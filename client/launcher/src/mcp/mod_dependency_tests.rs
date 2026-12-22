//! Dependency reports through the public MCP endpoint with platform API responses as fixtures.
use super::{
    mod_search_tests::mock,
    tests::{Live, context_with_ui},
};
use crate::catalog::{CatalogError, Platform, search::Handle};
use serde_json::{Value, json};
use std::time::Duration;

fn rpc(live: &Live, name: &str, arguments: Value) -> Value {
    live.rpc(json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":name,"arguments":arguments}}))["result"].take()
}

fn resolve(live: &Live, mods: Value) -> Value {
    rpc(
        live,
        "mod_dependency_resolve",
        json!({"minecraft":"1.21.1","loader":"NeoForge","mods":mods}),
    )
}

fn mr_project(id: &str, name: &str) -> Value {
    json!({"project_type":"mod","id":id,"slug":format!("rdi-mcp-test-{id}"),"title":name})
}

fn mr_release(project: &str, id: &str, deps: Value) -> Value {
    let hash = format!("{:040x}", id.trim_start_matches('A').parse::<u64>().unwrap());
    json!({"project_id":project,"id":id,"name":"Version 1.0","version_number":"1.0",
        "version_type":"release","game_versions":["1.21.1"],"loaders":["neoforge"],
        "date_published":"2026-01-01T00:00:00Z","dependencies":deps,
        "files":[{"filename":"test.jar","size":789,"url":"https://example.invalid/test.jar",
            "hashes":{"sha1":hash},"primary":true}]})
}

fn cf_project(id: u64, name: &str) -> Value {
    json!({"data":{"gameId":432,"classId":6,"id":id,"slug":format!("rdi-mcp-test-{id}"),
        "name":name,"allowModDistribution":true}})
}

fn cf_files(project: u64, id: u64, deps: Value) -> Value {
    json!({"data":[{"modId":project,"id":id,"displayName":"Version 1.0","fileName":"test.jar",
        "fileLength":789,"fileDate":"2026-01-01T00:00:00Z","gameVersions":["1.21.1","NeoForge"],
        "releaseType":1,"dependencies":deps,"downloadUrl":"https://example.invalid/test.jar",
        "hashes":[{"algo":1,"value":format!("b{id:039x}")}]}],
        "pagination":{"index":0,"resultCount":1,"totalCount":1}})
}

#[test]
fn mod_dependency_resolve_reads_both_platforms_without_account_or_draft() {
    let mut ctx = mock(|path, args| {
        Ok(match path {
            "mods/42" => cf_project(42, "Forge example"),
            "mods/77" => cf_project(77, "Forge library"),
            "mods/42/files" => {
                assert_eq!(args["gameVersion"], "1.21.1");
                assert_eq!(args["modLoaderType"], "6");
                cf_files(
                    42,
                    101,
                    json!([{"modId":77,"relationType":3},{"modId":88,"relationType":2}]),
                )
            }
            "mods/77/files" => cf_files(77, 102, json!([])),
            "project/Mr1" => mr_project("Mr1", "Modrinth example"),
            "project/Mr2" => mr_project("Mr2", "Modrinth library"),
            "versions" => match args["ids"].as_str().unwrap() {
                r#"["A101"]"# => json!([mr_release(
                    "Mr1",
                    "A101",
                    json!([
                        {"dependency_type":"required","project_id":"Mr2","version_id":"A102"},
                        {"dependency_type":"optional","project_id":"Mr3"}
                    ])
                )]),
                r#"["A102"]"# => json!([mr_release("Mr2", "A102", json!([]))]),
                _ => panic!("unexpected version IDs {args}"),
            },
            _ => panic!("unexpected platform request {path}"),
        })
    });
    let (bridge, requests) = super::bridge::Bridge::new();
    ctx.bridge = bridge;
    let live = Live::with_context(ctx.clone());
    let actions = live.rpc(json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}));
    let entry = actions["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "mod_dependency_resolve")
        .unwrap();
    assert_eq!(entry["inputSchema"]["required"], json!(["minecraft", "loader", "mods"]));
    assert_eq!(entry["inputSchema"]["properties"]["mods"]["maxItems"], 100);
    assert!(entry["inputSchema"]["properties"].get("draft_id").is_none());
    let init = live.rpc(json!({"jsonrpc":"2.0","id":3,"method":"initialize","params":{
        "clientInfo":{"name":"test","version":"1"},"protocolVersion":"2025-03-26","capabilities":{}}}));
    assert!(
        init["result"]["instructions"]
            .as_str()
            .unwrap()
            .contains("mod_dependency_resolve")
    );

    let result = resolve(
        &live,
        json!([
            {"platform":"cf","project_id":"42"},
            {"platform":"mr","project_id":"Mr1","file_id":"A101"}
        ]),
    );
    let v = &result["structuredContent"];
    assert_eq!(result["isError"], false, "{result}");
    assert_eq!(v["status"], "ok", "{v}");
    assert_eq!(v["target"], json!({"minecraft":"1.21.1","loader":"neoforge"}));
    assert_eq!(v["resolved_inputs"].as_array().unwrap().len(), 2);
    assert_eq!(v["required"].as_array().unwrap().len(), 2);
    let find = |section: &str, id: &str| {
        v[section]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["file_id"] == id)
            .unwrap()
    };
    assert_eq!(find("resolved_inputs", "101")["selected_by"], "auto");
    assert_eq!(find("resolved_inputs", "A101")["selected_by"], "pinned");
    assert_eq!(find("required", "102")["required_by"], json!(["cf:101"]));
    assert_eq!(
        find("required", "A102"),
        &json!({"platform":"mr","project_id":"Mr2","file_id":"A102",
        "name":"Modrinth library","version":"1.0","channel":"release","selected_by":"dependency","required_by":["mr:A101"]})
    );
    assert_eq!(v["unresolved"], json!([]));
    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("coverage=ok") && text.contains("file_id=A102"));
    assert!(text.contains("name=\"Modrinth library\" version=\"1.0\""));
    assert!(requests.try_recv().is_err());
    assert!(ctx.tasks.list().is_empty() && !ctx.versions.exists());
}

