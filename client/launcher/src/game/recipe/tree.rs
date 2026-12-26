use super::*;
use std::sync::Arc;

const MAX_NODES: usize = 4096;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Query {
    output_item_id: String,
    #[serde(default = "one")]
    output_count: u64,
    #[serde(default = "default_depth")]
    max_depth: usize,
    #[serde(default)]
    include_alternatives: bool,
    #[serde(default = "default_inventory")]
    use_inventory: bool,
    recipe_id: Option<String>,
    ingredient_item_id: Option<String>,
}

fn default_depth() -> usize {
    8
}

fn default_inventory() -> bool {
    true
}

impl Query {
    fn parse(args: &Value) -> Result<Self> {
        let mut query: Self = serde_json::from_value(args.clone())?;
        query.output_item_id = query.output_item_id.trim().into();
        ensure!(!query.output_item_id.is_empty(), "outputItemId is blank");
        ensure!(
            (1..=i32::MAX as u64).contains(&query.output_count),
            "outputCount must be a positive Int"
        );
        ensure!(query.max_depth <= 32, "maxDepth must be 0..32");
        for id in [&mut query.recipe_id, &mut query.ingredient_item_id] {
            *id = id
                .take()
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty());
        }
        Ok(query)
    }
}

#[derive(Default)]
struct Catalog {
    revision: Option<String>,
    recipes: HashMap<String, Vec<Arc<Process>>>,
    tags: TagMatches,
    stock: BTreeMap<String, u64>,
}

impl Catalog {
    fn apply(&mut self, items: &[String], batch: Batch, use_inventory: bool) -> Result<()> {
        if let Some(revision) = &self.revision {
            ensure!(*revision == batch.revision, "recipes changed during query");
        } else {
            self.revision = Some(batch.revision);
            if use_inventory {
                for stack in batch.inventory.context("recipe.query omitted inventory")? {
                    add(&mut self.stock, &stack.item_id, stack.count)?;
                }
            }
        }
        for item in items {
            self.recipes.insert(item.clone(), Vec::new());
        }
        for process in batch.recipes {
            let process = Arc::new(process);
            for output in &process.outputs {
                if let Some(candidates) = self.recipes.get_mut(&output.item_id)
                    && !candidates
                        .last()
                        .is_some_and(|last| Arc::ptr_eq(last, &process))
                {
                    candidates.push(process.clone());
                }
            }
        }
        // Keep the first view of each tag even if the player changes inventory between batches.
        for (tag, ids) in batch.tag_inventory_matches {
            self.tags.entry(tag).or_insert(ids);
        }
        Ok(())
    }

    fn take(&mut self, id: &str, count: u64) -> u64 {
        let Some(available) = self.stock.get_mut(id) else {
            return 0;
        };
        let used = count.min(*available);
        *available -= used;
        used
    }
}

fn add(map: &mut BTreeMap<String, u64>, id: &str, amount: u64) -> Result<()> {
    let count = map.entry(id.into()).or_default();
    *count = count
        .checked_add(amount)
        .context("recipe amount overflow")?;
    Ok(())
}

struct Node {
    id: String,
    count: u64,
    taken: u64,
    parent: Option<usize>,
    children: Vec<usize>,
    fluids: Vec<String>,
    process: Option<Arc<Process>>,
    batches: u64,
}

impl Node {
    fn new(id: String, count: u64, parent: Option<usize>) -> Self {
        Self {
            id,
            count,
            parent,
            taken: 0,
            children: Vec::new(),
            fluids: Vec::new(),
            process: None,
            batches: 0,
        }
    }

    fn label(&self) -> String {
        format!("{}x {}", self.count, self.id)
    }
}

struct Tree {
    nodes: Vec<Node>,
    frontier: std::ops::Range<usize>,
    catalog: Catalog,
    materials: BTreeMap<String, u64>,
    fluids: BTreeMap<String, u64>,
    leftovers: BTreeMap<String, u64>,
    unresolved: Vec<String>,
    alternatives: Vec<String>,
}

pub(super) async fn run(client: &GameClient<'_>, args: &Value) -> Result<String> {
    let query = Query::parse(args)?;
    let mut tree = Tree::new(&query);
    for depth in 0..=query.max_depth {
        let items = tree.missing();
        if !items.is_empty() {
            let mut request = json!({
                "items": items,
                "includeHidden": false,
                "inventory": query.use_inventory
            });
            if let Some(revision) = &tree.catalog.revision {
                request["revision"] = json!(revision);
            }
            if depth == 0
                && let Some(id) = &query.ingredient_item_id
            {
                request["ingredientItemId"] = json!(id);
            }
            let reply = client.request("recipe.query", &request).await?;
            tree.catalog
                .apply(&items, serde_json::from_value(reply)?, query.use_inventory)?;
        }
        tree.expand_layer(depth, &query)?;
        if tree.frontier.is_empty() {
            break;
        }
    }
    tree.render()
}

