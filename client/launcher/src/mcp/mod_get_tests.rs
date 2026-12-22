//! Public metadata lookup through the MCP server without an account or a draft.
use super::{mod_search_tests::mock, tests::*, tools};
use crate::catalog::{CatalogError, Platform, search::Handle};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

fn get(live: &Live, args: Value) -> Value {
    live.rpc(json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"mod_get","arguments":args}}))["result"].take()
}

fn mr_project() -> Value {
    json!({"project_type":"mod","id":"Ab12","slug":"factory","title":"Factory","description":"Example",
        "source_url":"https://example.org/repo","issues_url":"https://example.org/issues","body":"# Automation",
        "license":{"id":"MIT"},"categories":["technology"],"loaders":["neoforge"],"game_versions":["1.21.1"]})
}

fn mr_file(index: usize) -> Value {
    json!({"project_id":"Ab12","id":format!("v{index}"),"version_number":format!("{index}.0"),
        "version_type":"release","game_versions":["1.21.1"],"loaders":["neoforge"],
        "date_published":format!("2026-01-{index:02}T00:00:00Z"),
        "files":[{"filename":"example-sources.jar","hashes":{"sha1":"a".repeat(40)}},
                 {"filename":format!("factory-{index}.jar"),"hashes":{"sha1":"b".repeat(40),"sha512":"d".repeat(128)},
                  "size":123456,"url":"https://example.org/factory.jar","primary":true}],
        "dependencies":[{"dependency_type":"required","version_id":"v12","project_id":"Machinery"}]})
}

#[test]
fn public_get_resolves_slug_and_preserves_main_jar_and_declared_dependencies() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let record = calls.clone();
    let mut ctx = mock(move |path, args| {
        record.lock().unwrap().push(path.to_string());
        Ok(match path {
            "project/factory" => mr_project(),
            "project/Ab12/members" => json!([{"user":{"username":"Ada"}}]),
            "project/Ab12/version" => {
                assert_eq!(args["loaders"], r#"["neoforge"]"#);
                assert_eq!(args["game_versions"], r#"["1.21.1"]"#);
                assert_eq!(args["include_changelog"], "false");
                let mut other = mr_file(5);
                other["loaders"] = json!(["forge"]);
                let mut beta = mr_file(4);
                beta["version_type"] = json!("beta");
                json!([other, mr_file(1), beta, mr_file(3), mr_file(2)])
            }
            _ => panic!("unexpected {path}"),
        })
    });
    let (bridge, rx) = super::bridge::Bridge::new();
    ctx.bridge = bridge;
    let live = Live::with_context(ctx.clone());
    let tools = live.rpc(json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}));
    let entry = tools["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "mod_get")
        .unwrap();
    assert!(entry["inputSchema"]["properties"].get("draft_id").is_none());
    let mut args = json!({"platform":"mr","slug":"factory","view":"all","minecraft":"1.21.1",
                           "loader":"NeoForge","channel":"release","limit":2});
    let result = get(&live, args.clone());
    let v = &result["structuredContent"];
    assert_eq!(result["isError"], false, "{result}");
    assert_eq!(v["status"], "ok", "{v}");
    assert_eq!(v["info"]["authors"], json!(["Ada"]));
    assert_eq!(v["info"]["source_url"], "https://example.org/repo");
    assert_eq!(v["info"]["website_url"], "https://modrinth.com/mod/factory");
    assert_eq!(v["files"].as_array().unwrap().len(), 2);
    let first = &v["files"][0];
    assert_eq!(first["file_id"], "v3");
    assert_eq!(first["filename"], "factory-3.jar");
    assert_eq!(first["digests"]["sha1"], "b".repeat(40));
    assert_eq!(first["size"], 123456);
    assert_eq!(
        first["dependencies"][0],
        json!({"project_id":"Machinery","file_id":"v12","kind":"required"})
    );
    let text = result["content"][0]["text"].as_str().unwrap();
    for field in [
        "project_id=Ab12",
        "file_id=v3",
        "description",
        "authors=Ada",
        "next_cursor=",
        "kind=required",
    ] {
        assert!(text.contains(field), "{text}");
    }
    args["cursor"] = v["next_cursor"].clone();
    let next = get(&live, args.clone());
    let v = &next["structuredContent"];
    assert_eq!(v["files"][0]["file_id"], "v1");
    assert_eq!(v["files"].as_array().unwrap().len(), 1);
    assert_eq!(v["truncated"], false);
    assert!(v["next_cursor"].is_null());
    args["channel"] = json!("beta");
    assert_eq!(get(&live, args)["structuredContent"]["error"]["code"], "invalid_cursor");
    assert_eq!(calls.lock().unwrap().len(), 3);
    assert!(rx.try_recv().is_err());
    assert!(ctx.tasks.list().is_empty() && !ctx.versions.exists());
}

