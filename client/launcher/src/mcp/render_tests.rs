//! The text the agent reads for each tool (`render`), from structured results shaped as the
//! tools build them.
use super::render::{ModFilter, render};
use serde_json::{Value, json};

fn text(tool: &str, value: Value) -> String {
    render(tool, &json!({}), &value)
}

#[test]
fn status_lists_games_and_tasks_or_says_there_are_none() {
    let status = json!({"launcher_version": "6.8.0", "signed_in": true, "player": "Steve",
        "games": [{"session": "s3", "title": "周末房间", "state": "running", "game_tools": "available"}],
        "active_tasks": [{"id": "t42", "title": "服务端测试", "status": "running", "message": "正在启动服务器", "progress_percent": 60, "error": null}]});
    assert_eq!(
        text("launcher_status_get", status),
        "Signed in as Steve. Launcher 6.8.0.\nGames:\n  session=s3 \"周末房间\" running, game tools available\nActive tasks:\n  task_id=t42 \"Server test\" running 60%: Starting the server"
    );
    let idle = json!({"launcher_version": "6.8.0", "signed_in": false, "player": null, "games": [], "active_tasks": []});
    assert_eq!(
        text("launcher_status_get", idle),
        "Not signed in. mod_catalog_query action=search, mod_catalog_query action=get and mod_catalog_query action=resolve_dependencies work without a draft. Ask for sign-in only when required. Launcher 6.8.0. No running games or active tasks."
    );
}

#[test]
fn hosts_and_modpacks_are_rows_under_a_header() {
    let hosts = json!({"hosts": [
        {"host_id": "66a1b2c3d4e5f6a7b8c9d0e1", "name": "周末房间", "modpack": "甲包", "modpack_version": "1.0", "status": "playable", "can_play": true, "online_players": 2},
        {"host_id": "66a1b2c3d4e5f6a7b8c9d0e2", "name": "生存服", "modpack": "乙包", "modpack_version": "2.3", "status": "stopped", "can_play": false, "online_players": 0}]});
    let table = text("host_list", hosts);
    assert!(table.contains("host_id | name | status | can_play | modpack | modpack_version | online_players"), "{table}");
    assert!(table.contains("66a1b2c3d4e5f6a7b8c9d0e1 | 周末房间 | playable | true | 甲包 | 1.0 | 2"));
    assert!(table.contains("66a1b2c3d4e5f6a7b8c9d0e2 | 生存服 | stopped | false | 乙包 | 2.3 | 0"));
    assert_eq!(text("host_list", json!({"hosts": []})), "No hosts.");
    let packs = json!({"modpacks": [{"id": "p1", "name": "甲包", "version": "1.0", "kind": "rdi"}], "error": "网络错误"});
    assert_eq!(
        text("modpack_installed_list", packs),
        "1 modpack on this computer:\n  Modpack p1 is 甲包 1.0, from rdi.\nSome modpacks could not be read: Network error"
    );
}

#[test]
fn host_details_round_trip_as_yaml() {
    let host = json!({"host_id": "h1", "name": "周末房间", "modpack": {"id": "p1", "name": "甲包", "version": "1.0"},
        "modpack_on_this_computer": {"state": "installing", "task_id": "t7"}, "extra_mods": 0, "disabled_mods": 0, "supported": true});
    let yaml = text("host_get", host.clone());
    assert_eq!(serde_norway::from_str::<Value>(&yaml).unwrap(), host);
    assert!(yaml.contains("task_id: t7"));
}

#[test]
fn entering_and_installing_say_what_to_do_next() {
    let started = text("host_play", json!({"result": "started", "session": "s3"}));
    assert!(started.starts_with("The game is starting, session=s3;") && started.contains("\nNext: "), "{started}");
    let need = text("host_play", json!({"result": "need_install", "modpack": "甲包", "modpack_version": "1.0", "size": "1.2GB"}));
    assert!(need.starts_with("The modpack 甲包 1.0 is not on this computer (1.2GB)."), "{need}");
    let unknown_size = text("host_play", json!({"result": "need_install", "modpack": "甲包", "modpack_version": "1.0", "size": null}));
    assert!(unknown_size.starts_with("The modpack 甲包 1.0 is not on this computer."), "{unknown_size}");
    assert!(text("host_play", json!({"result": "duplicate"})).contains("allow_duplicate=true"));
    assert_eq!(text("host_modpack_install", json!({"result": "installed"})), "The modpack is installed.\nNext: call host_play.");
    assert_eq!(
        text("host_modpack_install", json!({"result": "started", "task_id": "t8", "modpack": "甲包", "modpack_version": "1.0"})),
        "Installing the modpack 甲包 1.0, task_id=t8.\nNext: follow it with task_get, then call host_play."
    );
}

