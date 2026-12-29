//! End-to-end install against a local fake RDI server; nothing contacts external hosts.
use super::*;
use crate::{
    catalog::transport::{HttpTransport, Transport, TransportFuture},
    content_store::Store,
    digests::{Digest, hash, murmur2},
    download::{Downloader, Source},
    tasks::Cancellation,
};
use serde_json::Value;
use std::{
    collections::HashMap,
    io::{Read, Write},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

#[path="review_tests.rs"]
mod review_tests;

static CANCEL_AT: Mutex<Vec<(String, usize)>> = Mutex::new(vec![]);
pub(super) fn cancel_at(version_id: &str) -> Option<usize> {
    CANCEL_AT.lock().unwrap().iter().find(|(v, _)| v == version_id).map(|(_, s)| *s)
}

/// Removed when dropped, also after a failed assertion.
fn temp() -> crate::test_dir::TestDir {
    crate::test_dir::TestDir::new("j4c")
}
fn sha1(bytes: &[u8]) -> String {
    use sha1::Digest as _;
    format!("{:x}", sha1::Sha1::digest(bytes))
}

#[derive(Clone)]
struct Route {
    status: u16,
    json: bool,
    body: Vec<u8>,
    delay: Duration,
}
#[derive(Clone, Default)]
struct Routes(Arc<Mutex<HashMap<String, Route>>>);
impl Routes {
    fn json(&self, path: &str, data: Value) {
        self.0.lock().unwrap().insert(
            path.into(),
            Route {
                status: 200,
                json: true,
                body: serde_json::to_vec(&json!({"code":0,"msg":"","data":data})).unwrap(),
                delay: Duration::ZERO,
            },
        );
    }
    fn file(&self, path: &str, body: Vec<u8>, delay: Duration) {
        self.0.lock().unwrap().insert(
            path.into(),
            Route {
                status: 200,
                json: false,
                body,
                delay,
            },
        );
    }
}
struct FakeServer {
    url: String,
    routes: Routes,
    log: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl FakeServer {
    fn new() -> Self {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let routes = Routes::default();
        let log = Arc::new(Mutex::new(vec![]));
        let stop = Arc::new(AtomicBool::new(false));
        let (r, l, s) = (routes.clone(), log.clone(), stop.clone());
        let thread = std::thread::spawn(move || {
            while !s.load(Ordering::Relaxed) {
                let Ok((mut stream, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(1));
                    continue;
                };
                let (r, l, s) = (r.clone(), l.clone(), s.clone());
                std::thread::spawn(move || {
                    stream.set_nonblocking(false).unwrap();
                    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                    let mut input = Vec::new();
                    let mut b = [0u8; 4096];
                    while !input.windows(4).any(|w| w == b"\r\n\r\n") {
                        match stream.read(&mut b) {
                            Ok(0) | Err(_) => return,
                            Ok(n) => input.extend_from_slice(&b[..n]),
                        }
                    }
                    let request = String::from_utf8_lossy(&input).to_string();
                    let line = request.lines().next().unwrap_or("").to_owned();
                    let mut parts = line.split(' ');
                    let method = parts.next().unwrap_or("").to_owned();
                    let path = parts.next().unwrap_or("").to_owned();
                    let auth = request.lines().any(|l| l.eq_ignore_ascii_case("authorization: bearer jwt"));
                    l.lock().unwrap().push(format!("{method} {path} {auth}"));
                    let route = r.0.lock().unwrap().get(&path).cloned().unwrap_or(Route {
                        status: 404,
                        json: false,
                        body: vec![],
                        delay: Duration::ZERO,
                    });
                    let until = Instant::now() + route.delay;
                    while Instant::now() < until && !s.load(Ordering::Relaxed) {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    let header = format!(
                        "HTTP/1.1 {} X\r\nContent-Length: {}\r\nContent-Type: {}\r\nConnection: close\r\n\r\n",
                        route.status,
                        route.body.len(),
                        if route.json {
                            "application/json"
                        } else {
                            "application/octet-stream"
                        }
                    );
                    let _ = stream.write_all(header.as_bytes());
                    if method != "HEAD" {
                        let _ = stream.write_all(&route.body);
                    }
                });
            }
        });
        Self {
            url,
            routes,
            log,
            stop,
            thread: Some(thread),
        }
    }
    fn gets(&self, path: &str) -> usize {
        self.log
            .lock()
            .unwrap()
            .iter()
            .filter(|l| l.starts_with(&format!("GET {path} ")))
            .count()
    }
}
impl Drop for FakeServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.thread.take().unwrap().join().unwrap();
    }
}

struct FakeCatalog(Arc<Mutex<Vec<String>>>, Value);
impl Transport for FakeCatalog {
    fn request<'a>(
        &'a self,
        p: crate::catalog::Platform,
        _: reqwest::Method,
        path: &'a str,
        _: Vec<(String, String)>,
        body: Option<Value>,
    ) -> TransportFuture<'a> {
        Box::pin(async move {
            self.0.lock().unwrap().push(format!("{p:?}:{path}:{}", body.unwrap_or_default()));
            Ok(self.1.clone())
        })
    }
}

/// A tar.zst built from (path, bytes) pairs.
fn tar_zst(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut builder = tar::Builder::new(Vec::new());
    for (path, data) in files {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        builder.append_data(&mut header, path, *data).unwrap();
    }
    zstd::encode_all(&builder.into_inner().unwrap()[..], 3).unwrap()
}

const PACK: &str = "6610000000000000000000ab";
struct Env {
    server: FakeServer,
    deps: Deps,
    _runtime: tokio::runtime::Runtime,
    catalog_calls: Arc<Mutex<Vec<String>>>,
    /// Last field, so the folder goes after the runtime and the deps that use it.
    data: crate::test_dir::TestDir,
}
const MR_JAR: &[u8] = b"modrinth jar";
const CF_JAR: &[u8] = b"curseforge jar";
const CF2_JAR: &[u8] = b"untrusted curseforge jar";
const RES: &[u8] = b"resource pack";

fn publish(server: &FakeServer, version: &str, files: &[(&str, &[u8])], metadata: Value) -> Vec<u8> {
    let archive = if files.is_empty() { vec![] } else { tar_zst(files) };
    let base = format!("/modpack/{PACK}/version/{version}");
    let mut m = manifest::ClientManifest {
        modpack_id: PACK.into(),
        version: version.into(),
        revision: String::new(),
        files: files
            .iter()
            .map(|(p, b)| FileEntry {
                path: p.to_string(),
                size: b.len() as u64,
                sha1: sha1(b),
                side: None,
            })
            .collect(),
        empty_client_pack: files.is_empty(),
        client_archive_size: archive.len() as u64,
        client_archive_sha1: (!files.is_empty()).then(|| sha1(&archive)),
    };
    m.revision = m.content_revision();
    let mut snap = InstallSnapshot {
        publication_id: metadata["publicationId"].as_str().map(str::to_owned),
        modpack_id: PACK.into(),
        version: version.into(),
        status: metadata["status"].as_str().unwrap_or("OK").into(),
        mc_ver: "V211".into(),
        modloader: "neoforge".into(),
        manifest: m,
        install_revision: String::new(),
        mods: serde_json::from_value(metadata["mods"].clone()).unwrap_or_default(),
        client_extras: serde_json::from_value(metadata["clientExtras"].clone()).unwrap_or_default(),
    };
    snap.install_revision = snap.revision();
    server.routes.json(&format!("{base}/install-snapshot"), json!(snap));
    server.routes.file(&format!("{base}/client"), archive.clone(), Duration::ZERO);
    archive
}

fn env(version: &str) -> Env {
    let server = FakeServer::new();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let data = temp();
    let url = &server.url;
    let mr_hash = sha1(MR_JAR);
    let cf_hash = murmur2(CF_JAR).to_string();
    let cf2_hash = murmur2(CF2_JAR).to_string();
    let res_hash = sha1(RES);
    server.routes.json(
        "/modpack/infos",
        json!([{"id":PACK,"name":"测试包","mcVer":"V211","modloader":"neoforge"}]),
    );
    let metadata = json!({"name":version,"status":"OK","totalSize":2048,"time":1,"modpackId":PACK,"changelog":"",
    "mods":[
        {"platform":"mr","projectId":"a","slug":"alpha","fileId":"1","hash":mr_hash,"side":"BOTH",
         "downloadUrls":[format!("{url}/files/alpha.jar")]},
        {"platform":"cf","projectId":"2","slug":"beta","fileId":"200","hash":cf_hash,"side":"CLIENT",
         "downloadUrls":[format!("{url}/files/beta.jar")]},
        {"platform":"cf","projectId":"3","slug":"gamma","fileId":"300","hash":cf2_hash,"side":"BOTH"},
        {"platform":"mr","projectId":"s","slug":"server-only","fileId":"9","hash":"9".repeat(40),"side":"SERVER"}
    ],
    "clientExtras":[
        {"platform":"Modrinth","type":"ResPack","projectId":"r","fileId":"1","slug":"res","hash":res_hash,
         "side":"Client","downloadUrls":[format!("{url}/files/res.zip")]},
        {"platform":"Modrinth","type":"ShaderPack","projectId":"k","fileId":"1","slug":"kept","hash":"b".repeat(40),
         "side":"Both","path":"shaderpacks/kept.zip","downloadUrls":[format!("{url}/files/never.zip")]}
    ]});
    publish(
        &server,
        version,
        &[
            ("options.txt", b"fov:0.5\r\nlang:en_us"),
            ("config/中文.json", b"{}"),
            ("shaderpacks/kept.zip", b"from the pack"),
        ],
        metadata,
    );
    server.routes.file("/files/alpha.jar", MR_JAR.to_vec(), Duration::ZERO);
    server.routes.file("/files/beta.jar", CF_JAR.to_vec(), Duration::ZERO);
    server
        .routes
        .file(&format!("/mod/download/gamma_cf_{cf2_hash}.jar"), CF2_JAR.to_vec(), Duration::ZERO);
    server.routes.file("/files/res.zip", RES.to_vec(), Duration::ZERO);
    let calls = Arc::new(Mutex::new(vec![]));
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let catalog = Catalog::with_transport(
        Arc::new(FakeCatalog(
            calls.clone(),
            json!({"data":[{"id":300,"modId":3,"fileName":"gamma.jar","displayName":"Gamma","fileLength":24,
            "releaseType":1,"fileDate":"2026-01-01T00:00:00Z","gameVersions":["1.21.1","NeoForge"],
            "fileFingerprint":cf2_hash.parse::<u64>().unwrap(),"hashes":[],
            "downloadUrl":"https://127.0.0.1:1/gamma.jar","dependencies":[]}]}),
        )),
        HttpTransport::new(http.clone(), false),
    );
    let mut server_api = ServerApi::with_token(url, "jwt");
    server_api.clients = server_api.clients.with_api(http.clone());
    let deps = Deps {
        server: server_api,
        tasks: Default::default(),
        store: Store {
            root: data.join("dlc"),
            downloader: Downloader { http },
        },
        catalog: Arc::new(catalog),
        runtime: runtime.handle().clone(),
        versions: data.join("mc").join("versions"),
        prefer_mirror: true,
        sessions: Default::default(),
    };
    Env {
        server,
        deps,
        _runtime: runtime,
        catalog_calls: calls,
        data,
    }
}
fn wait(deps: &Deps, id: &str) -> Value {
    let until = Instant::now() + Duration::from_secs(30);
    while deps.tasks.running() && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
    deps.tasks.snapshot(id).unwrap()
}
fn request(version: &str, extras: bool) -> InstallRequest {
    InstallRequest {
        update: Update::default(),
        modpack_id: PACK.to_uppercase(),
        version: version.into(),
        include_extras: extras,
    }
}
fn hidden(versions: &Path) -> Vec<String> {
    std::fs::read_dir(versions)
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().into_owned())
                .filter(|n| n.starts_with('.'))
                .collect()
        })
        .unwrap_or_default()
}

