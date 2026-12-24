use std::collections::{BTreeMap, BTreeSet};

use super::{
    Conflict, Failure, Provider, Release, Requirement, ResolveReport, ResolveRequest, SelectedBy,
    Selection, Unresolved, Warning,
};
use crate::catalog::{
    Channel, DependencyRequirement, DependencyTarget as Lookup, FileRef, Platform, ProjectRef,
    Target,
};
use crate::digests::Algorithm;

const MAX_LOOKUPS: usize = 512;
const MAX_EDGES_PER_PASS: usize = 4_096;
const MAX_PASSES: usize = 16;

#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd)]
struct Demand {
    target: Lookup,
    parent: Option<FileRef>,
    owner: Option<ProjectRef>,
}

#[derive(Default)]
struct Cache(BTreeMap<Lookup, Result<Release, Failure>>);

impl Cache {
    async fn load(
        &mut self,
        provider: &impl Provider,
        target: &Target,
        keys: impl IntoIterator<Item = Lookup>,
    ) {
        let missing: Vec<_> = keys
            .into_iter()
            .filter(|key| !self.0.contains_key(key))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .take(MAX_LOOKUPS - self.0.len())
            .collect();
        for chunk in missing.chunks(4) {
            let get = |index: usize| async move {
                let key = chunk.get(index)?;
                let result = match key {
                    Lookup::Project(project) => provider.select_file(project, target).await,
                    Lookup::File(file) => provider.get_file(file, target).await,
                };
                Some((key.clone(), result))
            };
            let (a, b, c, d) = tokio::join!(get(0), get(1), get(2), get(3));
            self.0.extend([a, b, c, d].into_iter().flatten());
        }
    }

    fn get(&self, key: &Lookup) -> Result<&Release, Failure> {
        self.0
            .get(key)
            .ok_or_else(|| Failure::new("resolution_limit"))?
            .as_ref()
            .map_err(Clone::clone)
    }

    fn file(&self, file: &FileRef) -> Option<&Release> {
        self.get(&Lookup::File(file.clone())).ok()
    }
}

#[derive(Clone, Default, Eq, Ord, PartialEq, PartialOrd)]
struct Aliases(BTreeMap<ProjectRef, ProjectRef>);

impl Aliases {
    fn from_cache(cache: &Cache) -> Self {
        let mut slugs = BTreeMap::<_, BTreeSet<_>>::new();
        let mut releases = BTreeMap::new();
        for release in cache.0.values().filter_map(|result| result.as_ref().ok()) {
            if !release.slug.is_empty() {
                slugs
                    .entry((
                        release.file.project.platform,
                        release.slug.to_ascii_lowercase(),
                    ))
                    .or_default()
                    .insert(release.file.project.clone());
                releases.insert(&release.file.project, release);
            }
        }
        let mut aliases = BTreeMap::new();
        for release in releases.values() {
            let Some(other_slug) = &release.counterpart_slug else {
                continue;
            };
            let other_platform = match release.file.project.platform {
                Platform::CurseForge => Platform::Modrinth,
                Platform::Modrinth => Platform::CurseForge,
            };
            let Some(projects) = slugs.get(&(other_platform, other_slug.to_ascii_lowercase()))
            else {
                continue;
            };
            let mut candidates = projects.iter();
            if let (Some(other), None) = (candidates.next(), candidates.next()) {
                let known = &releases[other];
                if !known
                    .counterpart_slug
                    .as_ref()
                    .is_some_and(|slug| slug.eq_ignore_ascii_case(&release.slug))
                {
                    continue;
                }
                let (canonical, alias) = if &release.file.project < other {
                    (&release.file.project, other)
                } else {
                    (other, &release.file.project)
                };
                aliases.insert(alias.clone(), canonical.clone());
            }
        }
        Self(aliases)
    }

    fn group<'a>(&'a self, project: &'a ProjectRef) -> &'a ProjectRef {
        self.0.get(project).unwrap_or(project)
    }
}

fn file_rank(selected_by: SelectedBy) -> u8 {
    match selected_by {
        SelectedBy::Pinned => 0,
        SelectedBy::Dependency => 1,
        SelectedBy::Auto => 2,
    }
}

fn same_file(first: &Release, second: &Release) -> bool {
    first.file.reference == second.file.reference
        || (first.file.reference.platform != second.file.reference.platform
            && first.file.digests.iter().any(|digest| {
                digest.algorithm != Algorithm::Murmur2 && second.file.digests.contains(digest)
            }))
}

