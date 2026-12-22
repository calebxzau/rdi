use super::{
    catalog_cursor,
    tools::{Context, signed_in},
};
use crate::{
    catalog::search::{ProjectQuery, Source, clean, compatible, search_window, valid_id},
    catalog::{self, Channel, FileRequest, Platform, ProjectRef, Sort, Target},
    digests::Algorithm,
    import::scanner,
    pack_install::mods::Mod,
};
use anyhow::{Context as _, Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn project(platform: &str, id: &str) -> Result<ProjectRef> {
    let platform = match platform {
        "mr" => Platform::Modrinth,
        "cf" => Platform::CurseForge,
        _ => bail!("仅支持mr和cf"),
    };
    ensure!(
        !id.is_empty() && id.bytes().all(|c| c.is_ascii_alphanumeric()),
        "无效的项目ID"
    );
    Ok(ProjectRef { platform, id: id.into() })
}
pub fn target(mc: &str, loader: &str) -> Target {
    Target {
        minecraft: mc.to_owned(),
        loader: loader.to_owned(),
    }
}
async fn upgrade_candidates(cat: &catalog::Catalog, p: &ProjectRef, t: Target, version: &str) -> Result<Vec<catalog::File>> {
    let mut matched = cat.get_mods(std::slice::from_ref(p)).await?;
    let item = matched.value.remove(p).context("未找到目标项目")?;
    let mut request = FileRequest {
        item,
        target: t,
        channels: vec![Channel::Release, Channel::Beta, Channel::Alpha],
        page_size: 50,
        cursor: Some((p.platform, 0)),
    };
    let mut out = vec![];
    for _ in 0..10 {
        let page = cat.list_files(&request).await?.value;
        for f in page.items.into_iter().filter(|f| compatible(f, p, &request.target)) {
            match version {
                "latest-compatible" if f.channel != Channel::Release => continue,
                v if v != "latest-compatible" && f.reference.id != v && f.version.as_deref() != Some(v) && f.filename != v => {
                    continue;
                }
                _ => out.push(f),
            }
        }
        let Some(next) = page.cursor else { break };
        if !out.is_empty() {
            break;
        }
        ensure!(next.1 > request.cursor.unwrap().1, "版本列表分页异常");
        request.cursor = Some(next);
    }
    out.sort_by(|a, b| b.published.cmp(&a.published));
    Ok(out)
}

pub async fn upgrade(cat: &catalog::Catalog, old: &Mod, t: Target, version: &str) -> Result<Mod> {
    let p = project(&old.platform, &old.project_id)?;
    let mut matches = upgrade_candidates(cat, &p, t, version).await?;
    ensure!(!matches.is_empty(), "{}无匹配的兼容版本 {version}", old.slug);
    ensure!(
        version == "latest-compatible" || matches.len() == 1,
        "有多个匹配文件，请指定文件ID"
    );
    let file = matches.remove(0);
    let algo = if p.platform == Platform::Modrinth {
        Algorithm::Sha1
    } else {
        Algorithm::Murmur2
    };
    let hash = file
        .digests
        .iter()
        .find(|d| d.algorithm == algo)
        .context("目标版本缺少平台校验值")?;
    let mut m = old.clone();
    m.file_id = file.reference.id;
    m.hash = hash.value.clone();
    m.download_urls = file.url.into_iter().collect();
    Ok(m)
}

pub fn schema() -> Value {
    let text = json!({"type":"string","pattern":"\\S"});
    json!({
        "type":"object","additionalProperties":false,
        "properties":{"query":text,"platform":{"type":"string","enum":["mr","cf"]},
            "project_id":text,"minecraft":text,"loader":text,"draft_id":text,
            "sort":{"type":"string","enum":["default","downloads","updated"],"default":"default",
                "description":"Platform default (Modrinth relevance, CurseForge Featured), downloads or last update."},
            "limit":{"type":"integer","minimum":1,"maximum":50,"default":10,"description":"Projects per platform."},
            "cursor":text},
        "oneOf":[
            {"required":["query"],"not":{"required":["project_id"]}},
            {"required":["platform","project_id"],
                "not":{"anyOf":[{"required":["query"]},{"required":["sort"]},{"required":["limit"]},{"required":["cursor"]}]},
                "dependentRequired":{"minecraft":["loader"]},
                "anyOf":[{"required":["draft_id"]},{"required":["minecraft","loader"]}]}
        ],
        "dependentRequired":{"loader":["minecraft"]}
    })
}

pub fn target_labels() -> String {
    scanner::RUNTIMES
        .map(|(mc, loader, _)| format!("{} {}", scanner::version_label(mc), loader.to_ascii_lowercase()))
        .join(", ")
}

fn external(t: &Target) -> Value {
    json!({"minecraft":t.minecraft,"loader":t.loader.to_ascii_lowercase()})
}

fn error(code: &str, field: &str, message: &str) -> Value {
    json!({"status":"error","error":{"code":code,"field":field,"message":message},
           "sources":[],"issues":[],"truncated":false})
}

fn normalize(mc: &str, loader: &str) -> Result<Target, Value> {
    let t = scanner::RUNTIMES
        .iter()
        .find(|(v, l, _)| scanner::version_label(v) == mc && l.eq_ignore_ascii_case(loader))
        .map(|(_, l, _)| target(mc, l))
        .filter(|t| t.validate().is_ok());
    t.ok_or_else(|| {
        error(
            "unsupported_target",
            "minecraft/loader",
            &format!("Use one of {}.", target_labels()),
        )
    })
}

#[derive(serde::Serialize)]
struct Discovery {
    query: ProjectQuery,
    sort: Sort,
    platform: Option<Platform>,
}

type Offsets = BTreeMap<Platform, usize>;
enum Request {
    Projects(Discovery, Offsets),
    Files(ProjectRef, Target),
}

async fn parse(ctx: &Context, args: &Value) -> Result<Request, Value> {
    let invalid = |field: &str, msg: &str| error("invalid_arguments", field, msg);
    // tools::check_call has already rejected non-objects.
    let limit = args
        .get("limit")
        .map_or(Some(10), Value::as_u64)
        .filter(|n| (1..=50).contains(n))
        .ok_or_else(|| invalid("limit", "Provide a per-platform integer limit from 1 to 50."))?;
    for (name, value) in args.as_object().unwrap() {
        if name == "limit" {
            continue;
        }
        if !matches!(
            name.as_str(),
            "query" | "platform" | "project_id" | "minecraft" | "loader" | "draft_id" | "sort" | "cursor"
        ) {
            return Err(invalid("arguments", "Unsupported mod_search argument."));
        }
        if value.as_str().is_none_or(|v| v.trim().is_empty()) {
            return Err(invalid(name, "Provide a non-blank string or omit the field."));
        }
    }
    let get = |k: &str| args.get(k).and_then(Value::as_str).map(str::trim);
    let platform = match get("platform") {
        Some("mr") => Some(Platform::Modrinth),
        Some("cf") => Some(Platform::CurseForge),
        None => None,
        _ => return Err(invalid("platform", "Use mr or cf.")),
    };
    let sort = match get("sort") {
        None | Some("default") => Sort::Relevance,
        Some("downloads") => Sort::Downloads,
        Some("updated") => Sort::Updated,
        _ => return Err(invalid("sort", "Use default, downloads or updated.")),
    };
    let project = match (get("query"), platform, get("project_id")) {
        (Some(_), _, None) => None,
        (None, Some(p), Some(id)) => {
            if ["sort", "limit", "cursor"].iter().any(|k| args.get(*k).is_some()) {
                return Err(invalid(
                    "sort/limit/cursor",
                    "Only project searches accept sort, limit and cursor.",
                ));
            }
            if !valid_id(p, id) {
                return Err(error(
                    "invalid_project",
                    "project_id",
                    "Use the exact project_id from a project search.",
                ));
            }
            Some(ProjectRef {
                platform: p,
                id: id.into(),
            })
        }
        _ => {
            return Err(invalid(
                "query/platform/project_id",
                "Provide query with optional platform, or both platform and project_id for files.",
            ));
        }
    };
    let minecraft = get("minecraft");
    let mut t = match (minecraft, get("loader")) {
        (Some(mc), Some(l)) => Some(normalize(mc, l)?),
        (Some(mc), None) if project.is_none() => {
            if !catalog::lookup::valid_minecraft(mc) {
                return Err(invalid("minecraft", "Provide a Minecraft version such as 1.20.1."));
            }
            None
        }
        (None, None) => None,
        _ => {
            return Err(invalid(
                "minecraft/loader",
                "A loader requires minecraft. Files require a complete target or draft_id.",
            ));
        }
    };
    if let Some(id) = get("draft_id") {
        signed_in(ctx)
            .await
            .map_err(|_| error("login_required", "draft_id", "Sign in to RDI to use a draft."))?;
        let (mc, l) = ctx.drafts.search_target(id).ok_or_else(|| {
            error(
                "draft_unavailable",
                "draft_id",
                "Draft missing or expired. Check modpack_upload_draft_list.",
            )
        })?;
        let draft = normalize(scanner::version_label(&mc), &l)?;
        if minecraft.is_some_and(|mc| mc != draft.minecraft) || t.as_ref().is_some_and(|explicit| explicit != &draft) {
            return Err(error(
                "target_conflict",
                "draft_id",
                "The requested target differs from the draft.",
            ));
        }
        t = Some(draft);
    }
    match project {
        Some(p) => Ok(Request::Files(
            p,
            t.ok_or_else(|| invalid("minecraft/loader", "File queries need minecraft and loader or draft_id."))?,
        )),
        None => {
            let discovery = Discovery {
                query: ProjectQuery {
                    query: get("query").unwrap().to_owned(),
                    minecraft: t
                        .as_ref()
                        .map(|t| t.minecraft.clone())
                        .or_else(|| minecraft.map(str::to_owned)),
                    loader: t.map(|t| t.loader.to_ascii_lowercase()),
                    limit: limit as usize,
                },
                sort,
                platform,
            };
            let allowed = |p| platform.is_none_or(|selected| selected == p);
            let offsets = if let Some(token) = get("cursor") {
                catalog_cursor::decode::<Offsets>(&discovery, token)
                    .filter(|offsets| !offsets.is_empty() && offsets.iter().all(|(&p, &n)| allowed(p) && n < search_window(p)))
                    .ok_or_else(|| {
                        error(
                            "invalid_cursor",
                            "cursor",
                            "Reuse next_cursor with the same query and filters.",
                        )
                    })?
            } else {
                [Platform::Modrinth, Platform::CurseForge]
                    .into_iter()
                    .filter(|&p| allowed(p))
                    .map(|p| (p, 0))
                    .collect()
            };
            Ok(Request::Projects(discovery, offsets))
        }
    }
}
fn short(p: Platform) -> &'static str {
    match p {
        Platform::CurseForge => "cf",
        Platform::Modrinth => "mr",
    }
}