#[test]
fn offline_dm_rejects_another_origin_version_modified_mod_or_receipt() -> Result<()> {
    let e = env("1.0");
    let id = start(&e.deps, request("1.0", true))?;
    assert_eq!(wait(&e.deps, &id)["status"], 2);
    let versions = &e.deps.versions;
    let root = versions.join(version_id(PACK, "1.0"));
    let pack = serde_json::from_value(json!({"id":PACK, "name":"测试包"}))?;
    let source = dm_cache::source(&e.deps.server)?;
    assert!(dm_cache::lookup(versions, &source, PACK, "1.0").is_err());
    let mut mods = diff::exact(&root, PACK, "1.0")?.unwrap().launch_mods;
    mods[0].download_urls.clear();
    dm_cache::remember(&root, source.clone(), &pack, "1.0", &mods)?;
    let (_, base) = dm_cache::lookup(versions, &source, PACK, "1.0")?;
    mods[0].hash.push('0');
    assert!(dm_cache::remember(&root, source.clone(), &pack, "1.0", &mods).is_err());
    assert!(dm_cache::lookup(versions, &source, PACK, "1.0").is_err());
    dm_cache::remember(&root, source.clone(), &pack, "1.0", &base.launch_mods)?;
    dm_cache::verify_mods(&root, &base)?;
    assert!(dm_cache::lookup(versions, "other", PACK, "1.0").is_err());
    assert!(dm_cache::lookup(versions, &source, PACK, "2.0").is_err());
    std::fs::write(root.join(&base.official_mods[0].relative_path), b"changed")?;
    assert!(dm_cache::verify_mods(&root, &base).is_err());
    std::fs::write(root.join(diff::BASELINE), b"{}")?;
    assert!(dm_cache::lookup(versions, &source, PACK, "1.0").is_err());
    Ok(())
}

#[test]
fn installs_room_pack_with_extras_and_kotlin_layout() {
    let e = env("1.0");
    assert_eq!(state(&e.deps, PACK, "1.0"), State::Missing);
    let id = start(&e.deps, request("1.0", true)).unwrap();
    let snap = wait(&e.deps, &id);
    assert_eq!(snap["status"], 2, "{snap}");
    assert!(snap["title"].as_str().unwrap().contains("测试包"));
    let rows: Vec<_> = snap["rows"].as_array().unwrap().iter().map(|r| r["title"].clone()).collect();
    assert_eq!(rows.len(), 8);
    assert_eq!(rows[1], "检查整合包文件");
    assert!(snap["rows"].as_array().unwrap().iter().all(|r| r["status"] == 2));
    let dir = e.deps.versions.join(format!("{PACK}_1.0"));
    assert_eq!(state(&e.deps, PACK, "1.0"), State::Installed);
    let read = |p: &str| std::fs::read(dir.join(p)).unwrap();
    assert_eq!(
        String::from_utf8(read("options.txt")).unwrap(),
        "fov:0.5\r\nlang:zh_cn\r\ndarkMojangStudiosBackground:true\r\nforceUnicodeFont:true"
    );
    assert_eq!(read("config/fancymenu/options.txt"), FANCYMENU_OPTIONS);
    assert_eq!(read("config/中文.json"), b"{}");
    assert_eq!(read(&format!("mods/alpha_mr_{}.jar", sha1(MR_JAR))), MR_JAR);
    assert_eq!(read(&format!("mods/beta_cf_{}.jar", murmur2(CF_JAR))), CF_JAR);
    assert_eq!(read(&format!("mods/gamma_cf_{}.jar", murmur2(CF2_JAR))), CF2_JAR);
    assert_eq!(std::fs::read_dir(dir.join("mods")).unwrap().count(), 3, "server mod skipped");
    assert_eq!(read(&format!("resourcepacks/res_mr_{}.zip", sha1(RES))), RES);
    assert_eq!(read("shaderpacks/kept.zip"), b"from the pack", "an existing file is kept");
    assert_eq!(e.server.gets("/files/never.zip"), 0);
    assert!(hidden(&e.deps.versions).is_empty());
    // One CurseForge lookup, only for the mod without a URL.
    let calls = e.catalog_calls.lock().unwrap().clone();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert!(calls[0].contains("300") && !calls[0].contains("200"));
    assert!(
        e.server.log.lock().unwrap().iter().any(|l| l.contains("/client true")),
        "the archive request carries the login token"
    );
    // The archive is fetched into the cache, not linked into the pack.
    assert!(!dir.join(format!("{PACK}_1.0.client-pack")).exists());

    let baseline: InstalledManifest = serde_json::from_slice(&read(".rdi/installed-manifest.json")).unwrap();
    baseline.validate(PACK, "1.0").unwrap();
    assert_eq!(baseline.official_mods.len(), 3);
    assert_eq!(baseline.official_extras.len(), 1);
    assert_eq!(baseline.skipped_extra_paths, ["shaderpacks/kept.zip"]);
    std::fs::write(dir.join("marker"), b"old").unwrap();
    let before = e.server.gets(&format!("/modpack/{PACK}/version/1.0/client"));
    let id = start(&e.deps, request("1.0", false)).unwrap();
    assert_eq!(wait(&e.deps, &id)["status"], 3);
    assert_eq!(read("marker"), b"old");
    std::fs::rename(&dir, e.data.join("preserved")).unwrap();
    let id = start(&e.deps, request("1.0", false)).unwrap();
    assert_eq!(wait(&e.deps, &id)["status"], 2);
    assert!(!dir.join("marker").exists());
    assert!(!dir.join("resourcepacks").exists(), "extras off");
    assert_eq!(e.server.gets(&format!("/modpack/{PACK}/version/1.0/client")), before);
    assert_eq!(e.catalog_calls.lock().unwrap().len(), 1, "cached mod needs no lookup");
    assert!(hidden(&e.deps.versions).is_empty());
    let _ = &e.data;
}

#[test]
fn second_start_returns_running_task_and_cancel_leaves_no_folder() {
    let e = env("2.0");
    let path = format!("/modpack/{PACK}/version/2.0/client");
    let body = e.server.routes.0.lock().unwrap()[&path].body.clone();
    e.server.routes.file(&path, body, Duration::from_secs(20));
    let id = start(&e.deps, request("2.0", true)).unwrap();
    assert_eq!(start(&e.deps, request("2.0", true)).unwrap(), id);
    assert_eq!(state(&e.deps, PACK, "2.0"), State::Installing(id.clone()));
    let until = Instant::now() + Duration::from_secs(10);
    while e.server.gets(&path) == 0 && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
    e.deps.tasks.cancel(&id);
    let snap = wait(&e.deps, &id);
    assert_eq!(snap["status"], 4);
    assert_eq!(state(&e.deps, PACK, "2.0"), State::Missing);
    assert!(!e.deps.versions.join(format!("{PACK}_2.0")).exists());
    assert!(hidden(&e.deps.versions).is_empty());
}

#[test]
fn cancel_at_every_step_keeps_older_install() {
    for step in 0..STEPS.len() {
        let version = format!("c{step}");
        let e = env(&version);
        let dir = e.deps.versions.join(format!("{PACK}_old"));
        std::fs::create_dir_all(dir.join("mods")).unwrap();
        std::fs::write(dir.join("marker"), b"old").unwrap();
        CANCEL_AT.lock().unwrap().push((format!("{PACK}_{version}"), step));
        let id = start(&e.deps, request(&version, true)).unwrap();
        let snap = wait(&e.deps, &id);
        assert_eq!(snap["status"], 4, "step {step}: {snap}");
        assert_eq!(std::fs::read(dir.join("marker")).unwrap(), b"old", "step {step}");
        assert!(hidden(&e.deps.versions).is_empty(), "step {step}");
    }
}