#[derive(Default)]
struct Group<'a> {
    // An unsuccessful pin still precludes silently substituting another file.
    has_pin: bool,
    unavailable_exact: bool,
    pins: BTreeMap<FileRef, &'a Release>,
    exact: BTreeMap<FileRef, &'a Release>,
}

impl<'a> Group<'a> {
    fn fixed(&self, target: Option<&Release>) -> Option<(&'a Release, SelectedBy)> {
        if self.has_pin {
            return self
                .pins
                .values()
                .copied()
                .find(|pin| target.is_none_or(|target| same_file(pin, target)))
                .map(|release| (release, SelectedBy::Pinned));
        }
        if self.unavailable_exact {
            return None;
        }
        let first = *self.exact.values().next()?;
        compatible_exact(self.exact.values().copied()).then_some((first, SelectedBy::Dependency))
    }

    fn has_fixed(&self) -> bool {
        self.has_pin || self.unavailable_exact || !self.exact.is_empty()
    }
}

#[derive(Debug)]
struct Node {
    release: Release,
    selected_by: SelectedBy,
    input: bool,
    parents: BTreeSet<FileRef>,
}

#[derive(Default)]
struct Closure {
    nodes: BTreeMap<FileRef, Node>,
    exact: BTreeMap<FileRef, BTreeSet<FileRef>>,
    unavailable_exact: BTreeSet<ProjectRef>,
    incompatible: BTreeSet<(FileRef, Lookup)>,
    unresolved: BTreeMap<(Lookup, &'static str), (BTreeSet<FileRef>, Failure)>,
    merged: BTreeSet<(FileRef, FileRef)>,
}

impl Closure {
    fn unresolved(&mut self, target: Lookup, parent: Option<FileRef>, failure: Failure) {
        self.unresolved
            .entry((target, failure.code))
            .or_insert_with(|| (BTreeSet::new(), failure))
            .0
            .extend(parent);
    }

    fn merge(&mut self, first: &FileRef, second: &FileRef) {
        if first.platform != second.platform {
            let (left, right) = if first < second {
                (first, second)
            } else {
                (second, first)
            };
            self.merged.insert((left.clone(), right.clone()));
        }
    }

