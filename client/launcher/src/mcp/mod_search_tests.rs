use std::sync::atomic::{AtomicUsize, Ordering::SeqCst};
use std::time::Duration;

use super::{draft_mods, tests::*, tools};
use crate::{
    catalog::{
        Catalog, CatalogError, Platform,
        search::{Handle, Search},
        transport::{HttpTransport, Transport, TransportFuture},
    },
    pack_install::Deps,
    test_dir::TestDir,
    upload::{
        drafts::Drafts,
        reader::Loaded,
        source::{Kind, Summary},
    },
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

fn project() -> Value {
    json!({"id":"Ab12","slug":"example","title":"Example","project_type":"mod","description":"Example mod","downloads":1234})
}

fn file(i: usize) -> Value {
    json!({"id":format!("v{i}"),"project_id":"Ab12","version_number":format!("{i}"),
        "version_type":if i == 0 {"beta"} else {"release"}, "date_published":format!("2026-01-{:02}T00:00:00Z",31-i),
        "game_versions":["1.20.1"],"loaders":["forge"],
        "files":[{"primary":true,"filename":format!("example-{i}.jar"),"hashes":{"sha1":format!("{i:040x}")},"url":"https://example.org/mod.jar"}]})
}

struct Fixture;
impl Transport for Fixture {
    fn request<'a>(
        &'a self,
        _: Platform,
        _: reqwest::Method,
        path: &'a str,
        _: Vec<(String, String)>,
        _: Option<Value>,
    ) -> TransportFuture<'a> {
        Box::pin(async move {
            Ok(match path {
                "mods/search" => json!({"data":[],"pagination":{"totalCount":0}}),
                "search" => json!({"hits":[project()],"total_hits":1}),
                "projects" => json!([project()]),
                "project/Ab12/version" => {
                    let mut files: Vec<_> = (0..25).map(file).collect();
                    files[4]["version_number"] = json!("3");
                    Value::Array(files)
                }
                _ => panic!("unexpected request {path}"),
            })
        })
    }
}

fn draft(ctx: &mut tools::Context, dir: &TestDir) -> String {
    ctx.drafts = Drafts::new(dir.join("root"));
    ctx.drafts.insert_read(sample_pack(dir), &dir.join("dlc"))
}

fn sample_pack(dir: &TestDir) -> Loaded {
    let old = json!({
        "slug":"example","platform":"mr","projectId":"Ab12","fileId":"old",
        "hash":"ff".repeat(20),"downloadUrls":["https://example.org/old"]
    });
    Loaded {
        summary: Summary {
            kind: Kind::Modrinth,
            name: "test".into(),
            version: "1".into(),
            mc_version: "V201".into(),
            loader: "forge".into(),
        },
        source_dir: dir.join("work"),
        mods: vec![serde_json::from_value(old).unwrap()],
        embedded_names: Default::default(),
        embedded_mods: vec![],
        extras: vec![],
        embedded_extras: vec![],
        contains_mca: false,
    }
}

fn deps(dir: &TestDir, runtime: &tokio::runtime::Runtime) -> Deps {
    let server = crate::api::server::ServerApi::from_dir("http://127.0.0.1:1".into(), dir).unwrap();
    let http = server.http.clone();
    Deps {
        server,
        tasks: Default::default(),
        sessions: Default::default(),
        prefer_mirror: false,
        versions: dir.join("versions"),
        store: crate::content_store::Store {
            root: dir.join("dlc"),
            downloader: crate::download::Downloader { http: http.clone() },
        },
        catalog: Arc::new(Catalog::with_transport(
            Arc::new(Fixture),
            HttpTransport::new(http, false),
            dir.join("absent.db"),
        )),
        runtime: runtime.handle().clone(),
    }
}

#[test]
fn legacy_draft_search_fields() {
    let dir = TestDir::new("mod-search");
    let runtime = runtime();
    let (mut ctx, ui) = context_with_ui();
    let id = draft(&mut ctx, &dir);
    let server = FakeServer::new(vec![]);
    signed_in(&ui, &server);
    ctx.search = Handle::new(|| Ok(Search::new(Arc::new(Fixture))));
    let (error, p) = call(&ctx, &runtime, "mod_search", json!({"draft_id":id,"query":"example"}));
    assert!(!error, "{p}");
    let row = &p["projects"][0];
    assert_eq!(
        json!([row["name"], row["slug"], row["platform"], row["project_id"]]),
        json!(["Example", "example", "mr", "Ab12"])
    );
    assert!(p["issues"].is_array());
    for mut args in [json!({"query":"example"}), json!({"query":"example","draft_id":id})] {
        args["minecraft"] = json!("1.20.1");
        args["loader"] = json!("Forge");
        assert_eq!(call(&ctx, &runtime, "mod_search", args).1, p);
    }
    let (error, f) = call(
        &ctx,
        &runtime,
        "mod_search",
        json!({"draft_id":id,"platform":"mr","project_id":"Ab12"}),
    );
    assert!(!error, "{f}");
    assert_eq!(f["files"].as_array().unwrap().len(), 20);
    assert_eq!(call(&ctx, &runtime, "mod_search", files()).1, f);
    let row = &f["files"][0];
    assert_eq!(row["channel"], "Beta");
    for key in ["id", "filename", "version", "published", "url", "digests"] {
        assert!(!row[key].is_null(), "{key}");
    }
    assert!(server.hits.lock().unwrap().is_empty());
}