#[test]
fn a_task_shows_its_steps_and_a_failure_its_error() {
    let task = json!({"id": "t42", "title": "服务端测试", "status": "running", "message": "正在启动服务器", "progress_percent": 60,
        "steps": [{"title": "安装测试服", "status": "done", "detail": null}, {"title": "启动服务器", "status": "running", "detail": "已加载120/200个Mod"}]});
    assert_eq!(
        text("task_get", task),
        "task_id=t42 \"Server test\" running 60%: Starting the server\n  done Install the test server\n  running Start the server: Loaded 120/200 mods"
    );
    let failed = json!({"id": "t9", "title": "下载Mod", "status": "failed", "message": "下载中", "progress_percent": 30, "error": "网络错误", "steps": []});
    assert_eq!(text("task_get", failed), "task_id=t9 \"Download mods\" failed: Network error");
    assert_eq!(text("task_list", json!({"tasks": []})), "No tasks.");
    assert_eq!(text("task_cancel", json!({"result": "cancelling", "task_id": "t42"})), "Cancelling task t42.");
}

#[test]
fn games_logs_and_in_game_tools() {
    let log = json!({"session": "s3", "title": "周末房间", "state": "running", "total_lines": 1532, "lines": ["[12:00:01] a", "[12:00:02] b"]});
    assert_eq!(text("game_log_get", log), "Game session=s3 \"周末房间\" running, 1532 log lines; the last 2:\n[12:00:01] a\n[12:00:02] b");
    assert_eq!(text("game_stop", json!({"result": "stopped", "session": "s3", "force": true})), "Force-stopped game s3.");
    assert!(text("game_restart", json!({"result": "restarted", "session": "s4", "previous_session": "s3"})).contains("use session=s4"));
    let tools = json!({"session": "s3", "title": "周末房间", "tools": [
        {"name": "command", "description": "Run a command", "inputSchema": {"type": "object", "properties": {"command": {"type": "string"}}, "required": ["command"]}}]});
    assert_eq!(
        text("game_tool_list", tools),
        "1 tool in game session=s3 \"周末房间\":\n- command: Run a command\n  Required argument command. type is string\nNext: call one with game_tool_call, tool = its name, arguments as given."
    );
}

/// A jar path on this platform.
fn jar(folder: &str, name: &str) -> String {
    std::path::Path::new(folder).join(format!("{name}.sha1")).display().to_string()
}

fn draft() -> Value {
    json!({
        "draft_id": "d9", "status": "ready",
        "pack": {"format": "curseforge", "name": "甲包", "version": "1.0", "minecraft": "1.21.1", "loader": "neoforge", "path": "C:\\Downloads\\甲包.zip"},
        "upload_as": "new_modpack",
        "form": {"name": "甲包", "version": "1.0", "categories": ["tech", "magic"], "info": "", "icon_url": "https://x/icon.png", "source_url": ""},
        "problems": ["简介需要10到100个字"], "preflight": "not_run", "notice": null,
        "tests": {"join": {"status": "failed", "pass_seconds": null, "error": "启动客户端阶段失败：测试客户端崩溃", "task_id": "t52", "stage": "client_start", "files": ["C:\\t\\logs\\latest.log"], "last_lines": ["boom"]},
                  "server": {"status": "passed", "pass_seconds": "4.2", "error": null, "task_id": "t53", "stage": null, "files": [], "last_lines": []}},
        "mods": [
            {"id": "curseforge:1:11:aa", "slug": "jei", "platform": "curseforge", "side": "both", "side_locked": false, "mod_id": "jei", "mod_version": "19.0", "jar": jar("cache", "aa"), "file_in_pack": null, "client_only_override": false},
            {"id": "curseforge:2:22:bb", "slug": "tweaks", "platform": "curseforge", "side": "unknown", "side_locked": true, "mod_id": null, "mod_version": null, "jar": null, "file_in_pack": "tweaks-1.2.jar", "client_only_override": false},
            {"id": "modrinth:3:33:cc", "slug": "tweaks", "platform": "modrinth", "side": "client", "side_locked": false, "mod_id": "tw", "mod_version": "2", "jar": jar("other", "cc"), "file_in_pack": null, "client_only_override": true}],
        "jars_missing": 1, "warnings": ["有1个Mod无法从平台下载"], "extras": 12, "server_pack": null
    })
}