#[test]
fn mod_dependency_resolve_distinguishes_partial_evidence_from_lookup_failure() {
    let ctx = mock(|path, _| {
        Ok(match path {
            "mods/42" => return Err(CatalogError::RateLimited(Platform::CurseForge, Some(2500)).into()),
            "project/Mr1" => mr_project("Mr1", "Modrinth example"),
            "project/Mr1/version" => json!([mr_release("Mr1", "A101", json!([]))]),
            _ => panic!("unexpected platform request {path}"),
        })
    });
    let live = Live::with_context(ctx);
    let failed = json!({"platform":"cf","project_id":"42"});
    let result = resolve(&live, json!([failed, {"platform":"mr","project_id":"Mr1"}]));
    let v = &result["structuredContent"];
    assert_eq!(result["isError"], false, "{result}");
    assert_eq!(v["status"], "partial", "{v}");
    assert_eq!(v["resolved_inputs"][0]["file_id"], "A101");
    assert_eq!(
        v["unresolved"][0],
        json!({"platform":"cf","project_id":"42","code":"rate_limited",
        "retry_after_ms":2500,"required_by":[]})
    );

    let result = resolve(&live, json!([failed]));
    assert_eq!(result["isError"], true, "{result}");
    assert_eq!(result["structuredContent"]["status"], "error");
    assert_eq!(result["structuredContent"]["unresolved"][0]["code"], "rate_limited");
}

#[test]
fn mod_dependency_resolve_conflict_is_evidence_even_with_ok_coverage() {
    let ctx = mock(|path, _| {
        Ok(match path {
            "project/Mr1" => mr_project("Mr1", "First mod"),
            "project/Mr2" => mr_project("Mr2", "Second mod"),
            "project/Mr1/version" => json!([mr_release(
                "Mr1",
                "A101",
                json!([
                    {"dependency_type":"incompatible","project_id":"Mr2"}
                ])
            )]),
            "project/Mr2/version" => json!([mr_release("Mr2", "A102", json!([]))]),
            _ => panic!("unexpected platform request {path}"),
        })
    });
    let result = resolve(
        &Live::with_context(ctx),
        json!([
            {"platform":"mr","project_id":"Mr1"},{"platform":"mr","project_id":"Mr2"}
        ]),
    );
    let v = &result["structuredContent"];
    assert_eq!(result["isError"], false, "{result}");
    assert_eq!(v["status"], "ok", "{v}");
    assert_eq!(
        v["conflicts"],
        json!([{"code":"incompatible","source":"mr:A101","target":"mr:A102"}])
    );
}

