use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write;

use super::GameClient;

mod tree;

type TagMatches = HashMap<String, Vec<String>>;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ListQuery {
    items: Vec<String>,
    #[serde(default)]
    include_hidden: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Batch {
    revision: String,
    recipes: Vec<Process>,
    inventory: Option<Vec<Stack>>,
    #[serde(default)]
    tag_inventory_matches: TagMatches,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Process {
    recipe_id: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    outputs: Vec<Stack>,
    #[serde(default)]
    fluid_outputs: Vec<Fluid>,
    #[serde(default)]
    inputs: Vec<Ingredient>,
    #[serde(default)]
    catalysts: Vec<Ingredient>,
    shape: Option<Shape>,
    experience: Option<f32>,
    cook_time: Option<u32>,
}

#[derive(Deserialize)]
struct Shape {
    pattern: Vec<String>,
    key: BTreeMap<char, Ingredient>,
}

#[derive(Deserialize)]
struct Ingredient {
    #[serde(default)]
    items: Vec<Stack>,
    #[serde(default)]
    fluids: Vec<Fluid>,
    #[serde(default)]
    tags: Vec<Tag>,
    #[serde(default = "one")]
    count: u64,
    #[serde(default = "certain")]
    chance: f32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Tag {
    tag_id: String,
    #[serde(default)]
    examples: Vec<Stack>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Stack {
    item_id: String,
    #[serde(default = "one")]
    count: u64,
    #[serde(default = "certain")]
    chance: f32,
    remainder: Option<Box<Stack>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Fluid {
    fluid_id: String,
    amount: u64,
    #[serde(default = "certain")]
    chance: f32,
}

fn one() -> u64 {
    1
}

fn certain() -> f32 {
    1.0
}

pub(super) async fn run(client: &GameClient<'_>, tool: &str, args: &Value) -> Result<String> {
    match tool {
        "recipe" => {
            let query: ListQuery = serde_json::from_value(args.clone())?;
            let items: Vec<_> = query.items.iter().map(|id| id.trim()).collect();
            ensure!(
                !items.is_empty() && items.iter().all(|id| !id.is_empty()),
                "items is blank"
            );
            let mut seen = HashSet::new();
            let unique: Vec<_> = items
                .iter()
                .copied()
                .filter(|id| seen.insert(*id))
                .collect();
            let reply = client
                .request(
                    "recipe.query",
                    &json!({
                        "items": unique,
                        "includeHidden": query.include_hidden,
                        "inventory": true
                    }),
                )
                .await?;
            let batch: Batch = serde_json::from_value(reply)?;
            batch.render(&items)
        }
        "recipe_tree" => tree::run(client, args).await,
        _ => bail!("unknown recipe tool {tool}"),
    }
}

impl Batch {
    fn render(&self, items: &[&str]) -> Result<String> {
        let mut by_item = HashMap::<&str, Vec<&Process>>::new();
        for process in &self.recipes {
            for output in &process.outputs {
                let candidates = by_item.entry(&output.item_id).or_default();
                if !candidates
                    .last()
                    .is_some_and(|last| std::ptr::eq(*last, process))
                {
                    candidates.push(process);
                }
            }
        }
        let mut result = String::new();
        for item in items {
            if !result.is_empty() {
                result.push_str("\n\n");
            }
            write!(result, "item {item}")?;
            let Some(processes) = by_item.get(item) else {
                result.push_str("\nunresolved reason=no_recipe");
                continue;
            };
            for (i, process) in processes.iter().enumerate() {
                write!(
                    result,
                    "\n{}. {}",
                    i + 1,
                    process.edge(&self.tag_inventory_matches)?
                )?;
            }
        }
        Ok(result)
    }
}

impl Process {
    fn output(&self, id: &str) -> Option<&Stack> {
        self.outputs.iter().find(|stack| stack.item_id == id)
    }

    // Shaped recipes repeat a symbol in the pattern. The collector stores its key only once.
    fn inputs(&self) -> Result<Vec<(Option<char>, &Ingredient, u64)>> {
        let Some(shape) = &self.shape else {
            return Ok(self
                .inputs
                .iter()
                .map(|input| (None, input, input.count))
                .collect());
        };
        let mut counts = BTreeMap::<char, u64>::new();
        let mut order = Vec::new();
        for symbol in shape
            .pattern
            .iter()
            .flat_map(|row| row.chars())
            .filter(|ch| *ch != ' ')
        {
            let count = counts.entry(symbol).or_default();
            if *count == 0 {
                order.push(symbol);
            }
            *count += 1;
        }
        order
            .into_iter()
            .map(|symbol| {
                let input = shape.key.get(&symbol).context("missing recipe shape key")?;
                Ok((Some(symbol), input, multiply(input.count, counts[&symbol])?))
            })
            .collect()
    }

    fn edge(&self, tags: &TagMatches) -> Result<String> {
        let inputs = self
            .inputs()?
            .into_iter()
            .map(|(symbol, ingredient, count)| match symbol {
                Some(symbol) => format!("{count}x {symbol}"),
                None => ingredient.text(tags),
            })
            .collect::<Vec<_>>()
            .join(" + ");
        let outputs = self
            .outputs
            .iter()
            .map(Stack::text)
            .chain(self.fluid_outputs.iter().map(Fluid::text))
            .collect::<Vec<_>>()
            .join(" + ");
        Ok(format!("{}> {outputs}", self.step(&inputs, tags, None)))
    }

    fn step(&self, inputs: &str, tags: &TagMatches, batches: Option<u64>) -> String {
        let mut attributes = vec![format!("recipe={}", self.recipe_id)];
        if let Some(batches) = batches {
            attributes.push(format!("batches={batches}"));
        }
        if let Some(shape) = &self.shape {
            attributes.push(format!("shape={}", shape.pattern.join("|")));
            for (symbol, ingredient) in &shape.key {
                attributes.push(format!("{symbol}={}", ingredient.text(tags)));
            }
        } else if self.kind.contains("crafting_shapeless") {
            attributes.push("layout=shapeless".into());
            for (i, ingredient) in self.inputs.iter().enumerate() {
                let symbol = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789"
                    .as_bytes()
                    .get(i)
                    .map_or_else(|| format!("I{i}"), |ch| char::from(*ch).to_string());
                attributes.push(format!("{symbol}={}", ingredient.text(tags)));
            }
        }
        if !self.catalysts.is_empty() {
            let catalysts = self
                .catalysts
                .iter()
                .map(|item| item.text(tags))
                .collect::<Vec<_>>();
            attributes.push(format!("catalysts={}", catalysts.join(" + ")));
        }
        if let Some(xp) = self.experience {
            attributes.push(format!("xp={xp:?}"));
        }
        if let Some(time) = self.cook_time {
            attributes.push(format!("time={time}t"));
        }
        let inputs = if inputs.is_empty() { "?" } else { inputs };
        format!("{inputs} --{}[{}]--", self.kind, attributes.join(","))
    }
}

fn multiply(a: u64, b: u64) -> Result<u64> {
    a.checked_mul(b).context("recipe amount overflow")
}

fn choices<T>(values: &[T], render: impl Fn(&T) -> String) -> String {
    let mut visible: Vec<_> = values.iter().take(4).map(render).collect();
    if values.len() > 4 {
        visible.push(format!("...(+{})", values.len() - 4));
    }
    visible.join("|")
}

impl Ingredient {
    fn text(&self, tags: &TagMatches) -> String {
        let mut parts = Vec::new();
        if !self.items.is_empty() {
            parts.push(choices(&self.items, |stack| {
                if stack.count == 1 && stack.chance == 1.0 && stack.remainder.is_none() {
                    stack.item_id.clone()
                } else {
                    stack.text()
                }
            }));
        }
        for tag in &self.tags {
            let matches = tags
                .get(&tag.tag_id)
                .filter(|v| !v.is_empty())
                .map_or_else(|| "none".into(), |ids| choices(ids, String::clone));
            parts.push(format!("#{} inv={matches}", tag.tag_id));
        }
        if !self.fluids.is_empty() {
            parts.push(choices(&self.fluids, |fluid| {
                format!(
                    "{}{}mb:{}",
                    chance(fluid.chance),
                    fluid.amount,
                    fluid.fluid_id
                )
            }));
        }
        let text = if parts.is_empty() {
            "?".into()
        } else {
            parts.join("|")
        };
        let prefix = chance(self.chance);
        if self.count == 1 {
            format!("{prefix}{text}")
        } else {
            format!("{prefix}{}x {text}", self.count)
        }
    }
}

fn chance(value: f32) -> &'static str {
    if value == 1.0 { "" } else { "~" }
}

impl Stack {
    fn text(&self) -> String {
        let mut result = format!("{}{}x {}", chance(self.chance), self.count, self.item_id);
        if let Some(remainder) = &self.remainder {
            result.push_str(" -> ");
            result.push_str(&remainder.text());
        }
        result
    }
}

impl Fluid {
    fn text(&self) -> String {
        format!("{}{}mb {}", chance(self.chance), self.amount, self.fluid_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn direct_recipe_preserves_layout_tag_matches_and_missing_items() {
        let batch: Batch = serde_json::from_value(json!({
            "revision": "world",
            "recipes": [{
                "type": "minecraft:crafting_shaped",
                "recipeId": "minecraft:stick",
                "outputs": [{"itemId":"minecraft:stick","count":4}],
                "shape": {
                    "pattern": ["A","A"],
                    "key": {"A":{"tags":[{"tagId":"minecraft:planks"}]}}
                }
            }],
            "tagInventoryMatches": {"minecraft:planks":["minecraft:oak_planks"]}
        }))
        .unwrap();
        assert_eq!(
            batch
                .render(&["minecraft:stick", "minecraft:stone"])
                .unwrap(),
            "item minecraft:stick\n1. 2x A --minecraft:crafting_shaped[recipe=minecraft:stick,shape=A|A,A=#minecraft:planks inv=minecraft:oak_planks]--> 4x minecraft:stick\n\nitem minecraft:stone\nunresolved reason=no_recipe"
        );
    }
}
