use super::{catalog_cursor, tools::Context};
use crate::catalog::{
    CatalogError, Platform, description,
    lookup::{Filters, Position, valid_minecraft, valid_slug},
    search::valid_id,
};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::time::Instant;

const FILE_FIELDS: [&str; 6] = ["minecraft", "loader", "channel", "version", "limit", "cursor"];

pub fn schema() -> Value {
    json!({
        "type":"object","additionalProperties":false,"required":["platform"],
        "oneOf":[{"required":["project_id"]},{"required":["slug"]}],
        "properties":{
            "platform":{"type":"string","enum":["mr","cf"]},
            "project_id":{"type":"string","pattern":"^[A-Za-z0-9]+$","maxLength":64},
            "slug":{"type":"string","pattern":"^[A-Za-z0-9_-]([A-Za-z0-9_.-]*[A-Za-z0-9_-])?$","maxLength":128},
            "view":{"type":"string","enum":["info","files","all"],"default":"info"},
            "description_offset":{"type":"integer","minimum":0,"description":"Use info.next_description_offset in info or all."},
            "minecraft":{"type":"string","minLength":1,"maxLength":64},
            "loader":{"type":"string","description":"forge, fabric or neoforge (case insensitive)"},
            "channel":{"type":"string","enum":["release","beta","alpha"]},
            "version":{"type":"string","minLength":1,"maxLength":256,"description":"Exact version, display name, file ID or filename."},
            "limit":{"type":"integer","minimum":1,"maximum":50,"default":10},
            "cursor":{"type":"string","minLength":1,"maxLength":1024,"description":"Use next_cursor with the same project and filters."}
        },
        "allOf":[
            {"if":{"properties":{"view":{"const":"info"}}},"then":{"not":{"anyOf":FILE_FIELDS.map(|field|json!({"required":[field]}))}}},
            {"if":{"required":["view"],"properties":{"view":{"const":"files"}}},"then":{"not":{"required":["description_offset"]}}}
        ]
    })
}

fn failure(args: &Value, code: &str, field: &str, message: &str) -> Value {
    json!({"status":"error","platform":args["platform"].as_str(),"view":args["view"].as_str().unwrap_or("info"),
        "project_id":args["project_id"].as_str(),"slug":args["slug"].as_str(),
        "error":{"code":code,"field":field,"message":message},
        "info":null,"files":[],"issues":[],"truncated":false,"next_cursor":null})
}
fn invalid(args: &Value, field: &str) -> Value {
    failure(
        args,
        "invalid_arguments",
        field,
        "Check the field against the mod_get input schema.",
    )
}

fn issue(section: &str, error: &anyhow::Error) -> Value {
    let (code, retry) = match error.downcast_ref::<CatalogError>() {
        Some(CatalogError::Timeout) => ("timeout", None),
        Some(CatalogError::InvalidProject) => ("invalid_project", None),
        Some(CatalogError::NotFound(_)) => ("not_found", None),
        Some(CatalogError::Network(_)) => ("network", None),
        Some(CatalogError::RateLimited(_, ms)) => ("rate_limited", *ms),
        Some(CatalogError::Unauthorized(_)) => ("rejected", None),
        _ => ("invalid_response", None),
    };
    json!({"section":section,"code":code,"retry_after_ms":retry})
}

struct Request<'a> {
    platform: Platform,
    selector: &'a str,
    slug: bool,
    view: &'a str,
    filters: Filters,
    limit: usize,
    offset: usize,
}