fn cf_project() -> Value {
    json!({"gameId":432,"classId":6,"id":42,"slug":"factory","name":"Factory","summary":"A test",
        "authors":[{"name":"Ada"}],"categories":[{"name":"Tech"}],"dateCreated":"2020-08-01T10:00:00Z",
        "links":{"websiteUrl":"https://example.org/mod","sourceUrl":"https://example.org/source"}})
}

fn cf_file(id: usize) -> Value {
    json!({"modId":42,"id":id,"displayName":format!("Factory build {id}"),"fileName":format!("factory-{id}.jar"),
        "gameVersions":["1.21.1","NeoForge"],"releaseType":1,"fileLength":321,
        "fileDate":"2026-01-01T00:00:00Z","hashes":[{"algo":1,"value":"a".repeat(40)}],
        "dependencies":[{"modId":77,"relationType":3}]})
}

#[test]
fn cf_slug_resolves_canonical_id_and_broken_description_preserves_metadata_and_files() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let record = calls.clone();
    let ctx = mock(move |path, args| {
        record.lock().unwrap().push(path.to_string());
        Ok(match path {
            "mods/search" => {
                assert_eq!(args["gameId"], "432");
                assert_eq!(args["classId"], "6");
                assert_eq!(args["slug"], "factory");
                json!({"data":[cf_project()]})
            }
            "mods/42" => json!({"data":cf_project()}),
            "mods/42/description" => return Err(CatalogError::RateLimited(Platform::CurseForge, Some(3000)).into()),
            "mods/42/files" => {
                assert_eq!(args["gameVersion"], "1.21.1");
                assert_eq!(args["modLoaderType"], "6");
                match args["index"].as_str().unwrap() {
                    "0" => json!({"data":[cf_file(101)],"pagination":{"totalCount":2,"index":0}}),
                    "1" => json!({"data":[cf_file(100)],"pagination":{"totalCount":2,"index":1}}),
                    _ => panic!("{args}"),
                }
            }
            _ => panic!("{path}"),
        })
    });
    let live = Live::with_context(ctx);
    let mut args =
        json!({"platform":"cf","slug":"factory","view":"all","minecraft":"1.21.1","loader":"neoforge","limit":1});
    let result = get(&live, args.clone());
    let v = &result["structuredContent"];
    assert_eq!(result["isError"], false);
    assert_eq!(v["status"], "partial", "{v}");
    assert_eq!(v["info_status"], "partial");
    assert_eq!(v["files_status"], "ok");
    assert_eq!(v["info"]["name"], "Factory");
    assert_eq!(v["info"]["source_url"], "https://example.org/source");
    assert_eq!(v["info"]["website_url"], "https://example.org/mod");
    assert_eq!(v["info"]["authors"][0], "Ada");
    assert_eq!(v["files"][0]["file_id"], "101");
    assert!(v["files"][0]["version"].is_null());
    assert!(v["files"][0]["url"].is_null());
    assert_eq!(v["files"][0]["dependencies"][0]["project_id"], "77");
    assert_eq!(v["issues"][0]["retry_after_ms"], 3000);
    assert!(result["content"][0]["text"].as_str().unwrap().contains("rate_limited"));
    args["cursor"] = v["next_cursor"].clone();
    args["view"] = json!("files");
    let r = get(&live, args);
    assert_eq!(r["structuredContent"]["files"][0]["file_id"], "100", "{r}");
    assert_eq!(r["structuredContent"]["status"], "ok");
    assert_eq!(calls.lock().unwrap().len(), 5);
}