#[test]
fn failure_leaves_no_version_dir_and_older_install_survives() {
    let e = env("3.0");
    e.server.routes.file("/files/alpha.jar", b"tampered".to_vec(), Duration::ZERO);
    let id = start(&e.deps, request("3.0", true)).unwrap();
    let snap = wait(&e.deps, &id);
    assert_eq!(snap["status"], 3, "{snap}");
    assert!(!e.deps.versions.join(format!("{PACK}_3.0")).exists());
    assert!(hidden(&e.deps.versions).is_empty());

    let dir = e.deps.versions.join(format!("{PACK}_3.0"));
    std::fs::create_dir_all(dir.join("mods")).unwrap();
    std::fs::write(dir.join("marker"), b"old").unwrap();
    let id = start(&e.deps, request("3.0", true)).unwrap();
    assert_eq!(wait(&e.deps, &id)["status"], 3);
    assert_eq!(std::fs::read(dir.join("marker")).unwrap(), b"old");
}

#[test]
fn running_game_blocks_commit_and_unbuilt_version_is_refused() {
    let e = env("4.0");
    e.deps.sessions.admit("测试", &format!("{PACK}_4.0"), false).unwrap();
    let id = start(&e.deps, request("4.0", false)).unwrap();
    let snap = wait(&e.deps, &id);
    assert_eq!(snap["error"], "整合包正在运行，不能安装");
    assert!(!e.deps.versions.join(format!("{PACK}_4.0")).exists());
    assert!(hidden(&e.deps.versions).is_empty());

    publish(&e.server, "5.0", &[], json!({"status":"BUILDING"}));
    assert!(
        start(&e.deps, request("5.0", false))
            .unwrap_err()
            .to_string()
            .contains("尚未构建完成")
    );
    assert!(start(&e.deps, request("../x", false)).is_err());
}

#[test]
fn leftovers_older_than_the_run_are_removed() {
    let versions = temp();
    let backup = format!(".replaced-v-{}", uuid::Uuid::now_v7());
    let older = format!(".installing-v-{}", uuid::Uuid::now_v7());
    let other = format!(".installing-w-{}", uuid::Uuid::now_v7());
    std::thread::sleep(Duration::from_millis(2));
    let run = uuid::Uuid::now_v7().to_string();
    std::thread::sleep(Duration::from_millis(2));
    let newer = format!(".replaced-v-{}", uuid::Uuid::now_v7());
    for d in [&backup, &older, &other, &newer] {
        std::fs::create_dir_all(versions.join(d).join("mods")).unwrap();
    }
    remove_leftovers(&versions, "v", &run);
    assert!(versions.join(&backup).exists());
    assert!(!versions.join(&older).exists());
    assert!(versions.join(&other).exists());
    assert!(versions.join(&newer).exists());
}

#[test]
fn options_merge_matches_kotlin() {
    let o = option_overrides("V211");
    assert_eq!(
        merge_options("", &o),
        "darkMojangStudiosBackground:true\nlang:zh_cn\nforceUnicodeFont:true"
    );
    let j4a: Value = serde_json::from_str(include_str!("../../protocol/fixtures/j4a.json")).unwrap();
    for (version, expected) in j4a["options"].as_object().unwrap() {
        assert_eq!(merge_options("", &option_overrides(version)), expected.as_str().unwrap());
    }
    assert_eq!(
        merge_options("a:1\n:x\nlang:en\n", &o),
        "a:1\n:x\nlang:zh_cn\n\ndarkMojangStudiosBackground:true\nforceUnicodeFont:true"
    );
    assert_eq!(
        merge_options("lang:en", &option_overrides("V071")),
        "lang:zh_CN\nforceUnicodeFont:true"
    );
}

// ---- archive reader ----

fn raw_tar(entries: &[(&str, u8, u64, &[u8])]) -> Vec<u8> {
    let mut out = vec![];
    for (name, kind, size, data) in entries {
        let mut h = tar::Header::new_ustar();
        // Raw name bytes: the builder refuses hostile names, which these tests need.
        h.as_mut_bytes()[..name.len()].copy_from_slice(name.as_bytes());
        h.set_entry_type(tar::EntryType::new(*kind));
        h.set_size(*size);
        h.set_mode(0o644);
        h.set_cksum();
        out.extend_from_slice(h.as_bytes());
        out.extend_from_slice(data);
        let pad = (512 - data.len() % 512) % 512;
        out.extend(std::iter::repeat_n(0u8, pad));
    }
    out.extend([0u8; 1024]);
    out
}
/// The folder guard comes back too, so `out` lives as long as the caller keeps it.
fn extract_bytes(bytes: Vec<u8>) -> (crate::test_dir::TestDir, PathBuf, Result<()>) {
    let dir = temp();
    let file = dir.join("pack");
    std::fs::write(&file, bytes).unwrap();
    let out = dir.join("out");
    std::fs::create_dir(&out).unwrap();
    let result = archive::extract(&file, &out, &Cancellation::default(), &|_, _, _| {});
    (dir, out, result)
}
fn rejected(bytes: Vec<u8>, message: &str) {
    let (_dir, _, result) = extract_bytes(bytes);
    let error = format!("{:#}", result.unwrap_err());
    assert!(error.contains(message), "{error} should contain {message}");
}

