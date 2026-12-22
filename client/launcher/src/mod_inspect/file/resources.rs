use super::{InspectError, JarReader, ScanContext, clip, contains, decode_text, escape_pointer};
use crate::mod_inspect::valid_resource_id;
use serde_json::{Value, json};
use std::io::{self, Write};

const MAX_POINTER_BYTES: usize = 4096;
const MAX_CONDITION_POINTER_BYTES: usize = 8192;
const MAX_SNIPPET_BYTES: usize = 4 * super::SNIPPET_CHARS;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Section {
    Lang,
    ItemModel,
    Blockstate,
    Recipe,
    Tag,
    LootTable,
}

impl Section {
    pub(super) const NAMES: [&str; 6] = [
        "lang",
        "item_model",
        "blockstate",
        "recipe",
        "tag",
        "loot_table",
    ];

    fn name(self) -> &'static str {
        Self::NAMES[self as usize]
    }

    fn classify(path: &str) -> Option<(Self, &str, &str, Option<&'static str>)> {
        let path = path.strip_suffix(".json")?;
        let (root, path) = path.split_once('/')?;
        let (namespace, path) = path.split_once('/')?;
        let (folder, name) = path.split_once('/')?;
        let (section, name, kind) = match (root, folder) {
            ("assets", "lang") if !name.contains('/') => (Self::Lang, name, None),
            ("assets", "models") => (Self::ItemModel, name.strip_prefix("item/")?, Some("item")),
            ("assets", "blockstates") => (Self::Blockstate, name, Some("block")),
            ("data", "recipe") => (Self::Recipe, name, None),
            ("data", "tags") => {
                let (kind, name) = name.split_once('/')?;
                let kind = match kind {
                    "item" => "item",
                    "block" => "block",
                    _ => return None,
                };
                (Self::Tag, name, Some(kind))
            }
            ("data", "loot_table") => (Self::LootTable, name, None),
            _ => return None,
        };
        Some((section, namespace, name, kind))
    }
}

struct Selector<'a> {
    section: Option<&'a str>,
    kind: Option<&'a str>,
    id: Option<&'a str>,
    query: Option<&'a str>,
}

pub(super) fn scan(
    jar: &mut JarReader,
    ctx: &mut ScanContext,
    args: &Value,
) -> Result<(), InspectError> {
    let selector = Selector {
        section: args["section"].as_str(),
        kind: args["kind"].as_str(),
        id: args["resource_id"].as_str(),
        query: args["query"].as_str(),
    };
    for section in Section::NAMES {
        if selector.section.is_none_or(|selected| selected == section) {
            ctx.scope(section);
        }
    }
    ctx.scope("resource_declarations");
    ctx.scope("explicit_resource_ids");
    for index in 0..jar.entries().len() {
        ctx.check()?;
        let entry = &jar.entries()[index];
        let Some((section, namespace, name, kind)) = Section::classify(&entry.path) else {
            continue;
        };
        if selector
            .section
            .is_some_and(|selected| selected != section.name())
            || kind
                .zip(selector.kind)
                .is_some_and(|(known, wanted)| known != wanted)
            || (matches!(section, Section::Recipe | Section::LootTable)
                && selector.kind == Some("block"))
        {
            continue;
        }
        let entry = entry.clone();
        let id = format!("{namespace}:{name}");
        let id = explicit_id(&id);
        let language = (section == Section::Lang).then(|| name.to_owned());
        let bytes = match jar.read(&entry, ctx) {
            Ok(bytes) => bytes,
            Err(error) if error.fatal() => return Err(error),
            Err(error) => {
                ctx.skip(error.code, &entry.path);
                continue;
            }
        };
        let Ok(raw) = decode_text(&bytes) else {
            ctx.skip("unreadable_entry", &entry.path);
            continue;
        };
        let Ok(document) = serde_json::from_str::<Value>(raw) else {
            ctx.skip("invalid_resource_json", &entry.path);
            continue;
        };
        if !document.is_object() {
            ctx.skip("invalid_resource_json", &entry.path);
            continue;
        }
        let mut out = Evidence {
            ctx,
            selector: &selector,
            section,
            path: &entry.path,
        };
        match section {
            Section::Lang => lang(&mut out, language.as_deref().unwrap_or_default(), &document)?,
            Section::ItemModel | Section::Blockstate => {
                model(&mut out, kind, id, &document)?;
            }
            Section::Recipe => super::recipes::scan(&mut out, id, &document)?,
            Section::Tag => tag(&mut out, kind, id, &document)?,
            Section::LootTable => super::loot::scan(&mut out, id, &document)?,
        }
    }
    Ok(())
}

pub(super) fn explicit_id(text: &str) -> Option<&str> {
    valid_resource_id(text).then_some(text)
}

