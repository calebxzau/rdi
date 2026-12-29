//! Exercise the real loopback transport with isolated launcher state.
use super::*;
use protocol::{CAPABILITIES, CLIENT, LEGACY, MODERN, VERSION};
use std::collections::HashSet;

fn modern(method: &str, mut params: Value) -> Value {
    params["_meta"] = json!({ (VERSION):MODERN,(CAPABILITIES):{},(CLIENT):{"name":"test-agent","version":"2"} });
    json!({"jsonrpc":"2.0","id":"r","method":method,"params":params})
}

fn send(live: &Live, body: &Value, changes: &[(&str, &str)], status: u16) -> Value {
    let mut headers = vec![
        ("MCP-Protocol-Version", MODERN),
        ("Mcp-Method", body["method"].as_str().unwrap()),
    ];
    if let Some(name) = body["params"]["name"].as_str() {
        headers.push(("Mcp-Name", name));
    }
    headers.extend_from_slice(changes);
    let (actual, text) = live.send(serde_json::to_vec(body).unwrap(), &headers);
    assert_eq!(actual, status, "{text}");
    if text.is_empty() {
        return Value::Null;
    }
    let reply: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(reply["id"], body["id"]);
    reply
}
fn rpc(live: &Live, modern_client: bool, method: &str, params: Value) -> Value {
    if modern_client {
        send(live, &modern(method, params), &[], 200)
    } else {
        live.rpc(json!({"jsonrpc":"2.0","id":"r","method":method,"params":params}))
    }
}

#[test]
fn discovery_and_initialization_share_one_catalog() {
    let live = Live::start();
    let direct = rpc(&live, true, "tools/call", json!({"name":"launcher_status_get"}));
    let result = &direct["result"];
    assert_eq!(result["isError"], false);
    assert_eq!(result["resultType"], "complete");
    assert_eq!(result["_meta"]["io.modelcontextprotocol/serverInfo"]["version"], "9.9.9");
    assert!(result.get("ttlMs").is_none());
    assert!(live.controller.agent().unwrap().detail.contains("test-agent"));
    let mut anonymous = modern("tools/call", json!({"name":"launcher_status_get"}));
    anonymous["params"]["_meta"].as_object_mut().unwrap().remove(CLIENT);
    send(
        &live,
        &anonymous,
        &[
            ("Mcp-Name", "=?base64?bGF1bmNoZXJfc3RhdHVzX2dldA==?="),
            ("User-Agent", "qwen-code/1"),
        ],
        200,
    );
    assert_eq!(live.controller.agent().unwrap().detail, "qwen-code 1");
    let list = json!({"jsonrpc":"2.0","id":"r","method":"tools/list","params":{"_meta":{"progressToken":"test"}}});
    assert_eq!(live.rpc(list.clone())["result"]["tools"].as_array().unwrap().len(), 32);
    for version in ["", "2025-06-18"] {
        assert_eq!(
            live.send(list.to_string().into_bytes(), &[("Mcp-Protocol-Version", version)])
                .0,
            400
        );
    }
    let discover = rpc(&live, true, "server/discover", json!({}));
    assert_eq!(discover["result"]["supportedVersions"], json!([MODERN, LEGACY]));
    let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":LEGACY,
        "capabilities":{},"clientInfo":{"name":"client","version":"1"}}});
    let (status, body) = live.send(serde_json::to_vec(&init).unwrap(), &[("MCP-Protocol-Version", "")]);
    assert_eq!(status, 200);
    let initialize: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(initialize["result"]["instructions"], discover["result"]["instructions"]);
    assert_eq!(initialize["result"]["protocolVersion"], LEGACY);
    assert_eq!(
        live.send(br#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#.to_vec(), &[]),
        (202, String::new())
    );
    assert_eq!(rpc(&live, false, "ping", json!({}))["result"], json!({}));
    let list = rpc(&live, true, "tools/list", json!({}));
    let legacy = rpc(&live, false, "tools/list", json!({}));
    assert_eq!(legacy["result"], json!({"tools":list["result"]["tools"]}));
    for reply in [&discover, &list] {
        assert_eq!(reply["result"]["resultType"], "complete");
        assert_eq!(reply["result"]["ttlMs"], if reply["result"]["tools"].is_array() { 0 } else { 300000 });
        assert_eq!(reply["result"]["cacheScope"], "private");
    }
    let status = rpc(&live, false, "tools/call", json!({"name":"launcher_status_get"}));
    assert_eq!(status["result"]["content"], result["content"]);
    if std::env::var_os("RDI_MCP_SNAPSHOT").is_some() {
        std::fs::write(
            "target/mcp-after-live.json",
            json!({"initialize":initialize,"discover":discover,"modern":list,"legacy":legacy}).to_string(),
        )
        .unwrap();
    }
}