fn response<T>(mode: &str, t: Option<Value>, sources: &[Source<T>], items: Vec<Value>) -> Value {
    let mut issues = vec![];
    let mut rows = vec![];
    for s in sources {
        let mut row = json!({"platform":short(s.platform),"status":s.status(),"count":s.items.len(),"truncated":s.truncated});
        if let Some(reason) = s.reason {
            row["reason"] = json!(reason);
            issues.push(catalog::Issue::SourceFailed(s.platform, reason.into()));
        }
        if let Some(ms) = s.retry_after_ms {
            row["retry_after_ms"] = json!(ms);
        }
        if s.skipped > 0 {
            row["skipped"] = json!(s.skipped);
        }
        rows.push(row);
    }
    let status = if sources.iter().all(|s| s.status() == "error") {
        "error"
    } else if sources.iter().any(|s| matches!(s.status(), "error" | "partial")) {
        "partial"
    } else if items.is_empty() {
        "empty"
    } else {
        "ok"
    };
    let mut value = json!({"mode":mode,"target":t,"status":status,
        "sources":rows,"issues":issues,"truncated":sources.iter().any(|s|s.truncated)});
    value[mode] = Value::Array(items);
    if status == "error" {
        value["error"] = match sources[0].reason {
            Some(code @ ("project_not_found" | "invalid_project")) => {
                json!({"code":code,"field":"project_id","message":"Search again and use the exact platform and project_id of a mod."})
            }
            _ => json!({"code":"sources_failed","message":"Check source errors before retrying."}),
        };
    }
    value
}

