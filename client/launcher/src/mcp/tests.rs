//! Launcher MCP tests: HTTP checks, protocol, settings and tools against fakes. Nothing here
//! contacts external hosts.
use super::*;
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Removed when dropped, also after a failed assertion.
fn temp() -> crate::test_dir::TestDir {
    crate::test_dir::TestDir::new("rdi-mcp-test")
}

type Make<T> = Arc<Mutex<Option<Box<dyn Fn() -> T + Send>>>>;

/// Answers bridge requests the way `App::tick` would, from a plain thread.
pub(crate) struct FakeUi {
    pub account: Arc<Mutex<Option<(crate::api::Client, String)>>>,
    pub room: Make<bridge::RoomKit>,
    pub install: Make<bridge::InstallKit>,
}

pub(crate) fn context_with_ui() -> (tools::Context, FakeUi) {
    let (bridge, requests) = bridge::Bridge::new();
    let ui = FakeUi { account: Default::default(), room: Default::default(), install: Default::default() };
    let (account, room, install) = (ui.account.clone(), ui.room.clone(), ui.install.clone());
    std::thread::spawn(move || {
        for request in requests {
            match request {
                bridge::Request::HostsChanged => {}
                bridge::Request::Account(reply) => {
                    let value = account.lock().unwrap().clone().map(|(api, name)| bridge::Account { api, name });
                    let _ = reply.send(value);
                }
                bridge::Request::Room(reply) => {
                    let _ = reply.send(room.lock().unwrap().as_ref().map(|make| make()));
                }
                bridge::Request::Install(reply) => {
                    let _ = reply.send(install.lock().unwrap().as_ref().map(|make| make()));
                }
            }
        }
    });
    let context = tools::Context {
        sessions: crate::play::Sessions::default(),
        tasks: crate::tasks::Manager::default(),
        bridge,
        search: crate::catalog::search::Handle::new(|| anyhow::bail!("no test transport")),
        inspect: Default::default(),
        pixel: Default::default(),
        launcher_version: "9.9.9".into(),
        // Never created here; a test that installs something points it at its own folder.
        versions: std::env::temp_dir().join(format!("rdi-mcp-missing-{}", uuid::Uuid::now_v7())).join("versions"),
        java: || crate::java_runtime::State::Searching,
        game: game::Forwarder::new(),
        // Never created here either; draft tests point it at their own folder.
        drafts: crate::upload::drafts::Drafts::new(std::env::temp_dir().join(format!("rdi-mcp-drafts-{}", uuid::Uuid::now_v7()))),
        agent: Default::default(),
    };
    (context, ui)
}

pub(crate) fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap()
}

pub(super) struct Live {
    runtime: tokio::runtime::Runtime,
    controller: Controller,
    port: u16,
    http: reqwest::Client,
    pub(super) timeout: Duration,
    /// Last, so the folder goes after the server that saved into it.
    _dir: crate::test_dir::TestDir,
}

/// Check the internal business result and the exact text produced from that same
/// invocation. Never replay a command, cancellation or diagnostic to inspect it.
#[derive(Debug)]
pub(crate) struct Checked {
    pub data: Value,
    pub text: String,
    pub is_error: bool,
}

pub(crate) async fn checked(context: &tools::Context, name: &str, args: Value) -> Checked {
    let data = tools::run(context, name, &args).await.unwrap().unwrap();
    let result = tools::response(name, &args, &data);
    assert!(result.get("structuredContent").is_none());
    let text = result["content"][0]["text"].as_str().unwrap().to_owned();
    assert!(!text.contains("No result description") && !text.is_empty(), "{name}: {text}");
    let is_error = result["isError"].as_bool().unwrap();
    Checked { data, text, is_error }
}

impl Live {
    pub(super) fn check(&self, name: &str, args: Value) -> Checked {
        self.runtime.block_on(checked(&self.controller.context, name, args))
    }

    pub(super) fn wire(&self, name: &str, args: Value, error: bool) -> String {
        let response = self.rpc(json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":name,"arguments":args}}));
        let result = &response["result"];
        assert_eq!(result["isError"], error, "{response}");
        assert!(result.get("structuredContent").is_none(), "{response}");
        result["content"][0]["text"].as_str().unwrap().to_owned()
    }

    fn start() -> Self {
        let (context, _) = context_with_ui();
        Self::with_context(context)
    }

    pub(super) fn with_context(context: tools::Context) -> Self {
        let runtime = runtime();
        let dir = temp();
        let mut controller = Controller::new(dir.join(SETTINGS_FILE), runtime.handle().clone(), context);
        let started = controller.start().unwrap();
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        Live { runtime, controller, port: started.port, http, timeout: Duration::from_secs(5), _dir: dir }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}/mcp", self.port)
    }

    /// Sends a request with the right headers, except that `changes` replace or, when empty,
    /// remove them (`RequestBuilder::header` would add a second value instead).
    fn send(&self, body: Vec<u8>, changes: &[(&str, &str)]) -> (u16, String) {
        let mut headers = vec![("content-type".to_owned(), "application/json".to_owned())];
        for (name, value) in changes {
            headers.retain(|(n, _)| n != &name.to_ascii_lowercase());
            if !value.is_empty() {
                headers.push((name.to_ascii_lowercase(), (*value).to_owned()));
            }
        }
        self.runtime.block_on(async {
            let mut request = self.http.post(self.url()).body(body).timeout(self.timeout);
            for (name, value) in headers {
                request = request.header(name, value);
            }
            let response = request.send().await.unwrap();
            let status = response.status().as_u16();
            (status, response.text().await.unwrap())
        })
    }

    /// A POST with the right headers plus `tail` (the last headers and the blank line), then
    /// `body`; returns the status line's code.
    fn raw(&self, tail: &str, body: &[u8]) -> u16 {
        use std::io::{Read, Write};
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let head = format!(
            "POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/json\r\n{tail}",
            self.port
        );
        stream.write_all(head.as_bytes()).unwrap();
        // The server may close while the body is still being sent; the answer is already there.
        let _ = stream.write_all(body);
        let mut answer = Vec::new();
        let mut buffer = [0u8; 1024];
        while !answer.windows(2).any(|w| w == b"\r\n") {
            match stream.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(n) => answer.extend_from_slice(&buffer[..n]),
            }
        }
        let line = String::from_utf8_lossy(&answer).lines().next().unwrap_or_default().to_owned();
        line.split(' ').nth(1).and_then(|code| code.parse().ok()).unwrap_or(0)
    }

    pub(super) fn rpc(&self, body: Value) -> Value {
        let (status, text) = self.send(serde_json::to_vec(&body).unwrap(), &[]);
        assert_eq!(status, 200, "{text}");
        serde_json::from_str(&text).unwrap()
    }
}

