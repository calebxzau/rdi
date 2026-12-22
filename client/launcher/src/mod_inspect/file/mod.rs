use super::{InspectError, JarReader, ScanContext, text_path, valid_path};
use serde_json::{Value, json};

mod loot;
mod recipes;
mod resources;
#[cfg(test)]
mod tests;

pub(crate) const VERSION: u32 = 1;
const METADATA: &str = "META-INF/neoforge.mods.toml";
const SNIPPET_CHARS: usize = 256;

pub(crate) fn properties() -> Value {
    json!({
        "view": {
            "type": "string",
            "enum": ["resources", "metadata", "entries", "read"],
            "default": "resources",
            "description": "Resource evidence, NeoForge mod declarations, outer JAR directory, or one UTF-8 text entry."
        },
        "section": {
            "type": "string",
            "enum": resources::Section::NAMES,
            "description": "Restrict the resources view to one resource section."
        },
        "path": {
            "type": "string",
            "minLength": 1,
            "maxLength": 512,
            "description": "Exact case-sensitive outer JAR entry path for the read view. Must be a supported text file."
        }
    })
}

pub(crate) fn validate(args: &Value) -> Result<(), InspectError> {
    let restricted: &[&str] = match args.get("view") {
        None => &["path"],
        Some(view) => match view.as_str() {
            Some("resources") => &["path"],
            Some("metadata") => &["query", "resource_id", "kind", "section", "path"],
            Some("entries") => &["resource_id", "kind", "section", "path"],
            Some("read") => &["query", "resource_id", "kind", "section", "limit"],
            _ => return Err(InspectError::invalid("view")),
        },
    };
    if let Some(field) = restricted.iter().find(|field| args.get(**field).is_some()) {
        return Err(InspectError::invalid(field));
    }
    if let Some(section) = args.get("section")
        && !section
            .as_str()
            .is_some_and(|s| resources::Section::NAMES.contains(&s))
    {
        return Err(InspectError::invalid("section"));
    }
    if args["view"] == "read"
        && !args["path"]
            .as_str()
            .is_some_and(|path| path.trim() == path && valid_path(path) && text_path(path))
    {
        return Err(InspectError::invalid("path"));
    }
    Ok(())
}

pub(super) fn scan(
    jar: &mut JarReader,
    ctx: &mut ScanContext,
    args: &Value,
) -> Result<(), InspectError> {
    match args["view"].as_str().unwrap_or("resources") {
        "resources" => resources::scan(jar, ctx, args),
        "metadata" => metadata(jar, ctx),
        "entries" => {
            ctx.scope("archive_directory");
            let query = args["query"].as_str();
            for entry in jar.entries() {
                ctx.check()?;
                ctx.scanned();
                if query.is_none_or(|query| contains(&entry.path, query)) {
                    ctx.push(json!({
                        "path": entry.path, "size": entry.size, "readable": entry.readable
                    }))?;
                }
            }
            Ok(())
        }
        "read" => {
            ctx.scope("exact_text_entry");
            let path = args["path"]
                .as_str()
                .ok_or_else(|| InspectError::invalid("path"))?;
            let entry = jar.entry(path)?;
            if !text_path(path) {
                return Err(unreadable_text());
            }
            let bytes = jar.read(&entry, ctx)?;
            ctx.push(json!({"path": path, "offset": 0, "text": decode_text(&bytes)?}))
        }
        _ => Err(InspectError::invalid("view")),
    }
}