impl Tree {
    fn new(query: &Query) -> Self {
        Self {
            frontier: 0..1,
            nodes: vec![Node::new(
                query.output_item_id.clone(),
                query.output_count,
                None,
            )],
            catalog: Catalog::default(),
            materials: BTreeMap::new(),
            fluids: BTreeMap::new(),
            leftovers: BTreeMap::new(),
            unresolved: Vec::new(),
            alternatives: Vec::new(),
        }
    }

    fn missing(&self) -> Vec<String> {
        let mut seen = HashSet::new();
        self.frontier
            .clone()
            .map(|i| &self.nodes[i].id)
            .filter(|id| !self.catalog.recipes.contains_key(*id) && seen.insert(*id))
            .cloned()
            .collect()
    }

    fn expand_layer(&mut self, depth: usize, query: &Query) -> Result<()> {
        let start = self.nodes.len();
        for index in self.frontier.clone() {
            self.expand(index, depth, query)?;
        }
        self.frontier = start..self.nodes.len();
        Ok(())
    }

    fn cycle(&self, index: usize) -> bool {
        let mut parent = self.nodes[index].parent;
        while let Some(i) = parent {
            if self.nodes[i].id == self.nodes[index].id {
                return true;
            }
            parent = self.nodes[i].parent;
        }
        false
    }

    fn expand(&mut self, index: usize, depth: usize, query: &Query) -> Result<()> {
        let node = &mut self.nodes[index];
        node.taken = self.catalog.take(&node.id, node.count);
        let needed = node.count - node.taken;
        if needed == 0 {
            return Ok(());
        }
        let id = node.id.clone();
        let candidates = self
            .catalog
            .recipes
            .get(&id)
            .context("recipe catalog missing item")?;
        let selected = if index == 0 {
            query.recipe_id.as_deref()
        } else {
            None
        };
        let process = candidates
            .iter()
            .find(|process| selected.is_none_or(|id| process.recipe_id == id));
        if process.is_none() && selected.is_some() {
            self.unresolved.push(format!(
                "{} reason=recipe_resolution_not_found",
                node.label()
            ));
        }
        let Some(process) = process.or_else(|| candidates.first()).cloned() else {
            return add(&mut self.materials, &id, needed);
        };
        if self.cycle(index) {
            return self.stop(index, needed, "cycle");
        }
        if depth >= query.max_depth {
            return self.stop(index, needed, "max_depth");
        }
        let inputs = process.inputs()?;
        if inputs.is_empty() {
            return self.stop(index, needed, "recipe_has_no_inputs");
        }
        let output = process
            .output(&id)
            .context("recipe has no matching output")?;
        ensure!(output.count > 0, "recipe output count must be positive");
        let batches = needed.div_ceil(output.count);
        let extra = multiply(batches, output.count)? - needed;
        if extra > 0 {
            add(&mut self.leftovers, &id, extra)?;
        }
        if query.include_alternatives && candidates.len() > 1 {
            let alternatives = candidates
                .iter()
                .filter(|other| !Arc::ptr_eq(other, &process))
                .map(|other| other.recipe_id.as_str())
                .collect::<Vec<_>>();
            self.alternatives
                .push(format!("{id} recipes={}", alternatives.join("|")));
        }
        let preferred = if index == 0 {
            query.ingredient_item_id.as_deref()
        } else {
            None
        };
        let mut matched = false;
        for (_, ingredient, count) in inputs {
            ensure!(count > 0, "recipe ingredient count must be positive");
            let required = multiply(count, batches)?;
            let choice = ingredient.choose(preferred, &self.catalog);
            if let Some(stack) = choice {
                matched |= preferred == Some(stack.item_id.as_str());
                ensure!(stack.count > 0, "recipe stack count must be positive");
                let amount = multiply(stack.count, required)?;
                if let Some(remainder) = &stack.remainder {
                    add(
                        &mut self.leftovers,
                        &remainder.item_id,
                        multiply(remainder.count, amount)?,
                    )?;
                }
                ensure!(
                    self.nodes.len() < MAX_NODES,
                    "recipe tree exceeds {MAX_NODES} nodes"
                );
                let child = self.nodes.len();
                self.nodes
                    .push(Node::new(stack.item_id.clone(), amount, Some(index)));
                self.nodes[index].children.push(child);
            }
            for fluid in &ingredient.fluids {
                let amount = multiply(fluid.amount, required)?;
                add(&mut self.fluids, &fluid.fluid_id, amount)?;
                self.nodes[index]
                    .fluids
                    .push(format!("{amount}mb {}", fluid.fluid_id));
            }
            if choice.is_none() && ingredient.fluids.is_empty() {
                self.unresolved
                    .push(format!("{required}x {id} reason=ingredient_no_item_choice"));
            }
            if query.include_alternatives && ingredient.has_choices() {
                self.alternatives.push(format!(
                    "{id} ingredient={}",
                    ingredient.text(&self.catalog.tags)
                ));
            }
        }
        if preferred.is_some() && !matched {
            self.unresolved.push(format!(
                "{} reason=ingredient_resolution_not_found",
                self.nodes[index].label()
            ));
        }
        self.nodes[index].process = Some(process);
        self.nodes[index].batches = batches;
        Ok(())
    }