#[test]
fn the_draft_shows_a_summary_and_mod_rows_only_on_request() {
    let summary = text("modpack_upload_draft_get", draft());
    assert_eq!(
        summary,
        "draft_id=d9 ready\n\
         Upload as: a new modpack (V1)\nFor categories, intro and icon requirements use modpack_upload_draft_manage action=help topic=edit.form.\n\
         Pack: curseforge export 甲包 1.0, Minecraft 1.21.1 neoforge, at C:\\Downloads\\甲包.zip\n\
         Form: name 甲包; version 1.0; categories tech, magic; info (empty); icon https://x/icon.png; source (empty)\n\
         Form problems:\n  - 简介需要10到100个字\n\
         Server check: not_run\n\
         Mods: 3; both 1, client 1, server 0, unknown 1; 1 jar missing; 1 side locked by the mod files\n\
         Resource and shader packs: 12; server pack: none\n\
         Warnings:\n  - 有1个Mod无法从平台下载\n\
         Tests:\n  join test failed task_id=t52 at stage client_start: Client startup failed. The test client crashed.\n    log: C:\\t\\logs\\latest.log\n  server test passed task_id=t53 (4.2 s)\n\
         Last 1 line of the join test:\nboom\n\
         Mod rows: mods=all|client|server|both|unknown|missing_jar|review"
    );
    let all = render("modpack_upload_draft_get", &json!({"mods": "all"}), &draft());
    let rows = all.split_once("\n3 mods").map(|(_, rows)| rows).expect("mod rows");
    assert!(rows.contains("id | slug | side | mod_id | version | jar | evidence"));
    assert!(rows.contains("curseforge:1:11:aa | jei | both | jei | 19.0"));
    assert!(rows.contains("curseforge:2:22:bb | tweaks | unknown | - | - | not downloaded | side_locked in_pack=tweaks-1.2.jar"));
    assert!(rows.contains("modrinth:3:33:cc | tweaks | client | tw | 2"));
    assert!(rows.contains("client_only_override"));
    for path in [jar("cache", "aa"), jar("other", "cc")] {
        assert!(rows.contains(&path.replace('\\', "\\\\")), "{rows}");
    }
    assert!(!all.contains("Mod rows: mods="));
    let unknown = render("modpack_upload_draft_get", &json!({"mods": "unknown"}), &draft());
    assert!(unknown.contains("1 mod with side unknown") && unknown.contains("curseforge:2:22:bb | tweaks")
        && !unknown.contains("modrinth:3:33:cc"), "{unknown}");
    let server = render("modpack_upload_draft_get", &json!({"mods": "server"}), &draft());
    assert!(server.ends_with("\nNo mods with side server."), "{server}");
}

#[test]
fn jars_in_one_folder_name_the_folder_once() {
    let mut draft = draft();
    draft["mods"].as_array_mut().unwrap().remove(2);
    let rows = render("modpack_upload_draft_get", &json!({"mods": "both"}), &draft);
    assert!(rows.contains("1 mod with side both; the jars are in cache:"), "{rows}");
    assert!(rows.ends_with("jei | 19.0 | aa.sha1 | -"), "{rows}");
}