#[test]
fn mod_get_rejects_bad_requests_before_network_and_does_not_confuse_slugs_with_ids() {
    let (mut ctx, _) = context_with_ui();
    ctx.search = Handle::new(|| panic!("invalid inputs must not initialize a service"));
    let live = Live::with_context(ctx);
    for args in [
        json!({}),
        json!({"platform":"cf","slug":"."}),
        json!({"platform":"mr","slug":"../x"}),
        json!({"platform":"mr","slug":"ab","project_id":"Ab12"}),
        json!({"platform":"mr","project_id":"Ab12","draft_id":"unused"}),
        json!({"platform":"mr","project_id":"Ab12","view":"info","loader":"forge"}),
        json!({"platform":"mr","project_id":"Ab12","view":"files","limit":0}),
        json!({"platform":"cf","project_id":"not-an-id","view":"files"}),
        json!({"platform":"mr","project_id":"Ab12","view":"files","cursor":"wrong"}),
    ] {
        let r = get(&live, args);
        assert_eq!(r["isError"], true, "{r}");
        let e = &r["structuredContent"]["error"];
        assert!(
            r["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains(e["code"].as_str().unwrap())
        );
    }
    let live = Live::with_context(mock(|path, _| {
        assert_eq!(path, "project/factory");
        Ok(mr_project())
    }));
    let r = get(&live, json!({"platform":"mr","project_id":"factory"}));
    assert_eq!(r["isError"], true);
    assert_eq!(r["structuredContent"]["error"]["code"], "invalid_project");
}

#[test]
fn project_info_is_independent_of_missing_files_and_has_unicode_continuation() {
    let live = Live::with_context(mock(|path, _| {
        Ok(match path {
            "mods/42" => json!({"data":cf_project()}),
            "mods/42/description" => json!({"data":format!("<p>{}尾</p>","星".repeat(6000))}),
            "mods/42/files" => return Err(CatalogError::Timeout.into()),
            _ => panic!("{path}"),
        })
    }));
    let args = json!({"platform":"cf","project_id":"42"});
    let r = get(&live, args);
    let v = &r["structuredContent"];
    assert_eq!(v["files_status"], "not_requested");
    assert_eq!(v["info"]["next_description_offset"], 6000);
    assert!(
        r["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("description_offset=6000")
    );
    let r = get(
        &live,
        json!({"platform":"cf","project_id":"42","view":"all","description_offset":6000}),
    );
    let v = &r["structuredContent"];
    assert_eq!(v["status"], "partial", "{v}");
    assert_eq!(v["files_status"], "error");
    assert_eq!(v["info"]["description"], "尾");
    assert_eq!(v["issues"][0]["code"], "timeout");
}

#[test]
fn bounded_lookup_separates_known_misses_from_bad_records_and_handles_duplicate_requests() {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let record = calls.clone();
    let ctx = mock(move |path, args| {
        record.lock().unwrap().push(path.to_string());
        Ok(match path {
            "project/Ab12" => mr_project(),
            "project/Ab12/version" if args.get("game_versions").is_some() => json!([]),
            "project/Ab12/version" => json!([mr_file(1),{"id":"invalid","project_id":"Ab12"}]),
            _ => panic!("{path}"),
        })
    });
    let args = json!({"platform":"mr","project_id":"Ab12","view":"files","minecraft":"1.20.1"});
    let runtime = runtime();
    let (a, b) = runtime
        .block_on(async { tokio::join!(tools::call(&ctx, "mod_get", &args), tools::call(&ctx, "mod_get", &args)) });
    let a = a.unwrap();
    assert_eq!(a, b.unwrap());
    assert_eq!(a["structuredContent"]["status"], "empty");
    assert_eq!(calls.lock().unwrap().len(), 2);
    let live = Live::with_context(ctx);
    let r = get(&live, json!({"platform":"mr","project_id":"Ab12","view":"files"}));
    assert_eq!(r["structuredContent"]["status"], "partial");
    assert_eq!(r["structuredContent"]["files"][0]["file_id"], "v1");
    assert_eq!(r["structuredContent"]["issues"][0]["code"], "incomplete_metadata");
}

#[test]
#[ignore = "Read-only live platform requests through local MCP. No JAR downloads."]
fn real_mod_get() {
    let (mut ctx, _) = context_with_ui();
    ctx.search = Handle::launcher();
    let mut live = Live::with_context(ctx.clone());
    live.timeout = std::time::Duration::from_secs(25);
    for platform in ["mr", "cf"] {
        let search = live.rpc(json!({"jsonrpc":"2.0","id":11,"method":"tools/call",
            "params":{"name":"mod_search","arguments":{"platform":platform,"query":"Create","minecraft":"1.21.1",
                "loader":"NeoForge","sort":"downloads","limit":5}}}));
        let results = &search["result"]["structuredContent"];
        eprintln!("{platform} search: {}", results["sources"]);
        let project = results["projects"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["slug"] == "create")
            .expect("Create");
        assert_eq!(project["platform"], platform);
        let args = json!({"platform":platform,"slug":"create","view":"all","minecraft":"1.21.1",
                             "loader":"neoforge","limit":2,"channel":"release"});
        let r = get(&live, args);
        let v = &r["structuredContent"];
        let file = &v["files"][0];
        eprintln!(
            "{platform} id={} status={} issues={} authors={} description_chars={} file_id={} filename={} more={}",
            v["project_id"],
            v["status"],
            v["issues"],
            v["info"]["authors"].as_array().map_or(0, Vec::len),
            v["info"]["description"].as_str().map_or(0, |s| s.chars().count()),
            file["file_id"],
            file["filename"],
            v["truncated"]
        );
        assert_eq!(v["project_id"], project["project_id"]);
        assert_eq!(v["info"]["slug"], "create");
        assert!(v["info"]["description"].as_str().is_some_and(|s| !s.trim().is_empty()));
        assert!(v["info"]["authors"].as_array().is_some_and(|a| !a.is_empty()));
        assert_eq!(file["channel"], "release");
        assert!(file["filename"].as_str().is_some_and(|name| name.ends_with(".jar")));
        let r = get(
            &live,
            json!({"platform":platform,"project_id":project["project_id"],"view":"files",
            "minecraft":"1.21.1","loader":"neoforge","version":file["file_id"]}),
        );
        assert_eq!(r["structuredContent"]["files"][0]["filename"], file["filename"]);
    }
    assert!(ctx.tasks.list().is_empty() && !ctx.versions.exists());
}
