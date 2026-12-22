use super::tools::Context;
use crate::catalog::{
    Channel, DependencyTarget, FileRef, Platform, ProjectRef, Target,
    dependency::{
        Candidate, Conflict, Input, PlatformProvider, ResolveReport, ResolveRequest, SelectedBy, Selection, resolve,
    },
    lookup::valid_minecraft,
    search::valid_id,
};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::{Instant, timeout_at};

const MAX_MODS: usize = 100;
const BUDGET: Duration = Duration::from_secs(45);

pub(super) fn schema() -> Value {
    let id = json!({"type":"string","pattern":"^[A-Za-z0-9]+$","maxLength":64});
    json!({
        "type":"object","additionalProperties":false,"required":["minecraft","loader","mods"],
        "properties":{
            "minecraft":{"type":"string","pattern":"^[0-9][A-Za-z0-9._-]*$","maxLength":64,
                "description":"Exact Minecraft version, for example 1.21.1."},
            "loader":{"type":"string","pattern":"^([Ff][Oo][Rr][Gg][Ee]|[Ff][Aa][Bb][Rr][Ii][Cc]|[Nn][Ee][Oo][Ff][Oo][Rr][Gg][Ee])$",
                "description":"forge, fabric or neoforge (case insensitive)."},
            "mods":{"type":"array","minItems":1,"maxItems":MAX_MODS,"items":{
                "type":"object","additionalProperties":false,"required":["platform","project_id"],
                "properties":{
                    "platform":{"type":"string","enum":["cf","mr"]},
                    "project_id":id,
                    "file_id":{"type":"string","pattern":"^[A-Za-z0-9]+$","maxLength":64,
                        "description":"Exact release file ID from mod_get. Omit to let the resolver select a file."}
                },
                "if":{"properties":{"platform":{"const":"cf"}}},
                "then":{"properties":{
                    "project_id":{"pattern":"^[1-9][0-9]*$","maxLength":20},
                    "file_id":{"pattern":"^[1-9][0-9]*$","maxLength":20}
                }}
            }}
        }
    })
}

fn failure(target: Option<&Target>, code: &str, field: Option<&str>, message: &str) -> Value {
    json!({"status":"error","target":target,"error":{"code":code,"field":field,"message":message},
        "resolved_inputs":[],"required":[],"conflicts":[],"unresolved":[],"warnings":[]})
}

fn parse(args: &Value) -> Result<ResolveRequest, String> {
    let args = args.as_object().ok_or_else(|| "arguments".to_owned())?;
    if let Some(key) = args
        .keys()
        .find(|k| !matches!(k.as_str(), "minecraft" | "loader" | "mods"))
    {
        return Err(key.clone());
    }
    let minecraft = args
        .get("minecraft")
        .and_then(Value::as_str)
        .filter(|s| valid_minecraft(s))
        .ok_or_else(|| "minecraft".to_owned())?;
    let loader = args
        .get("loader")
        .and_then(Value::as_str)
        .map(str::to_ascii_lowercase)
        .filter(|s| matches!(s.as_str(), "forge" | "fabric" | "neoforge"))
        .ok_or_else(|| "loader".to_owned())?;
    let list = args
        .get("mods")
        .and_then(Value::as_array)
        .filter(|v| (1..=MAX_MODS).contains(&v.len()))
        .ok_or_else(|| "mods".to_owned())?;
    let mut mods = Vec::with_capacity(list.len());
    for (index, row) in list.iter().enumerate() {
        let field = |key| format!("mods[{index}].{key}");
        let row = row.as_object().ok_or_else(|| format!("mods[{index}]"))?;
        if let Some(key) = row
            .keys()
            .find(|k| !matches!(k.as_str(), "platform" | "project_id" | "file_id"))
        {
            return Err(field(key.as_str()));
        }
        let platform = match row.get("platform").and_then(Value::as_str) {
            Some("cf") => Platform::CurseForge,
            Some("mr") => Platform::Modrinth,
            _ => return Err(field("platform")),
        };
        let id = |key| {
            row.get(key)
                .and_then(Value::as_str)
                .filter(|id| {
                    id.len() <= 64
                        && valid_id(platform, id)
                        && !(platform == Platform::CurseForge && id.starts_with('0'))
                })
                .map(str::to_owned)
                .ok_or_else(|| field(key))
        };
        let project = ProjectRef {
            platform,
            id: id("project_id")?,
        };
        let file = if row.contains_key("file_id") {
            Some(FileRef {
                platform,
                id: id("file_id")?,
            })
        } else {
            None
        };
        mods.push(Input { project, file });
    }
    Ok(ResolveRequest {
        target: Target {
            minecraft: minecraft.to_owned(),
            loader,
        },
        mods,
    })
}