#[test]
fn upgrade_is_atomic_and_uses_the_full_list() {
    let dir = TestDir::new("mod-upgrade");
    let runtime = runtime();
    let (mut ctx, _) = context_with_ui();
    let id = draft(&mut ctx, &dir);
    let deps = deps(&dir, &runtime);
    let edit = |version: &str| {
        draft_mods::apply(
            &ctx.drafts,
            &id,
            &[json!({"op":"upgrade","mod":"example","version":version})],
            Some(&deps),
        )
    };
    let state = || {
        ctx.drafts
            .with(&id, |d| Ok((d.revision, d.mods_for_edit()?[0].file_id.clone())))
            .unwrap()
    };
    let before = state();
    assert!(edit("3").unwrap_err().to_string().contains("多个"));
    assert!(edit("missing").is_err());
    assert_eq!(state(), before);
    assert!(edit("latest-compatible").unwrap());
    assert_eq!(state(), (before.0 + 1, "v1".into()));
    assert!(edit("v24").unwrap());
    assert_eq!(state().1, "v24");
    assert!(edit("example-2.jar").unwrap());
    assert_eq!(state().1, "v2");
}

struct Mock<F>(F);
impl<F> Transport for Mock<F>
where
    F: Fn(&str, Value) -> anyhow::Result<Value> + Send + Sync,
{
    fn request<'a>(
        &'a self,
        p: Platform,
        method: reqwest::Method,
        path: &'a str,
        query: Vec<(String, String)>,
        body: Option<Value>,
    ) -> TransportFuture<'a> {
        Box::pin(async move {
            assert_eq!(p == Platform::CurseForge, path.starts_with("mods"));
            assert_eq!(
                method,
                if matches!(path, "mods" | "mods/files") {
                    reqwest::Method::POST
                } else {
                    reqwest::Method::GET
                }
            );
            let args = body.unwrap_or_else(|| Value::Object(query.into_iter().map(|(k, v)| (k, Value::String(v))).collect()));
            tokio::task::yield_now().await;
            (self.0)(path, args)
        })
    }
}
pub(super) fn mock(respond: impl Fn(&str, Value) -> anyhow::Result<Value> + Send + Sync + 'static) -> tools::Context {
    let (mut ctx, _) = context_with_ui();
    let transport = Arc::new(Mock(respond));
    ctx.search = Handle::new(move || Ok(Search::new(transport.clone())));
    ctx
}

fn files() -> Value {
    json!({"platform":"mr","project_id":"Ab12","minecraft":"1.20.1","loader":"forge"})
}