#[test]
fn no_auth_required_but_origin_host_type_and_size_are_checked() {
    let live = Live::start();
    let ping = serde_json::to_vec(&json!({"jsonrpc":"2.0","id":1,"method":"ping"})).unwrap();
    assert_eq!(live.send(ping.clone(), &[]).0, 200);

    // Existing clients may still send their old authorization header.
    assert_eq!(live.send(ping.clone(), &[("Authorization", "Bearer legacy")]).0, 200);

    assert_eq!(live.send(ping.clone(), &[("Origin", "https://evil.example")]).0, 403);
    assert_eq!(live.send(ping.clone(), &[("Origin", "http://127.0.0.1:1")]).0, 403);
    assert_eq!(live.send(ping.clone(), &[("Origin", &format!("http://localhost:{}", live.port))]).0, 200);
    assert_eq!(live.send(ping.clone(), &[("Origin", "null")]).0, 403);

    assert_eq!(live.send(ping.clone(), &[("Host", "evil.example")]).0, 403);
    assert_eq!(live.send(ping.clone(), &[("Host", &format!("evil.example:{}", live.port))]).0, 403);
    assert_eq!(live.send(ping.clone(), &[("Host", &format!("localhost:{}", live.port))]).0, 200);

    assert_eq!(live.send(ping.clone(), &[("Content-Type", "text/plain")]).0, 415);
    assert_eq!(live.send(ping.clone(), &[("Content-Type", "application/json; charset=utf-8")]).0, 200);

    // The server answers before reading an oversized body, so these go over a raw socket.
    let declared = format!("Content-Length: {}\r\n\r\n", server::MAX_BODY + 10);
    assert_eq!(live.raw(&declared, b""), 413, "declared length over the limit");
    let mut chunked = Vec::new();
    for _ in 0..5 {
        chunked.extend_from_slice(format!("{:x}\r\n", 1024 * 1024).as_bytes());
        chunked.extend(std::iter::repeat_n(b' ', 1024 * 1024));
        chunked.extend_from_slice(b"\r\n");
    }
    chunked.extend_from_slice(b"0\r\n\r\n");
    assert_eq!(live.raw("Transfer-Encoding: chunked\r\n\r\n", &chunked), 413, "streamed body over the limit");

    let (get, other) = live.runtime.block_on(async {
        let get = live.http.get(live.url()).send().await.unwrap();
        let other = live.http.post(format!("http://127.0.0.1:{}/other", live.port)).send().await.unwrap();
        (get, other)
    });
    assert_eq!(get.status().as_u16(), 405);
    assert_eq!(get.headers()["allow"], "POST");
    assert_eq!(other.status().as_u16(), 404);
}

#[test]
fn initialize_list_unknown_tool_and_notifications() {
    let live = Live::start();
    let init = live.rpc(json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}));
    assert_eq!(init["id"], 1);
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(init["result"]["capabilities"]["tools"]["listChanged"], false);
    assert_eq!(init["result"]["serverInfo"]["version"], "9.9.9");
    let instructions = init["result"]["instructions"].as_str().unwrap();
    let status_first = instructions.find("Call launcher_status_get first.").unwrap();
    let upload_entry = instructions.find("For uploads, reuse a matching draft").unwrap();
    assert!(status_first < upload_entry, "{instructions}");
    assert!(instructions.contains("modpack_upload_draft_create with the supplied path, without repacking the export"));
    let newest = live.rpc(json!({"jsonrpc":"2.0","id":"a","method":"initialize","params":{"protocolVersion":"2099-01-01"}}));
    assert_eq!(newest["id"], "a");
    assert_eq!(newest["result"]["protocolVersion"], protocol::PROTOCOL_VERSION);

    let (status, body) = live.send(br#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#.to_vec(), &[]);
    assert_eq!((status, body.as_str()), (202, ""));

    let list = live.rpc(json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}));
    let names: Vec<&str> = list["result"]["tools"].as_array().unwrap().iter().map(|t| t["name"].as_str().unwrap()).collect();
    assert!(names.contains(&"launcher_status_get"), "{names:?}");
    for tool in list["result"]["tools"].as_array().unwrap() {
        assert_eq!(tool["inputSchema"]["type"], "object", "{tool}");
        let description = tool["description"].as_str().unwrap();
        assert!(!description.is_empty());
        let name = tool["name"].as_str().unwrap();
        let edits_draft = matches!(name, "modpack_upload_draft_create" | "modpack_upload_draft_exec" | "modpack_upload_draft_edit");
        assert_eq!(description.contains("preserve the original export and shared cache"), edits_draft, "{name}");
        assert_eq!(description.contains("Never rebuild the ZIP or recreate the draft to apply changes"), edits_draft, "{name}");
    }

    let unknown = live.rpc(json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"delete_host","arguments":{}}}));
    assert_eq!(unknown["error"]["code"], protocol::INVALID_PARAMS);
    let method = live.rpc(json!({"jsonrpc":"2.0","id":4,"method":"resources/list"}));
    assert_eq!(method["error"]["code"], protocol::METHOD_NOT_FOUND);
    let (status, text) = live.send(b"not json".to_vec(), &[]);
    assert_eq!(status, 200);
    assert_eq!(serde_json::from_str::<Value>(&text).unwrap()["error"]["code"], protocol::PARSE_ERROR);
    let batch = live.rpc(json!([{"jsonrpc":"2.0","id":5,"method":"ping"}]));
    assert_eq!(batch["error"]["code"], protocol::INVALID_REQUEST);
}

#[test]
fn upload_tool_descriptions_guide_evidence_based_testing() {
    let list = tools::list();
    let tools = list["tools"].as_array().unwrap();
    let tool = |name: &str| tools.iter().find(|tool| tool["name"] == name).unwrap();
    let description = |name: &str| tool(name)["description"].as_str().unwrap();

    let analyze = description("modpack_upload_draft_analyze");
    assert!(analyze.contains("review loading_configs candidates and the related mods"), "{analyze}");
    assert!(analyze.contains("Only when they give a lead, use modpack_upload_draft_exec with read_only=true"), "{analyze}");
    assert!(analyze.contains("only supported startup-video or loading-animation settings"), "{analyze}");
    assert!(analyze.contains("Preserve gameplay settings, other visuals and JARs"), "{analyze}");
    assert!(!analyze.contains("Forge"), "{analyze}");

    let test = description("modpack_upload_draft_test");
    let sample = test.find("modpack_upload_test_diagnose with target=client and thread_dump=true").unwrap();
    let cancel = test.find("task_cancel if active").unwrap();
    let terminal = test.find("terminal task_get result").unwrap();
    let record = test.find("Retry the unchanged join once with diagnostics=exceptions").unwrap();
    let inspect = test.find("modpack_upload_test_diagnose with target=client before editing").unwrap();
    assert!(sample < cancel && cancel < terminal && terminal < record && record < inspect, "{test}");
    assert!(test.contains("client appears stalled after the server is ready and has yet to connect"), "{test}");
    assert!(test.contains("background image alone does not implicate a menu mod"), "{test}");
    assert!(test.contains("Wait while loading progresses."), "{test}");
    assert!(test.contains("Resolve a blocking dialog or investigate a confirmed JVM blockage before retrying."), "{test}");
    assert!(test.contains("two ineffective fixes for the same symptom"), "{test}");

    let diagnose = tool("modpack_upload_test_diagnose");
    assert!(diagnose["inputSchema"]["properties"].get("diagnostics").is_none());
    assert_eq!(tool("modpack_upload_draft_test")["inputSchema"]["properties"]["diagnostics"]["enum"], json!(["exceptions"]));
    let evidence = description("modpack_upload_test_diagnose");
    assert!(evidence.contains("specific JAR, class or call path for bytecode_inspect or mod_file_inspect"), "{evidence}");

    let edit = tool("modpack_upload_draft_edit");
    let properties = &edit["inputSchema"]["properties"];
    assert_eq!(properties["update_modpack_id"]["type"], "string");
    assert_eq!(properties["confirmed_new"]["type"], "boolean");
    let edit = edit["description"].as_str().unwrap();
    assert!(edit.contains("Form and target edits preserve content test results"), "{edit}");

    let submit = description("modpack_upload_draft_submit");
    assert!(submit.contains("after the player approves the target, version, form and mod sides"), "{submit}");
    assert!(submit.contains("only if no join test has started"), "{submit}");
    assert!(submit.contains("Verify the plaza version with modpack_version_mod_list and local installation with modpack_installed_list"), "{submit}");
}

