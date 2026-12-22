//! The `modpack_version_*` tools against a fake RDI server: what they ask of it, and the text the
//! agent reads.
use super::tests::{FakeServer, call, call_text, context_with_ui, runtime, signed_in};
use serde_json::{Value, json};

const PACK: &str = "66c000000000000000000002";
/// The test client's account (`FakeServer::client`).
const ME: &str = "66a000000000000000000001";
const OTHER: &str = "66a0000000000000000000ff";

fn cf(slug: &str, project: &str, side: &str) -> Value {
    json!({"platform": "cf", "projectId": project, "slug": slug, "fileId": format!("{project}0"), "hash": format!("h{project}"), "side": side, "downloadUrls": []})
}

fn detail(author: &str) -> Value {
    json!({
        "name": "甲包", "authorId": author, "modloader": "neoforge", "mcVer": "V211",
        "versions": [
            {"name": "1.0", "status": "OK", "time": 1, "uploaderId": OTHER, "mods": [
                cf("jei", "238222", "BOTH"),
                cf("tweaks", "111", "CLIENT"),
                {"platform": "mr", "projectId": "AbC", "slug": "tweaks", "fileId": "xyz", "hash": "h2", "side": "SERVER", "downloadUrls": []},
            ]},
            {"name": "0.9", "status": "BUILDING", "time": 0, "uploaderId": OTHER, "mods": [cf("jei", "238222", "BOTH")]},
        ]
    })
}

fn routes(author: &str, batch: Value) -> Vec<(String, Value)> {
    vec![
        (format!("/modpack/{PACK}/detail"), detail(author)),
        (format!("/modpack/{PACK}/version/1.0/mods/batch"), batch),
        (format!("/modpack/{PACK}/version/1.0"), Value::Null),
        (format!("/modpack/{PACK}/version/1.0/rebuild"), Value::Null),
    ]
}

fn args(extra: Value) -> Value {
    let mut value = json!({"modpack_id": PACK, "version": "1.0"});
    value.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
    value
}

/// The requests other than the detail reads.
fn changes(server: &FakeServer) -> Vec<String> {
    server.requests.lock().unwrap().iter().filter(|r| !r.contains("/detail")).cloned().collect()
}

#[test]
fn the_list_names_mods_by_slug_or_id_and_says_who_may_change_them() {
    let runtime = runtime();
    let (context, ui) = context_with_ui();
    let server = FakeServer::new(routes(ME, Value::Null));
    signed_in(&ui, &server);
    let (error, text) = call_text(&context, &runtime, "modpack_version_mod_list", args(json!({})));
    assert!(!error, "{text}");
    assert_eq!(
        text,
        format!(
            "Version 1.0 of 甲包 (modpack_id={PACK}): status OK, 3 mods; the player can change it.\n\
             Mods: both 1, client 1, server 1, unknown 0\n\
             3 mods:\n  \
             jei runs on both (cf project_id=238222, file_id=2382220).\n  \
             cf:111:1110 runs on client (cf project_id=111, file_id=1110).\n  \
             mr:AbC:xyz runs on server (mr project_id=AbC, file_id=xyz)."
        )
    );
    let (_, client) = call_text(&context, &runtime, "modpack_version_mod_list", args(json!({"side": "client"})));
    assert!(client.ends_with("\n1 mod with side client:\n  cf:111:1110 runs on client (cf project_id=111, file_id=1110)."), "{client}");
    let (_, none) = call_text(&context, &runtime, "modpack_version_mod_list", args(json!({"query": "create"})));
    assert!(none.ends_with("\nNo mods matching \"create\"."), "{none}");
    let (error, missing) = call(&context, &runtime, "modpack_version_mod_list", json!({"modpack_id": PACK, "version": "2.0"}));
    assert_eq!((error, missing), (true, json!("整合包甲包没有版本2.0")));
    let (error, bad) = call(&context, &runtime, "modpack_version_mod_list", json!({"modpack_id": "../x", "version": "1.0"}));
    assert!(error && bad.as_str().unwrap().starts_with("整合包编号无效"), "{bad}");
    assert!(changes(&server).is_empty(), "reading changes nothing");

    let viewer = FakeServer::new(routes(OTHER, Value::Null));
    signed_in(&ui, &viewer);
    let (_, text) = call_text(&context, &runtime, "modpack_version_mod_list", args(json!({})));
    assert!(text.contains("; the player can view it but not change it"), "{text}");
    let (error, refused) = call(&context, &runtime, "modpack_version_mod_edit", args(json!({"changes": [{"mod": "jei", "side": "client"}]})));
    assert!(error && refused.as_str().unwrap().starts_with("只有版本上传者"), "{refused}");
    assert!(changes(&viewer).is_empty());
}