    fn select(&mut self, demand: Demand, release: &Release, selected_by: SelectedBy) -> bool {
        let file = &release.file.reference;
        let new = !self.nodes.contains_key(file);
        let node = self.nodes.entry(file.clone()).or_insert_with(|| Node {
            release: release.clone(),
            selected_by,
            input: false,
            parents: BTreeSet::new(),
        });
        if file_rank(selected_by) < file_rank(node.selected_by) {
            node.selected_by = selected_by;
        }
        node.input |= demand.parent.is_none();
        node.parents.extend(demand.parent);
        new
    }
}

pub(crate) async fn resolve(provider: &impl Provider, request: ResolveRequest) -> ResolveReport {
    let roots: BTreeSet<_> = request
        .mods
        .into_iter()
        .map(|input| Demand {
            target: input.file.as_ref().map_or_else(
                || Lookup::Project(input.project.clone()),
                |file| Lookup::File(file.clone()),
            ),
            parent: None,
            owner: input.file.map(|_| input.project),
        })
        .collect();
    let Some(first) = roots.first() else {
        return ResolveReport::default();
    };
    let mut cache = Cache::default();
    cache
        .load(
            provider,
            &request.target,
            roots.iter().filter_map(|root| match &root.target {
                Lookup::File(file) => Some(Lookup::File(file.clone())),
                Lookup::Project(_) => None,
            }),
        )
        .await;
    let mut aliases = Aliases::from_cache(&cache);
    let mut exact = BTreeSet::new();
    let mut unavailable = BTreeSet::new();
    let mut previous = BTreeSet::new();
    for pass in 0..MAX_PASSES {
        let mut closure = walk(
            provider,
            &request.target,
            &roots,
            &aliases,
            &exact,
            &unavailable,
            &mut cache,
        )
        .await;
        let new_exact: BTreeSet<_> = closure.exact.keys().cloned().collect();
        let new_unavailable = closure.unavailable_exact.clone();
        let new_aliases = Aliases::from_cache(&cache);
        if new_exact == exact && new_aliases == aliases && new_unavailable == unavailable {
            return report(closure, &roots, &aliases, &cache);
        }
        // Rewalking drops the outgoing edges and provisional issues of any auto
        // selection that a newly discovered exact version replaces.
        previous.insert((exact, aliases, unavailable));
        if pass + 1 == MAX_PASSES
            || previous.contains(&(
                new_exact.clone(),
                new_aliases.clone(),
                new_unavailable.clone(),
            ))
        {
            closure.unresolved(first.target.clone(), None, Failure::new("resolution_limit"));
            return report(closure, &roots, &new_aliases, &cache);
        }
        exact = new_exact;
        unavailable = new_unavailable;
        aliases = new_aliases;
    }
    unreachable!("the final pass returns a report")
}

async fn walk(
    provider: &impl Provider,
    target: &Target,
    roots: &BTreeSet<Demand>,
    aliases: &Aliases,
    seed: &BTreeSet<FileRef>,
    unavailable: &BTreeSet<ProjectRef>,
    cache: &mut Cache,
) -> Closure {
    let mut closure = Closure::default();
    let mut pending = roots.clone();
    let mut auto = BTreeMap::<ProjectRef, Lookup>::new();
    let mut edges = 0;
    while !pending.is_empty() {
        cache
            .load(
                provider,
                target,
                pending.iter().filter_map(|demand| match &demand.target {
                    Lookup::File(file) => Some(Lookup::File(file.clone())),
                    Lookup::Project(_) => None,
                }),
            )
            .await;
        for demand in &pending {
            if let Lookup::File(file) = &demand.target
                && let Some(parent) = &demand.parent
            {
                if cache.file(file).is_some_and(|release| {
                    demand
                        .owner
                        .as_ref()
                        .is_none_or(|owner| owner == &release.file.project)
                }) {
                    closure
                        .exact
                        .entry(file.clone())
                        .or_default()
                        .insert(parent.clone());
                } else if let Some(owner) = &demand.owner {
                    closure.unavailable_exact.insert(owner.clone());
                }
            }
        }
        let fixed = groups(
            roots,
            aliases,
            seed.iter().chain(closure.exact.keys()),
            unavailable.iter().chain(&closure.unavailable_exact),
            cache,
        );
        let projects: Vec<_> = pending
            .iter()
            .filter_map(|demand| match &demand.target {
                Lookup::Project(project)
                    if !fixed
                        .get(aliases.group(project))
                        .is_some_and(Group::has_fixed)
                        && !auto.contains_key(aliases.group(project)) =>
                {
                    Some(demand.target.clone())
                }
                _ => None,
            })
            .collect();
        cache.load(provider, target, projects.iter().cloned()).await;
        for key in projects {
            if let Lookup::Project(project) = &key
                && cache.get(&key).is_ok()
            {
                // One automatic selection per confirmed project. Exact file requests use
                // the separate fixed requirements, checked by file ID or digest.
                auto.entry(aliases.group(project).clone()).or_insert(key);
            }
        }
        let fixed = groups(
            roots,
            aliases,
            seed.iter().chain(closure.exact.keys()),
            unavailable.iter().chain(&closure.unavailable_exact),
            cache,
        );
        let mut next = BTreeSet::new();
        for demand in pending {
            let picked = pick(&demand, aliases, &fixed, &auto, cache);
            let (release, selected_by) = match picked {
                Ok(Some(pick)) => pick,
                Ok(None) => continue,
                Err(failure) => {
                    closure.unresolved(demand.target, demand.parent, failure);
                    continue;
                }
            };
            match &demand.target {
                Lookup::File(file) => closure.merge(file, &release.file.reference),
                Lookup::Project(_) => {
                    if let Ok(other) = cache.get(&demand.target) {
                        closure.merge(&other.file.reference, &release.file.reference);
                    }
                }
            }
            if closure.select(demand, release, selected_by) {
                let source = &release.file.reference;
                for dependency in &release.file.dependencies {
                    if edges >= MAX_EDGES_PER_PASS {
                        closure.unresolved(
                            Lookup::File(source.clone()),
                            None,
                            Failure::new("resolution_limit"),
                        );
                        break;
                    }
                    edges += 1;
                    let key = dependency.target.clone();
                    match dependency.requirement {
                        DependencyRequirement::Required => {
                            let owner = match &key {
                                Lookup::File(file) => {
                                    release.file_dependency_owners.get(file).cloned()
                                }
                                Lookup::Project(_) => None,
                            };
                            next.insert(Demand {
                                target: key,
                                parent: Some(source.clone()),
                                owner,
                            });
                        }
                        DependencyRequirement::Incompatible => {
                            closure.incompatible.insert((source.clone(), key));
                        }
                        _ => {}
                    }
                }
            }
        }
        pending = next;
    }
    closure
}

fn groups<'a, 'b>(
    roots: &BTreeSet<Demand>,
    aliases: &Aliases,
    exact: impl Iterator<Item = &'b FileRef>,
    unavailable: impl Iterator<Item = &'b ProjectRef>,
    cache: &'a Cache,
) -> BTreeMap<ProjectRef, Group<'a>> {
    let mut groups = BTreeMap::<_, Group<'_>>::new();
    for root in roots {
        if let (Some(owner), Lookup::File(file)) = (&root.owner, &root.target) {
            let group = groups.entry(aliases.group(owner).clone()).or_default();
            group.has_pin = true;
            if let Some(release) = cache.file(file)
                && release.file.project == *owner
            {
                group.pins.insert(file.clone(), release);
            }
        }
    }
    for file in exact {
        if let Some(release) = cache.file(file) {
            groups
                .entry(aliases.group(&release.file.project).clone())
                .or_default()
                .exact
                .insert(file.clone(), release);
        }
    }
    for project in unavailable {
        groups
            .entry(aliases.group(project).clone())
            .or_default()
            .unavailable_exact = true;
    }
    groups
}