fn draft_edit_fixture(context: &mut tools::Context, dir: &crate::test_dir::TestDir) -> String {
    context.drafts = crate::upload::drafts::Drafts::new(dir.join("drafts"));
    let pack = crate::upload::reader::Loaded {
        summary: crate::upload::source::Summary {
            kind: crate::upload::source::Kind::Modrinth,
            name: "test".into(),
            version: "1".into(),
            mc_version: "V201".into(),
            loader: "forge".into(),
        },
        source_dir: dir.join("work"),
        mods: vec![serde_json::from_value(json!({
            "slug":"test-mod", "platform":"cf", "projectId":"42", "fileId":"101", "hash":"101"
        })).unwrap()],
        embedded_names: Default::default(),
        embedded_mods: vec![],
        extras: vec![],
        embedded_extras: vec![],
        contains_mca: false,
    };
    context.drafts.insert_read(pack, &dir.join("cache"))
}

#[test]
fn upload_draft_edit_reports_the_target_checked_by_master_and_keeps_it_on_conflict() {
    let runtime = runtime();
    let (mut context, ui) = context_with_ui();
    let dir = temp();
    let id = draft_edit_fixture(&mut context, &dir);
    let server = FakeServer::new(vec![
        ("/modpack".into(), json!([{"id": PACK, "name": "原版包", "authorName": "甲"}])),
        (format!("/modpack/{PACK}/detail"), json!({"name": "原版包", "mcVer": "V201", "modloader": "forge",
            "categories": ["TECH"], "canUploadVersion": true})),
        ("/modpack/preflight".into(), Value::Null),
    ]);
    signed_in(&ui, &server);
    let edit = |args| call_text(&context, &runtime, "modpack_upload_draft_edit", args);
    let get = || call(&context, &runtime, "modpack_upload_draft_get", json!({"draft_id": id})).1;

    let (error, text) = edit(json!({"draft_id": id, "name": "原版包", "version": "1", "info": "保留这份未填完的新包简介"}));
    assert!(!error, "{text}");
    let (error, text) = edit(json!({"draft_id": id, "update_modpack_id": PACK, "version": "2 rc"}));
    assert!(!error && text.contains(PACK) && text.contains("2_rc"), "{text}");
    let requests = server.requests.lock().unwrap().clone();
    let body: Value = serde_json::from_str(requests.last().unwrap().strip_prefix("POST /modpack/preflight ").unwrap()).unwrap();
    assert_eq!(body["modpackId"], PACK);
    assert_eq!(body["verName"], "2_rc");

    let (error, text) = edit(json!({"draft_id": id, "confirmed_new": true}));
    assert!(error && text.contains("name"), "{text}");
    assert_eq!(get()["upload_as"]["new_version_of"]["id"], PACK);

    let (error, text) = edit(json!({"draft_id": id, "confirmed_new": true, "name": "原版包改编"}));
    assert!(!error && text.contains("原版包改编"), "{text}");
    let saved = get();
    assert_eq!(saved["upload_as"], "new_modpack");
    assert_eq!(saved["form"]["info"], "保留这份未填完的新包简介");
    assert_eq!(saved["form"]["version"], "2_rc");
    assert_eq!(saved["preflight"], "not_run");
}

#[test]
fn draft_edit_requires_one_known_operation_before_changing_the_draft() {
    let runtime = runtime();
    let (mut context, _ui) = context_with_ui();
    let dir = temp();
    let id = draft_edit_fixture(&mut context, &dir);
    let edit = |mut args: Value| {
        args["draft_id"] = json!(id);
        call(&context, &runtime, "modpack_upload_draft_edit", args)
    };
    let get = || call(&context, &runtime, "modpack_upload_draft_get", json!({"draft_id":id})).1;
    let before = get();
    let sides = json!([{"mod":"test-mod","side":"client"}]);
    let operations = [
        json!({"version":"2"}),
        json!({"mod_changes":[{"op":"delete","mod":"test-mod"}]}),
        json!({"mod_sides":sides}),
        json!({"server_pack_path":dir.join("server.zip")}),
        json!({"undo":true}),
    ];
    for (index, first) in operations.iter().enumerate() {
        for second in &operations[index + 1..] {
            let mut args = first.as_object().unwrap().clone();
            args.extend(second.as_object().unwrap().clone());
            let (error, message) = edit(Value::Object(args));
            assert!(error && message.as_str().unwrap().contains("Choose exactly one operation"), "{message}");
            assert_eq!(get(), before);
        }
    }
    for (args, expected) in [
        (json!({}), "Choose exactly one operation"),
        (json!({"version":null,"undo":false}), "Choose exactly one operation"),
        (json!({"mod_sides":[]}), "mod_sides must contain at least one entry"),
        (json!({"mod_changes":[],"undo":true}), "mod_changes must contain at least one entry"),
        (json!({"mod_sides":sides,"typo":null}), "Unknown field typo"),
        (json!({"mod_sides":[{"mod":"test-mod","side":"client","typo":null}]}), "Unknown field typo"),
        (json!({"mod_changes":[{"op":"delete","mod":"test-mod","typo":null}]}), "Unknown field typo"),
    ] {
        let (error, message) = edit(args);
        assert!(error && message.as_str().unwrap().contains(expected), "{message}");
        assert_eq!(get(), before);
    }
    let (error, result) = edit(json!({"mod_sides":sides,"version":null,"mod_changes":null,"server_pack_path":null,"undo":false}));
    assert!(!error, "{result}");
    assert_eq!(result["sides_changed"], 1);
    let (error, result) = edit(json!({"undo":true,"mod_sides":null}));
    assert!(!error, "{result}");
    assert_eq!(get(), before);
}

#[test]
fn draft_edit_checks_target_selection_as_one_form_operation() {
    let runtime = runtime();
    let (context, _ui) = context_with_ui();
    let edit = |mut args: Value| {
        args["draft_id"] = json!("draft");
        call(&context, &runtime, "modpack_upload_draft_edit", args)
    };
    for (args, expected) in [
        (json!({"update_modpack_id":"target","confirmed_new":true}), "Choose either update_modpack_id or confirmed_new=true"),
        (json!({"update_modpack_id":"  "}), "update_modpack_id must be a non-empty string"),
        (json!({"update_modpack_id":42}), "update_modpack_id must be a non-empty string"),
        (json!({"update_modpack_id":"target","version":" "}), "版本号不能为空"),
        (json!({"confirmed_new":false,"update_modpack_id":null}), "Choose exactly one operation"),
        (json!({"update_modpack_id":"target","mod_changes":[{"op":"delete","mod":"test-mod"}]}), "Choose exactly one operation"),
        (json!({"confirmed_new":true,"mod_sides":[{"mod":"test-mod","side":"client"}]}), "Choose exactly one operation"),
        (json!({"confirmed_new":true,"undo":true}), "Choose exactly one operation"),
    ] {
        let (error, message) = edit(args);
        assert!(error && message.as_str().unwrap().contains(expected), "{message}");
    }
    for args in [
        json!({"update_modpack_id":"target","version":"2","source_url":"https://example.org/pack","confirmed_new":false}),
        json!({"confirmed_new":true,"name":"My pack","categories":["tech"],"update_modpack_id":null}),
        json!({"version":"2","confirmed_new":null}),
    ] {
        assert_eq!(edit(args), (true, json!(tools::NOT_SIGNED_IN)));
    }
}