#[test]
fn skip_test_uses_the_upload_account_and_only_applies_to_one_submit() {
    let dir = temp();
    let (mut context, ui) = context_with_ui();
    let id = draft_edit_fixture(&mut context, &dir);
    context.drafts.with(&id, |draft| {
        draft.form.name = "test".into();
        draft.form.version = "1".into();
        draft.form.info = "a local test pack".into();
        draft.form.icon_url = "https://cdn.modrinth.com/test.png".into();
        draft.form.categories = vec!["TECH".into()];
        // Stop at the next validation after the join test, before any real upload.
        draft.summary.loader = "unsupported".into();
        Ok(())
    }).unwrap();
    let live = Live::with_context(context.clone());
    let tool = "modpack_upload_draft_submit";
    let list = tools::list(&context);
    let definition = list["tools"].as_array().unwrap().iter().find(|t| t["name"] == tool).unwrap();
    assert_eq!(definition["inputSchema"]["properties"]["skip_test"], json!({"type":"boolean","default":false}));
    let login = |name| {
        let mut deps = super::super::mod_search_tests::deps(&dir, &live.runtime);
        deps.server = crate::api::server::ServerApi::with_token("http://127.0.0.1:1", "fixture");
        deps.tasks = context.tasks.clone();
        let api = crate::api::Client::for_test(deps.server.clone(), PACK, name);
        assert_eq!(api.account_name(), name);
        // A display name alone must never grant the waiver.
        *ui.account.lock().unwrap() = Some((api.clone(), "davickk".into()));
        *ui.install.lock().unwrap() = Some(Box::new(move || {
            let deps = deps.clone();
            bridge::InstallKit { api: api.clone(), deps: Box::new(move || deps) }
        }));
    };
    let skip = || live.wire(tool, json!({"draft_id":id,"skip_test":true}), true);
    login("Steve");
    assert!(live.wire(tool, json!({"draft_id":id,"skip_test":"true"}), true).contains("skip_test"));
    assert!(live.wire(tool, json!({"draft_id":id,"skip_test":true,"isDav":true}), true).contains("Unexpected"));
    assert!(skip().contains("Only davickk"));
    let required = live.wire(tool, json!({"draft_id":id}), true);
    assert!(required.contains("join test"), "{required}");
    login("davickk");
    let skipped = skip();
    assert!(skipped.contains("unsupported"), "{skipped}");
    assert!(live.wire(tool, json!({"draft_id":id,"skip_test":false}), true).contains("join test"));
    context.drafts.with(&id, |draft| {
        draft.v2 = Some(crate::upload::v2::State::new(rdi_modpack::Target::NewVersion {
            modpack_id: uuid::Uuid::now_v7(),
        }));
        Ok(())
    }).unwrap();
    assert!(live.wire(tool, json!({"draft_id":id}), true).contains("singleplayer test"));
    login("Steve");
    assert!(skip().contains("Only davickk"));
    assert!(context.tasks.list().is_empty());
}