#[test]
fn an_edit_sends_one_batch_with_the_changed_fields() {
    let runtime = runtime();
    let (context, ui) = context_with_ui();
    let server = FakeServer::new(routes(ME, Value::Null));
    signed_in(&ui, &server);
    let (error, text) = call_text(
        &context,
        &runtime,
        "modpack_version_mod_edit",
        args(json!({"changes": [{"mod": "jei", "side": "client"}, {"mod": "mr:AbC:xyz", "urls": ["https://a/x.jar"]}]})),
    );
    assert!(!error, "{text}");
    assert_eq!(text, format!("Changed 2 mods of version 1.0 of 甲包 (modpack_id={PACK}): jei, mr:AbC:xyz."));
    let sent = changes(&server);
    assert_eq!(sent.len(), 1, "{sent:?}");
    let (head, body) = sent[0].split_once(' ').map(|(m, rest)| (m, rest.split_once(' ').unwrap())).unwrap();
    assert_eq!((head, body.0), ("PUT", format!("/modpack/{PACK}/version/1.0/mods/batch").as_str()));
    let items: Value = serde_json::from_str(body.1).unwrap();
    assert_eq!(items[0]["projectId"], "238222");
    assert_eq!(items[0]["mod"]["side"], "CLIENT");
    assert_eq!(items[0]["mod"]["slug"], "jei", "fields left out stay");
    assert_eq!(items[1]["mod"]["downloadUrls"], json!(["https://a/x.jar"]));

    for (changes_arg, expected) in [
        (json!([{"mod": "tweaks", "side": "both"}]), "有多个Mod叫tweaks，请用id指定"),
        (json!([{"mod": "nope", "side": "both"}]), "找不到Mod：nope"),
        (json!([{"mod": "jei"}]), "jei没有要修改的内容"),
        (json!([{"mod": "jei", "side": "sideways"}]), "运行端必须是client、server或both：sideways"),
    ] {
        let (error, message) = call(&context, &runtime, "modpack_version_mod_edit", args(json!({"changes": changes_arg})));
        assert_eq!((error, message), (true, json!(expected)));
    }
    assert_eq!(changes(&server).len(), 1, "refused edits send nothing");
}

#[test]
fn a_version_being_built_cannot_change() {
    let runtime = runtime();
    let (context, ui) = context_with_ui();
    let server = FakeServer::new(routes(ME, Value::Null));
    signed_in(&ui, &server);
    let building = json!({"modpack_id": PACK, "version": "0.9", "changes": [{"mod": "jei", "side": "client"}]});
    let (error, message) = call(&context, &runtime, "modpack_version_mod_edit", building);
    assert!(error && message.as_str().unwrap().contains("正在重构"), "{message}");
    let (error, _) = call(&context, &runtime, "modpack_version_rebuild", json!({"modpack_id": PACK, "version": "0.9"}));
    assert!(error);
    let (_, text) = call_text(&context, &runtime, "modpack_version_mod_list", json!({"modpack_id": PACK, "version": "0.9"}));
    assert!(text.contains("status BUILDING, 1 mod; it is being built"), "{text}");
    assert!(changes(&server).is_empty());
}