#[test]
fn stopping_closes_kept_alive_connections() {
    let mut live = Live::start();
    let ping = serde_json::to_vec(&json!({"jsonrpc":"2.0","id":1,"method":"ping"})).unwrap();
    assert_eq!(live.send(ping.clone(), &[]).0, 200);
    live.controller.stop();
    assert_eq!(live.controller.state(), &State::Stopped);
    assert_eq!(live.controller.prompt(), None);
    std::thread::sleep(Duration::from_millis(100));
    let after = live.runtime.block_on(async {
        live.http
            .post(live.url())
            .header("Content-Type", "application/json")
            .body(ping)
            .timeout(Duration::from_secs(3))
            .send()
            .await
    });
    assert!(after.is_err(), "a stopped assistant must not answer");
}

#[test]
fn prompt_guides_manual_setup_without_credentials() {
    let text = prompt(51234);
    for expected in ["手动添加", "名称：rdi", "Streamable HTTP", "http://127.0.0.1:51234/mcp", "无需认证", "重启", "launcher_status_get"] {
        assert!(text.contains(expected), "{expected}");
    }
    assert!(!text.contains("Authorization") && !text.contains("Bearer"));
}

#[test]
fn port_is_saved_and_a_busy_port_is_replaced() {
    let runtime = runtime();
    let dir = temp();
    let file = dir.join(SETTINGS_FILE);
    let (context, _) = context_with_ui();
    let mut first = Controller::new(file.clone(), runtime.handle().clone(), context.clone());
    let started = first.start().unwrap();
    assert!(!started.port_changed, "nothing saved yet, so nothing changed");
    let saved: Saved = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(saved.port, started.port);
    assert!(!first.configured());
    context.agent.initialize(&json!({"clientInfo":{"name":"test"}}));
    first.remember_connection().unwrap();
    assert!(first.configured());
    assert_eq!(first.prompt(), Some(prompt(started.port)));
    first.stop();
    std::thread::sleep(Duration::from_millis(100));

    let mut again = Controller::new(file.clone(), runtime.handle().clone(), context.clone());
    let restarted = again.start().unwrap();
    assert_eq!(restarted, Started { port: started.port, port_changed: false }, "same address after a restart");
    assert_eq!(again.prompt(), Some(prompt(started.port)));
    assert!(again.configured());
    again.stop();
    std::thread::sleep(Duration::from_millis(100));

    let busy = std::net::TcpListener::bind(("127.0.0.1", started.port)).unwrap();
    let mut moved = Controller::new(file.clone(), runtime.handle().clone(), context);
    let fallback = moved.start().unwrap();
    assert!(fallback.port_changed);
    assert_ne!(fallback.port, started.port);
    let resaved: Saved = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(resaved, Saved { port: fallback.port, enabled: true, configured: false });
    assert_eq!(moved.prompt(), Some(prompt(fallback.port)));
    drop(busy);
    moved.stop();
    let _ = std::fs::remove_dir_all(dir);
}

/// A tool's structured result (`tools::run`), or its error message; the text the agent reads
/// is checked in `render_tests`.
pub(crate) fn call(context: &tools::Context, runtime: &tokio::runtime::Runtime, name: &str, arguments: Value) -> (bool, Value) {
    match runtime.block_on(tools::run(context, name, &arguments)).unwrap() {
        Ok(value) => (false, value),
        Err(error) => (true, Value::String(format!("{error:#}"))),
    }
}

/// The text the agent reads, and whether it is an error.
pub(crate) fn call_text(context: &tools::Context, runtime: &tokio::runtime::Runtime, name: &str, arguments: Value) -> (bool, String) {
    let result = runtime.block_on(tools::call(context, name, &arguments)).unwrap();
    (result["isError"] == true, result["content"][0]["text"].as_str().unwrap().to_owned())
}

#[test]
fn status_reports_player_games_and_active_tasks() {
    let runtime = runtime();
    let (context, ui) = context_with_ui();
    let (error, status) = call(&context, &runtime, "launcher_status_get", json!({}));
    assert!(!error);
    assert_eq!(status["signed_in"], false);
    assert_eq!(status["player"], Value::Null);
    assert_eq!(status["launcher_version"], "9.9.9");

    let server = crate::api::server::ServerApi::with_token("http://127.0.0.1:9", "jwt");
    *ui.account.lock().unwrap() = Some((crate::api::Client::for_test(server, "66a000000000000000000001", "acc"), "玩家甲".into()));
    let local = context.sessions.admit("单机 - A", "local_a", false).unwrap().unwrap();
    let room = context.sessions.admit_room("游玩 房间", "pack_1", false).unwrap().unwrap();
    context.sessions.expect_game_tools(&room);
    context.sessions.game_line(&room, "[12:00:01] [Render thread/INFO] [RDI/]: AI MCP URL: http://127.0.0.1:61234/mcp");
    let ended = context.sessions.admit("单机 - B", "local_b", false).unwrap().unwrap();
    context.sessions.mark_exited(&ended, Some("已停止".into()));
    let task = context.tasks.submit(runtime.handle(), "完整下载整合包 甲".into(), "k".into(), |c| {
        while !c.cancel.cancelled() {
            std::thread::sleep(Duration::from_millis(1));
        }
        c.cancel.check()
    });
    let (_, status) = call(&context, &runtime, "launcher_status_get", json!({}));
    assert_eq!(status["signed_in"], true);
    assert_eq!(status["player"], "玩家甲");
    let games = status["games"].as_array().unwrap();
    assert_eq!(games.len(), 2, "ended games are left out: {games:?}");
    assert_eq!(games[0]["session"], local.as_str());
    assert_eq!(games[0]["game_tools"], "unsupported");
    assert_eq!(games[1]["game_tools"], "available");
    assert_eq!(status["active_tasks"][0]["id"], task.as_str());
    assert_eq!(status["active_tasks"][0]["title"], "完整下载整合包 甲");
    let text = serde_json::to_string(&status).unwrap();
    assert!(!text.contains("jwt"), "the login token never reaches the agent");
    let (error, text) = call_text(&context, &runtime, "launcher_status_get", json!({}));
    assert!(!error && text.starts_with("Signed in as 玩家甲. Launcher 9.9.9.\nGames:"), "{text}");
    assert!(text.contains(&format!("task_id={task} \"Download 甲\"")), "{text}");
    assert!(!text.contains("jwt"));
    context.tasks.shutdown(Duration::from_secs(2));
}