#[test]
fn a_draft_still_reading_has_no_mod_lines() {
    let mut reading = draft();
    reading["status"] = json!({"reading": {"task_id": "t50", "what": "modpack"}});
    for key in ["mods", "jars_missing", "warnings", "extras", "server_pack"] {
        reading.as_object_mut().unwrap().remove(key);
    }
    reading["reading_task_id"] = json!("t50");
    let checked = text("modpack_upload_draft_create", reading.clone());
    assert!(checked.starts_with("created draft_id=d9 reading the modpack (task_id=t50) (not uploaded)"), "{checked}");
    assert!(checked.contains("\nSteps: ") && checked.ends_with("\nNext: task_get id=t50, then modpack_upload_draft_query action=get."), "{checked}");
    let preflight = checked.find("modpack_upload_draft_query action=analyze").unwrap();
    assert!(preflight < checked.find("modpack_upload_draft_manage action=test").unwrap());
    assert!(checked.contains("loading_configs candidates and related mods"), "{checked}");
    assert!(checked.contains("player approves the target, version, form and mod sides"), "{checked}");
    assert!(!checked.contains("Mods:"));
    let rows = render("modpack_upload_draft_get", &json!({"mods": "all"}), &reading);
    assert!(rows.ends_with("\nThe mod rows come once the pack is read."), "{rows}");
    assert!(!text("modpack_upload_draft_get", reading).contains("Steps: "), "the flow is told once");
}

#[test]
fn an_edit_reports_changed_sides_and_tests_that_no_longer_count() {
    let mut edited = draft();
    edited["sides_changed"] = json!(2);
    let out = text("modpack_upload_draft_edit", edited);
    assert!(out.starts_with("updated draft_id=d9 sides_changed=2\nUpload as: a new modpack (V1)\nFor categories, intro and icon requirements use modpack_upload_draft_manage action=help topic=edit.form.\nForm:"), "{out}");
    assert!(out.contains("\nThe test results below are from before the side change; a passed test no longer counts.\nTests:"), "{out}");
    assert!(out.contains("log: C:") && !out.contains("boom") && !out.contains("Last 1 line"), "the console was already read: {out}");
    assert!(!out.contains(" | jei |"), "no mod rows");
    let unchanged = text("modpack_upload_draft_edit", draft());
    assert!(unchanged.starts_with("updated draft_id=d9\n") && !unchanged.contains("no longer counts"), "{unchanged}");
}

#[test]
fn a_form_edit_shows_the_actual_target_version_and_upload_check() {
    let mut value = draft();
    value["upload_as"] = json!({"new_version_of":{"name":"广场包","id":"p42"}});
    value["form"]["name"] = json!("广场包");
    value["form"]["version"] = json!("2.1_beta");
    value["problems"] = json!([]);
    value["preflight"] = json!("passed");
    value["tests"]["join"] = json!({"status":"passed","pass_seconds":"30"});
    let out = text("modpack_upload_draft_edit", value);
    assert!(out.contains("\nUpload as: a new version of 广场包 (modpack_id=p42)"), "{out}");
    assert!(out.contains("\nForm: name 广场包; version 2.1_beta; categories tech, magic;"), "{out}");
    assert!(out.contains("\nForm problems: none\nServer check: passed"), "{out}");
    assert!(out.contains("\nTests:\n  join test passed (30 s)"), "{out}");
    assert!(!out.contains("rerun the join test") && !out.contains("no longer counts"), "{out}");
}

#[test]
fn client_mods_with_content_are_named_before_and_after_join() {
    let mut value = draft();
    value["mods"][0]["client_with_content"] = json!(true);
    assert!(text("modpack_upload_draft_get", value.clone()).contains("Marked client"));
    value["tests"]["join"] = json!({"status": "passed", "pass_seconds": "170.9"});
    let out = text("modpack_upload_draft_get", value);
    assert!(out.contains("\nMarked client, but with block drops or recipes in the jar") && out.contains("cannot tell): jei. Look"), "{out}");
}

#[test]
fn v2_upload_reports_only_singleplayer_and_revision_checks() {
    let started = text("modpack_upload_draft_test", json!({"task_id":"t1","target":"singleplayer"}));
    assert!(started.contains("automatically") && started.contains("10 responsive seconds"));
    assert!(started.contains("event_id as after_event") && started.contains("every second"));
    let test = json!({"target":"singleplayer","status":"failed","error":"missing map","last_lines":["game log"]});
    let view = text("modpack_upload_draft_get", json!({"source":"v2","status":"ready","draft_id":"d1","v2":{},"tests":{"singleplayer":test}}));
    assert!(view.contains("missing map") && view.contains("action=diagnose"));
    assert!(!view.contains("game log") && !view.contains("join test"));
    let diagnostic = text("modpack_upload_test_diagnose", test);
    assert!(diagnostic.contains("game log") && diagnostic.contains("missing map"));
    for result in ["started", "already_running"] {
        let reply = text("modpack_upload_draft_submit", json!({"result":result,"task_id":"t2","source":"v2"}));
        assert!(reply.contains("action=version_list") && reply.contains("local_status"));
        assert!(!reply.contains("version_mod_list"));
    }
}