pub(super) fn child(pointer: &str, key: &str) -> String {
    format!("{pointer}/{}", escape_pointer(key))
}

pub(super) fn element(pointer: &str, index: usize) -> String {
    format!("{pointer}/{index}")
}

#[derive(Clone, Default)]
pub(super) struct Conditions {
    pointers: Vec<String>,
    truncated: bool,
}

impl Conditions {
    pub(super) fn with(&self, document: &Value, pointer: &str, key: &str) -> Self {
        let mut locations = self.clone();
        if document.get(key).is_some() {
            let path = child(pointer, key);
            let bytes: usize = self.pointers.iter().map(String::len).sum();
            if bytes + path.len() <= MAX_CONDITION_POINTER_BYTES {
                locations.pointers.push(path);
            } else {
                locations.truncated = true;
            }
        }
        locations
    }

    pub(super) fn attach(&self, details: &mut Value) {
        details["condition_pointers"] = json!(self.pointers);
        if self.truncated {
            details["conditions_truncated"] = json!(true);
        }
    }
}

pub(super) const CONDITIONS_KEY: &str = "neoforge:conditions";
pub(super) const VALUE_KEY: &str = "neoforge:value";

pub(super) fn conditional_document(document: &Value) -> (&Value, &'static str, Conditions) {
    let mut conditions = Conditions::default().with(document, "", CONDITIONS_KEY);
    if let Some(inner) = document
        .get(VALUE_KEY)
        .filter(|_| document.get(CONDITIONS_KEY).is_some())
    {
        let pointer = "/neoforge:value";
        conditions = conditions.with(inner, pointer, CONDITIONS_KEY);
        (inner, pointer, conditions)
    } else {
        (document, "", conditions)
    }
}

pub(super) struct Evidence<'a, 's> {
    ctx: &'a mut ScanContext,
    selector: &'a Selector<'s>,
    section: Section,
    path: &'a str,
}

impl Evidence<'_, '_> {
    pub(super) fn check(&self) -> Result<(), InspectError> {
        self.ctx.check()
    }

    pub(super) fn traversable(&mut self, pointer: &str, kind: Option<&str>) -> bool {
        if pointer.len() > MAX_POINTER_BYTES {
            self.unresolved("resource_pointer_limit", kind);
            false
        } else {
            true
        }
    }

    pub(super) fn unresolved(&mut self, code: &'static str, kind: Option<&str>) {
        if kind
            .zip(self.selector.kind)
            .is_none_or(|(known, wanted)| known == wanted)
        {
            self.ctx.unresolved(code, self.path);
        }
    }

    pub(super) fn query_relevant(&self, terms: &[Option<&str>]) -> bool {
        self.selector.query.is_none_or(|query| {
            contains(self.path, query) || terms.iter().flatten().any(|term| contains(term, query))
        })
    }

    fn matches(&self, kind: Option<&str>, id: Option<&str>, terms: &[Option<&str>]) -> bool {
        self.selector.kind.is_none_or(|wanted| kind == Some(wanted))
            && self.selector.id.is_none_or(|wanted| id == Some(wanted))
            && (self.query_relevant(terms)
                || id
                    .zip(self.selector.query)
                    .is_some_and(|(id, query)| contains(id, query)))
    }

    pub(super) fn emit(
        &mut self,
        evidence: &str,
        kind: Option<&str>,
        id: Option<&str>,
        pointer: &str,
        snippet: &Value,
        mut details: Value,
        terms: &[Option<&str>],
    ) -> Result<(), InspectError> {
        if !self.matches(kind, id, terms) || !self.traversable(pointer, kind) {
            return Ok(());
        }
        let (snippet, truncated) = snippet_for(snippet);
        details["section"] = json!(self.section.name());
        details["evidence"] = json!(evidence);
        details["kind"] = json!(kind);
        details["resource_id"] = json!(id);
        details["path"] = json!(self.path);
        details["pointer"] = json!(pointer);
        details["snippet"] = json!(snippet);
        details["snippet_truncated"] = json!(truncated);
        self.ctx.push(details)
    }
}

fn snippet_for(value: &Value) -> (String, bool) {
    if let Some(string) = value.as_str() {
        let (snippet, truncated) = clip(string);
        return (snippet.to_owned(), truncated);
    }
    let mut prefix = SnippetPrefix {
        bytes: Vec::new(),
        truncated: false,
    };
    let _ = serde_json::to_writer(&mut prefix, value);
    // The limit can split one UTF-8 character.
    let end = std::str::from_utf8(&prefix.bytes)
        .map_or_else(|error| error.valid_up_to(), |text| text.len());
    let text = std::str::from_utf8(&prefix.bytes[..end]).expect("valid UTF-8 prefix");
    let (snippet, clipped) = clip(text);
    (snippet.to_owned(), prefix.truncated || clipped)
}

