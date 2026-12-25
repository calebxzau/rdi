//! End-to-end inspection contracts. Platform metadata and downloads are fakes
//! except for the explicitly ignored live test.
use super::{mod_search_tests::mock, tests::*, tools};
use crate::{catalog::search::Handle, test_dir::TestDir};
use serde_json::{Value, json};
use sha2::Digest;
use std::{
    fs,
    io::{Cursor, Write},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use zip::{ZipWriter, write::SimpleFileOptions};

const FILE: &str = "mod_file_inspect";
const JVM: &str = "bytecode_inspect";

fn jar(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut zip = ZipWriter::new(Cursor::new(vec![]));
    for (name, data) in entries {
        zip.start_file(*name, SimpleFileOptions::default()).unwrap();
        zip.write_all(data).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

fn inspect(live: &Live, name: &str, args: Value) -> Value {
    let result = live.check(name, args);
    assert!(result.data["status"].is_string(), "{result:?}");
    assert_eq!(result.is_error, result.data["status"] == "error", "{result:?}");
    result.data
}

#[test]
fn offline_local_source_default_views_pagination_and_identity_change() {
    let root = TestDir::new("inspect-local");
    let path = root.join("机器.jar");
    let note = "机".repeat(5999) + "🌱余";
    let bytes = jar(&[
        ("notes.md", note.as_bytes()),
        (
            "assets/test/lang/zh_cn.json",
            r#"{"item.test.motor":"电动机"}"#.as_bytes(),
        ),
        ("assets/test/models/item/motor.json", b"{}"),
    ]);
    fs::write(&path, &bytes).unwrap();
    let (mut ctx, _) = context_with_ui();
    ctx.search = Handle::new(|| panic!("Local inspection must not initialize a platform client"));
    let live = Live::with_context(ctx.clone());
    let list = live.rpc(json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}));
    for name in ["mod_jar_inspect"] {
        let tool = list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["name"] == name)
            .unwrap();
        assert_eq!(tool["inputSchema"]["required"], json!(["action"]));
        assert!(tool["inputSchema"]["properties"]["jar_path"].is_object());
        assert_eq!(tool["inputSchema"]["additionalProperties"], false);
    }
    let file = inspect(&live, FILE, json!({"jar_path":path,"query":"电动机"}));
    assert_eq!(file["status"], "ok", "{file}");
    assert_eq!(file["view"], "resources");
    assert_eq!(file["results"][0]["evidence"], "translation");
    assert_eq!(file["file"]["source"], "local");
    assert!(file["file"]["platform"].is_null());
    let jvm = inspect(&live, JVM, json!({"jar_path":path}));
    assert_eq!(jvm["view"], "registrations");
    assert_eq!(jvm["status"], "empty", "{jvm}");
    assert_eq!(file["file"], jvm["file"]);
    assert_eq!(
        file["file"]["digests"]["sha1"],
        format!("{:x}", sha1::Sha1::digest(&bytes))
    );
    let args = json!({"jar_path":path,"view":"read","path":"notes.md"});
    let read = live.wire("mod_jar_inspect", json!({"action":"file","jar_path":path,"view":"read","path":"notes.md"}), false);
    assert!(read.contains("sha256:") && read.contains("next_cursor=") && read.ends_with('🌱'));
    let classes = live.wire("mod_jar_inspect", json!({"action":"bytecode","jar_path":path}), false);
    assert!(classes.contains("coverage:") && classes.contains("view=registrations"));
    let first = inspect(&live, FILE, args.clone());
    assert_eq!(
        first["results"][0]["text"]
            .as_str()
            .unwrap()
            .chars()
            .count(),
        6000
    );
    assert!(
        first["results"][0]["text"]
            .as_str()
            .unwrap()
            .ends_with('🌱')
    );
    let mut next = args;
    next["cursor"] = first["next_cursor"].clone();
    let second = inspect(&live, FILE, next);
    assert_eq!(second["results"][0]["text"], "余");
    assert_eq!(second["results"][0]["offset"], 6000);
    assert_eq!(second["truncated"], false);
    let mut listing = json!({"jar_path":path,"view":"entries","limit":1});
    let start = inspect(&live, FILE, listing.clone());
    assert_eq!(start["status"], "ok");
    assert_eq!(start["truncated"], true);
    listing["cursor"] = start["next_cursor"].clone();
    assert_ne!(
        inspect(&live, FILE, listing.clone())["results"][0],
        start["results"][0]
    );
    let other = inspect(
        &live,
        JVM,
        json!({"jar_path":path,"view":"classes","limit":1,"cursor":listing["cursor"]}),
    );
    assert_eq!(other["error"]["code"], "invalid_cursor");
    assert_eq!(fs::read(&path).unwrap(), bytes);
    fs::write(&path, jar(&[("new.txt", b"changed")])).unwrap();
    assert_eq!(inspect(&live, FILE, listing)["error"]["code"], "invalid_cursor");
    assert_eq!(
        inspect(
            &live,
            FILE,
            json!({"jar_path":path,"sha1":file["file"]["digests"]["sha1"]})
        )["error"]["code"],
        "digest_mismatch"
    );
    let changed = inspect(&live, FILE, json!({"jar_path":path,"view":"entries"}));
    assert_eq!(changed["results"][0]["path"], "new.txt");
    assert_ne!(changed["file"]["digests"], file["file"]["digests"]);
    assert!(ctx.tasks.list().is_empty());
}