fn pick<'a>(
    demand: &Demand,
    aliases: &Aliases,
    groups: &BTreeMap<ProjectRef, Group<'a>>,
    auto: &BTreeMap<ProjectRef, Lookup>,
    cache: &'a Cache,
) -> Result<Option<(&'a Release, SelectedBy)>, Failure> {
    match &demand.target {
        Lookup::File(_) => {
            let release = cache.get(&demand.target)?;
            if demand
                .owner
                .as_ref()
                .is_some_and(|owner| owner != &release.file.project)
            {
                let code = if demand.parent.is_none() {
                    "file_project_mismatch"
                } else {
                    "identity_mismatch"
                };
                return Err(Failure::new(code));
            }
            if demand.parent.is_none() {
                return Ok(Some((release, SelectedBy::Pinned)));
            }
            let group = &groups[aliases.group(&release.file.project)];
            if group.has_pin && group.pins.is_empty() {
                return Err(Failure::new("pinned_file_unavailable"));
            }
            Ok(group.fixed(Some(release)))
        }
        Lookup::Project(project) => {
            let group = aliases.group(project);
            if let Some(fixed) = groups.get(group).filter(|group| group.has_fixed()) {
                if fixed.has_pin && fixed.pins.is_empty() {
                    return Err(Failure::new("pinned_file_unavailable"));
                }
                return Ok(fixed.fixed(None));
            }
            let release = cache.get(auto.get(group).unwrap_or(&demand.target))?;
            Ok(Some((release, SelectedBy::Auto)))
        }
    }
}