struct SnippetPrefix {
    bytes: Vec<u8>,
    truncated: bool,
}

impl Write for SnippetPrefix {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let remaining = MAX_SNIPPET_BYTES - self.bytes.len();
        let copied = buf.len().min(remaining);
        self.bytes.extend_from_slice(&buf[..copied]);
        if copied < buf.len() {
            self.truncated = true;
            return Err(io::Error::other("snippet limit"));
        }
        Ok(copied)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn lang(out: &mut Evidence<'_, '_>, language: &str, document: &Value) -> Result<(), InspectError> {
    for (key, value) in document.as_object().into_iter().flatten() {
        out.check()?;
        let Some(text) = value.as_str() else {
            out.unresolved("invalid_translation", None);
            continue;
        };
        let (kind, key_tail) = match key.split_once('.') {
            Some((kind @ ("item" | "block"), tail)) => (Some(kind), Some(tail)),
            _ => (None, None),
        };
        // The conventional key maps "/" to "." in the item path. A second dot
        // after the namespace separator cannot be reversed unambiguously.
        let id = key_tail
            .and_then(|tail| tail.split_once('.'))
            .filter(|(_, path)| !path.contains(['.', '/']))
            .map(|(namespace, path)| format!("{namespace}:{path}"));
        let id = id.as_deref().and_then(explicit_id);
        if id.is_none()
            && let (Some(kind), Some(requested)) = (kind, out.selector.id)
            && key_tail == Some(requested.replace([':', '/'], ".").as_str())
        {
            out.unresolved("ambiguous_translation_id", Some(kind));
        }
        let (key_snippet, key_truncated) = clip(key);
        let pointer = child("", key);
        out.emit(
            "translation",
            kind,
            id,
            &pointer,
            value,
            json!({"language": language, "key": key_snippet, "key_truncated": key_truncated}),
            &[Some(key), Some(text)],
        )?;
    }
    Ok(())
}

fn model(
    out: &mut Evidence<'_, '_>,
    kind: Option<&str>,
    id: Option<&str>,
    document: &Value,
) -> Result<(), InspectError> {
    let reference = out.selector.query.and_then(|query| {
        if out.matches(kind, id, &[]) {
            return None;
        }
        let matches = |value: &Value| {
            value
                .as_str()
                .and_then(explicit_id)
                .is_some_and(|id| contains(id, query))
        };
        match out.section {
            Section::ItemModel => document
                .get("parent")
                .filter(|value| matches(value))
                .or_else(|| {
                    document["overrides"]
                        .as_array()?
                        .iter()
                        .filter_map(|value| value.get("model"))
                        .find(|value| matches(value))
                }),
            Section::Blockstate => {
                let mut variants = document["variants"]
                    .as_object()
                    .into_iter()
                    .flatten()
                    .map(|(_, v)| v)
                    .chain(
                        document["multipart"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|part| part.get("apply")),
                    );
                variants.find_map(|variant| {
                    let mut models = variant
                        .as_array()
                        .map(Vec::as_slice)
                        .unwrap_or(std::slice::from_ref(variant))
                        .iter();
                    models.find_map(|model| model.get("model").filter(|value| matches(value)))
                })
            }
            _ => None,
        }
    });
    let reference = reference.and_then(Value::as_str);
    out.emit(
        out.section.name(),
        kind,
        id,
        "",
        document,
        json!({"matched_reference": reference}),
        &[reference],
    )
}

fn tag(
    out: &mut Evidence<'_, '_>,
    kind: Option<&str>,
    containing_tag: Option<&str>,
    document: &Value,
) -> Result<(), InspectError> {
    let (document, pointer, conditions) = conditional_document(document);
    let Some(values) = document["values"].as_array() else {
        out.unresolved("invalid_tag_values", kind);
        return Ok(());
    };
    let replace = document["replace"].as_bool();
    for (index, value) in values.iter().enumerate() {
        out.check()?;
        let raw = value.as_str().or_else(|| value["id"].as_str());
        let (id, tag_id) = match raw {
            Some(raw) => match raw.strip_prefix('#') {
                Some(tag) => (None, explicit_id(tag)),
                None => (explicit_id(raw), None),
            },
            None => (None, None),
        };
        if id.is_none() && tag_id.is_none() && out.query_relevant(&[containing_tag, raw]) {
            out.unresolved("unresolved_tag_member", kind);
        }
        let pointer = element(&child(pointer, "values"), index);
        let mut details = json!({
            "containing_tag_id": containing_tag, "tag_id": tag_id, "replace": replace,
            "required": value["required"].as_bool(),
        });
        conditions.attach(&mut details);
        out.emit(
            "tag_member",
            kind,
            id,
            &pointer,
            value,
            details,
            &[containing_tag, raw],
        )?;
    }
    Ok(())
}