#[test]
fn game_address_is_exact_first_and_cleared_on_exit() {
    use crate::play::{GameAi, game_mcp_url};
    assert_eq!(game_mcp_url("AI MCP URL: http://127.0.0.1:5000/mcp\r").as_deref(), Some("http://127.0.0.1:5000/mcp"));
    assert_eq!(game_mcp_url("[x] [main/INFO]: AI MCP URL: http://127.0.0.1:5000/mcp").as_deref(), Some("http://127.0.0.1:5000/mcp"));
    for bad in [
        "AI MCP URL: http://192.168.1.2:5000/mcp",
        "AI MCP URL: http://localhost:5000/mcp",
        "AI MCP URL: http://127.0.0.1:5000/other",
        "AI MCP URL: http://127.0.0.1:5000/mcp?x=1",
        "AI MCP URL: http://127.0.0.1:99999/mcp",
        "AI MCP URL: http://127.0.0.1:0/mcp",
        "AI MCP URL: http://127.0.0.1:/mcp",
        "AI MCP URL: https://127.0.0.1:5000/mcp",
        "AI MCP URL: http://127.0.0.1:+50/mcp",
        "no marker http://127.0.0.1:5000/mcp",
    ] {
        assert_eq!(game_mcp_url(bad), None, "{bad}");
    }
    let sessions = crate::play::Sessions::default();
    let id = sessions.admit_room("游玩 房间", "pack_1", false).unwrap().unwrap();
    let ai = |s: &crate::play::Sessions| s.views().into_iter().find(|v| v.id == id).unwrap().ai;
    sessions.game_line(&id, "AI MCP URL: http://127.0.0.1:5000/mcp");
    assert_eq!(ai(&sessions), GameAi::Unsupported, "only games started with the RDI core take an address");
    sessions.expect_game_tools(&id);
    assert_eq!(ai(&sessions), GameAi::Waiting);
    sessions.game_line(&id, "AI MCP URL: http://10.0.0.1:5000/mcp");
    assert_eq!(ai(&sessions), GameAi::Waiting, "a wrong address is ignored");
    sessions.game_line(&id, "AI MCP URL: http://127.0.0.1:5001/mcp");
    sessions.game_line(&id, "[CHAT] <x> AI MCP URL: http://127.0.0.1:6000/mcp");
    assert_eq!(ai(&sessions), GameAi::Ready("http://127.0.0.1:5001/mcp".into()), "a later line cannot redirect");
    assert_eq!(sessions.lines(&id).len(), 4, "every line still reaches the console");
    sessions.mark_exited(&id, None);
    assert_eq!(ai(&sessions), GameAi::Unsupported);
}

// ---- M2: host, task and game tools ----

/// A tiny RDI server: fixed JSON envelopes per path, everything else 404. A route whose data is
/// `{"__error": "…"}` answers 400 with that message, as the server's `RequestError` does.
pub(crate) struct FakeServer {
    pub(crate) url: String,
    pub(crate) hits: Arc<Mutex<Vec<String>>>,
    /// `METHOD path body` of every request.
    pub(crate) requests: Arc<Mutex<Vec<String>>>,
}

impl FakeServer {
    pub(crate) fn new(routes: Vec<(String, Value)>) -> Self {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let hits = Arc::new(Mutex::new(Vec::new()));
        let seen = hits.clone();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let logged = requests.clone();
        let routes: std::collections::HashMap<String, Value> = routes.into_iter().collect();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let (routes, seen, logged) = (routes.clone(), seen.clone(), logged.clone());
                std::thread::spawn(move || {
                    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                    let mut input = Vec::new();
                    let mut buffer = [0u8; 4096];
                    while !input.windows(4).any(|w| w == b"\r\n\r\n") {
                        match stream.read(&mut buffer) {
                            Ok(0) | Err(_) => return,
                            Ok(n) => input.extend_from_slice(&buffer[..n]),
                        }
                    }
                    let split = input.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
                    let text = String::from_utf8_lossy(&input[..split]).to_string();
                    let length: usize = text
                        .lines()
                        .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse().unwrap_or(0)))
                        .unwrap_or(0);
                    let mut body = input[split..].to_vec();
                    while body.len() < length {
                        match stream.read(&mut buffer) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => body.extend_from_slice(&buffer[..n]),
                        }
                    }
                    let mut first = text.lines().next().unwrap_or("").split(' ');
                    let method = first.next().unwrap_or("").to_owned();
                    let path = first.next().unwrap_or("").split('?').next().unwrap_or("").to_owned();
                    seen.lock().unwrap().push(path.clone());
                    logged.lock().unwrap().push(format!("{method} {path} {}", String::from_utf8_lossy(&body)).trim_end().to_owned());
                    let (status, body) = match routes.get(&path) {
                        Some(data) if data["__error"].is_string() => (400, json!({"code": 400, "msg": data["__error"]}).to_string()),
                        Some(data) => (200, json!({"code": 0, "msg": "", "data": data}).to_string()),
                        None => (404, String::new()),
                    };
                    let head = format!("HTTP/1.1 {status} X\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n", body.len());
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(body.as_bytes());
                });
            }
        });
        Self { url, hits, requests }
    }

    pub(crate) fn client(&self) -> crate::api::Client {
        let mut server = crate::api::server::ServerApi::with_token(&self.url, "jwt");
        server.http = reqwest::Client::builder().no_proxy().build().unwrap();
        let mut client = crate::api::Client::for_test(server, "66a000000000000000000001", "acc");
        client.test_dm_base = Some(self.url.clone());
        client
    }
}

const HOST: &str = "66b000000000000000000001";
const PACK: &str = "66c000000000000000000002";

fn host_routes() -> Vec<(String, Value)> {
    vec![
        (
            "/host/my".into(),
            json!([{"_id": HOST, "name": "周末房间", "modpackName": "甲包", "packVer": "1.0", "status": "PLAYABLE",
                "onlinePlayerIds": ["a", "b"]}]),
        ),
        (
            format!("/host/{HOST}/detail"),
            json!({"_id": HOST, "name": "周末房间", "modpack": {"id": PACK, "name": "甲包", "mcVer": "V211", "modloader": "neoforge"},
                "packVer": "1.0", "port": 20001, "extraMods": [], "disabledMods": [],
                "version": 2, "difficulty": 3, "gameMode": 0, "levelType": "minecraft:normal",
                "ownerId": "66a000000000000000000001"}),
        ),
        (format!("/modpack/{PACK}/version/1.0"), json!({"name": "1.0", "totalSize": 1048576})),
    ]
}

pub(super) fn signed_in(ui: &FakeUi, server: &FakeServer) {
    *ui.account.lock().unwrap() = Some((server.client(), "玩家甲".into()));
    let client = server.client();
    *ui.room.lock().unwrap() = Some(Box::new(move || bridge::RoomKit {
        api: client.clone(),
        tasks: crate::tasks::Manager::default(),
        deps: Box::new(|| -> crate::play::room::RoomDeps { unreachable!("an installed pack is not part of these tests") }),
        window: (1280, 720),
    }));
}

#[test]
fn signed_out_tools_ask_for_sign_in() {
    let runtime = runtime();
    let (context, _) = context_with_ui();
    for (tool, arguments) in [
        ("host_list", json!({})),
        ("host_get", json!({"host_id": HOST})),
        ("host_play", json!({"host_id": HOST})),
        ("host_modpack_install", json!({"host_id": HOST})),
        ("modpack_installed_list", json!({})),
    ] {
        assert_eq!(call(&context, &runtime, tool, arguments), (true, json!(tools::NOT_SIGNED_IN)), "{tool}");
    }
    let (error, message) = call(&context, &runtime, "host_get", json!({"host_id": "../../player/x"}));
    assert!(error && message.as_str().unwrap().starts_with("房间编号无效"), "{message}");
    let (error, message) = call(&context, &runtime, "host_play", json!({}));
    assert_eq!((error, message), (true, json!("缺少参数host_id")));
    let (error, message) = call(&context, &runtime, "host_play", json!({"host_id": HOST, "allow_duplicate": "yes"}));
    assert!(error && message.as_str().unwrap().contains("allow_duplicate"), "{message}");
}