pub(super) async fn run(context: &Context, args: &Value) -> Value {
    let req = match parse(args) {
        Ok(req) => req,
        Err(field) => {
            return failure(
                None,
                "invalid_arguments",
                Some(&field),
                "Check the mod_dependency_resolve input schema.",
            );
        }
    };
    let deadline = Instant::now() + BUDGET;
    let search = match timeout_at(deadline, context.search.get()).await {
        Ok(Ok(search)) => search,
        Ok(Err(_)) => {
            return failure(
                Some(&req.target),
                "catalog_unavailable",
                None,
                "Could not initialize platform lookup.",
            );
        }
        Err(_) => {
            return failure(
                Some(&req.target),
                "timeout",
                None,
                "Platform lookup initialization timed out.",
            );
        }
    };
    let provider = PlatformProvider::new(&search.get, deadline);
    let target = req.target.clone();
    report(&target, resolve(&provider, req).await)
}

fn report(target: &Target, report: ResolveReport) -> Value {
    let incomplete = !report.unresolved.is_empty()
        || report
            .resolved_inputs
            .iter()
            .chain(&report.required)
            .any(|s| s.release.incomplete);
    let usable = !(report.resolved_inputs.is_empty() && report.required.is_empty() && report.conflicts.is_empty());
    let status = match (incomplete, usable) {
        (true, false) => "error",
        (true, true) => "partial",
        (false, _) => "ok",
    };
    let unresolved = report
        .unresolved
        .iter()
        .map(|u| {
            let mut row = match &u.target {
                DependencyTarget::Project(p) => json!({"platform":platform(p.platform),"project_id":p.id}),
                DependencyTarget::File(f) => json!({"platform":platform(f.platform),"file_id":f.id}),
            };
            row["required_by"] = json!(file_refs(&u.required_by));
            row["code"] = json!(u.failure.code);
            if !u.failure.candidates.is_empty() {
                row["candidates"] = json!(u.failure.candidates.iter().map(candidate).collect::<Vec<_>>());
            }
            if let Some(retry) = u.failure.retry_after_ms {
                row["retry_after_ms"] = json!(retry);
            }
            row
        })
        .collect::<Vec<_>>();
    let conflicts = report.conflicts.iter().map(|conflict| match conflict {
        Conflict::FileRequirements { project, requirements } => json!({
            "code":"file_requirement_conflict","platform":platform(project.platform),"project_id":project.id,
            "requirements":requirements.iter().map(|r| {
                json!({"platform":platform(r.file.platform),"file_id":r.file.id,"required_by":file_refs(&r.required_by)})
            }).collect::<Vec<_>>()
        }),
        Conflict::Incompatible { source, target } => json!({
            "code":"incompatible","source":file_ref(source),"target":file_ref(target)
        }),
    }).collect::<Vec<_>>();
    json!({"status":status,"target":target,
        "resolved_inputs":report.resolved_inputs.iter().map(selection).collect::<Vec<_>>(),
        "required":report.required.iter().map(selection).collect::<Vec<_>>(),
        "conflicts":conflicts,"unresolved":unresolved,
        "warnings":report.warnings.iter().map(|w| json!({"code":w.code,"files":file_refs(&w.files)})).collect::<Vec<_>>()})
}

fn selection(s: &Selection) -> Value {
    let file = &s.release.file;
    let selected_by = match s.selected_by {
        SelectedBy::Pinned => "pinned",
        SelectedBy::Dependency => "dependency",
        SelectedBy::Auto => "auto",
    };
    json!({"platform":platform(file.project.platform),"project_id":file.project.id,"file_id":file.reference.id,
        "name":s.release.name,"version":file.version,"channel":channel(file.channel),"selected_by":selected_by,
        "required_by":file_refs(&s.required_by)})
}

fn candidate(c: &Candidate) -> Value {
    json!({"file_id":c.file.id,"version":c.version,"channel":channel(c.channel)})
}

fn platform(p: Platform) -> &'static str {
    match p {
        Platform::CurseForge => "cf",
        Platform::Modrinth => "mr",
    }
}

fn channel(c: Channel) -> &'static str {
    match c {
        Channel::Release => "release",
        Channel::Beta => "beta",
        Channel::Alpha => "alpha",
    }
}

fn file_ref(file: &FileRef) -> String {
    format!("{}:{}", platform(file.platform), file.id)
}

fn file_refs(files: &[FileRef]) -> Vec<String> {
    files.iter().map(file_ref).collect()
}