#[test]
fn archive_rejections_match_kotlin() {
    let z = |e: &[(&str, u8, u64, &[u8])]| zstd::encode_all(&raw_tar(e)[..], 1).unwrap();
    for kind in *b"12346" {
        rejected(z(&[("a", kind, 0, b"")]), "不支持的文件类型");
    }
    rejected(z(&[("../evil", b'0', 1, b"x")]), "非法整合包文件路径");
    rejected(z(&[("C:/evil", b'0', 1, b"x")]), "非法整合包文件路径");
    rejected(z(&[("a/b:c", b'0', 1, b"x")]), "非法整合包文件路径");
    rejected(z(&[("Mods/A.jar", b'0', 1, b"x"), ("mods/a.jar", b'0', 1, b"y")]), "重复文件路径");
    rejected(z(&[("mods", b'0', 1, b"x"), ("mods/a.jar", b'0', 1, b"y")]), "文件与目录路径冲突");
    // Declared size larger than the data: the stream ends inside the entry.
    let mut short = raw_tar(&[("a", b'0', 600, b"abc")]);
    short.truncate(512 + 512);
    rejected(zstd::encode_all(&short[..], 1).unwrap(), "截断");
    rejected(z(&[("big", b'0', archive::MODPACK_LIMITS.entry + 1, b"")]), "单文件解压大小超过");
    let mut long = vec![];
    for _ in 0..17 {
        long.push(("././@LongLink", b'L', 4, b"abc\0".as_slice()));
    }
    // The tar reader itself refuses two long names in a row; the raw guard's layer limit is
    // checked on the bounded stream alone.
    assert!(extract_bytes(z(&long)).2.is_err());
    let raw = raw_tar(&long);
    let mut bounded = archive::bounded_for_test(&raw[..], archive::MODPACK_LIMITS, Cancellation::default());
    let error = std::io::copy(&mut bounded, &mut std::io::sink()).unwrap_err();
    assert!(error.to_string().contains("元数据层数过多"), "{error}");
    rejected(z(&[("././@LongLink", b'L', 2 * 1024 * 1024, b"")]), "元数据过大");

    // ZIP: same path rules, Chinese names read.
    let mut zip_bytes = std::io::Cursor::new(vec![]);
    {
        let mut zip = zip::ZipWriter::new(&mut zip_bytes);
        zip.start_file("config/中文.txt", zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(b"ok").unwrap();
        zip.finish().unwrap();
    }
    let (_dir, out, result) = extract_bytes(zip_bytes.into_inner());
    result.unwrap();
    assert_eq!(std::fs::read(out.join("config/中文.txt")).unwrap(), b"ok");
}

#[test]
fn archive_limits_count_entries_and_total() {
    let dir = temp();
    let file = dir.join("pack");
    std::fs::write(
        &file,
        zstd::encode_all(&raw_tar(&[("a", b'0', 3, b"abc"), ("b", b'0', 3, b"def")])[..], 1).unwrap(),
    )
    .unwrap();
    let limits = |entry, total, entries| archive::Limits { entry, total, entries };
    let run = |l| archive::for_each(&file, l, &Cancellation::default(), &mut |_, _| Ok(()));
    assert!(format!("{:#}", run(limits(10, 100, 1)).unwrap_err()).contains("文件数量超过"));
    assert!(format!("{:#}", run(limits(10, 5, 10)).unwrap_err()).contains("总解压大小超过"));
    run(limits(10, 6, 2)).unwrap();
}

#[cfg(unix)]
#[test]
fn archive_refuses_symbolic_link_on_target_path() {
    let (_dir, out, _) = extract_bytes(tar_zst(&[("x", b"1")]));
    let elsewhere = temp();
    std::os::unix::fs::symlink(&elsewhere, out.join("mods")).unwrap();
    let file = out.parent().unwrap().join("pack");
    std::fs::write(&file, tar_zst(&[("mods/a.jar", b"1")])).unwrap();
    let error = archive::extract(&file, &out, &Cancellation::default(), &|_, _, _| {}).unwrap_err();
    assert!(format!("{error:#}").contains("符号链接"));
    assert!(!elsewhere.join("a.jar").exists());
}
#[cfg(windows)]
#[test]
fn archive_refuses_symbolic_link_on_target_path() {
    let (_dir, out, _) = extract_bytes(tar_zst(&[("x", b"1")]));
    let elsewhere = temp();
    // Creating a directory link may need developer mode; a junction-free machine skips the check.
    if std::os::windows::fs::symlink_dir(&elsewhere, out.join("mods")).is_err() {
        eprintln!("symlink_dir unavailable, skipped");
        return;
    }
    let file = out.parent().unwrap().join("pack");
    std::fs::write(&file, tar_zst(&[("mods/a.jar", b"1")])).unwrap();
    let error = archive::extract(&file, &out, &Cancellation::default(), &|_, _, _| {}).unwrap_err();
    assert!(format!("{error:#}").contains("符号链接"));
    assert!(!elsewhere.join("a.jar").exists());
}

// ---- Store::fetch ----

#[test]
fn fetch_hit_mismatch_and_single_flight() {
    let server = FakeServer::new();
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let body = vec![7u8; 300_000];
    server.routes.file("/pack", body.clone(), Duration::from_millis(300));
    server.routes.file("/bad", b"other".to_vec(), Duration::ZERO);
    let cache = temp();
    let store = Store {
        root: cache.join("dlc"),
        downloader: Downloader {
            http: reqwest::Client::builder().no_proxy().build().unwrap(),
        },
    };
    let req = |path: &str, sha: &str| Request {
        id: "pack".into(),
        relative_path: "pack.client-pack".into(),
        size: None,
        digests: vec![Digest::new(Algorithm::Sha1, sha).unwrap()],
        sources: vec![Source {
            url: format!("{}{path}", server.url),
            ..Default::default()
        }],
    };
    let good = req("/pack", &sha1(&body));
    let c = Cancellation::default();
    // Requests one fetch makes (a probe plus the body), measured on a separate cache.
    let alone_cache = temp();
    let alone = Store {
        root: alone_cache.join("dlc"),
        ..store.clone()
    };
    runtime.block_on(alone.fetch(&good, &c, &|_| {})).unwrap();
    let per_fetch = server.gets("/pack");
    assert!(per_fetch >= 1);
    let (a, b) = runtime.block_on(async { tokio::join!(store.fetch(&good, &c, &|_| {}), store.fetch(&good, &c, &|_| {})) });
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_eq!(a.path, b.path);
    assert_eq!(a.path, store.cache_path(&good.digests[0]));
    assert_eq!(server.gets("/pack"), 2 * per_fetch, "single flight");
    assert_eq!(hash(&a.path, Algorithm::Sha1, &c).unwrap(), sha1(&body));
    runtime.block_on(store.fetch(&good, &c, &|_| {})).unwrap();
    assert_eq!(server.gets("/pack"), 2 * per_fetch, "cache hit");
    let bad = req("/bad", &sha1(b"expected"));
    assert!(runtime.block_on(store.fetch(&bad, &c, &|_| {})).is_err());
    assert!(!store.cache_path(&bad.digests[0]).exists());
}

#[test]
fn only_application_json_is_rejected_as_a_download() {
    use crate::download::json_response;
    assert!(json_response(Some("application/json")));
    assert!(json_response(Some("Application/JSON; charset=utf-8")));
    assert!(!json_response(Some("application/x-amz-json-1.0")), "forgecdn zip");
    assert!(!json_response(Some("application/octet-stream")));
    assert!(!json_response(None));
}

#[test]
fn empty_client_does_not_download_an_archive() {
    let e = env("empty");
    publish(&e.server, "empty", &[], json!({}));
    let id = start(&e.deps, request("empty", false)).unwrap();
    let snap = wait(&e.deps, &id);
    assert_eq!(snap["status"], 2, "{snap}");
    assert_eq!(e.server.gets(&format!("/modpack/{PACK}/version/empty/client")), 0);
    assert!(e.deps.versions.join(format!("{PACK}_empty/.rdi/installed-manifest.json")).is_file());
}

#[test]
fn layered_upload_archives_prefer_client_overrides_and_skip_server_files() {
    let dir = temp();
    let file = dir.join("upload.tar.zst");
    std::fs::write(
        &file,
        tar_zst(&[
            ("manifest.json", b"{}"),
            ("overrides/config/a.json", b"common"),
            ("client-overrides/config/a.json", b"client"),
            ("overrides/config/b.json", b"b"),
            ("server/server.properties", b"motd=x"),
            ("overrides/server-overrides/x.txt", b"x"),
            ("resourcepacks/r.zip", b"r"),
            ("loose.txt", b"not a pack file"),
        ]),
    )
    .unwrap();
    let out = dir.join("out");
    std::fs::create_dir(&out).unwrap();
    archive::extract_layered(&file, &out, &Cancellation::default(), &|_, _, _| {}).unwrap();
    let read = |p: &str| std::fs::read(out.join(p)).ok();
    assert_eq!(read("config/a.json").as_deref(), Some(b"client".as_slice()));
    assert_eq!(read("config/b.json").as_deref(), Some(b"b".as_slice()));
    assert_eq!(read("resourcepacks/r.zip").as_deref(), Some(b"r".as_slice()));
    assert_eq!(
        read("server-overrides/x.txt").as_deref(),
        Some(b"x".as_slice()),
        "only a leading server folder is the server's"
    );
    for gone in ["manifest.json", "server/server.properties", "server.properties", "loose.txt"] {
        assert!(read(gone).is_none(), "{gone}");
    }

    // Two files on one path and layer are refused, as in the flat archive.
    let twice = dir.join("twice.tar.zst");
    std::fs::write(&twice, tar_zst(&[("overrides/A.txt", b"1"), ("overrides/a.txt", b"2")])).unwrap();
    let out = dir.join("out2");
    std::fs::create_dir(&out).unwrap();
    let error = archive::extract_layered(&twice, &out, &Cancellation::default(), &|_, _, _| {}).unwrap_err();
    assert!(error.to_string().contains("客户端整合包包含重复文件路径"), "{error}");
}

#[test]
fn an_upload_archive_installs_locally_inside_the_upload_task() {
    let e = env("1.0");
    let file = e.data.join("upload.tar.zst");
    std::fs::write(
        &file,
        tar_zst(&[
            ("overrides/options.txt", b"lang:en_us"),
            ("client-overrides/config/c.json", b"client"),
            ("server/config/s.json", b"server"),
        ]),
    )
    .unwrap();
    let mr_hash = sha1(MR_JAR);
    let alpha = mods::Mod {
        platform: "mr".into(),
        project_id: "a".into(),
        slug: "alpha".into(),
        file_id: "1".into(),
        hash: mr_hash.clone(),
        side: mods::Side::Both,
        download_urls: vec![format!("{}/files/alpha.jar", e.server.url)],
        client_only_override: false,
        client_override_replaced: false,
    };
    let server_only = mods::Mod {
        slug: "server-only".into(),
        hash: "9".repeat(40),
        side: mods::Side::Server,
        ..alpha.clone()
    };
    let request = LocalInstall {
        modpack_id: PACK.to_uppercase(),
        version: "2.0".into(),
        mc_version: "V211".into(),
        fabric: false,
        mods: vec![alpha.clone(), server_only],
        extras: vec![],
        archive: file.clone(),
        embedded_names: [(alpha.file_name(), "mods/Alpha-1.0.jar".to_owned())].into(),
    };
    let worker = e.deps.clone();
    let id = e.deps.tasks.submit(
        &e.deps.runtime,
        "上传并安装整合包".into(),
        "upload-test".into(),
        move |ctx| install_local(&worker, &ctx, request),
    );
    let snap = wait(&e.deps, &id);
    assert_eq!(snap["status"], 2, "{snap}");
    assert_eq!(snap["rows"].as_array().unwrap().len(), 1, "no step rows of its own");
    let dir = e.deps.versions.join(format!("{PACK}_2.0"));
    let read = |p: &str| std::fs::read(dir.join(p)).ok();
    assert_eq!(
        read("mods/Alpha-1.0.jar").as_deref(),
        Some(MR_JAR),
        "an embedded mod keeps its name in the pack"
    );
    assert_eq!(std::fs::read_dir(dir.join("mods")).unwrap().count(), 1, "the server mod stays out");
    assert_eq!(read("config/c.json").as_deref(), Some(b"client".as_slice()));
    assert!(read("config/s.json").is_none());
    assert_eq!(read("config/fancymenu/options.txt").as_deref(), Some(FANCYMENU_OPTIONS));
    assert!(String::from_utf8(read("options.txt").unwrap()).unwrap().contains("lang:zh_cn"));
    assert_eq!(
        e.server.gets(&format!("/modpack/{PACK}/version/2.0/client")),
        0,
        "nothing is downloaded from master"
    );
    assert!(hidden(&e.deps.versions).is_empty());
    assert!(file.is_file(), "the caller removes the archive");
}

#[test]
fn local_mod_names_follow_kotlin_target_relative_path() {
    let m = mods::Mod {
        platform: "mr".into(),
        project_id: "p".into(),
        slug: "true-ending".into(),
        file_id: "1".into(),
        hash: "a".repeat(40),
        side: mods::Side::Both,
        download_urls: vec![],
        client_only_override: false,
        client_override_replaced: false,
    };
    let embedded: BTreeMap<String, String> = [(m.file_name(), "mods/TrueEnding.jar".to_owned())].into();
    assert_eq!(local_mod_name(&m, &embedded), m.file_name(), "an alias slug keeps the store name");
    let plain = mods::Mod { slug: "plain".into(), ..m };
    let embedded: BTreeMap<String, String> = [(plain.file_name(), "mods\\sub\\Plain 1.0.jar".to_owned()), ("x".into(), " ".into())].into();
    assert_eq!(local_mod_name(&plain, &embedded), "Plain 1.0.jar");
    assert_eq!(local_mod_name(&plain, &BTreeMap::new()), plain.file_name());
}

fn noisy(len: usize) -> Vec<u8> {
    let mut state = 12345678u32;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state as u8
        })
        .collect()
}

#[test]
fn legacy_sibling_reuses_renamed_bytes_and_only_downloads_a_small_delta() {
    let e = env("next");
    let old = e.deps.versions.join(format!("{PACK}_old"));
    std::fs::create_dir_all(old.join("mods")).unwrap();
    let large = noisy(1024 * 1024);
    std::fs::write(old.join("mods/old.jar"), &large).unwrap();
    let change = b"changed";
    let archive = publish(
        &e.server,
        "next",
        &[("mods/new.jar", &large), ("config/new.json", change), ("config/copy.json", change)],
        json!({}),
    );
    let base = format!("/modpack/{PACK}/version/next/client");
    let batch = tar_zst(&[(&sha1(change), change)]);
    let bytes = batch.len();
    e.server.routes.file(&format!("{base}/delta"), batch, Duration::ZERO);
    let id = start(&e.deps, request("next", false)).unwrap();
    let result = wait(&e.deps, &id);
    assert_eq!(result["status"], 2, "{result}");
    assert_eq!(e.server.gets(&base), 0);
    let requests = e.server.log.lock().unwrap();
    assert_eq!(
        requests.iter().filter(|l| l.contains("/client")).collect::<Vec<_>>(),
        [&format!("POST {base}/delta true")]
    );
    assert!(bytes * 10 < archive.len());
    println!("archive={} delta={bytes}", archive.len());
    let new = e.deps.versions.join(format!("{PACK}_next"));
    assert_eq!(std::fs::read(new.join("config/new.json")).unwrap(), change);
    assert_eq!(std::fs::read(new.join("config/copy.json")).unwrap(), change);
    assert_eq!(std::fs::read(new.join("mods/new.jar")).unwrap(), large);
    std::fs::write(new.join("mods/new.jar"), b"edited").unwrap();
    assert_eq!(std::fs::read(old.join("mods/old.jar")).unwrap(), large);
    assert_eq!(std::fs::read_dir(&old).unwrap().count(), 1);
}