#[test]
fn hosts_and_host_detail_follow_the_server() {
    let runtime = runtime();
    let (mut context, ui) = context_with_ui();
    let dir = temp();
    context.versions = dir.join("versions");
    let server = FakeServer::new(host_routes());
    signed_in(&ui, &server);
    let (error, hosts) = call(&context, &runtime, "host_list", json!({}));
    assert!(!error, "{hosts}");
    assert_eq!(hosts["status"], "partial", "DM is unavailable on this test server");
    assert_eq!(hosts["hosts"][0], json!({"type": "traditional", "role": null, "host_id": HOST, "name": "周末房间", "modpack": "甲包", "modpack_version": "1.0",
        "status": "playable", "can_play": true, "online_players": 2}));

    let (_, host) = call(&context, &runtime, "host_get", json!({"host_id": HOST}));
    assert_eq!(host["modpack"], json!({"id": PACK, "name": "甲包", "version": "1.0"}));
    assert_eq!(host["modpack_on_this_computer"]["state"], "missing");
    assert_eq!(host["supported"], true);
    assert_eq!(host["settings"]["difficulty"], "hard");
    assert_eq!(host["settings"]["game_mode"], "survival");
    std::fs::create_dir_all(context.versions.join(format!("{PACK}_1.0")).join("mods")).unwrap();
    let (_, host) = call(&context, &runtime, "host_get", json!({"host_id": HOST}));
    assert_eq!(host["modpack_on_this_computer"]["state"], "installed");

    let (error, message) = call(&context, &runtime, "host_get", json!({"host_id": "66b0000000000000000000ff"}));
    assert!(error && message.as_str().unwrap().starts_with("获取房间信息失败"), "{message}");
}

#[test]
fn play_host_reports_every_outcome() {
    let runtime = runtime();
    let (mut context, ui) = context_with_ui();
    let server = FakeServer::new(host_routes());
    signed_in(&ui, &server);

    context.java = || crate::java_runtime::State::Missing;
    let (_, java) = call(&context, &runtime, "host_play", json!({"host_id": HOST}));
    assert_eq!(java["result"], "java_missing");
    assert!(server.hits.lock().unwrap().is_empty(), "nothing is asked of the server without Java");

    context.java = || crate::java_runtime::State::Searching;
    let (error, need) = call(&context, &runtime, "host_play", json!({"host_id": HOST}));
    assert!(!error, "{need}");
    assert_eq!((need["result"].as_str(), need["modpack"].as_str(), need["modpack_version"].as_str()), (Some("need_install"), Some("甲包"), Some("1.0")));
    assert_eq!(need["size"], crate::packs::human_file_size(1048576));

    // The room kit carries its own task manager, as the UI's pack screens share theirs.
    let tasks = crate::tasks::Manager::default();
    let running = tasks.submit(runtime.handle(), "完整下载整合包 甲包".into(), crate::pack_install::task_key(PACK, "1.0"), |c| {
        while !c.cancel.cancelled() {
            std::thread::sleep(Duration::from_millis(1));
        }
        c.cancel.check()
    });
    let client = server.client();
    let kit_tasks = tasks.clone();
    *ui.room.lock().unwrap() = Some(Box::new(move || bridge::RoomKit {
        api: client.clone(),
        tasks: kit_tasks.clone(),
        deps: Box::new(|| -> crate::play::room::RoomDeps { unreachable!() }),
        window: (1280, 720),
    }));
    let (_, installing) = call(&context, &runtime, "host_play", json!({"host_id": HOST}));
    assert_eq!(installing, json!({"result": "installing", "task_id": running}));
    tasks.shutdown(Duration::from_secs(2));

    use crate::play::room::{Entered, PackNeeded};
    assert_eq!(tools::entered_result(Entered::Started("s1".into()))["session"], "s1");
    assert_eq!(tools::entered_result(Entered::Duplicate)["result"], "duplicate");
    let pack = PackNeeded { modpack_id: PACK.into(), version: "2".into(), name: "乙".into(), size: None };
    assert_eq!(tools::entered_result(Entered::NeedInstall(pack))["size"], Value::Null);
}

#[test]
fn game_log_and_stop_pick_the_right_game() {
    let runtime = runtime();
    let (context, _) = context_with_ui();
    let (error, message) = call(&context, &runtime, "game_log_get", json!({}));
    assert_eq!((error, message), (true, json!("还没有启动过游戏")));
    let first = context.sessions.admit("单机 - A", "local_a", false).unwrap().unwrap();
    for i in 0..600 {
        context.sessions.append(&first, format!("line {i}"));
    }
    let (_, log) = call(&context, &runtime, "game_log_get", json!({}));
    assert_eq!(log["session"], first.as_str());
    assert_eq!(log["lines"].as_array().unwrap().len(), tools::DEFAULT_LOG_TAIL as usize);
    assert_eq!(log["lines"].as_array().unwrap().last().unwrap(), "line 599");
    let (_, log) = call(&context, &runtime, "game_log_get", json!({"tail": 10000}));
    assert_eq!(log["lines"].as_array().unwrap().len(), tools::MAX_LOG_TAIL as usize);
    let (_, log) = call(&context, &runtime, "game_log_get", json!({"tail": 3}));
    assert_eq!(log["lines"], json!(["line 597", "line 598", "line 599"]));
    for bad in [json!(0), json!(-1), json!("5"), json!(2.5)] {
        let (error, _) = call(&context, &runtime, "game_log_get", json!({"tail": bad}));
        assert!(error, "tail {bad}");
    }

    let second = context.sessions.admit("单机 - B", "local_b", false).unwrap().unwrap();
    let (error, message) = call(&context, &runtime, "game_log_get", json!({}));
    assert!(error && message.as_str().unwrap().contains(&second), "lists the games: {message}");
    let (_, log) = call(&context, &runtime, "game_log_get", json!({"session": second}));
    assert_eq!(log["state"], "starting");
    let (error, message) = call(&context, &runtime, "game_log_get", json!({"session": "nope"}));
    assert_eq!((error, message), (true, json!("找不到这个游戏：nope")));

    let (error, _) = call(&context, &runtime, "game_stop", json!({"session": "nope"}));
    assert!(error);
    let (error, stopped) = call(&context, &runtime, "game_stop", json!({"session": second, "force": true}));
    assert!(!error, "{stopped}");
    assert_eq!(stopped["result"], "stopping");
    assert!(context.sessions.stop_requested(&second));
    assert!(context.sessions.reserve_pack_removal("local_b").is_err());
    // Simulate the worker returning from its last outstanding operation.
    context.sessions.mark_exited(&second, Some("已停止".into()));
    let (error, message) = call(&context, &runtime, "game_stop", json!({"session": second}));
    assert_eq!((error, message), (true, json!("这个游戏已经结束")));
    let (_, log) = call(&context, &runtime, "game_log_get", json!({}));
    assert_eq!(log["session"], first.as_str(), "the only game still running");

    let (error, message) = call(&context, &runtime, "game_restart", json!({"session": "nope"}));
    assert_eq!((error, message), (true, json!("找不到这个游戏：nope")));
    let (error, message) = call(&context, &runtime, "game_restart", json!({"session": second}));
    assert_eq!((error, message), (true, json!("这个游戏不能重新启动")), "started without a way to repeat it");
}