#[test]
fn deleting_mods_passes_on_the_servers_refusal() {
    let runtime = runtime();
    let (context, ui) = context_with_ui();
    let refused = json!({"__error": "以下房间正在使用此整合包，无法删除：周末房间"});
    let server = FakeServer::new(routes(ME, refused));
    signed_in(&ui, &server);
    let (error, message) = call_text(&context, &runtime, "modpack_version_mod_delete", args(json!({"mods": ["jei", "cf:111:1110"]})));
    assert!(error);
    assert!(message.contains("以下房间正在使用此整合包，无法删除：周末房间"), "{message}");
    let sent = changes(&server);
    assert_eq!(sent.len(), 1);
    assert!(sent[0].starts_with(&format!("DELETE /modpack/{PACK}/version/1.0/mods/batch [")), "{sent:?}");
    let refs: Value = serde_json::from_str(sent[0].split_once(" [").map(|(_, rest)| format!("[{rest}")).unwrap().as_str()).unwrap();
    assert_eq!(refs, json!([{"projectId": "238222", "fileId": "2382220"}, {"projectId": "111", "fileId": "1110"}]));

    let free = FakeServer::new(routes(ME, Value::Null));
    signed_in(&ui, &free);
    let (error, text) = call_text(&context, &runtime, "modpack_version_mod_delete", args(json!({"mods": ["jei"]})));
    assert!(!error, "{text}");
    assert_eq!(text, format!("Deleted 1 mod from version 1.0 of 甲包 (modpack_id={PACK}): jei."));
    let (error, message) = call(&context, &runtime, "modpack_version_mod_delete", args(json!({"mods": ["jei", "jei"]})));
    assert_eq!((error, message), (true, json!("Mod重复：jei")));
}

#[test]
fn deleting_and_rebuilding_a_version_ask_the_server() {
    let runtime = runtime();
    let (context, ui) = context_with_ui();
    let server = FakeServer::new(routes(ME, Value::Null));
    signed_in(&ui, &server);
    let (error, text) = call_text(&context, &runtime, "modpack_version_rebuild", args(json!({})));
    assert!(!error && text.starts_with(&format!("Rebuilding version 1.0 of 甲包 (modpack_id={PACK}); ")), "{text}");
    let (error, text) = call_text(&context, &runtime, "modpack_version_delete", args(json!({})));
    assert!(!error, "{text}");
    assert_eq!(text, format!("Deleted version 1.0 of 甲包 (modpack_id={PACK})."));
    assert_eq!(changes(&server), vec![format!("POST /modpack/{PACK}/version/1.0/rebuild"), format!("DELETE /modpack/{PACK}/version/1.0")]);
}

#[test]
fn adding_needs_jar_files_given_by_full_path() {
    let runtime = runtime();
    let (context, ui) = context_with_ui();
    let server = FakeServer::new(routes(ME, Value::Null));
    signed_in(&ui, &server);
    let dir = crate::test_dir::TestDir::new("rdi-version-mod-add");
    let text_file = dir.join("readme.txt");
    std::fs::write(&text_file, "x").unwrap();
    let missing = dir.join("gone.jar");
    for (jars, expected) in [
        (json!(["mods/a.jar"]), "请提供jar文件的完整路径：mods/a.jar"),
        (json!([text_file.display().to_string()]), &*format!("不是jar文件：{}", text_file.display())),
        (json!([missing.display().to_string()]), &*format!("找不到文件：{}", missing.display())),
        (json!([]), "参数jar_paths不能为空"),
    ] {
        let (error, message) = call(&context, &runtime, "modpack_version_mod_add", args(json!({"jar_paths": jars})));
        assert_eq!((error, message), (true, json!(expected)));
    }
    assert!(context.tasks.list().is_empty(), "no task starts");
    assert!(server.requests.lock().unwrap().is_empty(), "the paths are checked before the server is asked");
}

#[test]
fn public_info_edits_use_author_permissions_and_preserve_missing_fields() {
    for author in [ME, OTHER] {
        let runtime = runtime();
        let (context, ui) = context_with_ui();
        let mut data = detail(author);
        data["info"] = json!("保留原简介");
        let server = FakeServer::new(vec![(format!("/modpack/{PACK}/detail"), data), (format!("/modpack/{PACK}/options"), Value::Null)]);
        signed_in(&ui, &server);
        let (error, result) = call(&context, &runtime, "modpack_edit", json!({"modpack_id":PACK,"name":"修改后的整合包"}));
        assert_eq!(error, author != ME, "{result}");
        assert_eq!(changes(&server).len(), usize::from(author == ME));
        if author == ME {
            assert_eq!(result["updated"]["info"], "保留原简介");
        }
    }
}