#[test]
fn host_creation_advertises_cloud_and_requires_explicit_dm() {
    let live = Live::start();
    let list = rpc(&live, true, "tools/list", json!({}));
    let tools = list["result"]["tools"].as_array().unwrap();
    for name in ["host_query", "host_create"] {
        let tool = tools.iter().find(|t| t["name"] == name).unwrap();
        let field = &tool["inputSchema"]["properties"]["host_type"];
        assert_eq!(field["enum"], json!(["cloud","dm"]));
        let mut args = json!({"modpack_id":PACK,"version":"1.0","host_type":"auto"});
        if name == "host_query" {
            args["action"] = json!("creation_options");
            let help = live.wire(name, json!({"action":"help","topic":"creation_options"}), false);
            assert!(help.contains(r#"host_type? string enum=["cloud","dm"] default="cloud""#), "{help}");
        } else {
            assert_eq!(field["default"], "cloud");
        }
        assert!(live.wire(name, args, true).contains("host_type"));
    }
}

#[test]
fn all_help_examples_match_public_schemas_and_round_trip() {
    let live = Live::start();
    let list = tools::list(&live.controller.context);
    let mut names = HashSet::new();
    let mut ops = HashSet::new();
    for tool in dispatch::TOOLS {
        assert!(names.insert(tool.name));
        let definition = list["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == tool.name)
            .unwrap();
        let schema = &definition["inputSchema"];
        for key in ["oneOf", "allOf", "anyOf", "not", "if", "then", "dependentRequired"] {
            assert!(!schema.to_string().contains(&format!("\"{key}\":")), "{definition}");
        }
        for &(_, op) in tool.actions {
            assert!(ops.insert(op));
        }
        if !tool.grouped() {
            continue;
        }
        for topic in tool.topics() {
            let args = json!({"action":"help","topic":topic});
            let help = live.wire(tool.name, args.clone(), false);
            let other = rpc(&live, true, "tools/call", json!({"name":tool.name,"arguments":args}));
            assert_eq!(other["result"]["content"][0]["text"], help);
            let example: Value = serde_json::from_str(help.rsplit_once("Example: ").unwrap().1).unwrap();
            dispatch::validate(&example, schema, tool.name).unwrap_or_else(|e| panic!("{e}: {help}"));
            let dispatch::ResolvedCall::Run(op, normalized) = dispatch::resolve(tool.name, &example).unwrap().unwrap() else {
                panic!("{help}")
            };
            assert_eq!(op.route().1, topic.split('.').next().unwrap());
            assert_eq!(
                dispatch::public_call(op, normalized),
                json!({"tool":tool.name,"arguments":example})
            );
        }
    }
    assert_eq!((names.len(), ops.len()), (32, 59));
    for args in [
        json!({"action":"search","platform":"mr","project_id":"Ab12","minecraft":"1.20.1","loader":"forge"}),
        json!({"action":"search","query":"x","draft_id":"draft-id"}),
        json!({"action":"help","topic":"search","query":"x"}),
    ] {
        assert!(live.wire("mod_catalog_query", args, true).contains("Unexpected"));
    }
    for args in [Value::Null, json!([]), json!(false)] {
        let data = json!({"name":"launcher_status_get","arguments":args});
        let reply = send(&live, &modern("tools/call", data), &[], 400);
        assert_eq!(reply["error"]["code"], -32602);
    }
}

#[test]
fn retired_names_never_reach_a_handler() {
    const RETIRED: [&str; 29] = [
        "host_list",
        "host_get",
        "host_creation_options_get",
        "host_member_list",
        "host_rename",
        "host_member_add",
        "host_member_remove",
        "modpack_search",
        "modpack_version_list",
        "modpack_installed_list",
        "modpack_uploadable_list",
        "modpack_version_mod_list",
        "modpack_edit",
        "modpack_version_mod_add",
        "modpack_version_mod_edit",
        "modpack_version_rebuild",
        "mod_search",
        "mod_get",
        "mod_dependency_resolve",
        "mod_file_inspect",
        "bytecode_inspect",
        "modpack_upload_draft_list",
        "modpack_upload_draft_get",
        "modpack_upload_draft_analyze",
        "modpack_upload_test_diagnose",
        "modpack_upload_draft_create",
        "modpack_upload_draft_edit",
        "modpack_upload_draft_test",
        "modpack_upload_draft_mod_download",
    ];
    let live = Live::start();
    for name in RETIRED {
        let params = json!({"name":name,"arguments":{}});
        let old = rpc(&live, false, "tools/call", params.clone());
        let new = send(&live, &modern("tools/call", params), &[], 400);
        for reply in [old, new] {
            assert_eq!(reply["error"]["code"], -32602, "{name}");
        }
    }
    assert!(live.controller.context.tasks.list().is_empty());
}

#[test]
fn game_discovery_and_dispatch_are_scoped_to_the_live_session() {
    let live = Live::start();
    let sessions = &live.controller.context.sessions;
    let seen = Arc::new(Mutex::new(Vec::new()));
    let one = ready_game(&live.runtime, sessions, "one", seen.clone());
    for modern in [false, true] {
        let result = rpc(&live, modern, "tools/list", json!({}));
        let list = result["result"]["tools"].as_array().unwrap();
        assert_eq!(list.len(), 32 + 4);
        let get = |name: &str| list.iter().find(|t| t["name"] == name).unwrap();
        assert_eq!(get("game_screen_get")["annotations"]["readOnlyHint"], true);
        let control = get("game_screen_control");
        assert_eq!(control["annotations"]["readOnlyHint"], false);
        assert_eq!(control["inputSchema"]["properties"]["action"]["enum"], json!(["click","help"]));
        if modern { assert_eq!(result["result"]["ttlMs"], 0); }
    }
    assert!(live.wire("game_screen_control", json!({"action":"help","topic":"click"}), false).contains("widget"));
    live.wire("game_command_execute", json!({"command":"/rdi host create"}), true);
    live.wire("game_tool_call", json!({"tool":"command","arguments":{"command":"rdi host create"}}), true);
    live.wire("game_screen_control", json!({"action":"click","widget":1}), true);
    live.wire("game_screen_control", json!({"action":"key","key":"Escape"}), true);
    live.wire("game_screen_get", json!({"session":"bogus"}), true);
    assert!(seen.lock().unwrap().is_empty());
    assert!(live.wire("game_screen_get", json!({}), false).contains("version 17"));

    let others = Arc::new(Mutex::new(Vec::new()));
    let two = ready_game(&live.runtime, sessions, "two", others.clone());
    let click = json!({"version":17,"widget":1});
    let mut args = click.clone();
    args["action"] = json!("click");
    let error = live.wire("game_screen_control", args.clone(), true);
    assert!(error.contains(&one) && error.contains(&two), "{error}");
    args["session"] = json!(two);
    let direct = live.wire("game_screen_control", args, false);
    let legacy = live.wire("game_tool_call", json!({"session":one,"tool":"screen_click","arguments":click}), false);
    assert_eq!(direct, legacy);
    assert_eq!(seen.lock().unwrap().len(), 2);
    assert_eq!(seen.lock().unwrap()[1], json!({"method":"screen.click","params":click}));
    assert_eq!(*others.lock().unwrap(), vec![json!({"method":"screen.click","params":click})]);
    let error = live.wire("game_command_execute", json!({"session":one,"command":"slow"}), true);
    assert!(error.contains("outcome unknown"), "{error}");
    assert_eq!(seen.lock().unwrap().len(), 3);
    assert_eq!(others.lock().unwrap().len(), 1);
    sessions.mark_exited(&one, None);
    sessions.mark_exited(&two, None);
    assert_eq!(rpc(&live, false, "tools/list", json!({}))["result"]["tools"].as_array().unwrap().len(), 32);
}

#[test]
fn errors_and_notifications_cannot_replay_game_operations() {
    for edition in [true, false] {
        let (ctx, _) = context_with_ui();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let live = Live::with_context(ctx);
        ready_game(&live.runtime, &live.controller.context.sessions, "test", seen.clone());
        let call = json!({"name":"game_tool_call","arguments":{"tool":"command","arguments":{"command":"unknown"}}});
        let body = modern("tools/call", call.clone());
        for (k, v) in [
            ("Mcp-Name", ""),
            ("Mcp-Name", "other"),
            ("Mcp-Method", ""),
            ("Mcp-Method", "tools/list"),
            ("MCP-Protocol-Version", LEGACY),
            ("MCP-Protocol-Version", ""),
        ] {
            assert_eq!(send(&live, &body, &[(k, v)], 400)["error"]["code"], -32020);
        }
        for key in [VERSION, CAPABILITIES] {
            let mut bad = body.clone();
            bad["params"]["_meta"].as_object_mut().unwrap().remove(key);
            assert_eq!(send(&live, &bad, &[], 400)["error"]["code"], -32602);
        }
        let mut bad = body.clone();
        bad["params"]["_meta"][VERSION] = json!("2025-06-18");
        let err = send(&live, &bad, &[("MCP-Protocol-Version", "2025-06-18")], 400);
        assert_eq!(err["error"]["code"], -32022);
        assert_eq!(
            err["error"]["data"],
            json!({"requested":"2025-06-18","supported":[MODERN,LEGACY]})
        );
        assert_eq!(
            send(&live, &modern("resources/list", json!({})), &[], 404)["error"]["code"],
            -32601
        );
        let mut null_id = body.clone();
        null_id["id"] = Value::Null;
        assert_eq!(send(&live, &null_id, &[], 400)["error"]["code"], -32600);
        let mut notification = body.clone();
        notification.as_object_mut().unwrap().remove("id");
        assert!(send(&live, &notification, &[], 400).is_null());
        let legacy = json!({"jsonrpc":"2.0","method":"tools/call","params":call});
        assert_eq!(live.send(legacy.to_string().into_bytes(), &[]).0, 400);
        assert!(seen.lock().unwrap().is_empty());
        let failed = rpc(&live, edition, "tools/call", call);
        assert_eq!(failed["result"]["isError"], true);
        let shot = rpc(
            &live,
            edition,
            "tools/call",
            json!({"name":"game_tool_call","arguments":{"tool":"screenshot"}}),
        );
        assert_eq!(
            shot["result"]["content"],
            json!([{"type":"image","data":"iVBORw0KGgo=","mimeType":"image/png"}])
        );
        let requests = seen.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0]["method"], "command.execute");
        assert_eq!(requests[1]["method"], "screenshot.capture");
    }
}

#[test]
fn upload_defaults_to_v1_and_only_explicit_v2_contacts_dm() {
    let dir = temp();
    let path = dir.join("pack");
    std::fs::create_dir(&path).unwrap();
    std::fs::write(path.join("modrinth.index.json"), json!({
        "formatVersion":1, "game":"minecraft", "name":"Test", "versionId":"1.0", "files":[],
        "dependencies":{"minecraft":"1.21.1","neoforge":"21.1.1"}
    }).to_string()).unwrap();

    let (mut ctx, ui) = context_with_ui();
    ctx.drafts = crate::upload::drafts::Drafts::new(dir.join("drafts"));
    let server = FakeServer::new(vec![
        ("/modpack".into(), json!([])),
        ("/player/dm-ticket".into(), json!("ticket")),
        ("/modpacks/check".into(), json!("available")),
    ]);
    signed_in(&ui, &server);
    let live = Live::with_context(ctx.clone());
    let mut deps = super::super::mod_search_tests::deps(&dir, &live.runtime);
    deps.tasks = ctx.tasks.clone();
    let api = server.client();
    *ui.install.lock().unwrap() = Some(Box::new(move || {
        let deps = deps.clone();
        bridge::InstallKit { api: api.clone(), deps: Box::new(move || deps) }
    }));

    let manage = "modpack_upload_draft_manage";
    let help = live.wire(manage, json!({"action":"help","topic":"create"}), false);
    assert!(help.contains(r#"args.source? string enum=["v1","v2"] default="v1""#), "{help}");
    for args in [json!({"source":"auto"}), json!({"update_modpack_id":uuid::Uuid::now_v7()}),
        json!({"source":"v2","update_modpack_id":PACK})] {
        live.wire(manage, json!({"action":"create","path":path,"args":args}), true);
    }
    assert!(server.hits.lock().unwrap().is_empty());
    assert!(ctx.tasks.list().is_empty());

    for (source, label) in [("v1", "a new modpack (V1)"), ("v2", "Modpack V2")] {
        let mut create = json!({"action":"create","path":path});
        if source == "v2" {
            create["args"] = json!({"source":"v2"});
        }
        let created = live.wire(manage, create, false);
        assert!(created.contains(label), "{created}");
        let until = std::time::Instant::now() + Duration::from_secs(5);
        while ctx.tasks.running() && std::time::Instant::now() < until {
            std::thread::sleep(Duration::from_millis(10));
        }
        let list = ctx.drafts.list();
        let row = list["drafts"].as_array().unwrap().iter().find(|row| row["source"] == source).unwrap();
        assert_eq!(row["status"], "ready", "{:?}", ctx.tasks.list());
        let edited = live.wire(manage, json!({"action":"edit","draft_id":row["draft_id"],"args":{"version":"2.0"}}), false);
        assert!(edited.contains(label), "{edited}");
        let hits = std::mem::take(&mut *server.hits.lock().unwrap());
        if source == "v1" {
            assert_eq!(hits, ["/modpack"]);
        } else {
            assert_eq!(hits.iter().filter(|p| *p == "/modpacks/check").count(), 2);
            assert!(!hits.iter().any(|p| p.starts_with("/modpack/") || p == "/modpack"));
        }
    }
}

#[test]
fn v2_draft_has_one_mod_list_and_rejects_side_edits() {
    let dir = temp();
    let (mut ctx, ui) = context_with_ui();
    let id = draft_edit_fixture(&mut ctx, &dir);
    ctx.drafts.with(&id, |draft| {
        draft.v2 = Some(crate::upload::v2::State::new(rdi_modpack::Target::NewPack {
            name: "test".into(),
            visibility: rdi_modpack::Visibility::Listed,
        }));
        let mods = &mut draft.pack.as_mut().unwrap().mods;
        mods[0].side = crate::pack_install::mods::Side::Server;
        let mut old = mods[0].clone();
        old.file_id = "100".into();
        old.hash = "100".into();
        mods[0].client_only_override = true;
        mods.push(old);
        let view = draft.view();
        assert_eq!(view["mods"].as_array().unwrap().len(), 1);
        let row = &view["mods"][0];
        assert_eq!(row["slug"], "test-mod");
        for field in ["side", "side_evidence", "side_locked", "client_with_content"] {
            assert!(row.get(field).is_none());
        }
        Ok(())
    }).unwrap();
    local_account(&ui);
    let live = Live::with_context(ctx.clone());
    let query = "modpack_upload_draft_query";
    let manage = "modpack_upload_draft_manage";
    let list = live.wire(query, json!({"action":"get","draft_id":id,"mods":"all"}), false);
    assert!(list.contains("test-mod") && !list.contains("side") && !list.contains("votes="), "{list}");
    for filter in ["server", "client", "both", "unknown", "review"] {
        let error = live.wire(query, json!({"action":"get","draft_id":id,"mods":filter}), true);
        assert!(error.contains("V2"), "{error}");
    }
    for args in [
        json!({"mod_sides":[{"mod":"test-mod","side":"client"}]}),
        json!({"mod_changes":[{"op":"edit","mod":"test-mod","side":"both"}]}),
    ] {
        let error = live.wire(manage, json!({"action":"edit","draft_id":id,"args":args}), true);
        assert!(error.contains("V2"), "{error}");
    }
    let updated = live.wire(manage, json!({"action":"edit","draft_id":id,
        "args":{"mod_changes":[{"op":"delete","mod":"test-mod"}]}}), false);
    assert!(updated.contains("0 mods for singleplayer and DM"), "{updated}");
    live.wire(manage, json!({"action":"edit","draft_id":id,"args":{"undo":true}}), false);
    let restored = live.wire(query, json!({"action":"get","draft_id":id,"mods":"all"}), false);
    assert_eq!(list, restored);
}

#[test]
fn failed_v2_read_keeps_its_error_through_analyze_and_refresh() {
    use crate::upload::{drafts::Phase, v2::State};
    let dir = temp();
    let (mut ctx, ui) = context_with_ui();
    let id = draft_edit_fixture(&mut ctx, &dir);
    let reason = "嵌套归档超过地图分析上限：mods/test.jar!/large.zip";
    ctx.drafts.with(&id, |draft| {
        draft.v2 = Some(State::new(rdi_modpack::Target::NewPack {
            name: "test".into(),
            visibility: rdi_modpack::Visibility::Listed,
        }));
        draft.pack = None;
        draft.phase = Phase::Failed(reason.into());
        Ok(())
    }).unwrap();
    local_account(&ui);
    let live = Live::with_context(ctx.clone());
    let deps = super::super::mod_search_tests::deps(&dir, &live.runtime);
    let api = ui.account.lock().unwrap().as_ref().unwrap().0.clone();
    *ui.install.lock().unwrap() = Some(Box::new(move || {
        let deps = deps.clone();
        bridge::InstallKit { api: api.clone(), deps: Box::new(move || deps) }
    }));
    for (tool, action) in [("modpack_upload_draft_query", "analyze"), ("modpack_upload_draft_manage", "refresh")] {
        let error = live.wire(tool, json!({"action":action,"draft_id":id}), true);
        assert!(error.contains(reason) && error.contains("action=create"), "{error}");
    }
    assert!(ctx.tasks.list().is_empty());
    ctx.drafts.peek(&id, |d| {
        assert_eq!(d.phase, Phase::Failed(reason.into()));
        Ok(())
    }).unwrap();
}

#[test]
fn only_valid_authorized_draft_edits_can_change_state() {
    for modern_client in [true, false] {
        let dir = temp();
        let (mut ctx, ui) = context_with_ui();
        let id = draft_edit_fixture(&mut ctx, &dir);
        let live = Live::with_context(ctx.clone());
        let manage = "modpack_upload_draft_manage";
        let query = "modpack_upload_draft_query";
        let edit = json!({"action":"edit","draft_id":id,"args":{"mod_sides":[{"mod":"test-mod","side":"client"}]}});
        let before = ctx.drafts.list();
        live.wire(manage, edit.clone(), true);
        live.wire(query, json!({"action":"list"}), true);
        local_account(&ui);
        for invalid in [
            json!({}),
            json!({"action":"bad"}),
            json!({"action":"help","topic":"bad"}),
            json!({"action":"edit","args":[],"draft_id":id}),
            json!({"action":"edit","draft_id":id,"args":{"draft_id":id}}),
            json!({"action":"edit","draft_id":id,"args":{"unknown":true}}),
            json!({"action":"edit","draft_id":id,"path":"x","args":edit["args"]}),
            json!({"action":"edit","draft_id":id,"args":{"mod_sides":[{"mod":"test-mod","side":"invalid"}]}}),
        ] {
            live.wire(manage, invalid, true);
        }
        live.wire(query, json!({"action":"analyze","draft_id":id,"refresh":true}), true);
        let report = live.wire(query, json!({"action":"analyze","draft_id":id}), false);
        let next: Value = serde_norway::from_str(report.split_once("next_action:\n").unwrap().1).unwrap();
        assert_eq!(next, json!({"tool":manage,"arguments":{"action":"refresh","draft_id":id}}));
        assert_eq!(ctx.drafts.list(), before);
        assert!(ctx.tasks.list().is_empty());
        let changed = rpc(&live, modern_client, "tools/call", json!({"name":manage,"arguments":edit}));
        assert_eq!(changed["result"]["isError"], false, "{changed}");
        let review = live.wire(query, json!({"action":"get","draft_id":id,"mods":"all"}), false);
        assert!(review.contains("test-mod") && review.contains("client"), "{review}");
        live.wire(manage, json!({"action":"edit","draft_id":id,"args":{"undo":true}}), false);
        live.wire(manage, json!({"action":"edit","draft_id":id,"args":{"undo":true}}), true);
    }
}

#[test]
#[ignore = "Set RDI_MCP_CLIENT to a local Node client integration script"]
fn local_sdk_interop() {
    let live = Live::start();
    let status = std::process::Command::new("node")
        .arg(std::env::var_os("RDI_MCP_CLIENT").unwrap())
        .arg(live.url())
        .status()
        .unwrap();
    assert!(status.success());
}

/// Token accounting uses only the actual content blocks returned to the caller.
#[test]
fn workflow_samples() {
    let dir = temp();
    let (mut ctx, ui) = context_with_ui();
    let id = draft_edit_fixture(&mut ctx, &dir);
    ctx.drafts
        .with(&id, |draft| {
            draft.analysis = Some(json!({"summary":{"scanned":1,"high":1},
            "issues":[{"severity":"high","mod":"test-mod","check":"dependency","detail":"Check dependencies"}],
            "files":[{"mod":"embedded.jar","embedded":true}]}));
            Ok(())
        })
        .unwrap();
    let server = FakeServer::new(vec![
        (
            "/modpack/search".into(),
            json!({"hasMore":false,"items":[{"id":PACK,"name":"甲包","mcVer":"V211","modloader":"neoforge","latestVersion":"1.0"}]}),
        ),
        (
            format!("/modpack/{PACK}/detail"),
            json!({"name":"甲包","mcVer":"V211","modloader":"neoforge","authorId":"66a000000000000000000001","versions":[{"name":"1.0","status":"OK","time":5}]}),
        ),
        ("/player/dm-ticket".into(), json!("local-test")),
        ("/hosts".into(), json!([])),
    ]);
    signed_in(&ui, &server);
    let live = Live::with_context(ctx.clone());
    let deps = super::super::mod_search_tests::deps(&dir, &live.runtime);
    let api = server.client();
    *ui.install.lock().unwrap() = Some(Box::new(move || {
        let deps = deps.clone();
        bridge::InstallKit {
            api: api.clone(),
            deps: Box::new(move || deps),
        }
    }));
    let mut samples = Vec::new();
    let mut invoke = |name: &str, args: Value, failed: bool| {
        let params = json!({"name":name,"arguments":args});
        let reply = rpc(&live, true, "tools/call", params.clone());
        assert_eq!(reply["result"]["isError"], failed, "{reply}");
        let text = reply["result"]["content"][0]["text"].as_str().unwrap().to_owned();
        samples.push(json!({"request":params,"text":text,"error":failed}));
        text
    };
    invoke("launcher_status_get", json!({}), false);
    let search = invoke(
        "modpack_query",
        json!({"action":"search","query":"甲包","minecraft":"1.21.1","loader":"NeoForge"}),
        false,
    );
    assert!(search.contains(PACK) && search.contains("1.0"), "{search}");
    let options = invoke(
        "host_query",
        json!({"action":"creation_options","modpack_id":PACK,"version":"1.0","host_type":"dm"}),
        false,
    );
    assert!(
        options.contains("LAN disabled") && options.contains("Unsynced chunks") && options.contains("host_query action=list"),
        "{options}"
    );

    let query = "modpack_upload_draft_query";
    let manage = "modpack_upload_draft_manage";
    invoke("launcher_status_get", json!({}), false);
    assert!(invoke(query, json!({"action":"list"}), false).contains(&id));
    invoke(query, json!({"action":"analyze","draft_id":id}), false);
    invoke(manage, json!({"action":"help","topic":"edit.form"}), false);
    invoke(manage, json!({"action":"edit","draft_id":id,"args":{"version":"2"}}), false);
    assert!(invoke(manage, json!({"action":"test","draft_id":id}), false).contains("result=review"));
    invoke(query, json!({"action":"diagnose","draft_id":id}), false);
    // Negative publication probe. The unready fixture must not start an upload.
    invoke("modpack_upload_draft_submit", json!({"draft_id":id}), true);
    assert!(ctx.tasks.list().is_empty());
    if std::env::var_os("RDI_MCP_SNAPSHOT").is_some() {
        std::fs::write(
            "target/mcp-workflows.json",
            json!({"short":&samples[..3],"draft":&samples[3..]}).to_string(),
        )
        .unwrap();
    }
    let hint = live.wire(
        manage,
        json!({"action":"edit","draft_id":id,"args":{"mod_sides":[{"mod":"embedded.jar","side":"client"}]}}),
        true,
    );
    assert!(hint.contains("C$$_") && hint.contains("client-overrides/mods/"), "{hint}");
}