impl<'a> Request<'a> {
    fn parse(args: &'a Value) -> Result<Self, Value> {
        let map = args.as_object().ok_or_else(|| invalid(args, "arguments"))?;
        for (k, v) in map {
            match k.as_str() {
                "description_offset" if v.as_u64().is_some_and(|n| n <= usize::MAX as u64) => {}
                "limit" if v.as_u64().is_some_and(|n| (1..=50).contains(&n)) => {}
                "platform" | "project_id" | "slug" | "view" | "minecraft" | "loader" | "channel" | "version"
                | "cursor"
                    if v.as_str()
                        .is_some_and(|s| !s.trim().is_empty() && s.trim() == s && !s.chars().any(char::is_control)) => {
                }
                _ => return Err(invalid(args, k)),
            }
        }
        let platform = match args["platform"].as_str() {
            Some("mr") => Platform::Modrinth,
            Some("cf") => Platform::CurseForge,
            _ => return Err(invalid(args, "platform")),
        };
        let (selector, slug) = match (args["project_id"].as_str(), args["slug"].as_str()) {
            (Some(id), None)
                if id.len() <= 64
                    && valid_id(platform, id)
                    && !(platform == Platform::CurseForge && id.starts_with('0')) =>
            {
                (id, false)
            }
            (None, Some(slug)) if valid_slug(slug) => (slug, true),
            (None, Some(_)) => return Err(invalid(args, "slug")),
            _ => {
                return Err(failure(
                    args,
                    "invalid_arguments",
                    "project_id",
                    "Supply either the exact project_id or the slug, never both.",
                ));
            }
        };
        let view = args["view"].as_str().unwrap_or("info");
        if !matches!(view, "info" | "files" | "all") {
            return Err(invalid(args, "view"));
        }
        if view == "info"
            && let Some(field) = FILE_FIELDS.iter().find(|k| map.contains_key(**k))
        {
            return Err(failure(
                args,
                "invalid_arguments",
                field,
                "File filters and pagination require view=files or view=all.",
            ));
        }
        if view == "files" && map.contains_key("description_offset") {
            return Err(invalid(args, "description_offset"));
        }
        let opt = |k: &str| args[k].as_str().map(str::to_owned);
        let filters = Filters {
            minecraft: opt("minecraft"),
            loader: args["loader"].as_str().map(str::to_ascii_lowercase),
            channel: opt("channel"),
            version: opt("version"),
        };
        if filters.minecraft.as_ref().is_some_and(|v| !valid_minecraft(v)) {
            return Err(invalid(args, "minecraft"));
        }
        if filters
            .loader
            .as_deref()
            .is_some_and(|l| !matches!(l, "forge" | "fabric" | "neoforge"))
        {
            return Err(invalid(args, "loader"));
        }
        if filters
            .channel
            .as_deref()
            .is_some_and(|c| !matches!(c, "release" | "beta" | "alpha"))
        {
            return Err(invalid(args, "channel"));
        }
        if filters.version.as_ref().is_some_and(|s| s.chars().count() > 256) {
            return Err(invalid(args, "version"));
        }
        Ok(Self {
            platform,
            selector,
            slug,
            view,
            filters,
            limit: args["limit"].as_u64().unwrap_or(10) as usize,
            offset: args["description_offset"].as_u64().unwrap_or(0) as usize,
        })
    }
}