fn metadata(jar: &mut JarReader, ctx: &mut ScanContext) -> Result<(), InspectError> {
    ctx.scope("neoforge_mods_toml");
    let entry = match jar.entry(METADATA) {
        Ok(entry) => entry,
        Err(error) if error.code == "entry_not_found" => return Ok(()),
        Err(error) => return Err(error),
    };
    let bytes = jar.read(&entry, ctx)?;
    let table = toml::from_str::<toml::Table>(decode_text(&bytes)?).map_err(|_| {
        InspectError::new(
            "unreadable_entry",
            "The NeoForge metadata is not valid TOML.",
        )
    })?;
    let Some(mods) = table.get("mods") else {
        return Ok(());
    };
    let mods = mods.as_array().ok_or_else(|| {
        InspectError::new(
            "unreadable_entry",
            "The NeoForge mods declaration is not an array.",
        )
    })?;
    for (index, declaration) in mods.iter().enumerate() {
        ctx.check()?;
        let Some(mod_id) = toml_text(declaration, "modId").filter(|id| !id.is_empty()) else {
            ctx.unresolved("malformed_mod_declaration", METADATA);
            continue;
        };
        // A JSON Pointer locates a declaration in the TOML document's parsed tree.
        let (mod_id_snippet, id_truncated) = clip(mod_id);
        let (display_name, name_truncated) = clip_optional(toml_text(declaration, "displayName"));
        let (version, version_truncated) = clip_optional(toml_text(declaration, "version"));
        ctx.push(json!({
            "path": METADATA, "pointer": format!("/mods/{index}"),
            "evidence": "mod_declaration", "mod_id": mod_id_snippet,
            "display_name": display_name, "version": version,
            "snippet_truncated": id_truncated || name_truncated || version_truncated
        }))?;
        let Some(dependencies) = table.get("dependencies").and_then(|deps| deps.get(mod_id)) else {
            continue;
        };
        let Some(dependencies) = dependencies.as_array() else {
            ctx.unresolved("malformed_dependency_declaration", METADATA);
            continue;
        };
        for (index, dependency) in dependencies.iter().enumerate() {
            ctx.check()?;
            let Some(dependency_id) = toml_text(dependency, "modId").filter(|id| !id.is_empty())
            else {
                ctx.unresolved("malformed_dependency_declaration", METADATA);
                continue;
            };
            if id_truncated {
                ctx.unresolved("metadata_pointer_limit", METADATA);
                break;
            }
            let pointer = format!("/dependencies/{}/{index}", escape_pointer(mod_id));
            let (dependency_id, dep_truncated) = clip(dependency_id);
            let (dependency_type, type_truncated) = clip_optional(toml_text(dependency, "type"));
            let (version_range, range_truncated) =
                clip_optional(toml_text(dependency, "versionRange"));
            let (ordering, ordering_truncated) = clip_optional(toml_text(dependency, "ordering"));
            let (side, side_truncated) = clip_optional(toml_text(dependency, "side"));
            let (reason, reason_truncated) = clip_optional(toml_text(dependency, "reason"));
            ctx.push(json!({
                "path": METADATA, "pointer": pointer, "evidence": "dependency_declaration",
                "mod_id": mod_id, "dependency_id": dependency_id, "dependency_type": dependency_type,
                "version_range": version_range, "ordering": ordering, "side": side, "reason": reason,
                "mandatory": dependency.get("mandatory").and_then(toml::Value::as_bool),
                "snippet_truncated": dep_truncated || type_truncated || range_truncated
                    || ordering_truncated || side_truncated || reason_truncated
            }))?;
        }
    }
    Ok(())
}

fn toml_text<'a>(declaration: &'a toml::Value, key: &str) -> Option<&'a str> {
    declaration.get(key).and_then(toml::Value::as_str)
}

fn unreadable_text() -> InspectError {
    InspectError::new("unreadable_entry", "The entry is not readable UTF-8 text.")
}

fn decode_text(bytes: &[u8]) -> Result<&str, InspectError> {
    let text = std::str::from_utf8(bytes).map_err(|_| unreadable_text())?;
    if bytes
        .iter()
        .any(|byte| matches!(byte, 0..=8 | 11..=12 | 14..=31 | 127))
    {
        return Err(unreadable_text());
    }
    Ok(text)
}

fn contains(text: &str, query: &str) -> bool {
    text.to_ascii_lowercase()
        .contains(&query.to_ascii_lowercase())
}

fn clip(text: &str) -> (&str, bool) {
    match text.char_indices().nth(SNIPPET_CHARS) {
        Some((index, _)) => (&text[..index], true),
        None => (text, false),
    }
}

fn clip_optional(text: Option<&str>) -> (Option<&str>, bool) {
    match text {
        Some(text) => {
            let (snippet, truncated) = clip(text);
            (Some(snippet), truncated)
        }
        None => (None, false),
    }
}

fn escape_pointer(segment: &str) -> String {
    segment.replace('~', "~0").replace('/', "~1")
}