#[test]
fn mod_dependency_resolve_returns_alpha_candidates_for_explicit_pinning() {
    let ctx = mock(|path, _| {
        Ok(match path {
            "project/Mr1" => mr_project("Mr1", "Modrinth example"),
            "project/Mr1/version" => {
                let mut file = mr_release("Mr1", "A101", json!([]));
                file["version_type"] = json!("alpha");
                json!([file])
            }
            _ => panic!("unexpected platform request {path}"),
        })
    });
    let result = resolve(&Live::with_context(ctx), json!([{"platform":"mr","project_id":"Mr1"}]));
    let v = &result["structuredContent"];
    assert_eq!(v["resolved_inputs"], json!([]));
    assert_eq!(v["unresolved"][0]["code"], "alpha_only");
    assert_eq!(
        v["unresolved"][0]["candidates"],
        json!([{"file_id":"A101","version":"1.0","channel":"alpha"}])
    );
}

#[test]
fn mod_dependency_resolve_rejects_bad_requests_before_platform_lookup() {
    let (mut ctx, _) = context_with_ui();
    ctx.search = Handle::new(|| panic!("invalid arguments must not initialize a service"));
    let live = Live::with_context(ctx);
    let base = json!({"minecraft":"1.21.1","loader":"neoforge","mods":[{"platform":"cf","project_id":"42"}]});
    for (field, invalid, error_field) in [
        ("minecraft", json!("1.21.*"), "minecraft"),
        ("loader", json!("neoforge "), "loader"),
        ("draft_id", json!("old"), "draft_id"),
        ("mods", json!([]), "mods"),
        ("mods", json!(vec![base["mods"][0].clone(); 101]), "mods"),
        ("mods", json!([null]), "mods[0]"),
        (
            "mods",
            json!([{"platform":"curseforge","project_id":"42"}]),
            "mods[0].platform",
        ),
        (
            "mods",
            json!([{"platform":"cf","project_id":"042"}]),
            "mods[0].project_id",
        ),
        (
            "mods",
            json!([{"platform":"mr","project_id":"Mr1","file_id":"a/b"}]),
            "mods[0].file_id",
        ),
        (
            "mods",
            json!([{"platform":"mr","project_id":"Mr1","file_id":null}]),
            "mods[0].file_id",
        ),
        ("mods", json!([{"platform":"mr","slug":"other"}]), "mods[0].slug"),
    ] {
        let mut args = base.clone();
        args[field] = invalid;
        let r = rpc(&live, "mod_dependency_resolve", args);
        assert_eq!(r["isError"], true, "{r}");
        assert_eq!(r["structuredContent"]["error"]["code"], "invalid_arguments");
        assert_eq!(r["structuredContent"]["error"]["field"], error_field);
    }
}

#[test]
#[ignore = "Read-only live platform requests through local MCP. No JAR downloads."]
fn real_mod_dependency_resolve() {
    let (mut ctx, ui) = context_with_ui();
    ctx.search = Handle::launcher();
    let mut live = Live::with_context(ctx.clone());
    live.timeout = Duration::from_secs(55);
    for platform in ["mr", "cf"] {
        let details = rpc(&live, "mod_get", json!({"platform":platform,"slug":"jade"}));
        let project_id = details["structuredContent"]["project_id"]
            .as_str()
            .expect("Jade project ID");
        let r = resolve(&live, json!([{"platform":platform,"project_id":project_id}]));
        let v = &r["structuredContent"];
        assert_eq!(r["isError"], false, "{r}");
        assert_eq!(v["resolved_inputs"][0]["platform"], platform, "{v}");
        assert_eq!(v["resolved_inputs"][0]["project_id"], project_id);
        assert_eq!(v["resolved_inputs"][0]["selected_by"], "auto");
        assert!(v["resolved_inputs"][0]["file_id"].is_string());
        eprintln!("{platform} Jade dependency coverage: {v}");
    }
    assert!(ui.account.lock().unwrap().is_none());
    assert!(ctx.tasks.list().is_empty() && !ctx.versions.exists());
}
