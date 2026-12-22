//! Read-only JVM class inspection. No class loading, linking or execution.
mod annotations;
mod class;
pub(crate) mod jvm;
mod registrations;

use super::{InspectError, JarReader, ScanContext};
use class::{Class, Member};
use serde_json::{Value, json};

pub(crate) const VERSION: u32 = 1;

pub(crate) fn properties() -> Value {
    json!({
        "view": {"type": "string", "default": "registrations", "enum": ["registrations", "classes", "members", "calls", "strings", "annotations"],
                 "description": "Defaults to registrations. Generic JVM views also support local archives without a Minecraft target."},
        "class_name": {"type": "string", "minLength": 1, "maxLength": 512,
                       "description": "Exact JVM class name, dotted or slash-separated. Applies to members, calls, strings and annotations."},
        "method": {"type": "string", "minLength": 1, "maxLength": 256,
                   "description": "Exact name shared by all overloads. Requires class_name and applies to calls, strings and annotations."},
    })
}

pub(crate) fn validate(args: &Value) -> Result<(), InspectError> {
    let view = args["view"].as_str().unwrap_or("registrations");
    if !matches!(
        view,
        "registrations" | "classes" | "members" | "calls" | "strings" | "annotations"
    ) {
        return Err(InspectError::invalid("view"));
    }
    for key in ["kind", "resource_id"] {
        if args.get(key).is_some() && view != "registrations" {
            return Err(InspectError::invalid(key));
        }
    }
    if let Some(value) = args.get("class_name") {
        let name = value
            .as_str()
            .ok_or_else(|| InspectError::invalid("class_name"))?;
        if !matches!(view, "members" | "calls" | "strings" | "annotations")
            || name.len() > 512
            || name.trim() != name
            || name.contains(char::is_control)
            || name.contains([';', '['])
            || name.contains('.') && name.contains('/')
            || name.split(['.', '/']).any(str::is_empty)
        {
            return Err(InspectError::invalid("class_name"));
        }
    }
    if let Some(value) = args.get("method") {
        let name = value
            .as_str()
            .ok_or_else(|| InspectError::invalid("method"))?;
        if !matches!(view, "calls" | "strings" | "annotations")
            || args.get("class_name").is_none()
            || name.is_empty()
            || name.len() > 256
            || name.trim() != name
            || name.contains(char::is_control)
            || (!matches!(name, "<init>" | "<clinit>")
                && name.contains(['.', ';', '[', '/', '<', '>', '(', ')']))
        {
            return Err(InspectError::invalid("method"));
        }
    }
    Ok(())
}

pub(super) fn scan(
    jar: &mut JarReader,
    ctx: &mut ScanContext,
    args: &Value,
) -> Result<(), InspectError> {
    let view = args["view"].as_str().unwrap_or("registrations");
    match view {
        "registrations" => {
            ctx.scope("neoforge_1_21_1_deferred_register_items_blocks");
            ctx.scope("straight_line_registrar_provenance");
        }
        "classes" => ctx.scope("jvm_class_declarations"),
        "members" => ctx.scope("jvm_field_and_method_declarations"),
        "calls" => ctx.scope("jvm_direct_invocation_instructions"),
        "strings" => ctx.scope("jvm_ldc_string_constants"),
        "annotations" => ctx.scope("jvm_declaration_and_parameter_annotations"),
        _ => return Err(InspectError::invalid("view")),
    }
    let class_filter = args["class_name"]
        .as_str()
        .map(|name| name.replace('.', "/"));
    for index in 0..jar.entries().len() {
        ctx.check()?;
        let entry = &jar.entries()[index];
        if !entry.path.ends_with(".class") {
            continue;
        }
        if entry.path.starts_with("META-INF/versions/") {
            ctx.scope("multi_release_classes_excluded");
            ctx.skip("multi_release_skipped", &entry.path);
            continue;
        }
        let entry = entry.clone();
        let bytes = match jar.read(&entry, ctx) {
            Ok(bytes) => bytes,
            Err(e) if e.fatal() => return Err(e),
            Err(e) => {
                ctx.skip(e.code, &entry.path);
                continue;
            }
        };
        let class = match Class::read(&bytes) {
            Ok(class) => class,
            Err(_) => {
                ctx.skip("malformed_class", &entry.path);
                continue;
            }
        };
        if class_filter
            .as_ref()
            .is_some_and(|name| name != class.name())
        {
            continue;
        }
        let result = if view == "registrations" {
            registrations::scan(&class, &entry.path, ctx, args)
        } else {
            generic(&class, &entry.path, ctx, args, view)
        };
        match result {
            Ok(()) => {}
            Err(ClassScanError::Malformed) => ctx.skip("malformed_class", &entry.path),
            Err(ClassScanError::Inspect(e)) => return Err(e),
        }
    }
    Ok(())
}

pub(super) enum ClassScanError {
    Malformed,
    Inspect(InspectError),
}

impl From<anyhow::Error> for ClassScanError {
    fn from(_: anyhow::Error) -> Self {
        Self::Malformed
    }
}

impl From<InspectError> for ClassScanError {
    fn from(error: InspectError) -> Self {
        Self::Inspect(error)
    }
}

