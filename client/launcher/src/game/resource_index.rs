use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fmt::Write;
use tokio::sync::Mutex;

use super::GameClient;

#[derive(Default)]
pub(crate) struct Cache(Mutex<Option<Index>>);

struct Index {
    revision: String,
    entries: Vec<Entry>,
}

#[derive(Deserialize)]
struct Snapshot {
    revision: String,
    entries: Option<Vec<RawEntry>>,
}

#[derive(Deserialize)]
struct RawEntry {
    id: String,
    kind: String,
    name: String,
}

struct Entry {
    id: String,
    kind: String,
    name: String,
    normalized_id: String,
    normalized_name: String,
}

#[derive(Deserialize)]
struct Query {
    text: String,
    #[serde(default)]
    kinds: Vec<String>,
}

pub(super) async fn run(client: &GameClient<'_>, tool: &str, args: &Value) -> Result<String> {
    ensure!(tool == "res_id_resolve", "unknown resource tool {tool}");
    let query: Query = serde_json::from_value(args.clone())?;
    ensure!(!query.text.trim().is_empty(), "text is blank");
    let kinds = filter_kinds(&query.kinds)?;
    let search = normalize(&query.text);

    // Check the live revision on every lookup. Serialize refreshes within this session.
    let mut cache = client.cache().0.lock().await;
    let request = match cache.as_ref() {
        Some(index) => json!({"revision": index.revision}),
        None => json!({}),
    };
    let reply = client.request("registry.snapshot", &request).await?;
    let snapshot: Snapshot = serde_json::from_value(reply)?;
    let index = refresh(&mut cache, snapshot)?;
    Ok(index.resolve(&search, &kinds))
}

fn refresh(cache: &mut Option<Index>, snapshot: Snapshot) -> Result<&Index> {
    if let Some(entries) = snapshot.entries {
        return Ok(cache.insert(Index::new(snapshot.revision, entries)));
    }
    cache
        .as_ref()
        .filter(|index| index.revision == snapshot.revision)
        .context("registry.snapshot returned no entries for this revision")
}

fn filter_kinds(kinds: &[String]) -> Result<HashSet<String>> {
    let mut result = HashSet::new();
    for kind in kinds {
        let kind = kind.to_ascii_lowercase();
        match kind.as_str() {
            "tag" | "tags" => result.extend(["item_tag".to_owned(), "block_tag".to_owned()]),
            "item" | "block" | "item_tag" | "block_tag" => {
                result.insert(kind);
            }
            _ => anyhow::bail!("invalid resource kind {kind}"),
        }
    }
    Ok(result)
}

impl Index {
    fn new(revision: String, raw: Vec<RawEntry>) -> Self {
        let mut seen = HashSet::new();
        let mut entries = Vec::with_capacity(raw.len());
        for entry in raw {
            let kind = entry.kind.trim().to_ascii_lowercase();
            let id = entry.id.trim();
            let name = entry.name.trim();
            let normalized_name = normalize(name);
            if kind.is_empty() || id.is_empty() || normalized_name.is_empty() {
                continue;
            }
            if seen.insert((kind.clone(), id.to_owned())) {
                entries.push(Entry {
                    normalized_id: normalize(id),
                    normalized_name,
                    kind,
                    id: id.to_owned(),
                    name: name.to_owned(),
                });
            }
        }
        Self { revision, entries }
    }

    fn resolve(&self, query: &str, kinds: &HashSet<String>) -> String {
        let mut result = String::from("kind id name");
        if query.is_empty() {
            return result;
        }
        let mut matches: Vec<_> = self
            .entries
            .iter()
            .filter(|entry| kinds.is_empty() || kinds.contains(&entry.kind))
            .map(|entry| (entry.score(query), entry))
            .filter(|(score, _)| *score > 0.0)
            .collect();
        matches.sort_by(|(a, left), (b, right)| {
            b.total_cmp(a)
                .then_with(|| left.priority().cmp(&right.priority()))
                .then_with(|| left.id.len().cmp(&right.id.len()))
                .then_with(|| left.id.cmp(&right.id))
        });
        for (_, entry) in matches.into_iter().take(10) {
            let name = entry.name.replace(['\n', '\r'], " ");
            write!(result, "\n{} {} {name}", entry.kind, entry.id).unwrap();
        }
        result
    }
}