#[test]
fn upload_actions_are_one_sentence_and_a_next_step() {
    let join = text("modpack_upload_draft_test", json!({"result": "started", "task_id": "t52", "target": "join"}));
    assert!(join.starts_with("started task_id=t52 target=join") && join.contains("Keep the game open"), "{join}");
    assert!(join.contains("task_get id=t52"), "{join}");
    assert!(!join.contains("diagnostics=exceptions"), "{join}");
    let recording = text("modpack_upload_draft_test", json!({"result":"started","task_id":"t52","target":"join","record_exceptions":true}));
    assert!(recording.contains("JFR enabled"), "{recording}");
    assert!(recording.contains("modpack_upload_draft_query action=diagnose target=client before editing"), "{recording}");
    assert!(text("modpack_upload_draft_test", json!({"result": "started", "task_id": "t53", "target": "server"})).starts_with("started task_id=t53 target=server"));
    let submit = text("modpack_upload_draft_submit", json!({"result": "started", "task_id": "t54"}));
    assert!(submit.starts_with("started task_id=t54"), "{submit}");
    assert!(submit.contains("task_get id=t54. Verify publication and local installation separately"), "{submit}");
    assert_eq!(text("modpack_upload_draft_submit", json!({"result": "already_running", "task_id": "t54"})), "already_running task_id=t54\nNext: task_get id=t54. Verify publication and local installation separately. Use modpack_query action=version_mod_list and action=installed_list.");
    assert_eq!(text("modpack_upload_draft_discard", json!({"result": "discarded"})), "discarded");
    let mine = json!({"modpacks": [{"id": "p1", "name": "甲包", "versions": ["1.2", "1.1"], "categories": ["tech"]}]});
    assert_eq!(text("modpack_uploadable_list", mine), "1 modpack can take a new version:\n  modpack_id=p1 甲包; categories tech; versions 1.2, 1.1 (newest first)");
}

#[test]
fn mod_filters_parse_their_names_only() {
    for name in ModFilter::NAMES {
        assert!(ModFilter::parse(name).is_some(), "{name}");
    }
    assert_eq!(ModFilter::parse("clients"), None);
}

#[test]
fn registered_tools_have_non_json_responses() {
    for &(_, op) in super::dispatch::TOOLS.iter().flat_map(|t| t.actions) {
        let name = op.key();
        if name == "game_tool_call" { continue; }
        // An empty mapping serializes to "{}" in both YAML and JSON.
        let sample = match name {
            "host_creation_options_get" | "host_get" => json!({"type":"dm"}),
            _ => json!({}),
        };
        let response = super::tools::response(op, &json!({}), &sample);
        assert!(response.get("structuredContent").is_none());
        let text = response["content"][0]["text"].as_str().unwrap();
        assert!(!text.contains("No result description") && !text.starts_with(['[', '{']), "{name}: {text}");
    }
    let output = text("modpack_upload_draft_exec", json!({"exit_code":1,"stdout":"{\"n\":1}\n","stderr":"oops","truncated":true}));
    assert!(output.starts_with("The command failed with exit code 1.") && output.contains("truncated") && output.contains("{\"n\":1}\n") && output.ends_with("oops"));
}

#[test]
fn a_transfer_reports_rates_and_the_next_cursor() {
    let line = text("task_get", json!({"id":"t1","title":"上传整合包","status":"running","message":"old speed","event_id":7,
        "transfer":{"completed":1024,"total":4096,"average":512,"speed":1024,"eta":3,"idle":2,"retries":1}}));
    for part in ["1.0KB of 4.0KB", "1.0KB/s", "512B/s", "3s remaining", "after_event=7"] {
        assert!(line.contains(part), "{line}");
    }
    assert!(!line.contains("old speed"));
}