fn symbol((owner, name, descriptor): (&str, &str, &str)) -> String {
    format!("{}#{name}{descriptor}", owner.replace('/', "."))
}

fn fits<'a>(query: Option<&str>, fields: impl IntoIterator<Item = &'a str>) -> bool {
    query.is_none_or(|query| {
        if query.is_empty() {
            return true;
        }
        let needle = query.as_bytes();
        fields.into_iter().any(|field| {
            field
                .as_bytes()
                .windows(needle.len())
                .any(|candidate| candidate.eq_ignore_ascii_case(needle))
        })
    })
}

fn clip(value: &str, max_chars: usize) -> &str {
    value
        .char_indices()
        .nth(max_chars)
        .map_or(value, |(end, _)| &value[..end])
}

fn snippet<'a>(text: &'a str, query: Option<&str>) -> &'a str {
    let Some(query) = query.filter(|q| !q.is_empty()) else {
        return clip(text, 256);
    };
    // Use the same literal matching semantics as the filter and keep the hit in view.
    let offset = text
        .as_bytes()
        .windows(query.len())
        .position(|value| value.eq_ignore_ascii_case(query.as_bytes()))
        .unwrap_or(0);
    clip(&text[offset..], 256)
}

fn generic(
    class: &Class,
    path: &str,
    ctx: &mut ScanContext,
    args: &Value,
    view: &str,
) -> Result<(), ClassScanError> {
    let class_name = class.name().replace('/', ".");
    let query = args["query"].as_str();
    let method = args["method"].as_str();
    let class_display = clip(&class_name, 1024);
    if view == "classes" {
        if fits(query, [&*class_name]) {
            let mut interfaces = Vec::new();
            let mut total = 0;
            let mut truncated = class_display != class_name;
            for interface in class.interfaces() {
                let piece = clip(interface, 1024);
                total += piece.len();
                if total > 8192 || interfaces.len() == 128 {
                    truncated = true;
                    break;
                }
                truncated |= interface != piece;
                interfaces.push(piece.replace('/', "."));
            }
            let parent = class.parent().map(|parent| {
                let piece = clip(parent, 1024);
                truncated |= piece != parent;
                piece.replace('/', ".")
            });
            ctx.push(
                json!({"path": path, "class_name": class_display, "super_class": parent,
                "interfaces": interfaces, "major_version": class.major, "access_flags": class.flags,
                "truncated": truncated}),
            )?;
        }
        return Ok(());
    }
    if view == "annotations" {
        annotations::scan(class, path, &class_name, ctx, args)?;
        return Ok(());
    }
    if view == "members" {
        for (kind, members) in [("field", &class.fields), ("method", &class.methods)] {
            for member in members {
                ctx.check()?;
                let name = member.name(&class.pool);
                let descriptor = member.descriptor(&class.pool);
                if fits(query, [name, descriptor]) {
                    let name_display = clip(name, 512);
                    let desc_display = clip(descriptor, 1024);
                    ctx.push(json!({"path": path, "class_name": class_display, "member_type": kind,
                        "name": name_display, "descriptor": desc_display, "access_flags": member.flags,
                        "truncated": class_display != class_name || name != name_display || descriptor != desc_display}))?;
                }
            }
        }
        return Ok(());
    }
    for member in &class.methods {
        ctx.check()?;
        if method.is_none_or(|name| name == member.name(&class.pool)) {
            method_rows(ctx, class, &class_name, path, member, view, query)?;
        }
    }
    Ok(())
}

fn method_rows(
    ctx: &mut ScanContext,
    class: &Class,
    class_name: &str,
    path: &str,
    member: &Member,
    view: &str,
    query: Option<&str>,
) -> Result<(), ClassScanError> {
    let Some(code) = &member.code else {
        return Ok(());
    };
    let method = member.name(&class.pool);
    let descriptor = member.descriptor(&class.pool);
    let class_display = clip(class_name, 1024);
    let method_display = clip(method, 512);
    let desc_display = clip(descriptor, 1024);
    let truncated =
        class_display != class_name || method_display != method || desc_display != descriptor;
    for (index, instruction) in code.instructions().enumerate() {
        if index % 256 == 0 {
            ctx.check()?;
        }
        let instruction = instruction?;
        if view == "calls" {
            if let Some(symbol_parts) = instruction.call(&class.pool)? {
                let target = symbol(symbol_parts);
                if fits(query, [&*target]) {
                    let display = clip(&target, 2048);
                    ctx.push(json!({"path": path, "class_name": class_display, "method": method_display,
                        "descriptor": desc_display, "offset": instruction.offset, "instruction": instruction.mnemonic(),
                        "target": display, "truncated": truncated || display != target}))?;
                }
            }
        } else if let Some(literal) = instruction.string(&class.pool)?
            && fits(query, [literal])
        {
            let snippet = snippet(literal, query);
            ctx.push(json!({"path": path, "class_name": class_display, "method": method_display,
                "descriptor": desc_display, "offset": instruction.offset, "instruction": instruction.mnemonic(),
                "snippet": snippet, "snippet_truncated": snippet != literal, "truncated": truncated}))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