impl Entry {
    fn priority(&self) -> u8 {
        match self.kind.as_str() {
            "block" => 0,
            "item" => 1,
            "block_tag" => 2,
            "item_tag" => 3,
            _ => 4,
        }
    }

    fn score(&self, query: &str) -> f64 {
        let name = &self.normalized_name;
        let id = &self.normalized_id;
        let path = id.split_once(':').map_or(id.as_str(), |(_, path)| path);
        let name_score = if name == query {
            100.0
        } else if name.starts_with(query) {
            80.0
        } else if name.contains(query) {
            60.0
        } else {
            fuzzy(query, name) * 50.0
        };
        let id_score = if id == query {
            90.0
        } else if path == query {
            85.0
        } else if id.starts_with(query) || path.starts_with(query) {
            65.0
        } else if id.contains(query) || path.contains(query) {
            45.0
        } else {
            fuzzy(query, id) * 30.0
        };
        let score = name_score.max(id_score);
        if score > 0.0 && !self.id.starts_with("minecraft:") {
            score + 2.0
        } else {
            score
        }
    }
}

fn normalize(text: &str) -> String {
    text.to_lowercase()
        .chars()
        .filter(|ch| ch.is_alphanumeric() || matches!(ch, '_' | ':' | '.'))
        .collect()
}

fn fuzzy(query: &str, candidate: &str) -> f64 {
    let mut chars = candidate.chars();
    let mut matched = 0;
    for ch in query.chars() {
        if !chars.any(|other| other == ch) {
            break;
        }
        matched += 1;
    }
    if matched < 2 {
        return 0.0;
    }
    matched as f64 / candidate.chars().count() as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_localized_names_and_tag_aliases() {
        let snapshot: Snapshot = serde_json::from_value(json!({
            "revision": "world-1",
            "entries": [
                {"kind":"item","id":"minecraft:oak_planks","name":"橡木木板"},
                {"kind":"block","id":"minecraft:oak_planks","name":"橡木木板"},
                {"kind":"item_tag","id":"minecraft:planks","name":"planks"},
                {"kind":"block_tag","id":"minecraft:planks","name":"planks"},
                {"kind":"block_tag","id":"minecraft:planks","name":"duplicate"}
            ]
        }))
        .unwrap();
        let mut cache = None;
        let index = refresh(&mut cache, snapshot).unwrap();
        assert_eq!(
            index.resolve(&normalize("橡木 木板"), &HashSet::new()),
            "kind id name\nblock minecraft:oak_planks 橡木木板\nitem minecraft:oak_planks 橡木木板"
        );
        let kinds = filter_kinds(&["tags".into()]).unwrap();
        assert_eq!(
            index.resolve("planks", &kinds),
            "kind id name\nblock_tag minecraft:planks planks\nitem_tag minecraft:planks planks"
        );
        assert!(filter_kinds(&["fluid".into()]).is_err());
    }

    #[test]
    fn revisions_are_local_and_misses_cannot_return_stale_entries() {
        let mut cache = None;
        let snapshot = |revision: &str, entries| Snapshot {
            revision: revision.into(),
            entries,
        };
        refresh(&mut cache, snapshot("a", Some(vec![]))).unwrap();
        assert!(refresh(&mut cache, snapshot("a", None)).is_ok());
        assert!(refresh(&mut cache, snapshot("b", None)).is_err());
        assert!(refresh(&mut None, snapshot("a", None)).is_err());
        refresh(&mut cache, snapshot("b", Some(vec![]))).unwrap();
        assert!(refresh(&mut cache, snapshot("a", None)).is_err());
    }
}