#[test]
fn invalid_source_target_and_view_fail_before_any_io() {
    let (mut ctx, _) = context_with_ui();
    ctx.search = Handle::new(|| panic!("Rejected input used the catalog"));
    let live = Live::with_context(ctx);
    let local = std::env::temp_dir().join("not-needed.jar");
    for (tool, args) in [
        (FILE, json!({})),
        (JVM, json!({"jar_path":"relative.jar"})),
        (JVM, json!({"jar_path":local,"file_id":"x"})),
        (
            FILE,
            json!({"jar_path":local,"platform":"mr","project_id":"A","file_id":"B"}),
        ),
        (
            FILE,
            json!({"jar_path":local,"view":"read","path":"../config.toml"}),
        ),
        (
            FILE,
            json!({"jar_path":local,"view":"read","path":"file.json","limit":1}),
        ),
        (
            JVM,
            json!({"jar_path":local,"view":"classes","kind":"item"}),
        ),
        (
            JVM,
            json!({"jar_path":local,"view":"calls","method":"tick"}),
        ),
        (
            FILE,
            json!({"jar_path":local,"resource_id":"example:m","query":"m"}),
        ),
        (
            FILE,
            json!({"jar_path":local,"resource_id":"missing_namespace"}),
        ),
        (
            JVM,
            json!({"platform":"cf","project_id":"42","file_id":"007"}),
        ),
        (
            FILE,
            json!({"platform":"mr","project_id":"A","file_id":"B","url":"https://example.org/a.jar"}),
        ),
        (JVM, json!({"jar_path":local,"loader":"neoforge"})),
    ] {
        let result = inspect(&live, tool, args.clone());
        assert_eq!(
            result["error"]["code"], "invalid_arguments",
            "{args} {result}"
        );
    }
    assert_eq!(
        inspect(
            &live,
            FILE,
            json!({"jar_path":local,"minecraft":"1.20.1","loader":"forge"})
        )["error"]["code"],
        "unsupported_target"
    );
}

#[test]
fn unsafe_duplicate_entries_and_damaged_classes_do_not_turn_into_misses() {
    let root = TestDir::new("inspect-bad");
    let path = root.join("test.jar");
    let mut bytes = jar(&[
        ("a.txt", b"a"),
        ("b.txt", b"b"),
        ("example/X.class", b"bad"),
        ("lib/nested.jar", b"ignored"),
    ]);
    while let Some(i) = bytes.windows(5).position(|w| w == b"b.txt") {
        bytes[i] = b'a';
    }
    fs::write(&path, bytes).unwrap();
    let live = Live::with_context(context_with_ui().0);
    let read = inspect(
        &live,
        FILE,
        json!({"jar_path":path,"view":"read","path":"a.txt"}),
    );
    assert_eq!(read["error"]["code"], "ambiguous_entry", "{read}");
    let result = inspect(&live, JVM, json!({"jar_path":path,"view":"classes"}));
    assert_eq!(result["status"], "partial", "{result}");
    assert!(result["results"].as_array().unwrap().is_empty());
    assert!(!result["coverage"]["complete"].as_bool().unwrap());
    assert!(result["target"].is_null());
    fs::write(&path, b"not a zip").unwrap();
    assert_eq!(
        inspect(&live, FILE, json!({"jar_path":path}))["error"]["code"],
        "archive_invalid"
    );
}