fn request(live: &Live, args: Value) -> Value {
    live.rpc(json!({"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"mod_search","arguments":args}}))["result"]
        .take()
}

#[test]
fn standalone_http_never_uses_the_bridge_and_reports_limits() {
    let mut ctx = mock(|path, args| {
        Ok(match path {
            "search" => {
                assert_eq!(args["query"], "Example");
                assert_eq!(args["facets"], r#"[["project_type:mod"]]"#);
                let mut p = project();
                p["description"] = json!(format!("first\n  line {}", "x".repeat(900)));
                let mut other = project();
                other["id"] = json!("Ab13");
                let mut pack = project();
                pack["project_type"] = json!("modpack");
                json!({"hits":[p,project(),pack,other],"total_hits":40})
            }
            "mods/search" => {
                assert_eq!(args["searchFilter"], "Example");
                assert_eq!(args["gameId"], "432");
                assert_eq!(args["classId"], "6");
                for key in ["gameVersion", "modLoaderType"] {
                    assert!(args.get(key).is_none());
                }
                json!({"data":[{"gameId":432,"classId":6,"id":2,"slug":"example","name":"Example","downloadCount":9},
                    {"gameId":1,"classId":6,"id":7,"slug":"other","name":"Other"}],"pagination":{"totalCount":2}})
            }
            "projects" => {
                assert_eq!(args["ids"], r#"["Ab12"]"#);
                json!([project()])
            }
            "project/Ab12/version" => {
                assert_eq!(args["loaders"], r#"["forge"]"#);
                Value::Array((0..25).rev().map(file).collect())
            }
            _ => panic!("{path}"),
        })
    });
    let (bridge, rx) = super::bridge::Bridge::new();
    ctx.bridge = bridge;
    let live = Live::with_context(ctx.clone());
    let list = live.rpc(json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}));
    let tools: Vec<_> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|v| v["name"] == "mod_search")
        .collect();
    assert_eq!(tools.len(), 1);
    assert!(tools[0]["inputSchema"]["required"].is_null());
    assert!(
        tools[0]["description"]
            .as_str()
            .unwrap()
            .contains("No local Chinese alias index")
    );
    let p = request(&live, json!({"query":" Example "}));
    assert_eq!(p["isError"], false, "{p}");
    let v = &p["structuredContent"];
    assert_eq!(v["status"], "ok");
    assert_eq!(v["target"], Value::Null);
    assert_eq!(v["truncated"], true);
    let rows = v["projects"].as_array().unwrap();
    assert_eq!(
        rows.iter().map(|p| p["project_id"].as_str().unwrap()).collect::<Vec<_>>(),
        ["Ab12", "2", "Ab13"]
    );
    assert_eq!(rows[1]["downloads"], 9);
    assert_eq!(rows[0]["downloads"], 1234);
    let summary = rows[0]["summary"].as_str().unwrap();
    assert!(summary.starts_with("first line ") && summary.len() <= 400);
    let text = p["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("project_id=Ab12") && text.contains("truncated=true"));
    let f = request(&live, files());
    assert_eq!(f["isError"], false);
    assert_eq!(f["structuredContent"]["files"][0]["id"], "v0");
    assert_eq!(f["structuredContent"]["files"].as_array().unwrap().len(), 20);
    assert!(f["content"][0]["text"].as_str().unwrap().contains("file_id=v0"));
    assert!(rx.try_recv().is_err());
    assert!(ctx.tasks.list().is_empty() && !ctx.versions.exists());
}

#[test]
fn invalid_inputs_and_draft_conflicts_stop_before_initialization() {
    let (mut ctx, ui) = context_with_ui();
    let dir = TestDir::new("search-invalid");
    let id = draft(&mut ctx, &dir);
    let attempts = Arc::new(AtomicUsize::new(0));
    let counter = attempts.clone();
    ctx.search = Handle::new(move || {
        counter.fetch_add(1, SeqCst);
        anyhow::bail!("secret")
    });
    let live = Live::with_context(ctx);
    let check = |args, code: &str| {
        let result = request(&live, args);
        assert_eq!(result["isError"], true, "{result}");
        assert_eq!(result["structuredContent"]["error"]["code"], code, "{result}");
        assert!(result["content"][0]["text"].as_str().unwrap().contains(code));
    };
    for args in [
        json!({}),
        json!({"query":""}),
        json!({"query":"  "}),
        json!({"query":1}),
        json!({"query":"x","extra":true}),
        json!({"query":"x","draft_id":null}),
        json!({"query":"x","draft_id":" "}),
        json!({"query":"x","platform":"other"}),
        json!({"query":"x","sort":"relevance"}),
        json!({"query":"x","limit":0}),
        json!({"query":"x","limit":51}),
        json!({"query":"x","limit":1.5}),
        json!({"query":"x","limit":"1"}),
        json!({"query":"x","cursor":""}),
        json!({"query":"x","loader":"forge"}),
        json!({"query":"x","minecraft":"1.20.1 OR versions:1.21"}),
        json!({"query":"x","project_id":"abc","platform":"cf"}),
        json!({"project_id":"1"}),
        json!({"platform":"cf"}),
        json!({"platform":"mr","project_id":"Ab12","minecraft":"1.20.1"}),
        json!({"project_id":"p","platform":"mr"}),
        json!({"draft_id":id,"query":"x","loader":"forge"}),
    ] {
        check(args, "invalid_arguments");
    }
    for (field, value) in [("limit", json!(5)), ("sort", json!("default")), ("cursor", json!("x"))] {
        let mut args = files();
        args[field] = value;
        check(args, "invalid_arguments");
    }
    check(json!({"query":"x","cursor":"bad"}), "invalid_cursor");
    for (p, id) in [("cf", "0"), ("cf", "-3"), ("cf", "abc"), ("mr", "a-b"), ("mr", "../")] {
        check(
            json!({"platform":p,"project_id":id,"minecraft":"1.20.1","loader":"forge"}),
            "invalid_project",
        );
    }
    for l in ["quilt", "neoforge"] {
        check(json!({"query":"x","minecraft":"1.20.1","loader":l}), "unsupported_target");
    }
    check(json!({"query":"x","draft_id":id}), "login_required");
    let server = FakeServer::new(vec![]);
    signed_in(&ui, &server);
    check(json!({"query":"x","draft_id":"gone"}), "draft_unavailable");
    check(json!({"query":"x","draft_id":id,"minecraft":"1.21.1"}), "target_conflict");
    check(
        json!({"query":"x","draft_id":id,"minecraft":"1.20.1","loader":"Fabric"}),
        "target_conflict",
    );
    assert_eq!(attempts.load(SeqCst), 0);
}

#[tokio::test]
async fn discovery_projects_use_search_metadata_and_version_only_filters() {
    let ctx = mock(|path, args| {
        Ok(match path {
            "search" => {
                assert_eq!(args["limit"], "50");
                assert_eq!(args["index"], "updated");
                assert_eq!(args["facets"], r#"[["project_type:mod"],["versions:1.19.2"]]"#);
                json!({"hits":[{"project_id":"xyz","slug":"abc.v2","title":"ABC","project_type":"mod","author":" Dev\n Name ",
                    "categories":["forge"," magic "],"date_modified":"2024-01-01","downloads":12},project()],"total_hits":2})
            }
            "mods/search" => {
                assert_eq!(args["pageSize"], "50");
                assert_eq!(args["sortField"], "3");
                assert_eq!(args["gameVersion"], "1.19.2");
                assert!(args.get("modLoaderType").is_none());
                json!({"data":[{"gameId":432,"classId":6,"id":2,"slug":"example","name":"Example",
                    "authors":[{"name":"Alice"},{"name":"Bob"}],"categories":[{"name":"Magic"}],
                    "dateModified":"2024-03-01","links":{"websiteUrl":"https://www.curseforge.com/minecraft/mc-mods/example"}}],
                    "pagination":{"totalCount":1}})
            }
            _ => panic!("unexpected metadata request {path}"),
        })
    });
    let args = json!({"query":"x","minecraft":"1.19.2","sort":"updated","limit":50});
    let v = super::mod_catalog::search(&ctx, &args).await;
    assert_eq!(v["target"], json!({"minecraft":"1.19.2","loader":null}));
    assert_eq!(v["next_cursor"], Value::Null);
    let p = &v["projects"];
    assert_eq!(p[0]["authors"], json!(["Dev Name"]));
    assert_eq!(p[0]["categories"], json!(["forge", "magic"]));
    assert_eq!(p[0]["updated_at"], "2024-01-01");
    assert_eq!(p[0]["url"], "https://modrinth.com/mod/abc.v2");
    assert_eq!(p[1]["authors"], json!(["Alice", "Bob"]));
    assert_eq!(p[1]["categories"], json!(["Magic"]));
    assert_eq!(p[1]["updated_at"], "2024-03-01");
    assert_eq!(p[1]["url"], "https://www.curseforge.com/minecraft/mc-mods/example");
    assert!(p[1]["downloads"].is_null());
    assert!(p[2]["updated_at"].is_null());
    assert_eq!(p[2]["authors"], json!([]));
    assert_eq!(p[2]["categories"], json!([]));
}

#[tokio::test]
async fn discovery_cf_window_stops_at_cap_and_bounds_metadata() {
    use crate::catalog::{Sort, search::ProjectQuery};
    let ctx = mock(|path, args| {
        assert_eq!(path, "mods/search");
        assert_eq!(args["index"], "9999");
        assert_eq!(args["pageSize"], "1");
        let names = vec![json!({"name":"x".repeat(256)}); 60];
        Ok(
            json!({"data":[{"gameId":432,"classId":6,"id":2,"slug":"example","name":"Example",
            "authors":names,"categories":names}],"pagination":{"index":9999,"totalCount":10050,"resultCount":1}}),
        )
    });
    let search = ctx.search.get().await.unwrap();
    let query = ProjectQuery {
        query: "x".into(),
        minecraft: None,
        loader: None,
        limit: 50,
    };
    let offsets = [(Platform::CurseForge, 9999)].into();
    let page = search.projects(&query, Sort::Downloads, &offsets).await;
    assert!(page[0].truncated && page[0].next.is_none());
    let hit = &page[0].items[0];
    for fields in [&hit.authors, &hit.categories] {
        assert_eq!(fields.len(), 32);
        assert_eq!(fields[0].len(), 128);
    }
}

#[tokio::test]
async fn discovery_cursor_tracks_raw_rows_and_retries_only_pending_sources() {
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let ctx = mock(move |path, args| {
        count.fetch_add(1, SeqCst);
        match path {
            "search" => {
                assert_eq!(args["limit"], "2");
                assert_eq!(args["index"], "downloads");
                match args["offset"].as_str().unwrap() {
                    "0" => Ok(json!({"hits":[project(),null],"total_hits":3})),
                    "2" => Ok(json!({"hits":[project()],"offset":2,"total_hits":3})),
                    _ => panic!("{args}"),
                }
            }
            "mods/search" => {
                assert_eq!(args["pageSize"], "2");
                assert_eq!(args["sortField"], "6");
                assert_eq!(args["index"], "0");
                Err(CatalogError::Timeout.into())
            }
            _ => panic!("{path}"),
        }
    });
    let mut args = json!({"query":"x","limit":2,"sort":"downloads"});
    let first = super::mod_catalog::search(&ctx, &args).await;
    assert_eq!(first["status"], "partial");
    assert_eq!(first["sources"][0]["skipped"], 1);
    assert_eq!(first["truncated"], true);
    args["cursor"] = first["next_cursor"].clone();
    assert!(args["cursor"].is_string());
    for (key, v) in [
        ("query", json!("y")),
        ("platform", json!("mr")),
        ("sort", json!("updated")),
        ("limit", json!(3)),
        ("minecraft", json!("1.20.1")),
    ] {
        let mut other = args.clone();
        other[key] = v;
        let err = super::mod_catalog::search(&ctx, &other).await;
        assert_eq!(err["error"]["code"], "invalid_cursor");
    }
    assert_eq!(calls.load(SeqCst), 2);
    let second = super::mod_catalog::search(&ctx, &args).await;
    assert_eq!(second["status"], "partial");
    assert_eq!(second["projects"].as_array().unwrap().len(), 1);
    args["cursor"] = second["next_cursor"].clone();
    let third = super::mod_catalog::search(&ctx, &args).await;
    assert_eq!(third["status"], "error");
    assert_eq!(third["sources"].as_array().unwrap().len(), 1);
    assert_eq!(third["sources"][0]["platform"], "cf");
    assert!(third["next_cursor"].is_null());
    assert_eq!(calls.load(SeqCst), 5);
}

#[tokio::test]
async fn discovery_single_platform_and_cache_keys_keep_sort_limit_and_offset() {
    let calls = Arc::new(AtomicUsize::new(0));
    let count = calls.clone();
    let ctx = mock(move |path, args| {
        let n = count.fetch_add(1, SeqCst);
        if n == 0 {
            assert_eq!(path, "search");
            assert_eq!(args["index"], "relevance");
            assert_eq!(args["limit"], "10");
            return Ok(json!({"hits":[],"total_hits":0}));
        }
        assert_eq!(path, "mods/search");
        assert_eq!(args["sortField"], if n == 1 { "1" } else { "6" });
        assert_eq!(args["pageSize"], if n < 3 { "10" } else { "1" });
        let index = if n == 4 { 1 } else { 0 };
        assert_eq!(args["index"], index.to_string());
        Ok(
            json!({"data":[{"gameId":432,"classId":6,"id":index+1,"slug":"example","name":"Example"}],
            "pagination":{"index":index,"totalCount":2,"resultCount":1}}),
        )
    });
    let mut args = json!({"query":"x","platform":"mr"});
    let search = super::mod_catalog::search;
    assert_eq!(search(&ctx, &args).await["status"], "empty");
    args["platform"] = json!("cf");
    let first = search(&ctx, &args).await;
    assert_eq!(first["sources"].as_array().unwrap().len(), 1);
    args["sort"] = json!("default");
    assert_eq!(search(&ctx, &args).await, first);
    args["sort"] = json!("downloads");
    assert_eq!(search(&ctx, &args).await["status"], "ok");
    args["limit"] = json!(1);
    args["cursor"] = search(&ctx, &args).await["next_cursor"].clone();
    let last = search(&ctx, &args).await;
    assert_eq!(last["projects"][0]["project_id"], "2");
    assert_eq!(last["truncated"], false);
    assert!(last["next_cursor"].is_null());
    assert_eq!(calls.load(SeqCst), 5);
}

#[tokio::test]
async fn environments_and_project_cache_are_independent() {
    let hits = Arc::new(AtomicUsize::new(0));
    let n = hits.clone();
    let ctx = mock(move |path, args| {
        let mc = match path {
            "projects" => {
                n.fetch_add(1, SeqCst);
                return Ok(json!([project()]));
            }
            "project/Ab12/version" => {
                n.fetch_add(1, SeqCst);
                return Ok(json!([file(1)]));
            }
            "mods/search" => args["gameVersion"].as_str().unwrap(),
            "search" => {
                if args["facets"].as_str().unwrap().contains("neoforge") {
                    "1.21.1"
                } else {
                    "1.20.1"
                }
            }
            _ => panic!(),
        };
        let l = args["query"]
            .as_str()
            .or(args["searchFilter"].as_str())
            .unwrap()
            .to_lowercase();
        if path == "mods/search" {
            assert_eq!(
                args["modLoaderType"],
                match l.as_str() {
                    "forge" => "1",
                    "fabric" => "4",
                    "neoforge" => "6",
                    _ => panic!(),
                }
            );
            assert_eq!(mc, if l == "neoforge" { "1.21.1" } else { "1.20.1" });
            Ok(json!({"data":[],"pagination":{"totalCount":0}}))
        } else {
            assert_eq!(
                args["facets"],
                json!([["project_type:mod"], [format!("versions:{mc}")], [format!("categories:{l}")]]).to_string()
            );
            Ok(json!({"hits":[],"total_hits":0}))
        }
    });
    for (mc, l, _) in crate::import::scanner::RUNTIMES {
        let mc = crate::import::scanner::version_label(mc);
        let args = json!({"query":l,"minecraft":mc,"loader":l.to_uppercase()});
        let v = super::mod_catalog::search(&ctx, &args).await;
        assert_eq!(v["status"], "empty");
        assert_eq!(v["target"]["loader"], l.to_lowercase());
        assert!(v["supported_targets"].as_array().unwrap().contains(&v["target"]));
        let f = json!({"platform":"mr","project_id":"Ab12","minecraft":mc,"loader":l});
        let (a, b) = tokio::join!(super::mod_catalog::search(&ctx, &f), super::mod_catalog::search(&ctx, &f));
        assert_eq!(a, b);
        assert_eq!(a["status"], if l == "forge" { "ok" } else { "empty" });
        assert_eq!(a, super::mod_catalog::search(&ctx, &f).await);
    }
    assert_eq!(hits.load(SeqCst), 4);
}

#[tokio::test]
async fn partial_and_failed_responses_are_safe_and_retriable() {
    let hits = Arc::new(AtomicUsize::new(0));
    let n = hits.clone();
    let ctx = mock(move |path, args| {
        let q = args["query"].as_str().or(args["searchFilter"].as_str()).unwrap();
        if path == "mods/search" {
            n.fetch_add(1, SeqCst);
            return Err(CatalogError::RateLimited(Platform::CurseForge, Some(3000)).into());
        }
        match q {
            "both" => anyhow::bail!("Bearer secret"),
            "timeout" => Err(CatalogError::Timeout.into()),
            _ => Ok(json!({"hits":[],"total_hits":0})),
        }
    });
    // Finish lazy startup so both futures reach the same in-flight request before the mock replies.
    ctx.search.get().await.unwrap();
    let args = json!({"query":"half"});
    let (a, b) = tokio::join!(tools::call(&ctx, "mod_search", &args), tools::call(&ctx, "mod_search", &args));
    let a = a.unwrap();
    assert_eq!(a, b.unwrap());
    assert_eq!(hits.load(SeqCst), 1);
    assert_eq!(a["isError"], false);
    assert_eq!(a["structuredContent"]["status"], "partial");
    assert_eq!(a["structuredContent"]["sources"][1]["retry_after_ms"], 3000);
    assert!(a["content"][0]["text"].as_str().unwrap().contains("rate_limited"));
    for q in ["half", "both", "timeout"] {
        let v = tools::call(&ctx, "mod_search", &json!({"query":q})).await.unwrap();
        assert_eq!(v["isError"], q != "half");
        assert!(!v.to_string().contains("secret"));
        if q == "timeout" {
            assert_eq!(v["structuredContent"]["sources"][0]["reason"], "timeout");
        }
    }
    assert_eq!(hits.load(SeqCst), 4);
}

#[tokio::test]
async fn identity_and_corrupt_files_never_become_empty() {
    for (reply, code) in [
        (json!([]), "project_not_found"),
        (
            json!([{"id":"Ab12","title":"pack","slug":"pack","project_type":"modpack"}]),
            "invalid_project",
        ),
        (
            json!([{"id":"other","title":"Example","slug":"Ab12","project_type":"mod"}]),
            "invalid_project",
        ),
    ] {
        let ctx = mock(move |path, _| {
            assert_eq!(path, "projects");
            Ok(reply.clone())
        });
        let v = super::mod_catalog::search(&ctx, &files()).await;
        assert_eq!(v["error"]["code"], code);
    }
    let mut broken = file(1);
    broken["files"][0]["url"] = json!("http://example.org/insecure");
    let mut bad_digest = file(2);
    bad_digest["files"][0]["hashes"] = json!({});
    let mut mismatches = vec![file(3), file(4), file(5), file(6)];
    mismatches[0]["project_id"] = json!("Else");
    mismatches[1]["game_versions"] = json!(["1.21.1"]);
    mismatches[2]["loaders"] = json!(["fabric"]);
    mismatches[3]["files"][0]["filename"] = json!("readme.zip");
    for (rows, status) in [
        (json!([file(0), broken, bad_digest, null]), "partial"),
        (json!([broken, bad_digest]), "error"),
        (json!({}), "error"),
        (json!(mismatches), "empty"),
    ] {
        let ctx = mock(move |path, _| {
            Ok(if path == "projects" {
                json!([project()])
            } else {
                rows.clone()
            })
        });
        let v = super::mod_catalog::search(&ctx, &files()).await;
        assert_eq!(v["status"], status, "{v}");
        if status == "partial" {
            assert_eq!(v["files"].as_array().unwrap().len(), 1);
            assert_eq!(v["sources"][0]["skipped"], 3);
            assert_eq!(v["truncated"], false);
        }
    }
}

fn cf_file(id: usize, loader: &str) -> Value {
    json!({"id":id,"modId":42,"fileName":"demo.jar","hashes":[],"fileFingerprint":123,"releaseType":1,"gameVersions":["1.20.1",loader]})
}
#[tokio::test]
async fn cf_pages_track_raw_offsets_and_completeness() {
    for mode in ["second", "stuck", "repeat", "limit", "late_failure", "unknown", "dirty"] {
        let pages = Arc::new(AtomicUsize::new(0));
        let n = pages.clone();
        let ctx = mock(move |path, args| {
            if path == "mods" {
                assert_eq!(args, json!({"modIds":[42]}));
                return Ok(json!({"data":[{"id":42,"name":"Example","slug":"example","gameId":432,"classId":6}]}));
            }
            assert_eq!(path, "mods/42/files");
            assert_eq!(args["gameVersion"], "1.20.1");
            assert_eq!(args["modLoaderType"], "1");
            let i = n.fetch_add(1, SeqCst);
            assert_eq!(args["index"], i.to_string());
            let mut row = cf_file(
                i + 1,
                if i == 0 && !matches!(mode, "late_failure" | "stuck") || mode == "limit" {
                    "Fabric"
                } else {
                    "Forge"
                },
            );
            match mode {
                "stuck" => return Ok(json!({"data":[row],"pagination":{"index":0,"totalCount":2,"resultCount":0}})),
                "repeat" => row = cf_file(1, "Fabric"),
                "unknown" => return Ok(json!({"data":[row]})),
                "dirty" => {
                    return Ok(
                        json!({"data":[cf_file(2,"Forge"),null],"pagination":{"index":0,"totalCount":2,"resultCount":2}}),
                    );
                }
                "late_failure" if i > 0 => return Err(CatalogError::Timeout.into()),
                _ => {}
            }
            Ok(json!({"data":[row],"pagination":{"index":i,"totalCount":if mode=="limit"{12}else{2},"resultCount":1}}))
        });
        let mut args = files();
        args["platform"] = json!("cf");
        args["project_id"] = json!("42");
        let v = super::mod_catalog::search(&ctx, &args).await;
        assert_eq!(
            pages.load(SeqCst),
            match mode {
                "limit" => 10,
                "stuck" | "unknown" | "dirty" => 1,
                _ => 2,
            }
        );
        assert_eq!(v["truncated"], !matches!(mode, "second" | "dirty"), "{mode} {v}");
        match mode {
            "second" => {
                assert_eq!(v["status"], "ok");
                assert_eq!(v["files"][0]["id"], "2");
            }
            "late_failure" => {
                assert_eq!(v["files"][0]["id"], "1");
                assert_eq!(v["sources"][0]["reason"], "timeout");
            }
            "stuck" | "repeat" => assert_eq!(v["sources"][0]["reason"], "pagination_stalled"),
            _ => assert_eq!(v["status"], "partial", "{mode} {v}"),
        }
    }
}

#[tokio::test]
async fn initialization_retries_and_proxy_change_replaces_caches() {
    let (mut ctx, _) = context_with_ui();
    let attempts = Arc::new(AtomicUsize::new(0));
    let n = attempts.clone();
    ctx.search = Handle::new(move || {
        if n.fetch_add(1, SeqCst) == 0 {
            anyhow::bail!("secret proxy credential");
        }
        Ok(Search::new(Arc::new(Fixture)))
    });
    let args = json!({"query":"example"});
    let err = super::mod_catalog::search(&ctx, &args).await;
    assert_eq!(err["error"]["code"], "search_unavailable");
    assert!(!err.to_string().contains("secret"));
    let (a, b) = tokio::join!(ctx.search.get(), ctx.search.get());
    let a = a.unwrap();
    assert!(Arc::ptr_eq(&a, &b.unwrap()));
    ctx.search.clone().invalidate();
    assert!(!Arc::ptr_eq(&a, &ctx.search.get().await.unwrap()));
    assert_eq!(attempts.load(SeqCst), 3);
}

#[test]
#[ignore = "Read-only live platform requests through the local MCP server"]
fn real_mod_search() {
    let (mut ctx, ui) = context_with_ui();
    ctx.search = Handle::launcher();
    let dir = TestDir::new("search-live");
    ctx.drafts = Drafts::new(dir.join("root"));
    let mut live = Live::with_context(ctx.clone());
    live.timeout = Duration::from_secs(25);
    let status =
        live.rpc(json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"launcher_status_get","arguments":{}}}));
    assert_eq!(status["result"]["isError"], false);
    eprintln!("{}", status["result"]["content"][0]["text"]);
    let mut forge = Vec::new();
    for (query, slug) in [("Create", "create"), ("Farmer's Delight", "farmers-delight")] {
        let r = request(&live, json!({"query":query}));
        let v = &r["structuredContent"];
        eprintln!("{query} {} {}", v["status"], v["sources"]);
        let mut found = false;
        for row in v["projects"].as_array().unwrap().iter().filter(|row| row["slug"] == slug) {
            found = true;
            for t in v["supported_targets"].as_array().unwrap() {
                let mut args = t.clone();
                args["project_id"] = row["project_id"].clone();
                args["platform"] = row["platform"].clone();
                let f = request(&live, args.clone());
                let f = &f["structuredContent"];
                let first = &f["files"][0];
                eprintln!(
                    "{args} {} {} {} {} {}",
                    f["status"], f["sources"], first["id"], first["filename"], first["channel"]
                );
                assert_eq!(&f["target"], t);
                if t["loader"] == "forge" && t["minecraft"] == "1.20.1" {
                    forge.push((row.clone(), f.clone()));
                }
                assert!(
                    matches!(f["status"].as_str(), Some("ok" | "empty")),
                    "{args} {}",
                    f["sources"]
                );
            }
        }
        assert!(found, "no exact slug for {query}");
    }
    // Sign in only after completing all standalone calls. Reuse the same service and
    // compare identical platform snapshots without relying on fixed file IDs.
    let server = FakeServer::new(vec![]);
    signed_in(&ui, &server);
    let id = ctx.drafts.insert_read(sample_pack(&dir), &dir.join("dlc"));
    let before = ctx.drafts.list();
    for (row, expected) in &forge {
        let r = request(
            &live,
            json!({"draft_id":id,"platform":row["platform"],"project_id":row["project_id"]}),
        );
        assert_eq!(&r["structuredContent"], expected);
    }
    assert_eq!(before, ctx.drafts.list());
    assert!(server.hits.lock().unwrap().is_empty());
    eprintln!("Verified {} draft queries against standalone results.", forge.len());
}

#[test]
fn platform_wait_releases_the_draft_and_cannot_rewrite_it() {
    let dir = TestDir::new("mod-search-wait");
    let runtime = runtime();
    let (mut ctx, ui) = context_with_ui();
    let id = draft(&mut ctx, &dir);
    let server = FakeServer::new(vec![]);
    signed_in(&ui, &server);
    let (entered, waiting) = std::sync::mpsc::channel();
    let (release, rx) = std::sync::mpsc::channel();
    let rx = Mutex::new(rx);
    ctx.search = mock(move |path, _| {
        if path == "projects" {
            entered.send(()).unwrap();
            rx.lock().unwrap().recv_timeout(Duration::from_secs(3)).unwrap();
            Ok(json!([project()]))
        } else {
            Ok(json!([file(1)]))
        }
    })
    .search;
    let drafts = ctx.drafts.clone();
    let args = json!({"platform":"mr","project_id":"Ab12","draft_id":id});
    let search = runtime.spawn(async move { super::mod_catalog::search(&ctx, &args).await });
    waiting.recv_timeout(Duration::from_secs(3)).unwrap();
    drafts
        .with(&id, |d| {
            d.summary.loader = "Fabric".into();
            Ok(())
        })
        .unwrap();
    release.send(()).unwrap();
    let out = runtime.block_on(search).unwrap();
    assert_eq!(out["target"]["loader"], "forge");
    assert_eq!(drafts.search_target(&id).unwrap().1, "Fabric");
}

#[test]
fn upgrade_requires_the_platform_digest() {
    let dir = TestDir::new("mod-upgrade-digest");
    let runtime = runtime();
    let (mut ctx, _) = context_with_ui();
    let id = draft(&mut ctx, &dir);
    ctx.drafts
        .with(&id, |d| {
            let m = &mut d.pack.as_mut().unwrap().mods[0];
            m.platform = "cf".into();
            m.project_id = "42".into();
            m.hash = "3".into();
            Ok(())
        })
        .unwrap();
    let mut deps = deps(&dir, &runtime);
    let transport = Mock(|path: &str, _: Value| -> anyhow::Result<Value> {
        Ok(match path {
            "mods" => json!({"data":[{"id":42,"gameId":432,"classId":6,"name":"Example","slug":"example"}]}),
            "mods/42/files" => {
                json!({"data":[{"modId":42,"id":75544,"fileName":"demo.jar","hashes":[{"algo":1,"value":"ab".repeat(20)}],"releaseType":1,"gameVersions":["Forge","1.20.1"]}]})
            }
            _ => panic!("{path}"),
        })
    });
    deps.catalog = Arc::new(Catalog::with_transport(
        Arc::new(transport),
        HttpTransport::new(deps.server.http.clone(), false),
        dir.join("absent.db"),
    ));
    let e = draft_mods::apply(
        &ctx.drafts,
        &id,
        &[json!({"op":"upgrade","mod":"example","version":"latest-compatible"})],
        Some(&deps),
    )
    .unwrap_err();
    assert!(e.to_string().contains("缺少平台校验值"), "{e}");
    assert_eq!(
        ctx.drafts.with(&id, |d| Ok(d.mods_for_edit()?[0].file_id.clone())).unwrap(),
        "old"
    );
}