/// Pretty JSON before, text after: the summary of a 200-mod draft is far smaller.
#[test]
fn the_text_is_smaller_than_the_json_was() {
    let mut big = draft();
    let one = big["mods"][0].clone();
    big["mods"] = json!((0..200).map(|i| { let mut m = one.clone(); m["slug"] = json!(format!("mod-{i}")); m }).collect::<Vec<_>>());
    let json = serde_json::to_string_pretty(&big).unwrap();
    let summary = text("modpack_upload_draft_get", big.clone());
    let rows = render("modpack_upload_draft_get", &json!({"mods": "all"}), &big);
    assert!(summary.len() * 10 < json.len(), "summary {} vs json {}", summary.len(), json.len());
    assert!(rows.len() * 2 < json.len(), "rows {} vs json {}", rows.len(), json.len());
}

#[test]
fn side_review_shows_unresolved_votes_and_keeps_other_mods_out() {
    let mut value = draft();
    value["mods"][0]["side_evidence"] = json!({"source":"initial", "review":true, "conflict":true,
        "file":{"client":2,"server":0,"both":1}});
    value["mods"][1]["side_evidence"] = json!({"source":"local", "review":false});
    value["mods"][2]["side_evidence"] = json!({"source":"master", "review":false});
    let text = render("modpack_upload_draft_get", &json!({"mods":"review"}), &value);
    assert!(text.contains("local 1, Master 1. Review 1 including 1 conflicts."), "{text}");
    assert!(text.contains("source=initial review conflict file=2/0/1"));
    assert!(!text.contains(" | tweaks |") && !text.contains("source=local"));
}

#[test]
fn table_cells_are_single_line_and_keep_identifiers_and_download_evidence() {
    let v = json!({"status":"ok","files":[{"platform":"mr","project_id":"Test","id":"001",
        "filename":"hello | x\nnext_cursor=fake.jar","version":"1.0","digests":[{"algorithm":"sha1","value":"abcd"}],
        "url":"https://example.org/a.jar"}]});
    let out = text("mod_search", v);
    assert_eq!(out.lines().count(), 3, "{out}");
    let row = out.lines().last().unwrap();
    assert_eq!(row.split(" | ").count(), 7, "{row}");
    assert!(row.contains("001") && row.contains("abcd") && row.contains("https://example.org/a.jar"));
    assert!(row.contains("\\u007c") && row.contains("\\nnext_cursor"));
}

#[test]
fn dependency_evidence_survives_nested_yaml_and_more_than_six_rows() {
    let rows = (0..9).map(|i| json!({"project_id":i.to_string(),"code":"alpha_only",
        "candidates":[{"file_id":"001","version":"1.0","channel":"alpha"}]})).collect::<Vec<_>>();
    let v = json!({"status":"partial","unresolved":rows,
        "conflicts":[{"code":"file_requirement_conflict","requirements":[{"file_id":"001","required_by":["mr:A"]}]}]});
    let out = text("mod_dependency_resolve", v.clone());
    assert!(!out.contains("structuredContent"));
    assert!(out.contains("mr:A") && out.contains("requirements:"));
    let body = out.split_once("unresolved=9\n").unwrap().1.split_once("\nwarnings=").unwrap().0;
    assert_eq!(serde_norway::from_str::<Value>(body).unwrap(), v["unresolved"]);
}

#[test]
fn inspection_preserves_raw_file_text_and_retry_hints() {
    let raw = "  {\n  \"x\":1\n}\n\n";
    let out = text("mod_file_inspect", json!({"status":"ok","view":"read","results":[{"text":raw,"offset":0,"path":"x"}]}));
    assert!(out.ends_with(raw), "{out}");
    let out = text("bytecode_inspect", json!({"status":"error","error":{"code":"rate_limited","retry_after_ms":3000}}));
    assert!(out.contains("rate_limited") && out.contains("retry_after_ms: 3000"), "{out}");
}

#[test]
fn nested_feedback_retains_callable_arguments_and_failure_during_transfer() {
    let action = json!({"kind":"diagnose","tool":"modpack_upload_draft_query",
        "arguments":{"action":"diagnose","draft_id":"003","target":"join_server","thread_dump":true},"instruction":"Inspect the logs."});
    let out = text("task_get", json!({"id":"t1","title":"upload","status":"failed","error":"network failure",
        "transfer":{"completed":5,"total":10},"event_id":123,"next_action":action}));
    assert!(out.contains("network failure") && out.contains("event_id=123"), "{out}");
    let yaml = out.split_once("\nnext_action:\n").unwrap().1;
    assert_eq!(serde_norway::from_str::<Value>(yaml).unwrap(), action);
}
