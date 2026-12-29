//! Stage A5a: the upload drafts without the network.
use super::drafts::{Drafts, GONE, IDLE, MCA_WARNING, Phase, parse_side};
use super::reader::Loaded;
use super::source::{Kind, Summary};
use super::{FormChange, TargetChange};
use crate::content_store::cache_file;
use crate::mcp::tests::FakeServer;
use crate::pack_install::mods::{Mod, Side};
use crate::test_dir::TestDir;
use serde_json::json;
use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;
use std::time::{Duration, SystemTime};

fn summary(loader: &str) -> Summary {
    Summary { kind: Kind::Modrinth, name: "测试包".into(), version: "1.0".into(), mc_version: "V201".into(), loader: loader.into() }
}

fn sha1_of(n: u8) -> String {
    format!("{n:02x}").repeat(20)
}

fn mr(slug: &str, n: u8, side: Side) -> Mod {
    Mod {
        platform: "mr".into(),
        project_id: format!("p{n}"),
        slug: slug.into(),
        file_id: format!("f{n}"),
        hash: sha1_of(n),
        side,
        download_urls: vec![],
        client_only_override: false,
        client_override_replaced: false,
    }
}

pub(super) fn loaded(loader: &str, mods: Vec<Mod>, mca: bool) -> Loaded {
    Loaded {
        summary: summary(loader),
        source_dir: "work".into(),
        mods,
        embedded_names: BTreeMap::new(),
        embedded_mods: vec![],
        extras: vec![],
        embedded_extras: vec![],
        contains_mca: mca,
    }
}

/// A jar in the content store under the mod's digest, with a Fabric or Forge descriptor.
fn cache_jar(cache: &Path, m: &Mod, entry: &str, text: &str) -> std::path::PathBuf {
    let file = cache_file(cache, &m.digest().unwrap());
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    let mut zip = zip::ZipWriter::new(std::fs::File::create(&file).unwrap());
    zip.start_file(entry, zip::write::SimpleFileOptions::default()).unwrap();
    zip.write_all(text.as_bytes()).unwrap();
    zip.finish().unwrap();
    file
}

fn key(m: &Mod) -> String {
    format!("{}:{}:{}:{}", m.platform, m.project_id, m.file_id, m.hash)
}

#[test]
fn sides_are_set_by_id_or_unique_slug_and_all_or_nothing() {
    let dir = TestDir::new("rdi-upload-drafts");
    let drafts = Drafts::new(dir.join("root"));
    let (a, b, c) = (mr("alpha", 1, Side::Both), mr("beta", 2, Side::Both), mr("beta", 3, Side::Client));
    let id = drafts.insert_read(loaded("forge", vec![a.clone(), b.clone(), c.clone()], false), &dir.join("cache"));

    let changed = drafts.with(&id, |d| d.set_sides(&[(key(&a), Side::Client), ("ALPHA".into(), Side::Client)])).unwrap();
    assert_eq!(changed, 1, "the second change names the same mod with the same side");

    // One bad name stops every change of the call.
    let error = drafts.with(&id, |d| d.set_sides(&[(key(&b), Side::Server), ("beta".into(), Side::Server), ("gamma".into(), Side::Both)])).unwrap_err().to_string();
    assert!(error.contains("有多个Mod叫beta") && error.contains("找不到Mod：gamma"), "{error}");
    let sides = drafts.with(&id, |d| Ok(d.pack.as_ref().unwrap().mods.iter().map(|m| m.side).collect::<Vec<_>>())).unwrap();
    assert_eq!(sides, [Side::Client, Side::Both, Side::Client]);

    assert_eq!(drafts.with(&id, |d| d.set_sides(&[(key(&c), Side::Both)])).unwrap(), 1);
    assert_eq!(parse_side(" Server ").unwrap(), Side::Server);
    assert!(parse_side("unknown").is_err());
}