#[test]
fn big_change_uses_whole_archive_and_adopts_binary() {
    let e = env("big");
    let bytes = noisy(2 * 1024 * 1024);
    publish(&e.server, "big", &[("resourcepacks/new.zip", &bytes)], json!({}));
    let id = start(&e.deps, request("big", false)).unwrap();
    let result = wait(&e.deps, &id);
    assert_eq!(result["status"], 2, "{result}");
    let base = format!("/modpack/{PACK}/version/big/client");
    assert_eq!(e.server.gets(&base), 1);
    assert_eq!(
        std::fs::read(e.deps.store.root.join(format!("{}.sha1", sha1(&bytes)))).unwrap(),
        bytes
    );
}

#[test]
fn tampered_cache_downloads_raw_blob_and_twelve_mib_json_uses_delta() {
    let e = env("mixed");
    let big = noisy(8 * 1024 * 1024);
    let blob = noisy(300 * 1024);
    let mut config = vec![b' '; 12 * 1024 * 1024];
    config[0] = b'[';
    *config.last_mut().unwrap() = b']';
    publish(
        &e.server,
        "mixed",
        &[
            ("mods/cached.jar", &big),
            ("shaderpacks/new.zip", &blob),
            ("config/world-gen.json", &config),
        ],
        json!({}),
    );
    let cache = &e.deps.store.root;
    std::fs::create_dir_all(cache).unwrap();
    std::fs::write(cache.join(format!("{}.sha1", sha1(&big))), &big).unwrap();
    let bad = cache.join(format!("{}.sha1", sha1(&blob)));
    std::fs::write(&bad, vec![42; blob.len()]).unwrap();
    let base = format!("/modpack/{PACK}/version/mixed/client");
    let path = format!("{base}/blob/{}", sha1(&blob));
    e.server.routes.file(&path, blob.clone(), Duration::ZERO);
    e.server
        .routes
        .file(&format!("{base}/delta"), tar_zst(&[(&sha1(&config), &config)]), Duration::ZERO);
    let id = start(&e.deps, request("mixed", false)).unwrap();
    let result = wait(&e.deps, &id);
    assert_eq!(result["status"], 2, "{result}");
    assert_eq!(e.server.gets(&base), 0);
    assert_eq!(e.server.gets(&path), 1);
    assert_eq!(std::fs::read(bad).unwrap(), blob);
    let new = e.deps.versions.join(format!("{PACK}_mixed"));
    assert_eq!(std::fs::read(new.join("config/world-gen.json")).unwrap(), config);
    assert_eq!(std::fs::read(new.join("shaderpacks/new.zip")).unwrap(), blob);
}

#[test]
fn delta_rejects_bad_entries_before_cache_or_target_publication() {
    let e = env("reject");
    let hash = sha1(b"one");
    let second = sha1(b"two");
    let other = sha1(b"add");
    let wanted = |hash: &str| FileEntry {
        path: "config/a".into(),
        size: 3,
        sha1: hash.into(),
        side: None,
    };
    let (a, b) = (wanted(&hash), wanted(&second));
    let first = (hash.as_str(), b'0', 3, b"one".as_slice());
    let last = (second.as_str(), b'0', 3, b"two".as_slice());
    let invalid = vec![
        vec![first],
        vec![first, first, last],
        vec![first, last, (other.as_str(), b'0', 3, b"add")],
        vec![first, (second.as_str(), b'0', 3, b"bad")],
        vec![first, (second.as_str(), b'0', 2, b"tw")],
        vec![first, ("../bad", b'0', 3, b"two")],
        vec![first, (second.as_str(), b'2', 0, b"")],
        vec![first, (second.as_str(), b'1', 0, b"")],
        vec![first, (second.as_str(), b'S', 0, b"")],
        vec![first, (second.as_str(), b'7', 3, b"two")],
    ];
    for entries in invalid {
        let tmp = temp();
        let data = zstd::encode_all(&raw_tar(&entries)[..], 3).unwrap();
        e.server.routes.file("/client/delta", data, Duration::ZERO);
        assert!(delta::fetch(&e.deps, "/client", &[&a, &b], &tmp, &Cancellation::default()).is_err());
        assert!(!e.deps.store.root.join(format!("{hash}.sha1")).exists());
        assert!(!e.deps.versions.exists());
    }
}

#[test]
fn partial_target_is_untouched() {
    let e = env("partial");
    let target = e.deps.versions.join(format!("{PACK}_partial"));
    std::fs::create_dir_all(target.join("saves")).unwrap();
    let id = start(&e.deps, request("partial", false)).unwrap();
    let result = wait(&e.deps, &id);
    assert_eq!(result["status"], 3);
    assert!(target.join("saves").is_dir());
    assert!(!target.join("mods").exists());
}

#[test]
#[ignore = "run ModpackIncrementalTest.exportHistoricalSnapshots with RDI_CLIENT_ARCHIVES first"]
fn historical_master_manifests_match_launcher() {
    let e = env("history");
    let ctx = e.deps.tasks.begin("history".into(), "history".into()).unwrap();
    let base = Path::new("../../server/master");
    let mut count = 0;
    for pack in std::fs::read_dir(base.join("run/modpack")).unwrap().flatten() {
        if !pack.path().is_dir() {
            continue;
        }
        for archive in std::fs::read_dir(pack.path()).unwrap().flatten() {
            let name = archive.file_name().to_string_lossy().to_string();
            if !(name.ends_with("-client.zip") || name.ends_with("-client.tar.zst")) {
                continue;
            }
            let key = format!("{}_{name}.json", pack.file_name().to_string_lossy());
            let json = std::fs::read(base.join("run/build/historical-snapshots").join(&key)).unwrap();
            let snap: InstallSnapshot = serde_json::from_slice(&json).unwrap();
            snap.validate(&snap.modpack_id, &snap.version)
                .unwrap_or_else(|err| panic!("{key}: {err:#}"));
            let out = temp();
            sources::extract(&e.deps, &ctx, &archive.path(), &snap.manifest, &out).unwrap_or_else(|err| panic!("{key}: {err:#}"));
            count += 1;
        }
    }
    assert_eq!(count, 43);
}

#[test]
#[ignore = "requires the local Master delta route fixture"]
fn master_delta_response_is_accepted() {
    let data = std::fs::read("../../server/master/run/build/historical-snapshots/master-delta.tar.zst").unwrap();
    let file = FileEntry {
        path: "config/a".into(),
        size: 1,
        sha1: sha1(&[42]),
        side: None,
    };
    let tmp = temp();
    delta::verify(&data, &[&file], &tmp, &Cancellation::default()).unwrap();
    assert_eq!(std::fs::read(tmp.join(file.sha1)).unwrap(), [42]);
}

#[test]
fn changed_snapshot_is_replanned_before_commit() {
    let e = env("replan");
    let base = format!("/modpack/{PACK}/version/replan");
    let path = format!("{base}/client");
    let bytes = publish(&e.server, "replan", &[("config/a", b"first")], json!({}));
    e.server.routes.file(&path, bytes, Duration::from_millis(300));
    let id = start(&e.deps, request("replan", false)).unwrap();
    let until = Instant::now() + Duration::from_secs(10);
    while e.server.gets(&path) == 0 && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(5));
    }
    publish(&e.server, "replan", &[("config/a", b"second")], json!({}));
    let result = wait(&e.deps, &id);
    assert_eq!(result["status"], 2, "{result}");
    assert_eq!(
        std::fs::read(e.deps.versions.join(format!("{PACK}_replan/config/a"))).unwrap(),
        b"second"
    );
    assert_eq!(e.server.gets(&format!("{base}/install-snapshot")), 3);
}

#[test]
fn batch_limits_and_threshold() {
    let file = |path: &str, size| FileEntry {
        path: path.into(),
        size,
        sha1: "a".repeat(40),
        side: None,
    };
    let small = file("a.json", 1);
    let at_limit = file("a.json", 8 * 1024 * 1024);
    let large = file("b.json", 16 * 1024 * 1024);
    let huge = file("c.json", 16 * 1024 * 1024 + 1);
    let compressed = file("x.png", 256 * 1024);
    let plan = delta::plan([&small, &at_limit, &large, &huge, &compressed].into_iter(), 100 * 1024 * 1024);
    assert_eq!(plan.blobs.len(), 2);
    assert_eq!(plan.batches.len(), 3);
    assert!(plan.batches.iter().all(|b| b.len() == 1));
    let many = delta::plan(std::iter::repeat_n(&small, 2001), 100 * 1024 * 1024);
    assert_eq!(many.batches.iter().map(Vec::len).collect::<Vec<_>>(), [2000, 1]);
    let jar = file("a.jar", 900000 - 2048);
    assert!(delta::plan([&jar].into_iter(), 1000000).full);
    assert!(!delta::plan([&jar].into_iter(), 1000001).full);
}