fn remote(
    root: &TestDir,
    data: Vec<u8>,
    edit: fn(&mut Value),
) -> (tools::Context, Arc<AtomicUsize>) {
    let mut row = json!({"project_id":"Ab12","id":"v1","game_versions":["1.21.1"],"loaders":["neoforge"],
        "files":[{"filename":"sources.jar"},{"primary":true,"filename":"example.jar","size":data.len(),
        "url":"https://cdn.modrinth.com/test.jar",
        "hashes":{"sha1":format!("{:x}",sha1::Sha1::digest(&data)),"sha512":format!("{:x}",sha2::Sha512::digest(&data))}}]});
    edit(&mut row);
    let mut ctx = mock(move |path, args| {
        Ok(match path {
            "project/Ab12" => {
                json!({"project_type":"mod","id":"Ab12","title":"Test","slug":"test","description":"Example"})
            }
            "versions" => {
                assert_eq!(args["ids"], r#"["v1"]"#);
                json!([row])
            }
            _ => panic!("Unexpected path {path}"),
        })
    });
    let count = Arc::new(AtomicUsize::new(0));
    let calls = count.clone();
    let store = Arc::get_mut(&mut ctx.inspect).unwrap();
    store.directory = root.join("cache");
    store.fetch = Some(Arc::new(move || {
        calls.fetch_add(1, Ordering::SeqCst);
        Ok(data.clone())
    }));
    (ctx, count)
}

#[tokio::test]
async fn parallel_tools_share_verified_file_and_detect_tampered_cache() {
    let root = TestDir::new("inspect-download");
    let (ctx, count) = remote(&root, jar(&[("test.txt", b"ok")]), |_| {});
    let args = json!({"platform":"mr","project_id":"Ab12","file_id":"v1"});
    let (a, b) = tokio::join!(
        checked(&ctx, FILE, args.clone()),
        checked(&ctx, JVM, args.clone())
    );
    assert!(!a.is_error && !b.is_error);
    assert_eq!(a.data["file"], b.data["file"]);
    assert_eq!(a.data["file"]["filename"], "example.jar");
    assert!(a.text.contains("example.jar") && b.text.contains("example.jar"));
    assert_eq!(count.load(Ordering::SeqCst), 1);
    let mut copy = ctx.clone();
    copy.inspect = Default::default();
    let store = Arc::get_mut(&mut copy.inspect).unwrap();
    store.directory = ctx.inspect.directory.clone();
    store.fetch = ctx.inspect.fetch.clone();
    let again = tools::call(&copy, "mod_jar_inspect", &{ let mut a=args.clone(); a["action"]=json!("bytecode"); a }).await.unwrap();
    assert_eq!(again["isError"], false);
    assert_eq!(count.load(Ordering::SeqCst), 1);
    let file = fs::read_dir(&ctx.inspect.directory)
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::write(file, b"corrupt").unwrap();
    assert_eq!(
        tools::call(&ctx, "mod_jar_inspect", &{ let mut a=args.clone(); a["action"]=json!("file"); a }).await.unwrap()["isError"],
        false
    );
    assert_eq!(count.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn platform_identity_digest_size_and_source_restrictions() {
    let cases: &[(&str, fn(&mut Value), usize)] = &[
        ("identity_mismatch", |v| v["project_id"] = json!("ab12"), 0),
        ("identity_mismatch", |v| v["id"] = json!("another"), 0),
        (
            "identity_mismatch",
            |v| v["files"][0]["primary"] = json!(true),
            0,
        ),
        ("target_mismatch", |v| v["loaders"] = json!(["forge"]), 0),
        ("incomplete_metadata", |v| v["game_versions"] = json!([]), 0),
        ("digest_missing", |v| v["files"][1]["hashes"] = json!({}), 0),
        (
            "download_unavailable",
            |v| v["files"][1]["url"] = json!("https://example.org/data"),
            0,
        ),
        (
            "digest_mismatch",
            |v| v["files"][1]["hashes"]["sha512"] = json!("f".repeat(128)),
            1,
        ),
        ("size_mismatch", |v| v["files"][1]["size"] = json!(1), 1),
        (
            "limit_exceeded",
            |v| v["files"][1]["size"] = json!(268435457),
            0,
        ),
    ];
    for &(code, edit, hits) in cases {
        let root = TestDir::new("inspect-invalid");
        let (ctx, count) = remote(&root, jar(&[("a.txt", b"a")]), edit);
        let args = json!({"platform":"mr","project_id":"Ab12","file_id":"v1"});
        let out = tools::call(&ctx, "mod_jar_inspect", &{ let mut a=args.clone(); a["action"]=json!("bytecode"); a }).await.unwrap();
        assert_eq!(out["isError"], true, "{out}");
        assert!(out["content"][0]["text"].as_str().unwrap().contains(code), "{out}");
        assert_eq!(count.load(Ordering::SeqCst), hits);
        assert!(!ctx.inspect.directory.exists());
    }
    let ctx = mock(|path, args| {
        Ok(match path {
            "mods/42" => {
                json!({"data":{"gameId":432,"classId":6,"id":42,"slug":"test","name":"Test","summary":"A test"}})
            }
            "mods/files" => {
                assert_eq!(args["fileIds"], json!([999]));
                json!({"data":[{"modId":42,"id":999,"fileName":"mod.jar",
            "gameVersions":["1.21.1","NeoForge"],"hashes":[{"algo":1,"value":"a".repeat(40)}]}]})
            }
            _ => panic!("unexpected {path}"),
        })
    });
    let out = tools::call(
        &ctx,
        "mod_jar_inspect",
        &json!({"action":"file","platform":"cf","project_id":"42","file_id":"999"}),
    )
    .await
    .unwrap();
    assert_eq!(out["isError"], true);
    assert!(out["content"][0]["text"].as_str().unwrap().contains("download_unavailable"), "{out}");
}

#[test]
#[ignore = "Downloads two public mod JARs into an isolated test cache and only inspects their contents."]
fn real_inspect() {
    for platform in ["mr", "cf"] {
        // Distinct empty caches force both platforms' actual download paths.
        let root = TestDir::new("inspect-real");
        let (mut ctx, _) = context_with_ui();
        ctx.search = Handle::launcher();
        Arc::get_mut(&mut ctx.inspect).unwrap().directory = root.join("cache");
        let mut live = Live::with_context(ctx);
        live.timeout = Duration::from_secs(65);
        let lookup = inspect(
            &live,
            "mod_get",
            json!({"platform":platform,"slug":"jade","view":"files","channel":"release",
            "minecraft":"1.21.1","loader":"neoforge","limit":1}),
        );
        let f = &lookup["files"][0];
        let mut args = json!({"platform":platform,"project_id":lookup["project_id"],"file_id":f["file_id"],"sha1":f["digests"]["sha1"],
            "view":"metadata"});
        let file = inspect(&live, FILE, args.clone());
        assert_eq!(file["file"]["filename"], f["filename"], "{lookup} {file}");
        assert!(!file["results"].as_array().unwrap().is_empty(), "{file}");
        let mut language = args.clone();
        language["view"] = json!("resources");
        language["section"] = json!("lang");
        language["query"] = json!("jade");
        let lang = inspect(&live, FILE, language);
        assert_eq!(lang["results"][0]["evidence"], "translation", "{lang}");
        args["view"] = json!("classes");
        args["limit"] = json!(3);
        let classes = inspect(&live, JVM, args.clone());
        assert_eq!(file["file"], classes["file"], "{classes}");
        assert!(
            !classes["results"].as_array().unwrap().is_empty(),
            "{classes}"
        );
        eprintln!(
            "{platform} {} sha256={} {} classes={} issues={}",
            file["file"]["filename"],
            file["file"]["digests"]["sha256"],
            classes["status"],
            classes["coverage"]["scanned"],
            classes["issues"]
        );
        let cached = fs::read_dir(root.join("cache"))
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .find(|p| {
                p.file_stem().unwrap().to_string_lossy() == f["digests"]["sha1"].as_str().unwrap()
            })
            .unwrap();
        let local = inspect(
            &live,
            JVM,
            json!({"jar_path":cached,"view":"classes","limit":3}),
        );
        assert_eq!(local["results"], classes["results"]);
        let calls = inspect(
            &live,
            JVM,
            json!({"jar_path":cached,"view":"calls","limit":3}),
        );
        assert!(!calls["results"].as_array().unwrap().is_empty(), "{calls}");
        let regs = inspect(
            &live,
            JVM,
            json!({"jar_path":cached,"view":"registrations"}),
        );
        assert_ne!(regs["status"], "error", "{regs}");
        eprintln!(
            "Language status={} calls={} registrations={} issues={}",
            lang["status"], calls["status"], regs["status"], regs["issues"]
        );
    }
}