#[test]
fn fabric_sides_declared_by_the_jar_are_locked() {
    let dir = TestDir::new("rdi-upload-drafts");
    let cache = dir.join("cache");
    let (declared, open, plain) = (mr("sodium", 1, Side::Client), mr("lithium", 2, Side::Both), mr("jei", 3, Side::Both));
    cache_jar(&cache, &declared, "fabric.mod.json", r#"{"id": "Sodium", "version": "0.5", "environment": "client"}"#);
    let open_jar = cache_jar(&cache, &open, "fabric.mod.json", r#"{"id": "lithium", "version": "0.11", "environment": "*"}"#);
    let drafts = Drafts::new(dir.join("root"));
    let id = drafts.insert_read(loaded("Fabric", vec![declared.clone(), open.clone(), plain.clone()], false), &cache);

    let error = drafts.with(&id, |d| d.set_sides(&[("sodium".into(), Side::Both)])).unwrap_err().to_string();
    assert!(error.contains("sodium的运行端由Mod文件(fabric.mod.json)声明"), "{error}");
    // `*` declares no side, so the agent decides.
    assert_eq!(drafts.with(&id, |d| d.set_sides(&[("lithium".into(), Side::Server)])).unwrap(), 1);

    let view = drafts.with(&id, |d| Ok(d.view())).unwrap();
    assert_eq!(view["status"], "ready");
    assert_eq!(view["jars_missing"], 1);
    let mods = view["mods"].as_array().unwrap();
    assert_eq!(mods[0]["side_locked"], true);
    assert_eq!(mods[0]["side_evidence"]["source"], "jar");
    assert_eq!(mods[0]["mod_id"], "sodium");
    assert_eq!(mods[1]["side"], "server");
    assert_eq!(mods[1]["side_locked"], false);
    assert_eq!(mods[1]["mod_version"], "0.11");
    assert_eq!(mods[1]["jar"], open_jar.display().to_string());
    assert_eq!(mods[2]["jar"], serde_json::Value::Null);
    assert_eq!(mods[2]["id"], key(&plain));
}

#[test]
fn forge_jars_are_never_locked_and_the_map_warning_comes_first() {
    let dir = TestDir::new("rdi-upload-drafts");
    let cache = dir.join("cache");
    let m = mr("create", 1, Side::Both);
    cache_jar(&cache, &m, "META-INF/mods.toml", "[[mods]]\nmodId=\"create\"\nversion=\"6.0\"\n");
    let drafts = Drafts::new(dir.join("root"));
    let id = drafts.insert_read(loaded("forge", vec![m], true), &cache);
    let view = drafts.with(&id, |d| Ok(d.view())).unwrap();
    assert_eq!(view["warnings"][0], MCA_WARNING);
    assert_eq!(view["mods"][0]["mod_id"], "create");
    assert_eq!(drafts.with(&id, |d| d.set_sides(&[("create".into(), Side::Client)])).unwrap(), 1);
}

#[test]
fn drafts_coexist_and_discard_is_scoped() {
    let dir = TestDir::new("rdi-upload-drafts");
    let drafts = Drafts::new(dir.join("root"));
    let first = drafts.insert_read(loaded("forge", vec![], false), &dir.join("cache"));
    let first_dir = drafts.work_dir_of(&first);
    assert!(first_dir.is_dir());
    let second = drafts.insert_read(loaded("forge", vec![], false), &dir.join("cache"));
    assert!(first_dir.exists());
    assert!(drafts.with(&first, |_| Ok(())).is_ok());
    assert_eq!(drafts.list()["drafts"].as_array().unwrap().len(), 2);

    // A draft being read leaves its folder to its task, which removes it when it ends.
    drafts.set_phase(Phase::Reading { task: "t1".into(), server: false });
    let dropped = drafts.discard(&second).unwrap();
    assert_eq!(dropped.0.as_deref(), Some("t1"));
    assert!(drafts.work_dir_of(&second).is_dir());
    drafts.finish_for_test(&second, false);
    assert!(!drafts.work_dir_of(&second).exists());
    assert!(drafts.discard(&second).is_err());
}

#[test]
fn an_idle_draft_expires_unless_its_pack_is_being_read() {
    let dir = TestDir::new("rdi-upload-drafts");
    let drafts = Drafts::new(dir.join("root"));
    let id = drafts.insert_read(loaded("forge", vec![mr("a", 1, Side::Both)], false), &dir.join("cache"));
    drafts.set_phase(Phase::Reading { task: "t".into(), server: true });
    drafts.age(IDLE + Duration::from_secs(1));
    assert!(drafts.with(&id, |_| Ok(())).is_ok(), "a read in progress keeps the draft");
    // The read ended: the draft is ready again, then idle for too long.
    drafts.finish_for_test(&id, true);
    drafts.age(IDLE + Duration::from_secs(1));
    assert_eq!(drafts.with(&id, |_| Ok(())).unwrap_err().to_string(), GONE);
    assert!(!drafts.work_dir_of(&id).exists());
}

async fn wait_for_cleanup(folder: &Path) -> anyhow::Result<()> {
    tokio::time::timeout(Duration::from_secs(5), async {
        while folder.try_exists()? {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        std::io::Result::Ok(())
    }).await??;
    Ok(())
}

#[tokio::test]
async fn startup_cleanup_uses_saved_activity_or_legacy_checkpoint_time() -> anyhow::Result<()> {
    let dir = TestDir::new("upload-cleanup");
    let root = dir.join("root");
    let cache = dir.join("cache");
    let drafts = Drafts::new(root.clone());
    let make = || -> anyhow::Result<_> {
        let id = drafts.insert_read(loaded("forge", vec![], false), &cache);
        let folder = drafts.work_dir_of(&id);
        let source = folder.join("pack-local");
        std::fs::create_dir(&source)?;
        drafts.with(&id, |d| {
            d.pack_mut()?.loaded.source_dir = source;
            Ok(())
        })?;
        Ok((id, folder))
    };
    let (active, active_dir) = make()?;
    let saved = drafts.touched(&active);
    let old = SystemTime::now() - IDLE - Duration::from_secs(60);
    let backdate = |path| std::fs::File::options().write(true).open(path)?.set_modified(old);
    backdate(active_dir.join("draft.json"))?;
    let (_, expired) = make()?;
    let (_, legacy) = make()?;
    for folder in [&expired, &legacy] {
        let path = folder.join("draft.json");
        let mut data: serde_json::Value = serde_json::from_slice(&std::fs::read(&path)?)?;
        if folder == &legacy {
            data.as_object_mut().unwrap().remove("last_activity_ms");
            data["published"] = json!(UPLOAD_A);
            std::fs::write(folder.join("publication.json"), br#""pending""#)?;
        } else {
            data["last_activity_ms"] = json!(1);
        }
        std::fs::write(&path, serde_json::to_vec(&data)?)?;
        if folder == &legacy {
            backdate(path)?;
        }
    }
    let (_, invalid) = make()?;
    std::fs::write(invalid.join("draft.json"), "{")?;
    backdate(invalid.join("draft.json"))?;
    drop(drafts);

    let restored = Drafts::new(root);
    restored.restore(&cache);
    assert_eq!(restored.list()["drafts"].as_array().unwrap().len(), 1);
    restored.peek(&active, |_| Ok(()))?;
    assert_eq!(restored.touched(&active), saved);
    restored.start_cleanup(&tokio::runtime::Handle::current(), Duration::from_secs(3600));
    wait_for_cleanup(&expired).await?;
    wait_for_cleanup(&legacy).await?;
    assert!(active_dir.is_dir() && invalid.is_dir());
    Ok(())
}

#[tokio::test]
async fn periodic_cleanup_waits_for_tests_and_leaves_uploads_alone() -> anyhow::Result<()> {
    use super::testrun::Target;
    let dir = TestDir::new("upload-periodic-cleanup");
    let drafts = Drafts::new(dir.join("root"));
    let make = || drafts.insert_read(loaded("forge", vec![], false), &dir.join("cache"));
    let uploading = make();
    let form = drafts.inspect(&uploading, |d| d.form_state());
    let checkout = drafts.take(&uploading, &form, None, true)?;
    let busy = make();
    let tests = drafts.inspect(&busy, |d| d.tests.clone());
    let run = tests.begin(Target::Join, "sig".into())?;
    drafts.age(IDLE + Duration::from_secs(1));
    let expired = make();
    drafts.age(IDLE + Duration::from_secs(1));
    drafts.start_cleanup(&tokio::runtime::Handle::current(), Duration::from_millis(25));
    wait_for_cleanup(&drafts.work_dir_of(&expired)).await?;
    assert!(drafts.work_dir_of(&busy).is_dir());
    tests.end(Target::Join, run, None, None);
    wait_for_cleanup(&drafts.work_dir_of(&busy)).await?;
    assert!(checkout.work_dir.is_dir());
    Ok(())
}

#[test]
fn a_draft_still_reading_refuses_side_changes() {
    let dir = TestDir::new("rdi-upload-drafts");
    let drafts = Drafts::new(dir.join("root"));
    let id = drafts.insert_read(loaded("forge", vec![mr("a", 1, Side::Both)], false), &dir.join("cache"));
    drafts.set_phase(Phase::Reading { task: "t".into(), server: true });
    assert!(drafts.with(&id, |d| d.set_sides(&[("a".into(), Side::Client)])).unwrap_err().to_string().contains("正在读取"));
    drafts.set_phase(Phase::Failed("坏包".into()));
    let error = drafts.with(&id, |d| d.set_sides(&[("a".into(), Side::Client)])).unwrap_err().to_string();
    assert!(error.contains("读取整合包失败：坏包"), "{error}");
}

#[test]
fn a_new_version_keeps_the_pack_fields() {
    let mut form = super::draft::Draft { name: "原名".into(), version: "1".into(), info: "原来的简介内容".into(), ..Default::default() };
    let change = super::FormChange { name: Some("新名".into()), version: Some(" 2.0 beta ".into()), info: Some("x".into()), ..Default::default() };
    change.apply(&mut form, true);
    assert_eq!((form.name.as_str(), form.version.as_str(), form.info.as_str()), ("原名", "2.0_beta", "原来的简介内容"));
    change.apply(&mut form, false);
    assert_eq!((form.name.as_str(), form.info.as_str()), ("新名", "x"));
    assert!(super::FormChange::default().is_empty());
}

const UPLOAD_A: &str = "664000000000000000000001";
const UPLOAD_B: &str = "664000000000000000000002";

fn same_name_targets() -> FakeServer {
    let detail = json!({
        "name": "广场包", "mcVer": "V201", "modloader": "forge", "canUploadVersion": true,
        "categories": ["TECH"], "icon": "published icon", "info": "published description",
    });
    FakeServer::new(vec![
        (format!("/modpack/{UPLOAD_A}/detail"), detail.clone()),
        (format!("/modpack/{UPLOAD_B}/detail"), detail),
        ("/modpack/preflight".into(), serde_json::Value::Null),
        ("/modpack".into(), json!([])),
    ])
}

#[tokio::test]
async fn switching_a_v2_draft_to_an_existing_v1_pack_restores_side_rules() -> anyhow::Result<()> {
    let dir = TestDir::new("upload-v2-to-v1");
    let drafts = Drafts::new(dir.join("root"));
    let cf = serde_json::from_value(json!({
        "slug":"cf-mod", "platform":"cf", "projectId":"42", "fileId":"101", "hash":"101", "side":"UNKNOWN"
    }))?;
    let mut pack = loaded("neoforge", vec![cf, mr("structures", 2, Side::Server), mr("modern-ui", 3, Side::Both)], false);
    pack.summary.mc_version = "V211".into();
    let id = drafts.insert_read(pack, &dir.join("cache"));
    drafts.with(&id, |draft| {
        draft.v2 = Some(super::v2::State::new(rdi_modpack::Target::NewPack {
            name: draft.summary.name.clone(),
            visibility: rdi_modpack::Visibility::Listed,
        }));
        draft.form.version = "1.1".into();
        let before = draft.mods_for_edit()?;
        draft.replace_mods(&before, before[..2].to_vec())?;
        Ok(())
    })?;
    let server = FakeServer::new(vec![
        (format!("/modpack/{UPLOAD_A}/detail"), json!({
            "name":"existing", "mcVer":"V211", "modloader":"neoforge", "canUploadVersion":true, "categories":["TECH"]
        })),
        ("/modpack/preflight".into(), serde_json::Value::Null),
    ]);
    drafts.edit_form(&id, &server.client(), FormChange::default(), TargetChange::Update(UPLOAD_A.into())).await?;
    drafts.with(&id, |draft| {
        assert!(draft.v2.is_none());
        assert_eq!(draft.mods_for_edit()?[0].side, Side::Both);
        draft.undo()?;
        let sides: Vec<_> = draft.mods_for_edit()?.iter().map(|m| m.side).collect();
        assert_eq!(sides, [Side::Both, Side::Server, Side::Client]);
        Ok(())
    })
}

#[tokio::test]
async fn target_switch_preserves_content_and_checkpoints_the_first_publication_form() -> anyhow::Result<()> {
    use super::testrun::{Status, Target, run_mods, signature};
    let dir = TestDir::new("upload-target-restore");
    let root = dir.join("root");
    let cache = dir.join("cache");
    let drafts = Drafts::new(root.clone());
    let m = mr("a", 1, Side::Both);
    let id = drafts.insert_read(loaded("forge", vec![m], false), &cache);
    let form = super::draft::Draft {
        name: "独立整合包".into(), version: "1.1".into(), categories: vec!["ADVENTURE".into()],
        info: "用于测试的独立整合包简介".into(), ..Default::default()
    };
    let analysis = json!({"summary": {"high": 0}});
    let (revision, tests, run) = drafts.with(&id, |d| {
        let source = d.work_dir.join("pack-local");
        std::fs::create_dir(&source)?;
        d.pack_mut()?.loaded.source_dir = source;
        d.form = form.clone();
        d.set_sides(&[("a".into(), Side::Client)])?;
        d.analysis = Some(analysis.clone());
        let pack = d.pack_mut()?;
        let sig = signature(&run_mods(&pack.mods, pack.fabric));
        let run = d.tests.begin(Target::Join, sig)?;
        d.attempted_join = true;
        Ok((d.revision, d.tests.clone(), run))
    })?;

    let server = same_name_targets();
    let api = server.client();
    drafts.edit_form(&id, &api, FormChange::default(), TargetChange::Update(UPLOAD_A.into())).await?;
    assert!(tests.running(Target::Join));
    tests.pass(Target::Join, run);
    tests.end(Target::Join, run, None, None);
    let switched = drafts.with(&id, |d| {
        let state = d.form_state();
        assert_eq!(state.new_form.as_ref(), Some(&form));
        assert_eq!(state.update.as_ref().unwrap().id, UPLOAD_A);
        assert_eq!(d.preflight, Some(Ok(())));
        assert_eq!(d.revision, revision);
        assert_eq!(d.analysis.as_ref(), Some(&analysis));
        assert_eq!(d.pack_mut()?.mods[0].side, Side::Client);
        assert!(d.attempted_join);
        assert_eq!(d.tests.state(Target::Join).status, Status::Passed);
        Ok(state)
    })?;
    drafts.with(&id, |d| {
        d.undo()?;
        assert_eq!(d.pack_mut()?.mods[0].side, Side::Both);
        Ok(())
    })?;
    drop(drafts);

    let restored = Drafts::new(root);
    restored.restore(&cache);
    assert_eq!(restored.with(&id, |d| Ok(d.form_state()))?, switched);
    restored.edit_form(&id, &api, FormChange::default(), TargetChange::New).await?;
    restored.with(&id, |d| {
        assert_eq!(d.form, form);
        assert!(d.update.is_none() && d.form_state().new_form.is_none());
        assert_eq!(d.problems, ["图标链接不能为空"]);
        assert_eq!(d.preflight, None);
        Ok(())
    })
}

#[tokio::test]
async fn stale_form_edit_and_submit_both_detect_a_same_name_target_change() -> anyhow::Result<()> {
    use std::future::{Future, poll_fn};
    use std::task::Poll;
    let dir = TestDir::new("upload-target-race");
    let drafts = Drafts::new(dir.join("root"));
    let id = drafts.insert_read(loaded("forge", vec![], false), &dir.join("cache"));
    let server = same_name_targets();
    let api = server.client();
    let version = FormChange { version: Some("1.1".into()), ..Default::default() };
    drafts.edit_form(&id, &api, version, TargetChange::Update(UPLOAD_A.into())).await?;
    let before = drafts.with(&id, |d| Ok(d.form_state()))?;

    let mut stale = std::pin::pin!(drafts.edit_form(&id, &api, FormChange::default(), TargetChange::Update(UPLOAD_A.into())));
    poll_fn(|cx| {
        assert!(stale.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    }).await;
    drafts.edit_form(&id, &api, FormChange::default(), TargetChange::Update(UPLOAD_B.into())).await?;
    let latest = drafts.with(&id, |d| Ok(d.form_state()))?;
    assert_eq!(latest.form, before.form);
    assert_eq!(latest.update.as_ref().unwrap().id, UPLOAD_B);
    assert_eq!(stale.await.unwrap_err().to_string(), "上传信息已更改，请重新编辑");
    let error = drafts.take(&id, &before, None, true).err().unwrap();
    assert_eq!(error.to_string(), "上传信息已更改，请重新提交");
    assert_eq!(drafts.take(&id, &latest, None, true)?.form_state(), latest);
    Ok(())
}

#[tokio::test]
async fn failed_and_pending_drafts_reject_form_edits_before_contacting_master() -> anyhow::Result<()> {
    let dir = TestDir::new("upload-target-locked");
    let drafts = Drafts::new(dir.join("root"));
    let id = drafts.insert_read(loaded("forge", vec![], false), &dir.join("cache"));
    let server = same_name_targets();
    let api = server.client();
    let edit = || drafts.edit_form(&id, &api, FormChange::default(), TargetChange::Update(UPLOAD_A.into()));
    drafts.set_phase(Phase::Failed("坏包".into()));
    assert!(edit().await.unwrap_err().to_string().contains("读取整合包失败：坏包"));
    drafts.set_phase(Phase::Ready);
    for (published, message) in [("pending", "发布结果待确认"), (UPLOAD_A, "仅可重试安装")] {
        drafts.inspect(&id, |d| d.published = Some(published.into()));
        assert!(edit().await.unwrap_err().to_string().contains(message));
    }
    assert!(server.hits.lock().unwrap().is_empty());
    Ok(())
}

#[test]
fn a_failed_checkpoint_blocks_upload_handoff_until_it_can_be_saved() -> anyhow::Result<()> {
    let dir = TestDir::new("upload-target-checkpoint");
    let drafts = Drafts::new(dir.join("root"));
    let id = drafts.insert_read(loaded("forge", vec![], false), &dir.join("cache"));
    let checkpoint = drafts.work_dir_of(&id).join("draft.json");
    std::fs::remove_file(&checkpoint)?;
    std::fs::create_dir(&checkpoint)?;
    let form = drafts.inspect(&id, |d| {
        d.form.version = "1.1".into();
        d.dirty = true;
        d.form_state()
    });

    let error = drafts.take(&id, &form, None, true).err().unwrap();
    assert!(error.to_string().contains("无法保存上传草稿"));
    assert!(drafts.inspect(&id, |d| d.dirty));
    std::fs::remove_dir(&checkpoint)?;
    assert!(drafts.take(&id, &form, None, true).is_ok());
    let saved: serde_json::Value = serde_json::from_slice(&std::fs::read(checkpoint)?)?;
    assert_eq!(saved["form"]["version"], "1.1");
    Ok(())
}

#[test]
fn replacing_a_draft_mod_invalidates_passes_and_updates_the_test_input() {
    use super::testrun::{Target, Status};
    let dir = TestDir::new("rdi-draft-mods");
    let cache = dir.join("cache");
    let drafts = Drafts::new(dir.join("root"));
    let old = vec![mr("a", 1, Side::Both)];
    let new = vec![mr("a", 2, Side::Both)];
    cache_jar(&cache, &new[0], "fabric.mod.json", r#"{"id":"a","version":"2"}"#);
    let id = drafts.insert_read(loaded("Fabric", old.clone(), false), &cache);
    drafts.with(&id, |draft| {
        let run = draft.tests.begin(Target::Join, "sig".into())?;
        assert!(draft.replace_mods(&old, new.clone()).is_err());
        draft.tests.pass(Target::Join, run);
        draft.tests.end(Target::Join, run, None, None);
        assert!(!draft.replace_mods(&old, old.clone())?);
        assert_eq!(draft.tests.state(Target::Join).status, Status::Passed);
        assert!(draft.replace_mods(&old, new.clone())?);
        assert_eq!(draft.tests.state(Target::Join).status, Status::NotRun);
        assert!(draft.replace_mods(&old, vec![]).is_err());
        Ok(())
    }).unwrap();
    assert_eq!(drafts.test_input(&id, Target::Join).unwrap().0.mods, new);
}

#[test]
fn reuse_exact_sides_across_drafts_with_ordered_master_fallback() -> anyhow::Result<()> {
    use crate::mcp::tests::FakeServer;
    use serde_json::json;
    let dir = TestDir::new("rdi-side-reuse");
    let file = crate::data_db::path(&dir);
    crate::data_db::initialize(&file)?;
    let db = crate::data_db::open(&file)?;
    let a = mr("a", 1, Side::Both);
    let b = mr("b", 2, Side::Both);
    let c = mr("c", 3, Side::Both);
    let d = mr("d", 4, Side::Both);
    let e = mr("e", 5, Side::Both);
    let f = mr("f", 6, Side::Both);
    let mut g = mr("g", 7, Side::Client);
    let h = mr("h", 8, Side::Both);
    g.client_only_override = true;
    for (run, pack, loader, mc, side) in [
        (1, "other", "forge", "V201", "both"),
        (2, "other", "forge", "V201", "client"),
        (3, "different-loader", "fabric", "V201", "server"),
        (4, "different-mc", "forge", "V211", "server"),
    ] {
        db.execute(
            "INSERT INTO mod_side_test_run VALUES(?1,'draft',?1,?2,?2,'1',?3,?4,'s',?1,1)",
            rusqlite::params![run, pack, mc, loader],
        )?;
        db.execute(
            "INSERT INTO mod_side_history VALUES(?1,'mr','p1','f1','a',?2,'both',?3,'edited',1)",
            rusqlite::params![run, a.hash, side],
        )?;
    }
    db.execute_batch("INSERT INTO mod_side_history VALUES('2','mr','p2','f2','b','wrong','both','server','edited',1)")?;
    for (run, side) in [(1, "server"), (2, "client")] {
        db.execute(
            "INSERT INTO mod_side_history VALUES(?1,'mr','p6','f6','f',?2,'both',?3,'edited',1)",
            rusqlite::params![run, f.hash, side],
        )?;
    }
    for (run, side) in [(1, "server"), (5, "client")] {
        if run == 5 {
            db.execute_batch("INSERT INTO mod_side_test_run VALUES('5','different',1,'pack2',NULL,'1','V201','forge','s',5,1)")?;
        }
        db.execute(
            "INSERT INTO mod_side_history VALUES(?1,'mr','p8','f8','h',?2,'both',?3,'edited',1)",
            rusqlite::params![run, h.hash, side],
        )?;
    }
    let master = FakeServer::new(vec![(
        "/modpack/mod-sides".into(),
        json!([
            null, {"file":{"client":0,"server":2,"both":0}},
            {"project":{"client":4,"server":0,"both":0}},
            {"file":{"client":5,"server":0,"both":1}}
        ]),
    )]);
    let drafts = Drafts::new(dir.join("root"));
    let id = drafts.insert_read(loaded("forge", vec![a, b, c, d, e, f, g, h], false), &dir.join("cache"));
    let runtime = tokio::runtime::Runtime::new()?;
    drafts.with(&id, |draft| {
        runtime.block_on(super::sides::apply(draft.pack_mut()?, &file, master.client().server()));
        let view = draft.view();
        let mods = view["mods"].as_array().unwrap();
        assert_eq!(
            mods.iter().map(|m| m["side"].as_str().unwrap()).collect::<Vec<_>>(),
            ["client", "both", "server", "both", "both", "client", "client", "both"]
        );
        assert_eq!(mods[0]["side_evidence"]["source"], "local");
        assert_eq!(mods[0]["side_evidence"]["local"]["client"], 1);
        assert_eq!(mods[1]["side_evidence"]["review"], true);
        assert_eq!(mods[2]["side_evidence"]["source"], "master");
        assert_eq!(mods[3]["side_evidence"]["project"]["client"], 4);
        assert_eq!(mods[4]["side_evidence"]["conflict"], true);
        assert_eq!(mods[6]["side_evidence"]["source"], "override");
        assert_eq!(mods[7]["side_evidence"]["conflict"], true);
        assert_eq!(mods[7]["side_evidence"]["review"], true);
        draft.set_sides(&[("a".into(), Side::Server)])?;
        assert_eq!(draft.view()["mods"][0]["side_evidence"]["source"], "manual");
        assert_eq!(draft.view()["tests"]["join"]["status"], "not_run");
        Ok(())
    })?;
    let requests = master.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    let body: serde_json::Value = serde_json::from_str(requests[0].strip_prefix("POST /modpack/mod-sides ").unwrap())?;
    assert_eq!(body["mcVer"], "V201");
    assert_eq!(body["modLoader"], "forge");
    assert_eq!(body["mods"].as_array().unwrap().len(), 4);
    assert_eq!(body["mods"][0], json!({"platform":"mr","projectId":"p2","fileId":"f2","hash":sha1_of(2)}));
    Ok(())
}

#[test]
fn a_short_response_never_shifts_votes_between_mods() -> anyhow::Result<()> {
    let dir = TestDir::new("rdi-side-short");
    let drafts = Drafts::new(dir.join("root"));
    let id = drafts.insert_read(
        loaded("forge", vec![mr("a", 1, Side::Both), mr("b", 2, Side::Both)], false),
        &dir.join("cache"),
    );
    let server = crate::mcp::tests::FakeServer::new(vec![(
        "/modpack/mod-sides".into(),
        serde_json::json!([{"file":{"client":2,"server":0,"both":0}}]),
    )]);
    let runtime = tokio::runtime::Runtime::new()?;
    drafts.with(&id, |draft| {
        let pack = draft.pack_mut()?;
        runtime.block_on(super::sides::apply(pack, &dir.join("missing.db"), server.client().server()));
        assert!(pack.mods.iter().all(|m| m.side == Side::Both));
        assert_eq!(pack.warnings.len(), 2);
        Ok(())
    })
}

#[test]
fn restores_ready_draft_without_a_test_pass_and_rejects_foreign_paths() -> anyhow::Result<()> {
    let dir = TestDir::new("upload-resume");
    let cache = dir.join("cache");
    let root = dir.join("root");
    let drafts = Drafts::new(root.clone());
    let id = drafts.insert_read(loaded("forge", vec![mr("a", 1, Side::Both)], false), &cache);
    drafts.with(&id, |d| {
        let p = d.work_dir.join("pack-local");
        std::fs::create_dir(&p)?;
        d.pack_mut()?.loaded.source_dir = p;
        d.set_sides(&[("a".into(), Side::Client)])?;
        d.undo()?;
        assert_eq!(d.pack_mut()?.mods[0].side, Side::Both);
        assert!(d.undo().is_err());
        Ok(())
    })?;
    let restored = Drafts::new(root.clone());
    let checkpoint: serde_json::Value = serde_json::from_slice(&std::fs::read(drafts.work_dir_of(&id).join("draft.json"))?)?;
    assert!(checkpoint.get("new_form").is_none());
    restored.restore(&cache);
    restored.with(&id, |d| {
        assert!(d.form_state().new_form.is_none());
        assert!(d.attempted_join && d.analysis.is_none());
        assert_eq!(d.tests.state(super::testrun::Target::Join).status, super::testrun::Status::NotRun);
        d.pack_mut()?.loaded.source_dir = dir.to_path_buf();
        d.dirty = true;
        Ok(())
    })?;
    let reopened = Drafts::new(root);
    reopened.restore(&cache);
    assert!(reopened.with(&id, |_| Ok(())).is_err());
    Ok(())
}

#[test]
fn preflight_uses_cached_file_facts_but_rechecks_both_sides_and_exact_failure_history() -> anyhow::Result<()> {
    use super::{analyze, testrun};
    let dir = TestDir::new("upload-preflight");
    let db = dir.join("data.db");
    crate::data_db::initialize(&db)?;
    let source = dir.join("pack");
    std::fs::create_dir_all(source.join("kubejs/server_scripts"))?;
    std::fs::write(source.join("kubejs/server_scripts/test.js"), "event.remove({output: 'widget:hat'})")?;
    let cache = dir.join("cache");
    let a = mr("widget", 1, Side::Client);
    let b = mr("example", 2, Side::Both);
    cache_jar(&cache, &a, "META-INF/mods.toml", "[[mods]]\nmodId='widget'\nversion='1.2.0+forge'");
    cache_jar(
        &cache,
        &b,
        "META-INF/mods.toml",
        "[[mods]]\nmodId='example'\n[[dependencies.example]]\nmandatory=true\nmodId='widget'\nversionRange='[1.1.0,2.0)'\nside='BOTH'",
    );
    let mut input = analyze::Input { source, cache, mods: vec![a, b], loader: "forge".into(), mc: "1.20.1".into(), server: vec![] };
    let scan = |inp: &analyze::Input| analyze::run(inp, &db, &Default::default(), &|_, _| {});
    let report = scan(&input)?;
    assert_eq!(report["summary"]["cached"], 0);
    let issues = report["issues"].as_array().unwrap();
    assert!(issues.iter().any(|i| i["check"] == "scripts"));
    assert!(issues.iter().any(|i| i["check"] == "dependency" && i["detail"].as_str().unwrap().starts_with("server:")));
    let mut state = testrun::State::default();
    state.push_line("Channels [widget:main] rejected, password=secret");
    state.push_line("Mismatched mod channel list: example and widget");
    assert_eq!(analyze::record_failure(&db, &input, &report, &state)?, 1);
    input.mods[0].side = Side::Both;
    let report = scan(&input)?;
    assert_eq!(report["summary"]["cached"], 2);
    assert_eq!(report["issues"].as_array().unwrap().len(), 1, "{report}");
    assert_eq!(report["issues"][0]["check"], "history");
    assert!(!report.to_string().contains("secret"));
    input.loader = "Fabric".into();
    assert_eq!(scan(&input)?["issues"].as_array().unwrap().len(), 0);
    Ok(())
}

#[test]
fn server_reuse_key_tracks_only_mods_loaded_by_the_server() {
    use super::tester::server_signature;
    let mut mods = vec![mr("widget", 1, Side::Both), mr("renderer", 2, Side::Client)];
    let initial = server_signature(&mods);
    mods[1] = mr("renderer", 3, Side::Client);
    assert_eq!(initial, server_signature(&mods));
    mods[1].side = Side::Both;
    assert_ne!(initial, server_signature(&mods));
}

#[test]
fn embedding_uses_a_private_copy_and_undo_will_not_remove_edited_files() -> anyhow::Result<()> {
    let dir = TestDir::new("upload-embed");
    let cache = dir.join("cache");
    let drafts = Drafts::new(dir.join("root"));
    let m = mr("widget", 1, Side::Client);
    let original = cache_jar(&cache, &m, "fabric.mod.json", r#"{"id":"widget"}"#);
    let bytes = std::fs::read(&original)?;
    let id = drafts.insert_read(loaded("forge", vec![m.clone()], false), &cache);
    drafts.with(&id, |d| {
        let root = d.work_dir.join("pack-local");
        d.pack_mut()?.loaded.source_dir = root.clone();
        let list = d.mods_for_edit()?;
        d.embed(&list, 0)?;
        let file = root.join("client-overrides/mods").join(m.file_name());
        assert!(d.mods_for_edit()?.is_empty());
        std::fs::write(&file, b"local edit")?;
        assert_eq!(std::fs::read(&original)?, bytes);
        assert!(d.undo().is_err());
        std::fs::write(&file, &bytes)?;
        d.undo()?;
        assert!(!file.exists());
        assert_eq!(d.mods_for_edit()?, list);
        Ok(())
    })
}

#[test]
fn high_risks_are_shown_before_starting_any_java_process()->anyhow::Result<()>{
    use crate::mcp::tests::{runtime,context_with_ui,call};
    use serde_json::json;
    let dir=TestDir::new("upload-review");
    let runtime=runtime();
    let (mut ctx,_ui)=context_with_ui();
    ctx.drafts=Drafts::new(dir.join("root"));
    let id=ctx.drafts.insert_read(loaded("forge",vec![],false),&dir.join("cache"));
    ctx.drafts.with(&id,|d|{
        d.analysis=Some(json!({"summary":{"high":1},"issues":[{"severity":"high","check":"network","mod":"widget"}]}));
        Ok(())
    })?;
    let (err,result)=call(&ctx,&runtime,"modpack_upload_draft_test",json!({"draft_id":id}));
    assert!(!err,"{result}");
    assert_eq!(result["result"],"review");
    assert_eq!(result["issues"][0]["mod"],"widget");
    let (err, review) = call(&ctx, &runtime, "modpack_upload_draft_test", json!({"draft_id":id,"diagnostics":"exceptions"}));
    assert!(!err && review == result, "{review}");
    for invalid in [json!({"target":"server","diagnostics":"exceptions"}), json!({"diagnostics":"profile"}), json!({"diagnostics":true})] {
        let mut args = invalid;
        args["draft_id"] = json!(id);
        let (err, message) = call(&ctx, &runtime, "modpack_upload_draft_test", args);
        assert!(err && message.to_string().contains("diagnostics"), "{message}");
    }
    ctx.drafts.with(&id,|d|{assert!(!d.tests.busy() && !d.attempted_join);Ok(())})
}

#[test]
fn freshly_downloaded_fabric_declarations_take_priority()->anyhow::Result<()>{
    let dir=TestDir::new("upload-fabric");
    let drafts=Drafts::new(dir.join("root"));
    let cache=dir.join("cache");
    let m=mr("client",1,Side::Both);
    let id=drafts.insert_read(loaded("Fabric",vec![m.clone()],false),&cache);
    cache_jar(&cache,&m,"fabric.mod.json",r#"{"id":"client","environment":"client","version":"1"}"#);
    drafts.with(&id,|d|{
        assert!(d.reconcile_fabric());
        assert_eq!(d.mods_for_edit()?[0].side,Side::Client);
        assert!(d.set_sides(&[("client".into(),Side::Both)]).is_err());
        Ok(())
    })
}

#[test]
fn search_target_is_read_only_even_with_expired_neighbors() {
    use super::testrun::Target;
    let dir = TestDir::new("rdi-draft-search");
    let drafts = Drafts::new(dir.join("root"));
    let make = || drafts.insert_read(loaded("forge", vec![], false), &dir.join("cache"));
    let id = make();
    let expired = make();
    let path = drafts.work_dir_of(&id).join("draft.json");
    drafts.inspect(&id, |d| {
        d.dirty = true;
        Drafts::checkpoint(d);
        d.form.name = "unsaved".into();
        d.dirty = true;
    });
    let snapshot = || (drafts.touched(&id), drafts.inspect(&id, |d| (d.dirty, d.revision, d.tests.view(&id))), std::fs::read(&path).unwrap());
    let before = snapshot();
    drafts.age(IDLE + Duration::from_secs(1));
    let expected = Some(("V201".to_owned(), "forge".to_owned()));
    assert_eq!(drafts.search_target(&id), expected);
    assert_eq!(drafts.search_target(&expired), None);
    assert_eq!(snapshot(), before);
    assert!(drafts.work_dir_of(&expired).is_dir());
    drafts.inspect(&expired, |d| d.phase = Phase::Reading { task: "reading".into(), server: false });
    assert_eq!(drafts.search_target(&expired), expected);
    let tests = drafts.inspect(&expired, |d| { d.phase = Phase::Ready; d.tests.clone() });
    let run = tests.begin(Target::Join, "sig".into()).unwrap();
    assert_eq!(drafts.search_target(&expired), expected);
    tests.end(Target::Join, run, None, None);
    assert!(drafts.search_target(&expired).is_none());
}