#[test]
fn task_wait_accepts_only_bounded_times_and_known_events() {
    let runtime = runtime();
    let (context, _) = context_with_ui();
    let task = context.tasks.begin("test".into(), "wait".into()).unwrap();
    let id = context.tasks.active("wait").unwrap();
    for args in [json!({"id":id,"wait_seconds":121}), json!({"id":id,"wait_seconds":-1}), json!({"id":id,"after_event":1})] {
        assert!(call_text(&context, &runtime, "task_get", args).0);
    }
    let (_, summary) = call_text(&context, &runtime, "task_get", json!({"id":id,"wait_seconds":0}));
    assert!(summary.contains("after_event=0"));
    task.event("The client stopped responding.");
    let (_, summary) = call_text(&context, &runtime, "task_get", json!({"id":id,"after_event":0}));
    assert!(summary.contains("after_event=1") && summary.contains("stopped responding"));
    task.complete(Ok(()));
}

#[test]
fn tasks_can_be_listed_read_and_cancelled() {
    let runtime = runtime();
    let (context, _) = context_with_ui();
    let (error, message) = call(&context, &runtime, "task_get", json!({"id": "nope"}));
    assert_eq!((error, message), (true, json!("找不到这个任务：nope")));
    let (error, _) = call(&context, &runtime, "task_cancel", json!({"id": "nope"}));
    assert!(error);
    let id = context.tasks.submit_steps(runtime.handle(), "完整下载整合包 甲".into(), "k".into(), &["下载", "解压"], |c| {
        c.step(0);
        c.progress("下载中", Some(0.5));
        while !c.cancel.cancelled() {
            std::thread::sleep(Duration::from_millis(1));
        }
        c.cancel.check()
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while context.tasks.snapshot(&id).unwrap()["message"] != "下载中" && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    let (_, task) = call(&context, &runtime, "task_get", json!({"id": id}));
    assert_eq!(task["status"], "running");
    assert_eq!(task["steps"], json!([{"title": "下载", "status": "running", "detail": "50%"}, {"title": "解压", "status": "waiting", "detail": ""}]));
    let (_, list) = call(&context, &runtime, "task_list", json!({}));
    assert_eq!(list["tasks"][0]["id"], id.as_str());
    let (_, cancelled) = call(&context, &runtime, "task_cancel", json!({"id": id}));
    assert_eq!(cancelled["result"], "cancelling");
    while context.tasks.running() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    let (_, task) = call(&context, &runtime, "task_get", json!({"id": id}));
    assert_eq!(task["status"], "cancelled");
    let (error, message) = call(&context, &runtime, "task_cancel", json!({"id": id}));
    assert_eq!((error, message), (true, json!("任务已结束，无法取消")));
}

// ---- M3: game tools ----

/// A stand-in for the game's RMCP: answers `tools/list` and a few `tools/call` names and records
/// whether requests carried a session header.
fn fake_game() -> (String, Arc<Mutex<Vec<Value>>>) {
    use std::io::{Read, Write};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { continue };
            let log = log.clone();
            std::thread::spawn(move || {
                stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let mut input = Vec::new();
                let mut buffer = [0u8; 4096];
                let body = loop {
                    if let Some(end) = input.windows(4).position(|w| w == b"\r\n\r\n") {
                        let head = String::from_utf8_lossy(&input[..end]).to_ascii_lowercase();
                        let length: usize = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length:").map(|v| v.trim().parse().unwrap()))
                            .unwrap_or(0);
                        if input.len() >= end + 4 + length {
                            break serde_json::from_slice::<Value>(&input[end + 4..end + 4 + length]).unwrap();
                        }
                    }
                    match stream.read(&mut buffer) {
                        Ok(0) | Err(_) => return,
                        Ok(n) => input.extend_from_slice(&buffer[..n]),
                    }
                };
                log.lock().unwrap().push(body.clone());
                let result = match (body["method"].as_str(), body["params"]["name"].as_str()) {
                    (Some("tools/list"), _) => json!({"result": {"tools": [{"name": "screen_read", "description": "Read the screen", "inputSchema": {"type": "object"}}]}}),
                    (Some("tools/call"), Some("screenshot")) => json!({"result": {"content": [{"type": "image", "data": "iVBORw0KGgo=", "mimeType": "image/png"}], "isError": false}}),
                    (Some("tools/call"), Some("command")) => json!({"result": {"content": [{"type": "text", "text": "Unknown command"}], "isError": true}}),
                    _ => json!({"error": {"code": -32602, "message": "unknown tool: nope"}}),
                };
                let mut answer = json!({"jsonrpc": "2.0", "id": body["id"]});
                answer.as_object_mut().unwrap().extend(result.as_object().unwrap().clone());
                let text = answer.to_string();
                let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n", text.len());
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(text.as_bytes());
            });
        }
    });
    (url, seen)
}

fn ready_game(sessions: &crate::play::Sessions, title: &str, url: &str) -> String {
    let id = sessions.admit_room(title, &format!("pack_{title}"), false).unwrap().unwrap();
    sessions.expect_game_tools(&id);
    sessions.game_line(&id, format!("[main/INFO]: AI MCP URL: {url}"));
    id
}

#[test]
fn game_tools_pick_the_game_with_an_address() {
    let runtime = runtime();
    let (context, _) = context_with_ui();
    let (error, message) = call(&context, &runtime, "game_tool_list", json!({}));
    assert_eq!((error, message), (true, json!("没有正在运行的游戏")));

    let local = context.sessions.admit("单机 - A", "local_a", false).unwrap().unwrap();
    let (_, message) = call(&context, &runtime, "game_tool_list", json!({}));
    assert_eq!(message, "这个游戏不支持AI操作");
    let (_, message) = call(&context, &runtime, "game_tool_list", json!({"session": local}));
    assert_eq!(message, "这个游戏不支持AI操作");

    let starting = context.sessions.admit_room("游玩 甲", "pack_a", false).unwrap().unwrap();
    context.sessions.expect_game_tools(&starting);
    let (_, message) = call(&context, &runtime, "game_tool_list", json!({}));
    assert_eq!(message, "游戏还在启动，请稍后再试");

    let (url, seen) = fake_game();
    let one = ready_game(&context.sessions, "乙", &url);
    let (error, tools) = call(&context, &runtime, "game_tool_list", json!({}));
    assert!(!error, "{tools}");
    assert_eq!(tools["session"], one.as_str());
    assert_eq!(tools["tools"][0]["name"], "screen_read");
    assert_eq!(seen.lock().unwrap()[0]["method"], "tools/list");

    let two = ready_game(&context.sessions, "丙", &url);
    let (error, message) = call(&context, &runtime, "game_tool_list", json!({}));
    assert!(error && message.as_str().unwrap().contains(&one) && message.as_str().unwrap().contains(&two), "{message}");
    let (error, tools) = call(&context, &runtime, "game_tool_list", json!({"session": two}));
    assert!(!error && tools["session"] == two.as_str());

    context.sessions.mark_exited(&two, None);
    let (_, message) = call(&context, &runtime, "game_tool_list", json!({"session": two}));
    assert_eq!(message, "这个游戏已经结束");
    let (_, tools) = call(&context, &runtime, "game_tool_list", json!({}));
    assert_eq!(tools["session"], one.as_str(), "the ended game no longer counts");
}

