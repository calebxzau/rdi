use super::resources::{Conditions, Evidence, child, conditional_document, element, explicit_id};
use super::{InspectError, clip};
use serde_json::{Value, json};

struct Table<'a> {
    id: Option<&'a str>,
    loot_type: Option<&'a str>,
}

pub(super) fn scan(
    out: &mut Evidence<'_, '_>,
    id: Option<&str>,
    document: &Value,
) -> Result<(), InspectError> {
    let (document, pointer, conditions) = conditional_document(document);
    if !document.is_object() {
        out.unresolved("malformed_loot_table", Some("item"));
        return Ok(());
    }
    let table = Table {
        id,
        loot_type: document["type"].as_str(),
    };
    table.pools(out, document, pointer, &conditions)
}

impl Table<'_> {
    fn pools(
        &self,
        out: &mut Evidence<'_, '_>,
        table: &Value,
        pointer: &str,
        conditions: &Conditions,
    ) -> Result<(), InspectError> {
        out.check()?;
        if !out.traversable(pointer, Some("item")) {
            return Ok(());
        }
        let Some(pools) = table.get("pools") else {
            return Ok(());
        };
        let Some(pools) = pools.as_array() else {
            out.unresolved("malformed_loot_table", Some("item"));
            return Ok(());
        };
        let conditions = conditions.with(table, pointer, "conditions");
        let pointer = child(pointer, "pools");
        for (index, pool) in pools.iter().enumerate() {
            out.check()?;
            let pool_pointer = element(&pointer, index);
            let conditions = conditions.with(pool, &pool_pointer, "conditions");
            self.entries(
                out,
                &pool["entries"],
                &child(&pool_pointer, "entries"),
                &conditions,
            )?;
        }
        Ok(())
    }

    fn entries(
        &self,
        out: &mut Evidence<'_, '_>,
        entries: &Value,
        pointer: &str,
        conditions: &Conditions,
    ) -> Result<(), InspectError> {
        if !out.traversable(pointer, Some("item")) {
            return Ok(());
        }
        let Some(entries) = entries.as_array() else {
            out.unresolved("malformed_loot_entries", Some("item"));
            return Ok(());
        };
        for (index, entry) in entries.iter().enumerate() {
            out.check()?;
            let pointer = element(pointer, index);
            let conditions = conditions.with(entry, &pointer, "conditions");
            self.entry(out, entry, &pointer, &conditions)?;
        }
        Ok(())
    }

    fn entry(
        &self,
        out: &mut Evidence<'_, '_>,
        entry: &Value,
        pointer: &str,
        conditions: &Conditions,
    ) -> Result<(), InspectError> {
        let entry_type = entry["type"].as_str();
        let vanilla = entry_type.and_then(|kind| match kind.split_once(':') {
            None => Some(kind),
            Some(("minecraft", name)) => Some(name),
            _ => None,
        });
        let name = entry["name"].as_str();
        let mut details = json!({
            "loot_table_id": self.id,
            "loot_type": self.loot_type.map(|name| clip(name).0),
            "entry_type": entry_type.map(|name| clip(name).0),
        });
        conditions.attach(&mut details);
        match vanilla {
            Some("item") => {
                let id = name.and_then(explicit_id);
                if id.is_none() && out.query_relevant(&[self.id, self.loot_type, entry_type, name])
                {
                    out.unresolved("unresolved_loot_item", Some("item"));
                }
                out.emit(
                    "loot_entry",
                    Some("item"),
                    id,
                    pointer,
                    entry,
                    details,
                    &[self.id, self.loot_type, entry_type, name],
                )
            }
            Some("tag") => {
                let tag_id = name.and_then(explicit_id);
                if tag_id.is_none()
                    && out.query_relevant(&[self.id, self.loot_type, entry_type, name])
                {
                    out.unresolved("unresolved_loot_tag", Some("item"));
                }
                details["tag_id"] = json!(tag_id);
                out.emit(
                    "loot_entry",
                    Some("item"),
                    None,
                    pointer,
                    entry,
                    details,
                    &[self.id, self.loot_type, entry_type, name],
                )
            }
            Some("alternatives" | "group" | "sequence") => self.entries(
                out,
                &entry["children"],
                &child(pointer, "children"),
                conditions,
            ),
            Some("loot_table") => {
                let target = &entry["value"];
                if target.is_object() {
                    return self.pools(out, target, &child(pointer, "value"), conditions);
                }
                let reference = target.as_str();
                let table_id = reference.and_then(explicit_id);
                if table_id.is_none()
                    && out.query_relevant(&[self.id, self.loot_type, entry_type, reference])
                {
                    out.unresolved("unresolved_loot_table", Some("item"));
                }
                details["referenced_loot_table_id"] = json!(table_id);
                out.emit(
                    "reference",
                    None,
                    None,
                    pointer,
                    entry,
                    details,
                    &[self.id, self.loot_type, entry_type, reference],
                )
            }
            Some("empty") => Ok(()),
            _ => {
                if out.query_relevant(&[self.id, self.loot_type, entry_type, name]) {
                    out.unresolved("unsupported_loot_entry", Some("item"));
                }
                details["reference_id"] = json!(name.map(|name| clip(name).0));
                out.emit(
                    "reference",
                    None,
                    None,
                    pointer,
                    entry,
                    details,
                    &[self.id, self.loot_type, entry_type, name],
                )
            }
        }
    }
}