    fn stop(&mut self, index: usize, needed: u64, reason: &str) -> Result<()> {
        let id = &self.nodes[index].id;
        self.unresolved
            .push(format!("{needed}x {id} reason={reason}"));
        add(&mut self.materials, id, needed)
    }

    fn render(&self) -> Result<String> {
        let mut result = format!("target {}", self.nodes[0].label());
        let materials = self
            .materials
            .iter()
            .map(|(id, count)| format!("{count}x {id}"))
            .chain(
                self.fluids
                    .iter()
                    .map(|(id, count)| format!("{count}mb {id}")),
            )
            .collect::<Vec<_>>();
        if !materials.is_empty() {
            write!(result, "\nmaterials {}", materials.join(" + "))?;
        }
        let mut aliases = Vec::new();
        let mut steps = Vec::new();
        self.roadmap(0, &mut aliases, &mut steps);
        if !aliases.is_empty() {
            write!(result, "\nnodes\n{}", aliases.join("\n"))?;
        }
        result.push_str("\nroadmap");
        for step in steps {
            write!(result, "\n{step}")?;
        }
        if !self.leftovers.is_empty() {
            let values = self
                .leftovers
                .iter()
                .map(|(id, count)| format!("{count}x {id}"))
                .collect::<Vec<_>>();
            write!(result, "\nleftovers {}", values.join(" + "))?;
        }
        for line in &self.alternatives {
            write!(result, "\nalternatives {line}")?;
        }
        for line in &self.unresolved {
            write!(result, "\nunresolved {line}")?;
        }
        Ok(result)
    }

    fn roadmap(&self, index: usize, aliases: &mut Vec<String>, steps: &mut Vec<String>) -> String {
        let node = &self.nodes[index];
        let mut label = node.label();
        if node.taken > 0 {
            label.push_str(&format!(" (inventory={})", node.taken));
        }
        let Some(process) = &node.process else {
            return label;
        };
        let mut inputs = node
            .children
            .iter()
            .map(|child| self.roadmap(*child, aliases, steps))
            .collect::<Vec<_>>();
        inputs.extend(node.fluids.iter().cloned());
        if index != 0 {
            let alias = format!("N{}", aliases.len() + 1);
            aliases.push(format!("{alias} {label}"));
            label = alias;
        }
        let step = process.step(&inputs.join(" + "), &self.catalog.tags, Some(node.batches));
        steps.push(format!("{step}> {label}"));
        label
    }
}

impl Ingredient {
    fn has_choices(&self) -> bool {
        self.items.len() > 1 || !self.tags.is_empty() || self.fluids.len() > 1
    }

    fn choose(&self, preferred: Option<&str>, catalog: &Catalog) -> Option<&Stack> {
        let choices = self
            .items
            .iter()
            .chain(self.tags.iter().flat_map(|tag| tag.examples.iter()));
        choices
            .clone()
            .find(|stack| preferred == Some(stack.item_id.as_str()))
            .or_else(|| {
                choices.clone().find(|stack| {
                    catalog
                        .stock
                        .get(&stack.item_id)
                        .is_some_and(|count| *count > 0)
                })
            })
            .or_else(|| choices.into_iter().next())
    }
}

#[cfg(test)]
mod tests;