pub async fn get(context: &Context, args: &Value) -> Value {
    let req = match Request::parse(args) {
        Ok(req) => req,
        Err(error) => return error,
    };
    let key = ("mod_get", req.platform, req.slug, req.selector, &req.filters);
    let pos = match args["cursor"].as_str() {
        None => Position::default(),
        Some(token) => match catalog_cursor::decode::<Position>(&key, token) {
            Some(pos) if pos.valid(req.platform) => pos,
            _ => {
                return failure(
                    args,
                    "invalid_cursor",
                    "cursor",
                    "Reuse next_cursor with the same project selector and file filters.",
                );
            }
        },
    };
    let end = Instant::now() + Duration::from_secs(20);
    let Ok(search) = context.search.get().await else {
        return failure(args, "catalog_unavailable", "platform", "Could not initialize platform lookup.");
    };
    let lookup = &search.get;
    let details = match lookup.project(req.platform, req.selector, req.slug, end).await {
        Ok(details) => details,
        Err(error) => {
            let reason = issue("project", &error);
            let mut out = failure(
                args,
                reason["code"].as_str().unwrap(),
                if req.slug { "slug" } else { "project_id" },
                "Could not verify the selected mod. Check the source issue and project identifier.",
            );
            out["issues"] = json!([reason]);
            return out;
        }
    };
    let p = &details.project.reference;
    let (extra, listing) = tokio::join!(
        async {
            if req.view != "files" {
                Some(lookup.extra(p, end).await)
            } else {
                None
            }
        },
        async {
            if req.view != "info" {
                Some(lookup.files(p, &req.filters, pos, req.limit, end).await)
            } else {
                None
            }
        },
    );
    let mut issues = vec![];
    let mut info = Value::Null;
    let mut info_status = "not_requested";
    let mut more_description = false;
    if let Some(extra) = extra {
        info = details.info.clone();
        let cf = req.platform == Platform::CurseForge;
        let mut body = details.body.as_deref();
        match &extra {
            Ok(value) if cf => body = value.as_str(),
            Ok(authors) => info["authors"] = (**authors).clone(),
            Err(error) => issues.push(issue(if cf { "description" } else { "authors" }, error)),
        }
        if let Some(raw) = body {
            let Some((page, next)) = description::page(raw, req.platform, req.offset) else {
                return invalid(args, "description_offset");
            };
            info["description"] = json!(page);
            info["next_description_offset"] = json!(next);
            more_description = next.is_some();
        } else if !cf {
            issues.push(json!({"section":"description","code":"incomplete_metadata"}));
        }
        info_status = if issues.is_empty() { "ok" } else { "partial" };
    }
    let mut files_status = "not_requested";
    let mut files = vec![];
    let mut cursor = None;
    if let Some(listing) = listing {
        files = listing.rows;
        cursor = listing.next.map(|pos| catalog_cursor::encode(&key, &pos));
        if listing.incomplete {
            issues.push(json!({"section":"files","code":"incomplete_metadata"}));
        }
        files_status = if let Some(error) = listing.error {
            issues.push(issue("files", &error));
            if files.is_empty() { "error" } else { "partial" }
        } else if listing.incomplete || (files.is_empty() && cursor.is_some()) {
            "partial"
        } else if files.is_empty() {
            "empty"
        } else {
            "ok"
        };
    }
    let status = if req.view == "files" {
        files_status
    } else if !issues.is_empty() || files_status == "partial" {
        "partial"
    } else {
        "ok"
    };
    let mut result = json!({"status":status,"platform":args["platform"],"project_id":p.id,"slug":details.project.slug,"view":req.view,
        "info_status":info_status,"files_status":files_status,"info":info,"files":files,
        "issues":issues,"truncated":more_description || cursor.is_some(),"next_cursor":cursor});
    if status == "error" {
        result["error"] = json!({"code":issues.last().unwrap()["code"],"field":"files","message":"Could not query release files."});
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mod_get_selector_and_file_filter_validation() {
        for slug in [".", "..", "a/b", "a%2fb", "a?b", "a#b", " /etc/", "a\\b"] {
            assert!(Request::parse(&json!({"platform":"mr","slug":slug})).is_err(), "{slug}");
        }
        let args = json!({"platform":"mr","slug":"one.two","view":"files","loader":"NeoForge"});
        let req = Request::parse(&args).unwrap();
        assert_eq!(req.filters.loader.as_deref(), Some("neoforge"));
        assert!(req.filters.minecraft.is_none());
        for (field, value) in [
            ("view", json!("info")),
            ("description_offset", json!(0)),
            ("version", json!(" ".repeat(257))),
            ("limit", json!(51)),
            ("project_id", json!("abc")),
            ("loader", json!(null)),
            ("channel", json!("latest")),
        ] {
            let mut bad = args.clone();
            bad[field] = value;
            assert!(Request::parse(&bad).is_err(), "{field}");
        }
    }
}