#[test]
#[ignore = "requires the local 1.0.0 and 1.0.1 archives and Master JSON fixtures"]
fn historical_small_update_over_http() {
    let e = env("1.0.1");
    let id = "6b0670282181b6146857c17b";
    let base = Path::new("../../server/master/run");
    let archive_path = |version: &str| base.join(format!("modpack/{id}/{version}-client.tar.zst"));
    let old = e.deps.versions.join(format!("{PACK}_1.0.0"));
    std::fs::create_dir_all(old.join("mods")).unwrap();
    archive::extract(&archive_path("1.0.0"), &old, &Cancellation::default(), &|_, _, _| {}).unwrap();
    let old_jar = old.join("mods/qiqir28.jar");
    let before = std::fs::read(&old_jar).unwrap();
    let bytes = std::fs::read(base.join(format!("build/historical-snapshots/{id}_1.0.1-client.tar.zst.json"))).unwrap();
    let mut snap: InstallSnapshot = serde_json::from_slice(&bytes).unwrap();
    snap.manifest.modpack_id = PACK.into();
    snap.modpack_id = PACK.into();
    snap.manifest.revision = snap.manifest.content_revision();
    snap.install_revision = snap.revision();
    let route = format!("/modpack/{PACK}/version/1.0.1");
    e.server.routes.json(&format!("{route}/install-snapshot"), json!(snap));
    let mut jar = Vec::new();
    archive::for_each(
        &archive_path("1.0.1"),
        archive::MODPACK_LIMITS,
        &Cancellation::default(),
        &mut |entry, input| {
            if entry.path == "mods/qiqir28.jar" {
                input.read_to_end(&mut jar)?;
            }
            Ok(())
        },
    )
    .unwrap();
    let blob = format!("{route}/client/blob/{}", sha1(&jar));
    e.server.routes.file(&blob, jar.clone(), Duration::ZERO);
    let task = start(&e.deps, request("1.0.1", false)).unwrap();
    let result = wait(&e.deps, &task);
    assert_eq!(result["status"], 2, "{result}");
    assert_eq!(std::fs::read(old_jar).unwrap(), before);
    assert_eq!(
        std::fs::read(e.deps.versions.join(format!("{PACK}_1.0.1/mods/qiqir28.jar"))).unwrap(),
        jar
    );
    let log = e.server.log.lock().unwrap();
    assert_eq!(
        log.iter()
            .filter(|l| l.contains("/client") && !l.starts_with("HEAD"))
            .collect::<Vec<_>>(),
        [&format!("GET {blob} true")]
    );
    println!("archive={} blob={}", snap.manifest.client_archive_size, jar.len());
    assert!((jar.len() as u64) * 10 < snap.manifest.client_archive_size);
}

fn complete(e: &Env, req: InstallRequest) {
    let id = start(&e.deps, req).unwrap();
    let result = wait(&e.deps, &id);
    assert_eq!(result["status"], 2, "{result}");
}
fn upgrade(old: &str, new: &str) -> InstallRequest {
    let mut r = request(new, false);
    r.update = Update {
        from_version: Some(old.into()),
        migrate_user_data: true,
        copy_saves: true,
        ..Default::default()
    };
    r
}
fn put(root: &Path, path: &str, data: &[u8]) {
    let p = root.join(path);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, data).unwrap();
}

#[test]
fn coexist_three_way_worlds_overrides_and_history() {
    let e = env("v1");
    publish(
        &e.server,
        "v1",
        &[
            ("config/keep", b"old"),
            ("config/removed", b"old"),
            ("config/edit", b"old"),
            ("options.txt", b"fov:0"),
            ("shaderpacks/a.zip.txt", b"old"),
        ],
        json!({}),
    );
    complete(&e, request("v1", false));
    let old = e.deps.versions.join(version_id(PACK, "v1"));
    for p in [
        "config/keep",
        "config/removed",
        "config/edit",
        "shaderpacks/a.zip.txt",
        "saves/My/level.dat",
        "journeymap/a",
        "mods/added.jar",
        ".rdi/update-backups/prev/conf",
        "other/copy",
    ] {
        put(&old, p, b"player");
    }
    put(&old, "other/copy", b"old");
    put(&old, "options.txt", b"fov:0.3");
    publish(
        &e.server,
        "v2",
        &[
            ("config/keep", b"old"),
            ("config/edit", b"new"),
            ("mods/added.jar", b"official"),
            ("saves/My/level.dat", b"preset"),
            ("journeymap/a", b"default"),
            ("journeymap/b", b"new"),
        ],
        json!({}),
    );
    complete(&e, upgrade("v1", "v2"));
    let new = e.deps.versions.join(version_id(PACK, "v2"));
    let read = |p: &str| std::fs::read(new.join(p)).unwrap();
    for p in [
        "config/keep",
        "shaderpacks/a.zip.txt",
        "saves/My/level.dat",
        "journeymap/a",
        ".rdi/update-backups/prev/conf",
        ".rdi/update-backups/v1/mods/added.jar",
        ".rdi/update-backups/v1/config/removed",
        ".rdi/update-backups/v1/config/edit",
    ] {
        assert_eq!(read(p), b"player", "{p}");
    }
    assert_eq!(read("saves/My (版本v2预置)/level.dat"), b"preset");
    assert_eq!(read("journeymap/b"), b"new");
    assert_eq!(read("config/edit"), b"new");
    assert_eq!(read("mods/added.jar"), b"official");
    assert!(!new.join("config/removed").exists());
    assert!(std::fs::read_to_string(new.join("options.txt")).unwrap().contains("fov:0.3"));
    put(&new, "shaderpacks/a.zip.txt", b"changed");
    for p in [
        "config/edit",
        "config/removed",
        "mods/added.jar",
        "saves/My/level.dat",
        "shaderpacks/a.zip.txt",
    ] {
        assert_eq!(std::fs::read(old.join(p)).unwrap(), b"player");
    }
}

#[test]
fn missing_baseline_only_carries_whitelist_and_existing_records() {
    let e = env("v2");
    let old = e.deps.versions.join(version_id(PACK, "v0"));
    for p in [
        "config/unknown",
        "config/iris.properties",
        "mods/mine.jar",
        "mods/unknown.jar",
        "saves/A/level.dat",
        "saves/B/level.dat",
        "screenshots/p.png",
    ] {
        put(&old, p, b"data");
    }
    put(&old,".rdi/content-installations.json",json!({"entries":(["mine.jar","gone.jar"].map(|file|json!({"type":"MOD","source":"mr","projectId":file,"versionId":"1","fileName":file})))}).to_string().as_bytes());
    put(
        &e.data,
        "save-import-marking.json",
        json!([{"hostId":"h","copyPath":old.join("saves/B"),"sourcePath":"src","createdAt":0,"launchUuid":"id"}])
            .to_string()
            .as_bytes(),
    );
    complete(&e, upgrade("v0", "v2"));
    let new = e.deps.versions.join(version_id(PACK, "v2"));
    for p in ["config/unknown", "mods/unknown.jar", "saves/B"] {
        assert!(!new.join(p).exists(), "{p}");
    }
    for p in ["config/iris.properties", "mods/mine.jar", "saves/A/level.dat", "screenshots/p.png"] {
        assert!(new.join(p).is_file(), "{p}");
    }
    assert_eq!(crate::content::records::read(&new).unwrap().len(), 1);
}

fn repair_request(version: &str, extras: bool) -> InstallRequest {
    let mut r = request(version, extras);
    r.update.repair = true;
    r
}

// Historical snapshots only contain archive entries. Exercise the real launcher
// transformations together with local fixtures for all platform digest types.
pub(super) fn install_and_repair_settings(originals: &[(String, Vec<u8>)]) -> Result<()> {
    use sha2::Digest as _;
    let e = env("settings");
    let url = &e.server.url;
    let mut snap = snapshot(&e.deps, PACK, "settings")?;
    for (name, body, hash) in [
        ("one", b"first".as_slice(), sha1(b"first")),
        ("two", b"second".as_slice(), format!("{:x}", sha2::Sha256::digest(b"second"))),
    ] {
        e.server.routes.file(&format!("/files/{name}.jar"), body.to_vec(), Duration::ZERO);
        snap.mods.push(serde_json::from_value(json!({
            "platform":"github","projectId":name,"slug":name,"fileId":"1","hash":hash,
            "downloadUrls":[format!("{url}/files/{name}.jar")]
        }))?);
    }
    let mut files = originals.iter().map(|(p, b)| (p.as_str(), b.as_slice())).collect::<Vec<_>>();
    files.push(("shaderpacks/kept.zip", b"pack"));
    publish(
        &e.server,
        "settings",
        &files,
        json!({"mods":snap.mods,"clientExtras":snap.client_extras}),
    );
    complete(&e, request("settings", true));
    remove_tree(&e.deps.store.root)?;
    e.server.log.lock().unwrap().clear();
    let estimate = preview::estimate(&e.deps, PACK, "settings", None, true, &Cancellation::default())?;
    assert!(estimate.installed_extras && estimate.description.contains("无需下载"));
    complete(&e, repair_request("settings", true));
    let root = e.deps.versions.join(version_id(PACK, "settings"));
    let installed = diff::exact(&root, PACK, "settings")?.unwrap();
    assert_eq!(installed.official_mods.len(), 5);
    assert!(installed.official_mods.iter().any(|m| m.algorithm == Algorithm::Sha256));
    assert_eq!(installed.official_extras.len(), 1);
    for line in e.server.log.lock().unwrap().iter() {
        assert!(line.contains("install-snapshot") || line.contains("/infos"), "{line}");
    }
    Ok(())
}

#[test]
fn repair_uses_generated_settings_and_all_platform_digests_without_redownloading() {
    install_and_repair_settings(&[
        ("options.txt".into(), b"lang:fr_fr\nfov:0.6".to_vec()),
        ("config/fancymenu/options.txt".into(), b"pack menu".to_vec()),
    ])
    .unwrap();
}