fn report(
    mut closure: Closure,
    roots: &BTreeSet<Demand>,
    aliases: &Aliases,
    cache: &Cache,
) -> ResolveReport {
    let mut report = ResolveReport::default();
    let mut ordered: Vec<_> = closure.nodes.values().collect();
    ordered.sort_by_key(|node| {
        (
            file_rank(node.selected_by),
            !node.input,
            &node.release.file.reference,
        )
    });
    let mut representatives = BTreeMap::new();
    let mut distinct: Vec<&Node> = Vec::new();
    for node in ordered {
        let file = &node.release.file.reference;
        if let Some(other) = distinct
            .iter()
            .find(|other| same_file(&node.release, &other.release))
        {
            let other = &other.release.file.reference;
            representatives.insert(file.clone(), other.clone());
            let (left, right) = if file < other {
                (file, other)
            } else {
                (other, file)
            };
            closure.merged.insert((left.clone(), right.clone()));
        } else {
            distinct.push(node);
        }
    }

    let mut selections = BTreeMap::<_, (bool, Selection)>::new();
    let mut unresolved = std::mem::take(&mut closure.unresolved);
    for (file, node) in &closure.nodes {
        let canonical = representatives.get(file).unwrap_or(file);
        let selected = &closure.nodes[canonical];
        let (input, selection) = selections.entry(canonical.clone()).or_insert_with(|| {
            (
                false,
                Selection {
                    release: selected.release.clone(),
                    selected_by: selected.selected_by,
                    required_by: Vec::new(),
                },
            )
        });
        *input |= node.input;
        selection.required_by.extend(node.parents.iter().cloned());
        if node.release.incomplete {
            unresolved.insert(
                (Lookup::File(file.clone()), "incomplete_metadata"),
                (node.parents.clone(), Failure::new("incomplete_metadata")),
            );
        }
    }
    for (_, (input, mut selection)) in selections {
        selection.required_by = canonical_parents(selection.required_by, &representatives);
        let release = &selection.release;
        let channel = match release.file.channel {
            Channel::Beta => Some("beta_selected"),
            Channel::Alpha => Some("alpha_selected"),
            Channel::Release => None,
        };
        for code in channel.into_iter().chain(
            release
                .distribution_restricted
                .then_some("distribution_restricted"),
        ) {
            report.warnings.push(Warning {
                code,
                files: vec![release.file.reference.clone()],
            });
        }
        if input {
            report.resolved_inputs.push(selection);
        } else {
            report.required.push(selection);
        }
    }
    let fixed = groups(
        roots,
        aliases,
        closure.exact.keys(),
        closure.unavailable_exact.iter(),
        cache,
    );
    for (project, group) in fixed {
        let mut files: Vec<_> = group
            .pins
            .values()
            .chain(group.exact.values())
            .copied()
            .collect();
        files.sort_by_key(|release| &release.file.reference);
        files.dedup_by_key(|release| &release.file.reference);
        if !compatible_exact(files.iter().copied()) {
            let mut requirements = Vec::new();
            for release in files {
                let file = &release.file.reference;
                if group.pins.contains_key(file) {
                    requirements.push(Requirement {
                        file: file.clone(),
                        required_by: Vec::new(),
                    });
                }
                if let Some(parents) = closure.exact.get(file) {
                    requirements.push(Requirement {
                        file: file.clone(),
                        required_by: canonical_parents(parents.iter().cloned(), &representatives),
                    });
                }
            }
            report.conflicts.push(Conflict::FileRequirements {
                project,
                requirements,
            });
        }
    }

    let known_files: BTreeMap<_, _> = cache
        .0
        .values()
        .filter_map(|result| result.as_ref().ok())
        .map(|release| (&release.file.reference, release))
        .collect();
    let mut incompatible = BTreeSet::new();
    for (source, target) in closure.incompatible {
        for (file, node) in &closure.nodes {
            let matches = match &target {
                Lookup::Project(project) => {
                    aliases.group(project) == aliases.group(&node.release.file.project)
                }
                Lookup::File(wanted) => {
                    let known = closure
                        .nodes
                        .get(wanted)
                        .map(|node| &node.release)
                        .or_else(|| known_files.get(wanted).copied());
                    if let Some(known) = known.filter(|known| same_file(known, &node.release)) {
                        let source_release = &closure.nodes[&source].release;
                        if source_release
                            .file_dependency_owners
                            .get(wanted)
                            .is_some_and(|owner| owner != &known.file.project)
                        {
                            unresolved
                                .entry((target.clone(), "identity_mismatch"))
                                .or_insert_with(|| {
                                    (BTreeSet::new(), Failure::new("identity_mismatch"))
                                })
                                .0
                                .insert(source.clone());
                            false
                        } else {
                            true
                        }
                    } else {
                        false
                    }
                }
            };
            if matches {
                incompatible.insert((
                    representatives.get(&source).unwrap_or(&source).clone(),
                    representatives.get(file).unwrap_or(file).clone(),
                ));
            }
        }
    }
    report.conflicts.extend(
        incompatible
            .into_iter()
            .map(|(source, target)| Conflict::Incompatible { source, target }),
    );
    for ((target, _), (parents, failure)) in unresolved {
        report.unresolved.push(Unresolved {
            target,
            required_by: canonical_parents(parents, &representatives),
            failure,
        });
    }

    for (left, right) in closure.merged {
        report.warnings.push(Warning {
            code: "cross_platform_merged",
            files: vec![left, right],
        });
    }
    for (index, left) in distinct.iter().enumerate() {
        let left = &left.release;
        for right in &distinct[index + 1..] {
            let right = &right.release;
            if left.file.project.platform != right.file.project.platform
                && aliases.group(&left.file.project) != aliases.group(&right.file.project)
                && ((!left.slug.is_empty() && left.slug.eq_ignore_ascii_case(&right.slug))
                    || (!left.name.is_empty() && left.name.eq_ignore_ascii_case(&right.name)))
            {
                report.warnings.push(Warning {
                    code: "possible_duplicate",
                    files: vec![left.file.reference.clone(), right.file.reference.clone()],
                });
            }
        }
    }
    report
}

fn compatible_exact<'a>(releases: impl Iterator<Item = &'a Release> + Clone) -> bool {
    releases.clone().enumerate().all(|(index, release)| {
        releases
            .clone()
            .skip(index + 1)
            .all(|other| same_file(release, other))
    })
}

fn canonical_parents(
    parents: impl IntoIterator<Item = FileRef>,
    representatives: &BTreeMap<FileRef, FileRef>,
) -> Vec<FileRef> {
    parents
        .into_iter()
        .map(|parent| representatives.get(&parent).cloned().unwrap_or(parent))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

#[cfg(test)]
#[path = "resolver_tests.rs"]
mod tests;
