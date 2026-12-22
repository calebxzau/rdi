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
        "detail":{"type":"boolean","description":"Include class and protocol evidence for selected files."},
        "refresh":{"type":"boolean","description":"Rebuild the report using cached file facts, downloading missing jars."}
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
    if a["refresh"] != true
        && let Some(v) = context.drafts.with(id, |d| {
            d.analysis.as_ref().map(|r| select(a, r)).transpose()
        })?
    {
        return Ok(v);
    }
    let deps = super::tools::install_deps(context).await?;
    let task = context.drafts.start_analysis(deps, id)?;
    Ok(
        json!({"draft_id":id,"task_id":task,"next":"Follow task_get, then call modpack_upload_draft_analyze without refresh."}),
    )
}

// Keep all rows until rendering has computed the counts and resolved duplicate slugs.
pub fn filter(v: &mut Value, a: &Value) -> Result<()> {
    let Some(rows) = v["mods"].as_array() else {
        return Ok(());
    };
    let Some(filter) = a["mods"].as_str().and_then(ModFilter::parse) else {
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
pub fn structured(mut v: Value) -> Value {
    if let Some(rows) = v["mods"].as_array() {
        let mut counts = json!({"total":rows.len()});
        for side in ["client", "server", "both", "unknown"] {
            counts[side] = json!(rows.iter().filter(|r| r["side"] == side).count());
        }
        let selected = v["indices"].as_array().map(|ids| {
            ids.iter()
                .filter_map(|i| rows.get(i.as_u64()? as usize).cloned())
                .collect::<Vec<_>>()
        });
        let obj = v.as_object_mut().unwrap();
        obj.remove("indices");
        obj.remove("mods");
        obj.insert("counts".into(), counts);
        if let Some(rows) = selected {
            obj.insert("mods".into(), Value::Array(rows));
        }
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pages_preserve_total_and_full_identifiers() {
        let mut v = json!({"mods":[{"id":"a","slug":"abc","side":"server"},{"id":"b","slug":"abc","side":"client"}]});
        assert!(structured(v.clone()).get("mods").is_none());
        filter(
            &mut v,
            &json!({"mods":"all","query":"ABC","offset":1,"limit":1}),
        )
        .unwrap();
        let r = structured(v);
        assert_eq!(r["matched"], 2);
        assert_eq!(r["counts"]["server"], 1);
        assert_eq!(r["mods"][0]["id"], "b");
    }
    #[test]
    fn reports_are_bounded_and_filtered() {
        let report = json!({"issues":[{"severity":"info","check":"network","mod":"a"},{"severity":"high","check":"network","mod":"b"}],"files":[{"embedded":true,"mod":"abc","facts":{"ids":{"test":"1"}}}]});
        let v = select(&json!({"severity":"high","check":"network"}), &report).unwrap();
        assert_eq!(v["total"], 1);
        assert_eq!(v["issues"][0]["mod"], "b");
        let v = select(&json!({"view":"embedded","query":"test"}), &report).unwrap();
        assert_eq!(v["files"][0]["mod"], "abc");
        assert!(v["files"][0].get("facts").is_none());
        assert!(select(&json!({"limit":101}), &report).is_err());
    }
}

pub fn describe(v: &Value) -> String {
    use std::fmt::Write as _;
    if let Some(task) = v["task_id"].as_str() {
        return format!(
            "Preflight started, task_id={task}. Follow task_get, then query again without refresh."
        );
    }
    let s = &v["summary"];
    let mut out = format!(
        "Preflight: {} jars, {} cached, {} high-risk findings, {} incomplete, {} missing. Draft {} bytes, saves {} bytes.",
        s["scanned"],
        s["cached"],
        s["high"],
        s["partial"],
        s["missing"],
        s["draft_bytes"],
        s["save_bytes"]
    );
    if let Some(n) = v["total"].as_u64() {
        let _ = write!(out, "\nMatched {n}, offset {}.", v["offset"]);
    }
    for i in v["issues"].as_array().into_iter().flatten() {
        let _ = write!(
            out,
            "\n  {} [{}] {}: {}",
            i["severity"].as_str().unwrap_or("?"),
            i["check"].as_str().unwrap_or("?"),
            i["mod"].as_str().unwrap_or("?"),
            i["detail"].as_str().unwrap_or("?")
        );
    }
    for f in v["files"].as_array().into_iter().flatten() {
        let _ = write!(
            out,
            "\n  {} ({}) {} bytes, sha1={}",
            f["mod"].as_str().unwrap_or("?"),
            f["side"].as_str().unwrap_or("?"),
            f["bytes"],
            f["sha1"].as_str().unwrap_or("?")
        );
        for ch in f["facts"]["code"]["channels"]
            .as_array()
            .into_iter()
            .flatten()
            .take(8)
        {
            let _ = write!(
                out,
                "\n    {} {} at {}, protocol {}, needs server {}, needs client {}",
                ch["api"],
                ch["name"],
                ch["at"],
                ch["protocol"],
                ch["client_requires_server"],
                ch["server_requires_client"]
            );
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
    for cfg in v["loading_configs"].as_array().into_iter().flatten() {
        let _ = write!(
            out,
            "\n  Check loading settings in {}",
            cfg.as_str().unwrap_or_default()
        );
    }
    out
}