#[test]
fn game_call_returns_the_game_result_unchanged() {
    let runtime = runtime();
    let (context, _) = context_with_ui();
    let (url, seen) = fake_game();
    ready_game(&context.sessions, "甲", &url);

    let image = runtime.block_on(tools::call(&context, "game_tool_call", &json!({"tool": "screenshot", "arguments": {"scale": 0.5}}))).unwrap();
    assert_eq!(image, json!({"content": [{"type": "image", "data": "iVBORw0KGgo=", "mimeType": "image/png"}], "isError": false}));
    let request = seen.lock().unwrap().last().cloned().unwrap();
    assert_eq!(request["method"], "tools/call");
    assert_eq!(request["params"], json!({"name": "screenshot", "arguments": {"scale": 0.5}}));

    let failed = runtime.block_on(tools::call(&context, "game_tool_call", &json!({"tool": "command"}))).unwrap();
    assert_eq!(failed["isError"], true);
    assert_eq!(failed["content"][0]["text"], "Unknown command");
    assert_eq!(seen.lock().unwrap().last().unwrap()["params"]["arguments"], json!({}));

    let (error, message) = call(&context, &runtime, "game_tool_call", json!({"tool": "nope"}));
    assert_eq!((error, message), (true, json!("游戏返回错误：unknown tool: nope")));
    let (error, message) = call(&context, &runtime, "game_tool_call", json!({"tool": "screenshot", "arguments": [1]}));
    assert_eq!((error, message), (true, json!("参数arguments必须是对象")));
    let (error, message) = call(&context, &runtime, "game_tool_call", json!({}));
    assert_eq!((error, message), (true, json!("缺少参数tool")));

    // A game that went away: the address now points at a closed port.
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
    let (context, _) = context_with_ui();
    ready_game(&context.sessions, "丁", &format!("http://127.0.0.1:{closed}/mcp"));
    let (error, message) = call(&context, &runtime, "game_tool_call", json!({"tool": "screenshot"}));
    assert!(error && message.as_str().unwrap().starts_with("无法连接游戏"), "{message}");
}

#[test]
fn the_assistant_starts_by_itself_until_the_player_turns_it_off() {
    let runtime = runtime();
    let dir = temp();
    let (context, _) = context_with_ui();
    let file = dir.join(SETTINGS_FILE);
    let make = || Controller::new(file.clone(), runtime.handle().clone(), context.clone());
    let mut controller = make();
    assert!(controller.starts_by_itself(), "a new player");
    controller.start().unwrap();
    // Closing the launcher is not turning the assistant off.
    controller.stop();
    assert!(make().starts_by_itself());

    let mut controller = make();
    controller.start().unwrap();
    // The port may be another one: the stopped server lets go of its own a moment later.
    let saved: Saved = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    controller.turn_off().unwrap();
    assert_eq!(controller.state(), &State::Stopped);
    assert!(!make().starts_by_itself());
    let off: Saved = serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(off, Saved { enabled: false, ..saved.clone() }, "address is kept");

    let mut controller = make();
    controller.start().unwrap();
    controller.stop();
    assert!(make().starts_by_itself(), "the player turned it on again");

    // A file from before this setting.
    std::fs::write(&file, serde_json::json!({"port": saved.port, "token": "legacy"}).to_string()).unwrap();
    assert!(make().starts_by_itself());
    let mut upgraded = make();
    let started = upgraded.start().unwrap();
    let settings: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(settings, json!({"port": started.port, "enabled": true, "configured": false}));
    upgraded.stop();
}

#[test]
fn dm_workflow_over_http_keeps_creation_in_game_and_checks_ownership() {
    use crate::play::room::uuid_of;
    let owner = uuid_of("66a000000000000000000001").unwrap();
    let friend = uuid_of("66a000000000000000000002").unwrap();
    let host = "0193d3a4-1111-7000-8000-000000000001";
    let other = "0193d3a4-1111-7000-8000-000000000002";
    let dm = json!({"id":host, "name":"玩家世界", "state":"Offline", "creatorId":owner,
        "role":"OWNER", "modpackId":uuid_of(PACK).unwrap(), "packVer":"1.0", "memberCount":2});
    let mut member_host = dm.clone();
    member_host["id"] = json!(other);
    member_host["role"] = json!("MEMBER");
    member_host["creatorId"] = json!(friend);
    let mut routes = host_routes();
    routes.extend([
        (format!("/modpack/{PACK}/detail"), json!({"name":"甲包", "mcVer":"V211", "modloader":"neoforge",
            "authorId":"66a000000000000000000001", "versions":[{"name":"1.0", "status":"OK", "time":5}]})),
        ("/player/dm-ticket".into(), json!("local-test")),
        ("/hosts".into(), json!([member_host])),
        (format!("/hosts/{host}"), dm),
        (format!("/hosts/{other}"), member_host),
        (format!("/hosts/{host}/members"), json!([
            {"id":owner, "name":"玩家甲", "role":"OWNER", "skin":"", "isSlim":false},
            {"id":friend, "name":"好友乙", "role":"MEMBER", "skin":"", "isSlim":false}])),
        (format!("/hosts/{host}/members/{friend}"), Value::Null),
        ("/modpack/infos".into(), json!([{"id":PACK, "name":"甲包"}])),
    ]);
    let server = FakeServer::new(routes);
    let (context, ui) = context_with_ui();
    signed_in(&ui, &server);
    let live = Live::with_context(context);
    let selection = json!({"modpack_id":PACK, "version":"1.0"});
    let options = live.wire("host_creation_options_get", selection.clone(), false);
    let yaml: Value = serde_norway::from_str(&options).unwrap();
    assert_eq!(yaml["type"], "dm");
    assert_eq!(yaml["command"], "/rdi host create");
    assert!(yaml["existing_host"].is_null());
    let refused = live.wire("host_create", selection, true);
    assert!(refused.contains("/rdi host create") && refused.contains("not created"));
    let list = live.wire("host_list", json!({}), false);
    assert!(list.contains(other) && list.contains(HOST) && list.contains(PACK), "{list}");
    let info = live.wire("host_get", json!({"host_id":host}), false);
    let detail: Value = serde_norway::from_str(&info).unwrap();
    assert_eq!(detail["permissions"]["can_manage"], true);
    assert_eq!(detail["modpack"]["id"], PACK);
    live.wire("host_rename", json!({"host_id":other,"name":"无权限"}), true);
    live.wire("host_member_add", json!({"host_id":other,"qq":"10001"}), true);
    live.wire("host_member_remove", json!({"host_id":host,"player_id":owner}), true);
    live.wire("host_rename", json!({"host_id":host,"name":"新名字"}), false);
    live.wire("host_member_add", json!({"host_id":host,"qq":"10001"}), false);
    let members = live.wire("host_member_list", json!({"host_id":host}), false);
    assert!(members.contains(&friend) && members.contains("好友乙"));
    live.wire("host_member_remove", json!({"host_id":host,"player_id":friend}), false);
    let requests = server.requests.lock().unwrap();
    let writes: Vec<_> = requests.iter().filter(|r| !r.starts_with("GET ") &&
        !r.starts_with("POST /player/dm-ticket ") && !r.starts_with("POST /modpack/infos ")).cloned().collect();
    assert_eq!(writes, [
        format!(r#"PATCH /hosts/{host} {{"name":"新名字"}}"#),
        format!(r#"POST /hosts/{host}/members {{"qq":"10001"}}"#),
        format!("DELETE /hosts/{host}/members/{friend}"),
    ]);
}