async fn execute(context: &Context, a: &Value) -> Result<Value, Value> {
    let request = parse(context, a).await?;
    let search = context.search.get().await.map_err(|_| {
        error(
            "search_unavailable",
            "search",
            "Could not initialize platform search. Check launcher network settings.",
        )
    })?;
    Ok(match request {
        Request::Projects(discovery, offsets) => {
            let q = &discovery.query;
            let sources = search.projects(q, discovery.sort, &offsets).await;
            let mut rows = vec![];
            for rank in 0..sources.iter().map(|s| s.items.len()).max().unwrap_or(0) {
                for s in &sources {
                    if let Some(hit) = s.items.get(rank) {
                        let p = &hit.project;
                        rows.push(json!({"platform":short(p.reference.platform),"project_id":p.reference.id,
                            "name":clean(&p.name,160),"slug":p.slug,"summary":clean(&p.summary,400),
                            "authors":hit.authors,"categories":hit.categories,"downloads":hit.downloads,
                            "updated_at":hit.updated_at,"url":hit.url}));
                    }
                }
            }
            let target = q.minecraft.as_ref().map(|mc| json!({"minecraft":mc,"loader":q.loader}));
            let mut out = response("projects", target, &sources, rows);
            // Retry failed sources at their original offsets without replaying successful ones.
            let mut next = Offsets::new();
            if out["status"] != "error" {
                for source in &sources {
                    if source.status() == "error" {
                        next.insert(source.platform, offsets[&source.platform]);
                    } else if let Some(offset) = source.next {
                        next.insert(source.platform, offset);
                    }
                }
            }
            out["next_cursor"] = json!((!next.is_empty()).then(|| catalog_cursor::encode(&discovery, &next)));
            out
        }
        Request::Files(p, t) => {
            let source = search.files(&p, &t).await;
            let rows = source
                .items
                .iter()
                .map(|f| {
                    json!({
                        "platform":short(p.platform), "project_id":p.id, "id":f.reference.id,
                        "filename":f.filename, "version":f.version, "channel":f.channel,
                        "published":f.published, "digests":f.digests, "url":f.url
                    })
                })
                .collect();
            response("files", Some(external(&t)), &[source], rows)
        }
    })
}

pub async fn search(context: &Context, args: &Value) -> Value {
    let mut out = execute(context, args).await.unwrap_or_else(|e| e);
    out["supported_targets"] = json!(scanner::RUNTIMES.map(|(mc, l, _)| external(&target(scanner::version_label(mc), l))));
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn catalog_targets_use_the_launchers_loader_spelling() {
        for (mc, loader, _) in crate::import::scanner::RUNTIMES {
            super::target(crate::import::scanner::version_label(mc), loader)
                .validate()
                .unwrap();
        }
    }
}
