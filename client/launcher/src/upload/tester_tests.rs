//! Stage A6c and A6d: the test runs with real child processes standing in for the game and the
//! server, the server command, and the draft's test checks and upload gate.
use super::drafts::Drafts;
use super::reader::Loaded;
use super::source::{Kind, Summary};
use super::join::{Join, Peer};
use super::tester::{End, Proc, Processes, Tests, run_join, server_command};
use super::testrun::{Status, Target, signature};
use crate::content_store::cache_file;
use crate::pack_install::mods::{Mod, Side};
use crate::test_dir::TestDir;
use std::collections::BTreeMap;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A process that runs for half a minute unless stopped.
pub(super) fn sleeper() -> std::process::Child {
    let mut command = if cfg!(windows) {
        let mut c = Command::new("ping");
        c.args(["-n", "30", "127.0.0.1"]);
        c
    } else {
        let mut c = Command::new("sleep");
        c.arg("30");
        c
    };
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap()
}

/// A process that ends once it reads a line, as the Fabric server does on `stop`.
fn line_reader() -> std::process::Child {
    let mut command = if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.args(["/c", "set /p x="]);
        c
    } else {
        let mut c = Command::new("sh");
        c.args(["-c", "read x"]);
        c
    };
    command.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap()
}

fn ended(process: &Proc, limit: Duration) -> bool {
    let until = Instant::now() + limit;
    while process.alive() {
        if Instant::now() > until {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    true
}

fn mr(slug: &str, n: u8, side: Side) -> Mod {
    Mod {
        platform: "mr".into(),
        project_id: format!("p{n}"),
        slug: slug.into(),
        file_id: format!("f{n}"),
        hash: format!("{n:02x}").repeat(20),
        side,
        download_urls: vec![],
        client_only_override: false,
        client_override_replaced: false,
    }
}

fn check_v1_zstd_jni(original: &[u8]) -> anyhow::Result<()> {
    use super::{tester, testrun};
    use crate::play::runtime::{GameRuntime, Selection};
    use std::fs;

    let root = TestDir::new("v1-join-jarjar");
    let source = root.join("source");
    let client = root.join("client");
    let server = root.join("server");
    let cache = root.join("dlc-original");
    let mods = [mr("krypton-hybrid", 1, Side::Both)];
    let name = mods[0].file_name();
    fs::create_dir_all(&source)?;
    fs::write(&cache, original)?;
    for dir in [&client, &server] {
        let files = dir.join(testrun::MOD_SOURCES);
        fs::create_dir_all(&files)?;
        fs::hard_link(&cache, files.join(&name))?;
    }
    testrun::prepare_server_content(&server, &source, &mods)?;
    testrun::prepare_client_content(&client, &source, &mods, "V201")?;
    let jar = client.join("mods").join(&name);
    let cancel = crate::tasks::Cancellation::default();
    let mut runtime = GameRuntime { zstd: vec![], media_native: Default::default(), media_platform: String::new() };
    let forge = Selection::for_room("1.20.1", "forge");
    let prepare = |runtime: &GameRuntime, selection| tester::prepare_test_mods(runtime, selection, &client, &cancel, &|_| {});
    assert_eq!(prepare(&runtime, forge)?, 0);
    runtime.zstd.push("zstd-jni.jar".into());
    assert_eq!(prepare(&runtime, Selection::for_room("1.20.1", "Fabric"))?, 0);
    assert_eq!(fs::read(&jar)?, original);
    assert_eq!(prepare(&runtime, forge)?, 1);
    assert_ne!(fs::read(&jar)?, original);
    assert_eq!(prepare(&runtime, forge)?, 0);
    assert_eq!(fs::read(client.join(testrun::MOD_SOURCES).join(&name))?, original);
    assert_eq!(fs::read(server.join("mods").join(&name))?, original);
    assert_eq!(fs::read(&cache)?, original);
    Ok(())
}

#[test]
fn v1_zstd_jni_only_changes_the_forge_test_client() -> anyhow::Result<()> {
    check_v1_zstd_jni(&crate::zstd_jni::test_jar()?)
}

#[test]
#[ignore = "RDI_ZSTD_TEST_JAR points to a real Mod with an embedded zstd-jni dependency"]
fn v1_zstd_jni_real_mod() -> anyhow::Result<()> {
    check_v1_zstd_jni(&std::fs::read(std::env::var("RDI_ZSTD_TEST_JAR")?)?)
}

#[test]
fn done_passes_a_server_run_and_stops_it() {
    let tests = Tests::default();
    let run = tests.begin(Target::Server, "sig".into()).unwrap();
    assert_eq!(tests.begin(Target::Server, "sig".into()).unwrap_err().to_string(), "测试服务器已经在运行中");
    let process = Arc::new(Proc::new(sleeper(), false));
    assert!(tests.attach(Target::Server, run, process.clone()));

    tests.line(Target::Server, run + 1, "Done (4.2s)! For help", "");
    assert_eq!(tests.state(Target::Server).status, Status::Running, "an older or newer run's line is ignored");
    tests.line(Target::Server, run, "Done (4.2s)! For help", "");
    let state = tests.state(Target::Server);
    assert_eq!((state.status, state.pass_seconds.as_deref(), state.signature.as_deref()), (Status::Passed, Some("4.2"), Some("sig")));
    // A crash line after the pass changes nothing.
    tests.line(Target::Server, run, "Preparing crash report", "");
    assert_eq!(tests.state(Target::Server).status, Status::Passed);

    assert!(ended(&process, Duration::from_secs(10)), "the server is stopped after the pass");
    let end = tests.end(Target::Server, run, Some(Some(1)), None);
    assert_eq!((end.status, end.error), (Status::Passed, None));
    assert!(!tests.busy());
}

#[test]
fn a_crash_fails_the_run_with_the_exit_code() {
    let tests = Tests::default();
    let run = tests.begin(Target::Server, "sig".into()).unwrap();
    assert!(tests.begin(Target::Join, "sig".into()).is_ok(), "the join test runs alongside");
    let process = Arc::new(Proc::new(sleeper(), false));
    assert!(tests.attach(Target::Server, run, process.clone()));
    tests.line(Target::Server, run, "Error: could not open `libraries/x/win_args.txt'", "缺少测试服务端文件");
    assert_eq!(tests.state(Target::Server).lines().last().unwrap(), "缺少测试服务端文件");
    tests.line(Target::Server, run, "---- Minecraft Crash Report ----", "");
    assert_eq!(tests.state(Target::Server).status, Status::Failed);
    assert!(ended(&process, Duration::from_secs(10)));
    let end = tests.end(Target::Server, run, Some(Some(1)), None);
    assert_eq!((end.status, end.error.as_deref()), (Status::Failed, Some("测试服务器异常退出: 1")));
}

#[test]
fn a_run_that_ends_without_a_result_is_stopped_and_a_failure_names_its_cause() {
    let tests = Tests::default();
    let run = tests.begin(Target::Join, "sig".into()).unwrap();
    assert_eq!(tests.begin(Target::Join, "sig".into()).unwrap_err().to_string(), "进服测试已经在运行中");
    tests.request_stop(Target::Join, run);
    let end = tests.end(Target::Join, run, None, None);
    assert_eq!(end.status, Status::Stopped);
    assert_eq!(end.lines().last().unwrap(), "[RDI] 已发送停止进服测试指令");

    let run = tests.begin(Target::Join, "sig".into()).unwrap();
    let end = tests.end(Target::Join, run, None, Some("启动进服测试失败: 没找到可用的完整版64位JDK25".into()));
    assert_eq!(end.status, Status::Failed);
    assert_eq!(end.error.as_deref(), Some("启动进服测试失败: 没找到可用的完整版64位JDK25"));

    let run = tests.begin(Target::Join, "sig".into()).unwrap();
    tests.pass(Target::Join, run + 1);
    assert_eq!(tests.state(Target::Join).status, Status::Running);
    tests.pass(Target::Join, run);
    let end = tests.end(Target::Join, run, None, None);
    assert_eq!((end.status, end.signature.as_deref(), end.error.as_deref()), (Status::Passed, Some("sig"), None));
    assert_eq!(end.lines().last().unwrap(), "[RDI] 进服测试通过");
}

/// A process that ends at once with code 3.
fn quitter() -> std::process::Child {
    let mut command = if cfg!(windows) {
        let mut c = Command::new("cmd");
        c.args(["/c", "exit 3"]);
        c
    } else {
        let mut c = Command::new("sh");
        c.args(["-c", "exit 3"]);
        c
    };
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap()
}

/// Runs `run_join` in a launcher task; the server sleeps, `client` makes the client.
fn join_run(server_is_up: bool, client: fn() -> std::process::Child, cancel: bool) -> (String, Tests, Vec<Arc<Proc>>) {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let tasks = crate::tasks::Manager::default();
    let tests = Tests::default();
    let run = tests.begin(Target::Join, "sig".into()).unwrap();
    let (send, receive) = std::sync::mpsc::channel();
    let worker = tests.clone();
    let steps = ["下载测试服务端", "准备服务端和客户端", "启动服务端", "启动客户端并进服", "停留"];
    let task = tasks.submit_steps(runtime.handle(), "进服测试".into(), "join".into(), &steps, move |ctx| {
        let machine = Mutex::new(Join::new(Instant::now()));
        let mut processes = Processes::default();
        let end = run_join(&worker, run, "test-draft", &ctx, &machine, &mut processes, |side| {
            Ok(match side {
                Peer::Server => {
                    if server_is_up {
                        machine.lock().unwrap().line(Peer::Server, "Done (1.0s)! For help", Instant::now());
                    }
                    Proc::new(sleeper(), false)
                }
                Peer::Client => Proc::new(client(), false),
            })
        });
        let started = worker.processes(Target::Join);
        processes.stop(false);
        let text = match end {
            Ok(End::Failed(message)) => message,
            Ok(other) => format!("{other:?}"),
            Err(error) => error.to_string(),
        };
        send.send((text, started)).unwrap();
        Ok(())
    });
    if cancel {
        std::thread::sleep(Duration::from_millis(500));
        tasks.cancel(&task);
    }
    let (text, started) = receive.recv_timeout(Duration::from_secs(20)).unwrap();
    (text, tests, started)
}

#[test]
fn a_join_run_whose_client_quits_fails_and_stops_both() {
    let (text, tests, started) = join_run(true, quitter, false);
    assert_eq!(text, "启动客户端阶段失败：测试客户端意外退出，退出代码3");
    assert_eq!(started.len(), 2);
    assert!(started.iter().all(|p| !p.alive()));
    let view = tests.view("test-draft");
    assert_eq!(view["join"]["stage"], "client_start");
}

#[test]
fn a_cancelled_join_run_stops_its_server() {
    let (text, _, started) = join_run(false, quitter, true);
    assert_eq!(text, "任务已取消");
    assert_eq!(started.len(), 1, "the client was never started");
    assert!(started.iter().all(|p| !p.alive()));
}

#[test]
fn a_server_takes_console_lines() {
    let process = Proc::new(line_reader(), false);
    process.send("tellraw RDITest {}").unwrap();
    assert!(ended(&process, Duration::from_secs(10)), "it read the line");
    let silent = Proc::new(sleeper(), false);
    assert!(silent.send("x").is_err(), "no standard input");
    silent.stop().unwrap();
}

#[test]
fn closing_stops_the_processes_and_refuses_new_runs() {
    let tests = Tests::default();
    let run = tests.begin(Target::Server, "sig".into()).unwrap();
    let process = Arc::new(Proc::new(sleeper(), false));
    assert!(tests.attach(Target::Server, run, process.clone()));
    // The run's task would end it; here the run ends once its process is gone.
    let ender = {
        let (tests, process) = (tests.clone(), process.clone());
        std::thread::spawn(move || {
            while process.alive() {
                std::thread::sleep(Duration::from_millis(50));
            }
            tests.end(Target::Server, run, Some(None), None);
        })
    };
    assert!(tests.close(Duration::from_secs(10)));
    ender.join().unwrap();
    assert!(!process.alive());
    assert_eq!(tests.begin(Target::Join, "sig".into()).unwrap_err().to_string(), "整合包测试会话已关闭");
    let late = Arc::new(Proc::new(sleeper(), false));
    assert!(!tests.attach(Target::Server, run, late.clone()), "a process of a closed session is not taken");
    late.stop().unwrap();
}

#[test]
fn a_graceful_stop_sends_stop_on_standard_input() {
    let process = Proc::new(line_reader(), true);
    let started = Instant::now();
    process.stop().unwrap();
    assert!(!process.alive());
    assert!(started.elapsed() < Duration::from_secs(15), "it ended on the stop line, not by the force wait");
}

#[test]
fn the_server_command_follows_launch_server() {
    let root = TestDir::new("rdi-a6c-command");
    let deps = crate::mc_install::Deps {
        downloader: crate::download::Downloader { http: reqwest::Client::new() },
        server_base: None,
        auth_server: None,
        prefer_mirror: false,
        mc_dir: root.join("mc"),
        java: "java25".into(),
        host: crate::mc_launch::manifest::Host { os_name: "windows".into(), os_arch: "amd64".into(), os_version: "10".into(), path_separator: ";".into() },
    };
    let dir = root.join("servertest-1");
    std::fs::create_dir_all(&dir).unwrap();
    let forge = crate::mc_install::server::ServerRuntime::resolve("1.20.1", "forge").unwrap();
    assert_eq!(
        server_command(&forge, &deps, &dir).unwrap(),
        [
            "java25",
            "-XX:-UseBASE64Intrinsics",
            "-Xmx6G",
            "-Xms1G",
            "-Dfile.encoding=UTF-8",
            "-Dsun.stdout.encoding=UTF-8",
            "-Dsun.stderr.encoding=UTF-8",
            "@libraries/net/minecraftforge/forge/1.20.1-47.4.29/win_args.txt",
            "%*",
            "--nogui"
        ]
    );
    assert_eq!(std::fs::read_to_string(dir.join("eula.txt")).unwrap(), "eula=true");
    let fabric = crate::mc_install::server::ServerRuntime::Fabric;
    assert_eq!(server_command(&fabric, &deps, &dir).unwrap_err().to_string(), "Fabric测试服务端未安装或安装不完整，请先下载测试服务端");
}

fn loaded(loader: &str, mods: Vec<Mod>) -> Loaded {
    Loaded {
        summary: Summary { kind: Kind::Modrinth, name: "测试包".into(), version: "1.0".into(), mc_version: "V201".into(), loader: loader.into() },
        source_dir: "work".into(),
        mods,
        embedded_names: BTreeMap::new(),
        embedded_mods: vec![],
        extras: vec![],
        embedded_extras: vec![],
        contains_mca: false,
    }
}

fn cache_jar(cache: &std::path::Path, m: &Mod) {
    let file = cache_file(cache, &m.digest().unwrap());
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, "jar").unwrap();
}

#[test]
fn a_client_mod_whose_jar_has_content_is_marked() {
    use std::io::Write as _;
    let dir = TestDir::new("rdi-join-content");
    let cache = dir.join("cache");
    let drafts = Drafts::new(dir.join("root"));
    let mods = vec![mr("torch", 1, Side::Client), mr("hud", 2, Side::Client), mr("both", 3, Side::Both), mr("data", 4, Side::Client)];
    let entries = ["data/torch/loot_table/blocks/lamp.json", "assets/hud/lang/en_us.json", "data/both/recipes/a.json", "data/data/tags/block/a.json"];
    for (m, entry) in mods.iter().zip(entries) {
        cache_jar(&cache, m);
        let mut zip = zip::ZipWriter::new(std::fs::File::create(cache_file(&cache, &m.digest().unwrap())).unwrap());
        zip.start_file(entry, zip::write::SimpleFileOptions::default()).unwrap();
        zip.write_all(b"{}").unwrap();
        zip.finish().unwrap();
    }
    let id = drafts.insert_read(loaded("neoforge", mods), &cache);
    let view = drafts.with(&id, |d| Ok(d.view())).unwrap();
    let marked: Vec<bool> = view["mods"].as_array().unwrap().iter().map(|m| m["client_with_content"] == true).collect();
    assert_eq!(marked, [true, false, false, false]);
}

#[test]
fn tests_can_fetch_missing_jars_but_need_a_supported_server() {
    let dir = TestDir::new("rdi-a6d-input");
    let cache = dir.join("cache");
    let drafts = Drafts::new(dir.join("root"));
    let (a, b) = (mr("alpha", 1, Side::Both), mr("beta", 2, Side::Client));
    let id = drafts.insert_read(loaded("forge", vec![a.clone(), b.clone()]), &cache);
    cache_jar(&cache, &a);
    let (pending, _) = drafts.test_input(&id, Target::Join).unwrap();
    assert_eq!(pending.mods.len(),2);
    cache_jar(&cache, &b);
    let (input, _) = drafts.test_input(&id, Target::Server).unwrap();
    assert_eq!((input.mc_version.as_str(), input.mc_label.as_str(), input.loader.as_str()), ("1.20.1", "V201", "forge"));
    assert!(input.work.ends_with("tests"));

    let other = drafts.insert_read(loaded("neoforge", vec![]), &cache);
    assert_eq!(drafts.test_input(&other, Target::Server).err().unwrap().to_string(), "不支持1.20.1 neoforge测试服务端");
}

#[test]
fn only_complete_join_runs_commit_their_own_side_snapshot() -> anyhow::Result<()> {
    let dir = TestDir::new("rdi-side-history");
    let db = crate::data_db::path(&dir);
    crate::data_db::initialize(&db)?;
    let cache = dir.join("cache");
    let drafts = Drafts::new(dir.join("root"));
    let mut mods = vec![mr("a", 1, Side::Both), mr("b", 2, Side::Client)];
    mods[1].client_only_override = true;
    for m in &mods {
        cache_jar(&cache, m);
    }
    let id = drafts.insert_read(loaded("forge", mods), &cache);
    drafts.with(&id, |draft| {
        draft.form.name = "修订包名".into();
        draft.form.version = "1.1".into();
        draft.set_sides(&[("a".into(), Side::Client)])
    })?;
    let (input, tests) = drafts.test_input(&id, Target::Join)?;
    let (server, _) = drafts.test_input(&id, Target::Server)?;
    let mods = super::testrun::run_mods(&input.mods, input.fabric);
    let store = |input: &super::tester::Input, run, state: &super::testrun::State| {
        super::history::record(&db, input, run, state, &mods, Duration::from_secs(8))
    };
    let conn = crate::data_db::open(&db)?;
    let count = || conn.query_row("SELECT count(*) FROM mod_side_test_run", [], |r| r.get::<_, i64>(0));
    let run = tests.begin(Target::Server, signature(&mods))?;
    tests.line(Target::Server, run, "Done (4.2s)! For help", "");
    store(&server, run, &tests.end(Target::Server, run, Some(Some(0)), None))?;
    let run = tests.begin(Target::Join, signature(&mods))?;
    store(&input, run, &tests.end(Target::Join, run, None, Some("failed".into())))?;
    let run = tests.begin(Target::Join, signature(&mods))?;
    tests.request_stop(Target::Join, run);
    store(&input, run, &tests.end(Target::Join, run, None, None))?;
    assert_eq!(count()?, 0);

    let run = tests.begin(Target::Join, signature(&mods))?;
    tests.pass(Target::Join, run);
    let state = tests.end(Target::Join, run, None, None);
    drafts.with(&id, |draft| draft.set_sides(&[("a".into(), Side::Both)]))?;
    assert!(super::history::record(&db, &input, run, &state, &mods[..1], Duration::ZERO).is_err());
    conn.execute_batch("CREATE TRIGGER reject_row BEFORE INSERT ON mod_side_history
                        WHEN NEW.slug='b' BEGIN SELECT RAISE(ABORT,'test rollback'); END;")?;
    assert!(store(&input, run, &state).is_err());
    assert_eq!(count()?, 0);
    conn.execute_batch("DROP TRIGGER reject_row")?;
    store(&input, run, &state)?;
    store(&input, run, &state)?;
    assert_eq!(count()?, 1);
    let n: i64 = conn.query_row(
        "SELECT count(*) FROM mod_side_history h JOIN mod_side_test_run t ON t.id=h.run_id
         WHERE modpack_name='修订包名' AND version='1.1' AND duration_ms=8000 AND tested_side='client'
         AND ((slug='a' AND original_side='both' AND reusable=1) OR (slug='b' AND reusable=0))",
        [], |r| r.get(0),
    )?;
    assert_eq!(n, 2);

    // Reopen the recorded run from a different draft. Local hits need no Master request.
    let other = drafts.insert_read(loaded("forge", vec![mr("a", 1, Side::Both)]), &cache);
    let server = crate::mcp::tests::FakeServer::new(vec![]);
    let runtime = tokio::runtime::Runtime::new()?;
    drafts.with(&other, |draft| {
        runtime.block_on(super::sides::apply(draft.pack_mut()?, &db, server.client().server()));
        let view = draft.view();
        assert_eq!(view["mods"][0]["side"], "client");
        assert_eq!(view["mods"][0]["side_evidence"]["source"], "local");
        assert!(server.hits.lock().unwrap().is_empty());
        Ok(())
    })?;
    conn.execute("DELETE FROM mod_side_test_run", [])?;
    assert_eq!(conn.query_row("SELECT count(*) FROM mod_side_history", [], |r| r.get::<_, i64>(0))?, 0);
    Ok(())
}

#[test]
fn the_upload_needs_the_join_test_passed_with_the_current_sides() {
    let dir = TestDir::new("rdi-a6d-gate");
    let drafts = Drafts::new(dir.join("root"));
    let mods = vec![mr("alpha", 1, Side::Both), mr("beta", 2, Side::Client)];
    let id = drafts.insert_read(loaded("forge", mods.clone()), &dir.join("cache"));
    let tests = drafts.with(&id, |d| Ok(d.tests.clone())).unwrap();
    let gate = |has_server: bool| {
        let mods = drafts.with(&id, |d| Ok(d.pack.as_ref().unwrap().mods.clone())).unwrap();
        tests.check_upload(has_server, &mods, false, false, false).err().map(|e| e.to_string())
    };
    assert_eq!(gate(false).as_deref(), Some("请先完成进服测试并通过"));
    assert_eq!(gate(true), None, "a server pack needs no tests");

    let run = tests.begin(Target::Server, signature(&mods)).unwrap();
    assert_eq!(gate(true).as_deref(), Some("服务端测试进行中"));
    tests.line(Target::Server, run, "Done (4.2s)! For help", "");
    tests.end(Target::Server, run, Some(Some(0)), None);
    assert_eq!(gate(false).as_deref(), Some("请先完成进服测试并通过"), "the server alone is not enough");

    let run = tests.begin(Target::Join, signature(&mods)).unwrap();
    tests.end(Target::Join, run, None, Some("客户端崩溃".into()));
    assert_eq!(gate(true).as_deref(), Some("进服测试失败，请修复后重新测试并通过"));
    tests.reset();
    assert!(gate(true).is_some(), "replacing the server pack cannot clear the need to retest");
    let run = tests.begin(Target::Join, signature(&mods)).unwrap();
    tests.request_stop(Target::Join, run);
    tests.end(Target::Join, run, None, None);
    assert!(gate(true).is_some(), "a stopped retry cannot clear a failed test");

    let run = tests.begin(Target::Join, signature(&mods)).unwrap();
    assert_eq!(gate(true).as_deref(), Some("进服测试进行中"));
    tests.pass(Target::Join, run);
    assert_eq!(tests.view("test-draft")["join"]["status"], "running", "the game and the server are still closing");
    assert_eq!(gate(false).as_deref(), Some("进服测试进行中"));
    tests.end(Target::Join, run, None, None);
    assert_eq!(gate(false), None);
    let view = drafts.with(&id, |d| Ok(d.view())).unwrap();
    assert_eq!(view["tests"]["join"]["status"], "passed");

    // A side change makes both passes count no more.
    drafts.with(&id, |d| d.set_sides(&[("beta".into(), Side::Both)])).unwrap();
    assert_eq!(gate(false).as_deref(), Some("请先完成进服测试并通过"));
    assert!(gate(true).is_some());
    let form = drafts.with(&id, |d| Ok(d.form_state())).unwrap();
    assert!(drafts.take(&id, &form, None, false).is_err(), "handoff rechecks the changed sides");
    let current = drafts.with(&id, |d| Ok(d.pack.as_ref().unwrap().mods.clone())).unwrap();
    let run = tests.begin(Target::Join, signature(&current)).unwrap();
    tests.pass(Target::Join, run);
    tests.end(Target::Join, run, None, None);
    assert_eq!(gate(true), None);
    assert!(drafts.take(&id, &form, None, false).is_ok());
    assert!(tests.begin(Target::Join, signature(&current)).is_err(), "a pending start cannot reopen the handed-off draft");
    assert_eq!(tests.state(Target::Server).status, Status::NotRun);
}

#[test]
fn a_draft_with_a_running_test_neither_expires_nor_uploads() {
    let dir = TestDir::new("rdi-a6d-busy");
    let drafts = Drafts::new(dir.join("root"));
    let id = drafts.insert_read(loaded("forge", vec![]), &dir.join("cache"));
    let (tests, form) = drafts.with(&id, |d| Ok((d.tests.clone(), d.form_state()))).unwrap();
    let run = tests.begin(Target::Server, "sig".into()).unwrap();
    drafts.age(super::drafts::IDLE + Duration::from_secs(1));
    assert!(drafts.with(&id, |_| Ok(())).is_ok(), "not expired while the test runs");
    assert_eq!(drafts.take(&id, &form, None, true).err().unwrap().to_string(), "服务端测试进行中");
    tests.end(Target::Server, run, Some(Some(0)), None);
    assert!(drafts.take(&id, &form, None, true).is_ok());
}

/// Reads a pack, downloads its jars and runs the join test with the real server and game, without
/// an account. `RDI_UPLOAD_SAMPLE` names the pack, `RDI_JOIN_SIDES` (`slug=client,...`) changes
/// sides first, and `RDI_JOIN_EXPECT=failed` expects a failure. `RDI_PREFER_MIRROR=0` downloads
/// from the official sources instead of the mirror (CI runners are far from it).
#[test]
#[ignore = "opens the game with a real modpack named by RDI_UPLOAD_SAMPLE"]
fn real_join_test() {
    use crate::pack_install::Deps;
    let sample = std::path::PathBuf::from(std::env::var("RDI_UPLOAD_SAMPLE").expect("RDI_UPLOAD_SAMPLE"));
    let dir = TestDir::new("rdi-join-live");
    let prefer_mirror = std::env::var("RDI_PREFER_MIRROR").map_or(true, |value| value != "0");
    let data = crate::paths::data_dir();
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(4).enable_all().build().unwrap();
    crate::java_runtime::start(runtime.handle(), crate::tasks::Manager::default());
    let http = reqwest::Client::builder().timeout(Duration::from_secs(120)).build().unwrap();
    let tasks = crate::tasks::Manager::default();
    let downloader = crate::download::Downloader { http: http.clone() };
    let install = Deps {
        server: crate::api::server::ServerApi::new("http://127.0.0.1:1".into()).unwrap(),
        tasks: tasks.clone(),
        store: crate::content_store::Store { root: data.join("dlc"), downloader: downloader.clone() },
        catalog: Arc::new(crate::catalog::Catalog::new(http, &dir.join("catalog"))),
        runtime: runtime.handle().clone(),
        versions: dir.join("versions"),
        prefer_mirror,
        sessions: Default::default(),
    };
    let wait = |task: &str| loop {
        let view = tasks.snapshot(task).unwrap();
        match view["status"].as_i64() {
            Some(0 | 1) | None => std::thread::sleep(Duration::from_secs(1)),
            Some(_) => return eprintln!("[task] {view}"),
        }
    };

    let (sender, receiver) = std::sync::mpsc::channel();
    let (deps, work) = (install.clone(), dir.join("work"));
    let task = tasks.submit(runtime.handle(), "读取".into(), "read".into(), move |ctx| {
        let (loaded, warnings) = super::drafts::read(&deps, &ctx, &work, |c| super::prepare::client(c, &deps.store.root, &sample));
        eprintln!("[read] warnings {warnings:?}");
        sender.send(loaded).unwrap();
        Ok(())
    });
    let loaded = receiver.recv().unwrap().unwrap();
    wait(&task);
    eprintln!("[read] {:?}, {} mods", loaded.summary, loaded.mods.len());

    let drafts = Drafts::new(dir.join("root"));
    let id = drafts.insert_read(loaded, &install.store.root);
    if let Ok(changes) = std::env::var("RDI_JOIN_SIDES") {
        let changes: Vec<(String, Side)> = changes
            .split(',')
            .map(|change| {
                let (slug, side) = change.split_once('=').unwrap();
                let side = match side {
                    "client" => Side::Client,
                    "server" => Side::Server,
                    _ => Side::Both,
                };
                (slug.to_owned(), side)
            })
            .collect();
        drafts.with(&id, |d| d.set_sides(&changes)).unwrap();
        eprintln!("[sides] {changes:?}");
    }
    if let Some((task, count)) = drafts.start_download(install.clone(), &id).unwrap() {
        eprintln!("[download] {count}");
        wait(&task);
    }
    let room = crate::play::room::RoomDeps {
        play: crate::play::Deps {
            sessions: Default::default(),
            runtime: runtime.handle().clone(),
            install: crate::mc_install::Deps {
                downloader,
                server_base: None,
                auth_server: None,
                prefer_mirror,
                mc_dir: data.join("mc"),
                java: Default::default(),
                host: crate::mc_launch::manifest::Host::current(),
            },
            database: data.join("data.db"),
            max_memory_mb: 0,
            launcher_version: "6.8.0".into(),
        },
        install,
        endpoint: crate::route::Endpoint::new("http://127.0.0.1:1"),
        runtime_dir: crate::play::runtime::default_dir(),
        tools: data.join("tools"),
        account_name: "unused".into(),
    };
    let started = Instant::now();
    let task = drafts.start_test(&id, Target::Join, super::tester::Needs { room, window: (1280, 720), reuse_server: false, record_exceptions: false, reviewed_revision: None }).unwrap();
    let tests = drafts.with(&id, |d| Ok(d.tests.clone())).unwrap();
    let mut stage = String::new();
    while tests.running(Target::Join) {
        let view = tests.view("test-draft")["join"].clone();
        if view["stage"].as_str().is_some_and(|s| s != stage) {
            stage = view["stage"].as_str().unwrap().to_owned();
            eprintln!("[{:?}] stage {stage}, free {} MB", started.elapsed(), crate::play::free_memory_mb());
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    wait(&task);
    let state = tests.state(Target::Join);
    for line in state.lines() {
        eprintln!("| {line}");
    }
    eprintln!("[{:?}] {:?} {:?} stage {:?} seconds {:?}", started.elapsed(), state.status, state.error, state.stage, state.pass_seconds);
    let view = drafts.with(&id, |d| Ok(d.view())).unwrap();
    for m in view["mods"].as_array().unwrap().iter().filter(|m| m["client_with_content"] == true) {
        eprintln!("[content] {} is client", m["slug"]);
    }
    // The folders go with the test: keep the logs of a failure.
    if let Ok(keep) = std::env::var("RDI_JOIN_KEEP") {
        for (n, file) in state.files.iter().enumerate() {
            eprintln!("[file] {}", file.display());
            std::fs::create_dir_all(&keep).unwrap();
            std::fs::copy(file, std::path::Path::new(&keep).join(format!("{n}-{}", file.file_name().unwrap().to_string_lossy()))).unwrap();
        }
    }
    let expected = if std::env::var_os("RDI_JOIN_EXPECT").is_some() { Status::Failed } else { Status::Passed };
    assert_eq!(state.status, expected);
}
