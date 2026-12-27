//! Bound replies independently of the size of the draft or its bytecode cache.
use super::{
    render::ModFilter,
    tools::{Context, optional_string, string_arg},
};
use anyhow::{Context as _, Result, ensure};
use serde_json::{Value, json};

pub fn schema() -> Value {
    json!({"type":"object","properties":{
        "draft_id":{"type":"string"},
        "view":{"type":"string","enum":["issues","files","embedded","size"],"default":"issues"},
        "query":{"type":"string","description":"Substring of mod name, mod ID, or issue text."},
        "check":{"type":"string","description":"For example network, registries, scripts, dependency, duplicate, version, history, java, mixin."},
        "severity":{"type":"string","enum":["high","warning","info"]},
        "offset":{"type":"integer","minimum":0},
        "limit":{"type":"integer","minimum":1,"maximum":100,"default":20},
        "detail":{"type":"boolean","description":"Include class and protocol evidence for selected files."}
    },"required":["draft_id"],"additionalProperties":false})
}
fn page(a: &Value) -> Result<(usize, usize)> {
    let read = |k: &str, d: u64| {
        a.get(k)
            .map_or(Ok(d), |v| v.as_u64().context("需要非负整数"))
    };
    let limit = read("limit", 20)?;
    ensure!((1..=100).contains(&limit), "limit应在1到100之间");
    Ok((usize::try_from(read("offset", 0)?)?, limit as usize))
}
fn select(a: &Value, report: &Value) -> Result<Value> {
    let (offset, limit) = page(a)?;
    let view = optional_string(a, "view")?.unwrap_or("issues");
    ensure!(
        matches!(view, "files" | "embedded" | "issues" | "size"),
        "未知预检视图"
    );
    let severity = optional_string(a, "severity")?;
    let check = optional_string(a, "check")?;
    let query = optional_string(a, "query")?
        .unwrap_or_default()
        .to_lowercase();
    let detail = a["detail"] == true;
    let mut result = json!({"draft_id":a["draft_id"],"summary":report["summary"],"view":view,"loading_configs":report["loading_configs"]});
    if view == "size" {
        result["largest"] = report["largest"].clone();
        return Ok(result);
    }
    let entries = if view == "issues" { "issues" } else { "files" };
    let mut rows: Vec<_> = report[entries]
        .as_array()
        .context("缺少预检结果")?
        .iter()
        .filter(|r| {
            (view != "embedded" || r["embedded"] == true)
                && severity.is_none_or(|s| r["severity"] == s)
                && check.is_none_or(|s| r["check"] == s)
                && (query.is_empty()
                    || [&r["mod"], &r["detail"], &r["facts"]["ids"]]
                        .iter()
                        .any(|v| v.to_string().to_lowercase().contains(&query)))
        })
        .collect();
    if view != "issues" {
        rows.sort_by_key(|r| std::cmp::Reverse(r["bytes"].as_u64()));
    }
    result["total"] = json!(rows.len());
    result["offset"] = json!(offset);
    result[entries]=Value::Array(rows.into_iter().skip(offset).take(limit).map(|r|{
        if view=="issues"||detail {r.clone()}else{
            json!({"mod":r["mod"],"side":r["side"],"embedded":r["embedded"],"bytes":r["bytes"],"sha1":r["sha1"],"ids":r["facts"]["ids"]})
        }
    }).collect());
    Ok(result)
}
pub async fn analyze(context: &Context, a: &Value) -> Result<Value> {
    let id = string_arg(a, "draft_id")?;
    context.drafts.peek(id, |d| {
        if let crate::upload::drafts::Phase::Reading { task, .. } = &d.phase {
            return Ok(json!({"draft_id":id,"task_id":task}));
        }
        d.check_read_failure()?;
        if let Some(report) = &d.analysis {
            if report["source"] == "v2" {
                let (offset, limit) = page(a)?;
                let mut v = report.clone();
                let maps = report["maps"].as_array().context("缺少地图分析")?;
                v["total"] = json!(maps.len());
                v["offset"] = json!(offset);
                v["maps"] = json!(maps.iter().skip(offset).take(limit).collect::<Vec<_>>());
                v["draft_id"] = json!(id);
                return Ok(v);
            }
            return select(a,report);
        }
        let next = super::dispatch::public_call(super::dispatch::InternalOp::DraftRefresh,json!({"draft_id":id}));
        Ok(json!({"draft_id":id,"next_action":next}))
    })
}