#[test]
fn repair_removes_only_overridden_personal_mod_records() {
    let e = env("same");
    complete(&e, request("same", false));
    let root = e.deps.versions.join(version_id(PACK, "same"));
    for name in ["mine.jar", "other.jar"] {
        put(&root, &format!("mods/{name}"), b"mine");
    }
    let records = ["mine.jar", "other.jar"].map(|file| {
        json!({
            "type":"MOD","source":"mr","projectId":file,"versionId":"1","fileName":file
        })
    });
    put(
        &root,
        ".rdi/content-installations.json",
        &serde_json::to_vec(&json!({"entries": records})).unwrap(),
    );
    publish(&e.server, "same", &[("mods/mine.jar", b"official")], json!({}));
    complete(&e, repair_request("same", false));
    assert_eq!(std::fs::read(root.join("mods/mine.jar")).unwrap(), b"official");
    assert_eq!(std::fs::read(root.join(".rdi/update-backups/same/mods/mine.jar")).unwrap(), b"mine");
    let records = crate::content::records::read(&root).unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].file_name, "other.jar");
}
#[test]
fn repairs_generated_files_platform_hashes_and_deleted_mod_without_touching_saves() {
    let e = env("fix");
    complete(&e, request("fix", true));
    let root = e.deps.versions.join(version_id(PACK, "fix"));
    put(&root, "saves/My/level.dat", b"world");
    put(&root, "options.txt", b"fov:0.2\nlang:fr");
    put(&root, "config/fancymenu/options.txt", b"bad");
    put(&root, "shaderpacks/kept.zip", b"bad");
    complete(&e, repair_request("fix", true));
    assert_eq!(std::fs::read(root.join("shaderpacks/kept.zip")).unwrap(), b"from the pack");
    assert_eq!(std::fs::read(root.join("config/fancymenu/options.txt")).unwrap(), FANCYMENU_OPTIONS);
    assert!(std::fs::read_to_string(root.join("options.txt")).unwrap().contains("fov:0.2"));
    put(&root, "config/中文.json", b"changed");
    publish(
        &e.server,
        "fix",
        &[("saves/My/level.dat", b"preset"), ("mods/new.jar", b"new")],
        json!({}),
    );
    complete(&e, repair_request("fix", false));
    assert_eq!(std::fs::read(root.join("saves/My/level.dat")).unwrap(), b"world");
    assert_eq!(
        std::fs::read(root.join(".rdi/update-backups/fix/config/中文.json")).unwrap(),
        b"changed"
    );
    assert_eq!(std::fs::read_dir(root.join("mods")).unwrap().count(), 1);
    assert!(!root.join("config/中文.json").exists());
}

#[test]
fn invalid_running_or_tx_records_freeze_all_versions_and_preserve_originals() {
    for (p, s) in [
        ("running_games.json", "{\"schema\":900,\"games\":[]}"),
        ("running_games.json", "{"),
        ("mc/versions/.rdi-tx/tx-bad.json", "{"),
    ] {
        let d = temp();
        put(&d, p, s.as_bytes());
        let sessions = crate::play::Sessions::default();
        sessions.set_journal(d.join("running_games.json"));
        assert!(!tx::recover(&d.join("mc/versions"), &sessions, None).message.is_empty());
        sessions.recover();
        assert_eq!(std::fs::read_to_string(d.join(p)).unwrap(), s);
        assert!(sessions.reserve_pack_removal("any").is_err());
    }
}

fn crash_at(data: &Path, point: &str) {
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "pack_install::tests::crash_child", "--nocapture"])
        .env("TEMP", data)
        .env("TMP", data)
        .env("TMPDIR", data)
        .env("RDI_TX_CRASH_TEST", point)
        .env("RDI_TX_TEST_DATA", data)
        .output()
        .unwrap();
    assert_eq!(
        out.status.code(),
        Some(81),
        "{point} {} {}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
}

// Abrupt process exit, without destructors or the task manager's ordinary error cleanup.
#[test]
fn crash_child() {
    let Some(path) = std::env::var_os("RDI_TX_TEST_DATA") else { return };
    let d = PathBuf::from(path);
    let point = std::env::var("RDI_TX_CRASH_TEST").unwrap();
    let mut e = env("old");
    let v = d.join("mc/versions");
    e.deps.versions = v.clone();
    if point.contains("undo-") || point == "RollingBack" {
        tx::recover(&v, &e.deps.sessions, None);
        panic!("did not interrupt rollback")
    }
    publish(&e.server, "old", &[], json!({}));
    complete(&e, request("old", false));
    let old_id = version_id(PACK, "old");
    let old = v.join(&old_id);
    put(&old, "saves/A/level.dat", b"world");
    put(&old, "screenshots/p.png", b"photo");
    put(&old, "journeymap/mine", b"private");
    let db = d.join("data.db");
    std::fs::copy("protocol/fixtures/data_v5.db", &db).unwrap();
    crate::data_db::initialize(&db).unwrap();
    let mut draft = crate::pack_options::Draft::default();
    draft.custom_jvm_params = "-Dkeep=true".into();
    crate::pack_options::save(&e.deps.sessions, &db, &old_id, &draft, 8192).unwrap();
    let run = uuid::Uuid::now_v7().to_string();
    let ctx = e.deps.tasks.test_context();
    if point.starts_with("repair-") {
        let files = (0..20).map(|i| format!("mods/{i:02}.jar")).collect::<Vec<_>>();
        let entries = files.iter().map(|p| (p.as_str(), b"ok".as_slice())).collect::<Vec<_>>();
        publish(&e.server, "old", &entries, json!({}));
        let mut plan = remote_plan(snapshot(&e.deps, PACK, "old").unwrap(), false).unwrap();
        plan.update.repair = true;
        let stage = repair::stage(&v, &old_id, &run).unwrap();
        install_into(&e.deps, &plan, &ctx, &old_id, &stage, &run).unwrap();
    } else {
        publish(
            &e.server,
            "new",
            &[("journeymap/preset", b"default"), ("saves/A/level.dat", b"preset")],
            json!({}),
        );
        let mut plan = remote_plan(snapshot(&e.deps, PACK, "new").unwrap(), false).unwrap();
        plan.update = upgrade("old", "new").update;
        plan.update.remove_old_version = true;
        let new_id = version_id(PACK, "new");
        let stage = v.join(format!(".installing-{new_id}-{run}"));
        install_into(&e.deps, &plan, &ctx, &new_id, &stage, &run).unwrap();
    }
    panic!("did not interrupt {point}")
}

#[test]
fn process_crashes_preserve_worlds_options_and_repair_progress() {
    for point in [
        "Prepared",
        "MovingUserData",
        "before-move-0",
        "after-move-0",
        "before-move-1",
        "after-move-1",
        "SwappingTarget",
        "before-swap",
        "after-swap",
        "PostCommit",
        "cloned",
        "before-retire",
        "after-retire",
        "retired",
        "trash",
        "forgot",
        "Completed",
        "marker-removed",
        "RollingBack",
        "before-undo-1",
        "after-undo-1",
        "before-undo-0",
        "after-undo-0",
        "repair-10",
        "repair-20",
    ] {
        let d = temp();
        let v = d.join("mc/versions");
        if point.contains("undo-") || point == "RollingBack" {
            crash_at(&d, "before-swap");
        }
        crash_at(&d, point);
        let s = crate::play::Sessions::default();
        s.set_journal(d.join("running_games.json"));
        let report = tx::recover(&v, &s, None);
        assert!(report.message.is_empty(), "{point} {report:?}");
        assert!(tx::recover(&v, &s, None).message.is_empty());
        let old = version_id(PACK, "old");
        let new = version_id(PACK, "new");
        let id = if v.join(&new).is_dir() { &new } else { &old };
        for (p, b) in [
            ("saves/A/level.dat", "world"),
            ("screenshots/p.png", "photo"),
            ("journeymap/mine", "private"),
        ] {
            assert_eq!(std::fs::read_to_string(v.join(id).join(p)).unwrap(), b, "{point} {p}");
        }
        let db = d.join("data.db");
        assert_eq!(
            crate::pack_options::snapshot_row(&db, id).unwrap().unwrap().custom_jvm_params,
            "-Dkeep=true"
        );
        if id == &new {
            assert!(!v.join(&old).exists() && v.join(".rdi-retired").is_dir());
            assert!(crate::pack_options::snapshot_row(&db, &old).unwrap().is_none());
        }
        if point.starts_with("repair-") {
            assert_eq!(std::fs::read_dir(v.join(id).join("mods")).unwrap().count(), 20);
        }
        assert!(s.reserve_pack_removal(id).is_ok());
        assert_eq!(std::fs::read_dir(v.join(".rdi-tx")).unwrap().count(), 0);
    }
}

#[test]
fn manual_unlock_rescues_staging_before_reinstall_and_preserves_legacy() {
    let d = temp();
    crash_at(&d, "before-swap");
    let v = d.join("mc/versions");
    let old = version_id(PACK, "old");
    put(&v.join(&old), "saves/A/another", b"new");
    let s = crate::play::Sessions::default();
    let report = tx::recover(&v, &s, None);
    let id = report.unlock.unwrap();
    assert!(s.reserve_pack_removal(&old).is_err());
    assert!(tx::recover(&v, &s, Some(&id)).message.is_empty());
    assert!(s.reserve_pack_removal(&old).is_ok());
    put(&v, ".replaced-legacy/saves/B/level.dat", b"legacy");
    tx::recover(&v, &s, None);
    let mut e = env("new");
    e.deps.versions = v.clone();
    complete(&e, request("new", false));
    assert!(v.join(".rdi-recovery/legacy-.replaced-legacy/saves/B/level.dat").is_file());
    assert!(v.join(".rdi-recovery").join(id).join("saves/A/level.dat").is_file());
}