pub async fn refresh(context: &Context, a: &Value) -> Result<Value> {
    let id = string_arg(a,"draft_id")?;
    let deps = super::tools::install_deps(context).await?;
    let task = context.drafts.start_analysis(deps, id)?;
    Ok(
        json!({"draft_id":id,"task_id":task}),
    )
}

// Keep all rows until rendering has computed the counts and resolved duplicate slugs.
pub fn filter(v: &mut Value, a: &Value) -> Result<()> {
    let Some(filter) = a["mods"].as_str().and_then(ModFilter::parse) else {
        return Ok(());
    };
    ensure!(v["source"] != "v2" || matches!(filter, ModFilter::All | ModFilter::MissingJar),
        "V2不区分Mod运行端，请使用mods=all或missing_jar");
    let Some(rows) = v["mods"].as_array() else {
        return Ok(());
    };
    let q = optional_string(a, "query")?
        .unwrap_or_default()
        .to_lowercase();
    let (offset, limit) = page(a)?;
    let matched: Vec<usize> = rows
        .iter()
        .enumerate()
        .filter(|(_, r)| {
            filter.keeps(r)
                && ["id", "slug", "mod_id", "mod_version"]
                    .iter()
                    .any(|k| r[k].as_str().is_some_and(|s| s.to_lowercase().contains(&q)))
        })
        .map(|(i, _)| i)
        .collect();
    v["matched"] = json!(matched.len());
    v["offset"] = json!(offset);
    v["indices"] = json!(
        matched
            .into_iter()
            .skip(offset)
            .take(limit)
            .collect::<Vec<_>>()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pages_preserve_total_and_full_identifiers() {
        let mut v = json!({"mods":[{"id":"a","slug":"abc","side":"server"},{"id":"b","slug":"abc","side":"client"}]});
        assert!(!super::super::render::render("modpack_upload_draft_get", &json!({}), &v).contains("abc"));
        filter(
            &mut v,
            &json!({"mods":"all","query":"ABC","offset":1,"limit":1}),
        )
        .unwrap();
        let text = super::super::render::render("modpack_upload_draft_get", &json!({"mods":"all"}), &v);
        assert!(text.contains("Matched 2 mods, offset 1.") && text.contains("server 1"), "{text}");
        assert!(text.contains("b | abc | client") && !text.contains("a | abc | server"), "{text}");
    }
    #[test]
    fn detail_keeps_all_channels_and_classes_on_the_requested_page() {
        let channels = (0..12).map(|id| json!({"name":format!("channel{id}"),"protocol":"1.0"})).collect::<Vec<_>>();
        let report = json!({"summary":{"scanned":2},"files":[
            {"mod":"first","bytes":2,"facts":{"ids":["first"],"code":{"channels":channels,"classes":["pkg.Main"]}}},
            {"mod":"second","bytes":1}
        ]});
        let page = select(&json!({"view":"files","limit":1,"detail":true}), &report).unwrap();
        let text = describe(&page);
        assert!(!text.contains(EMBEDDED_SIDE_HINT));
        assert!(text.contains("offset=1") && text.contains("channel11") && text.contains("pkg.Main"), "{text}");
        assert!(!text.contains("second"));
        let data = text.split_once("\nfiles:\n").unwrap().1;
        assert_eq!(serde_norway::from_str::<Value>(data).unwrap(), page["files"]);
    }

    #[test]
    fn reports_are_bounded_and_filtered() {
        let report = json!({"issues":[{"severity":"info","check":"network","mod":"a"},{"severity":"high","check":"network","mod":"b"}],"files":[{"embedded":true,"mod":"abc","facts":{"ids":{"test":"1"}}}]});
        let v = select(&json!({"severity":"high","check":"network"}), &report).unwrap();
        assert_eq!(v["total"], 1);
        assert_eq!(v["issues"][0]["mod"], "b");
        let v = select(&json!({"view":"embedded","query":"test"}), &report).unwrap();
        assert_eq!(v["files"][0]["mod"], "abc");
        assert!(describe(&v).contains(EMBEDDED_SIDE_HINT));
        let detailed = select(&json!({"view":"files","detail":true}), &report).unwrap();
        assert!(describe(&detailed).contains(EMBEDDED_SIDE_HINT));
        assert!(v["files"][0].get("facts").is_none());
        assert!(select(&json!({"limit":101}), &report).is_err());
    }
}

pub(super) const EMBEDDED_SIDE_HINT: &str = "V1 only. If mod_sides cannot target an embedded JAR in mods/ or overrides/mods/, check logs and dependencies first. \
Only for a confirmed client-only JAR, use modpack_upload_draft_exec with read_only=false to move it into client-overrides/mods/ in the same draft, keeping one copy. No separate server pack is needed. \
The literal filename prefix 'C$$_' excludes a JAR from the host but local join tests also skip it on the client. Use the unprefixed filename in client-overrides/mods/. \
Refresh preflight, rerun the join test and verify the mod loads on the client and is absent from the host.";

pub fn describe(v: &Value) -> String {
    use std::fmt::Write as _;
    if let Some(next) = v.get("next_action") {
        return format!("No report. Refresh may download JARs. Confirm large downloads first.\nnext_action:\n{}",serde_norway::to_string(next).expect("JSON action"));
    }
    if let Some(task) = v["task_id"].as_str() {
        return format!("started draft_id={} task_id={task}\nNext: task_get id={task}, then modpack_upload_draft_query action=analyze.",
            v["draft_id"].as_str().unwrap_or_default());
    }
    if v["source"] == "v2" {
        return serde_norway::to_string(v).expect("JSON report");
    }
    let s = &v["summary"];
    let mut out = String::from("Preflight");
    if let Some(id) = v["draft_id"].as_str() {
        let _ = write!(out, " draft_id={id}");
    }
    if let Some(summary) = s.as_object() {
        for (key, value) in summary {
            let _ = write!(out, " {key}={value}");
        }
    }
    if let Some(n) = v["total"].as_u64() {
        let _ = write!(out, "\nMatched {n}, offset {}.", v["offset"]);
    }
    if let Some(view) = v["view"].as_str() {
        let _ = write!(out, " view={view}");
    }
    for key in ["issues", "files"] {
        let Some(rows) = v[key].as_array().filter(|rows| !rows.is_empty()) else { continue };
        let next = v["offset"].as_u64().unwrap_or_default() + rows.len() as u64;
        if v["total"].as_u64().is_some_and(|total| total > next) {
            let _ = write!(out, "\nRepeat with offset={next}.");
        } else if key == "issues" && v["result"] == "review" && s["high"].as_u64().is_some_and(|n| n > next) {
            out.push_str("\nMore findings: modpack_upload_draft_query action=analyze severity=high.");
        }
        if key == "files" && rows.iter().any(|row| row["embedded"] == true) {
            let _ = write!(out, "\n{EMBEDDED_SIDE_HINT}");
        }
        if key == "files" && rows.iter().all(|row| row.get("facts").is_none()) {
            super::render::table(&mut out, &v[key], &["mod", "side", "embedded", "bytes", "sha1", "ids"]);
        } else {
            let _ = write!(out, "\n{key}:\n{}", super::render::yaml(&v[key]));
        }
    }
    for row in v["largest"].as_array().into_iter().flatten() {
        let _ = write!(
            out,
            "\n  {} bytes {}",
            row[0],
            row[1].as_str().unwrap_or_default()
        );
    }
    if v["loading_configs"].as_array().is_some_and(|a| !a.is_empty()) {
        out.push_str("\nReview loading_configs candidates and related mods. Only when they give a lead, use modpack_upload_draft_exec with read_only=true. Change only supported startup-video or loading-animation settings. Preserve gameplay settings, other visuals and JARs.");
    }
    for cfg in v["loading_configs"].as_array().into_iter().flatten() {
        let _ = write!(
            out,
            "\n  Check loading settings in {}",
            cfg.as_str().unwrap_or_default()
        );
    }
    out
}