#[test]
#[ignore = "started by ModpackServiceQueryTest against its loopback Netty server"]
fn loopback_master_updates() {
    let mut e = env("unused");
    let server = std::env::var("RDI_MASTER_TEST_URL").unwrap();
    assert!(server.starts_with("http://127.0.0.1:"));
    let pack = std::env::var("RDI_MASTER_TEST_PACK").unwrap();
    e.deps.server = ServerApi::with_token(&server, &std::env::var("RDI_MASTER_TEST_TOKEN").unwrap());
    e.deps.server.clients = e.deps.server.clients.with_api(e.deps.store.downloader.http.clone());
    let sync = |publication: &str| {
        let snap = snapshot(&e.deps, &pack, "same").unwrap();
        assert_eq!(snap.publication_id.as_deref(), Some(publication));
        install_published(&e.deps, &e.deps.tasks.test_context(), snap).unwrap()
    };
    assert!(!sync("first"));
    let same = e.deps.versions.join(version_id(&pack, "same"));
    put(&same, "saves/world/level.dat", b"mine");
    let next: String = e.deps.runtime.block_on(e.deps.server.post("/test/republish", &json!({}))).unwrap();
    assert_eq!(next, "second");
    let (drafts, id, needs) = crate::upload::submit::restored_for_test(&e.deps, &pack, "same", &next);
    let crate::upload::submit::Started::Task(task) = e.deps.runtime.block_on(crate::upload::submit::start(&drafts, &id, needs, Default::default())).unwrap()
        else { panic!("expected local retry") };
    let status = wait(&e.deps, &task);
    assert_eq!(status["publication"]["local_status"], "repaired", "{status}");
    assert!(sync("second"));
    assert_eq!(std::fs::read(same.join("saves/world/level.dat")).unwrap(), b"mine");
    assert_eq!(std::fs::read(same.join("mods/kotlin.jar")).unwrap(), b"new");
    assert!(!same.join("mods/ruok.jar").exists());
    assert!(diff::exact(&same, &pack, "same").unwrap().is_some());
    let install = |mut r: InstallRequest| {
        r.modpack_id = pack.clone();
        let new = e.deps.versions.join(version_id(&pack, &r.version));
        complete(&e, r);
        new
    };
    let retired_root = e.deps.versions.join(version_id(&pack, "retired"));
    put(&retired_root, "config/old", &[42]);
    put(&retired_root, "saves/Legacy/level.dat", b"legacy");
    std::fs::create_dir_all(retired_root.join("mods")).unwrap();
    assert!(snapshot(&e.deps, &pack, "retired").is_err());
    let history = migration_snapshot(&e.deps, &pack, "retired").unwrap();
    assert_eq!(history.manifest.files[0].path, "config/old");
    let mods = e.deps.runtime.block_on(retired_solo_mods(&e.deps, &pack, "retired")).unwrap();
    assert_eq!(mods[0].project_id, "ordsPcFz");
    let old = install(upgrade("retired", "initial"));
    assert_eq!(std::fs::read(old.join("saves/Legacy/level.dat")).unwrap(), b"legacy");
    assert!(!old.join("config/old").exists());
    put(&old, "saves/My/level.dat", b"world");
    put(&old, "journeymap/mine", b"explored");
    put(&old, "shaderpacks/test.zip.txt", b"user");
    let small = install(upgrade("initial", "small"));
    assert_eq!(std::fs::read(small.join("config/small")).unwrap(), b"changed");
    let new = install(upgrade("small", "complex"));
    assert_eq!(std::fs::read(new.join("saves/My/level.dat")).unwrap(), b"world");
    assert_eq!(std::fs::read(new.join("saves/My (版本complex预置)/level.dat")).unwrap(), b"preset");
    assert_eq!(std::fs::read(new.join("journeymap/mine")).unwrap(), b"explored");
    assert_eq!(std::fs::read(new.join("journeymap/other")).unwrap(), b"default");
    assert_eq!(std::fs::read(new.join("shaderpacks/test.zip.txt")).unwrap(), b"user");
    assert_eq!(new.join("config/world-gen.json").metadata().unwrap().len(), 11 * 1024 * 1024);
    let empty = install(upgrade("complex", "empty"));
    assert!(!empty.join("mods/static.jar").exists());
    assert_eq!(std::fs::read(empty.join("saves/My/level.dat")).unwrap(), b"world");
}

#[test]
fn rejects_approximate_missing_or_marked_sources_before_any_move() {
    let e = env("new");
    let root = e.deps.versions.join(version_id(PACK, "old"));
    std::fs::create_dir_all(root.join("mods")).unwrap();
    put(&root, "saves/A/level.dat", b"safe");
    let mut plan = remote_plan(snapshot(&e.deps, PACK, "new").unwrap(), false).unwrap();
    plan.update = upgrade("old", "new").update;
    plan.update.remove_old_version = true;
    let check = || assert!(diff::decide_content(&e.deps, &plan, &Default::default()).is_err());
    check();
    publish(&e.server, "old", &[], json!({}));
    check();
    complete(&e, request("new", false));
    let new = e.deps.versions.join(version_id(PACK, "new"));
    let mut baseline: InstalledManifest = serde_json::from_slice(&std::fs::read(new.join(diff::BASELINE)).unwrap()).unwrap();
    baseline.version = "old".into();
    put(&root, diff::BASELINE, &serde_json::to_vec(&baseline).unwrap());
    put(
        &e.data,
        "save-import-marking.json",
        json!([{"hostId":"h","copyPath":root.join("saves/A"),"sourcePath":"src","createdAt":0,"launchUuid":"id"}])
            .to_string()
            .as_bytes(),
    );
    check();
    assert_eq!(std::fs::read(root.join("saves/A/level.dat")).unwrap(), b"safe");
}

#[test]
fn runtime_repair_failure_locks_game_and_options_until_reverified() {
    let e = env("a");
    publish(&e.server, "a", &[], json!({}));
    complete(&e, request("a", false));
    let id = version_id(PACK, "a");
    let path = e.deps.versions.join(&id);
    put(&path, "mods/b.jar/occupied", b"busy");
    publish(&e.server, "a", &[("mods/a.jar", b"a"), ("mods/b.jar", b"b")], json!({}));
    let run = start(&e.deps, repair_request("a", false)).unwrap();
    assert_eq!(wait(&e.deps, &run)["status"], 3);
    assert!(path.join("mods/a.jar").is_file());
    assert!(e.deps.sessions.admit("test", &id, false).is_err());
    let err = crate::pack_options::save(&e.deps.sessions, &e.data.join("data.db"), &id, &Default::default(), 4096).unwrap_err();
    assert!(err.to_string().contains("恢复"));
    remove_tree(&path.join("mods/b.jar")).unwrap();
    let report = tx::recover(&e.deps.versions, &e.deps.sessions, None);
    assert!(report.message.is_empty(), "{report:?}");
    assert_eq!(std::fs::read(path.join("mods/b.jar")).unwrap(), b"b");
    assert!(e.deps.sessions.reserve_pack_removal(&id).is_ok());
}

#[test]
fn repair_reuses_verified_mods_and_extras_with_empty_download_cache() {
    let e = env("offline");
    complete(&e, request("offline", true));
    remove_tree(&e.deps.store.root).unwrap();
    let before = e.catalog_calls.lock().unwrap().len();
    e.server.log.lock().unwrap().clear();
    let root = e.deps.versions.join(version_id(PACK, "offline"));
    put(&root, "config/中文.json", b"custom");
    complete(&e, repair_request("offline", true));
    assert_eq!(std::fs::read(root.join("config/中文.json")).unwrap(), b"custom");
    assert_eq!(e.catalog_calls.lock().unwrap().len(), before);
    for line in e.server.log.lock().unwrap().iter() {
        assert!(line.contains("install-snapshot") || line.contains("/infos"), "{line}");
    }
}

#[test]
fn recycle_is_explicit_and_unavailable_while_source_is_busy() {
    let e = env("old");
    complete(&e, request("old", false));
    publish(&e.server, "new", &[], json!({}));
    let id = version_id(PACK, "old");
    let old = e.deps.versions.join(&id);
    put(&old, "saves/A/level.dat", b"keep");
    let mut r = upgrade("old", "new");
    r.update.remove_old_version = true;
    r.update.copy_saves = false;
    r.update.migrate_user_data = false;
    assert!(start(&e.deps, r).is_err());
    let mut r = upgrade("old", "new");
    r.update.remove_old_version = true;
    r.update.copy_saves = false;
    let lease = e.deps.sessions.reserve_pack_removal(&id).unwrap();
    let run = start(&e.deps, r).unwrap();
    assert_eq!(wait(&e.deps, &run)["status"], 3);
    drop(lease);
    assert!(old.is_dir());
    let mut r = upgrade("old", "new");
    r.update.remove_old_version = true;
    r.update.copy_saves = false;
    complete(&e, r);
    assert!(!old.try_exists().unwrap());
    assert_eq!(
        std::fs::read(e.deps.versions.join(version_id(PACK, "new")).join("saves/A/level.dat")).unwrap(),
        b"keep"
    );
}

#[test]
fn retired_source_is_only_a_migration_hint_and_solo_prefers_verified_local_mods() {
    let e = env("old");
    complete(&e, request("old", false));
    let base = format!("/modpack/{PACK}/version/old");
    let route = e.server.routes.0.lock().unwrap().remove(&format!("{base}/install-snapshot")).unwrap();
    let data: Value = serde_json::from_slice(&route.body).unwrap();
    let path = format!("{base}/retired");
    let solo = || e.deps.runtime.block_on(retired_solo_mods(&e.deps, PACK, "old"));
    assert!(solo().is_err());
    e.server.routes.json(&path, json!({"modpackId":PACK,"version":"old","snapshot":null}));
    assert_eq!(solo().unwrap()[0].slug, "alpha");
    let root = e.deps.versions.join(version_id(PACK, "old"));
    std::fs::remove_file(root.join(diff::BASELINE)).unwrap();
    assert!(solo().is_err());
    e.server.routes.json(&path, json!({"modpackId":PACK,"version":"old","snapshot":data["data"]}));
    assert_eq!(solo().unwrap()[0].slug, "alpha");
    assert!(snapshot(&e.deps, PACK, "old").is_err());
    assert!(migration_snapshot(&e.deps, PACK, "old").is_ok());
    assert!(diff::exact(&root, PACK, "old").unwrap().is_none());
    e.server.routes.json(&path, json!({"modpackId":PACK,"version":"other","snapshot":data["data"]}));
    assert!(solo().is_err());
    assert!(migration_snapshot(&e.deps, PACK, "old").is_err());
}
