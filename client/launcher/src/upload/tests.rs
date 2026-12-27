//! Stage A1: draft rules, the manifest look and the checks before upload, against fakes.
use super::draft::{self, Draft};
use super::source::{self, Kind};
use super::{FormChange, FormState, TargetChange, prepare_form};
use crate::mcp::tests::FakeServer;
use crate::test_dir::TestDir;
use rdi_modpack::Source;
use serde_json::{Value, json};
use std::io::Write;

fn good() -> Draft {
    Draft {
        name: "测试包".into(),
        version: "1.0".into(),
        categories: vec!["TECH".into()],
        icon_url: "https://media.forgecdn.net/avatars/1/2/icon.png".into(),
        source_url: String::new(),
        info: "一个用来测试上传的整合包".into(),
    }
}

#[test]
fn draft_problems_follow_the_kotlin_page() {
    assert!(draft::problems(&good(), false).is_empty());
    let with = |change: fn(&mut Draft)| {
        let mut d = good();
        change(&mut d);
        draft::problems(&d, false)
    };
    assert_eq!(with(|d| d.name = " ".into()), ["整合包名称不能为空"]);
    assert_eq!(with(|d| d.version = "".into()), ["版本号不能为空"]);
    assert_eq!(with(|d| d.info = "".into()), ["简介不能为空"]);
    assert_eq!(with(|d| d.info = "九个字九个字九个字".into()), ["简介至少需要10个字符"]);
    // Code points, as Kotlin `codePointCount`: ten emoji are ten characters.
    assert!(with(|d| d.info = "🐱".repeat(10)).is_empty());
    assert_eq!(with(|d| d.info = "字".repeat(101)), ["简介最多100个字符"]);
    assert_eq!(with(|d| d.icon_url = "".into()), ["图标链接不能为空"]);
    assert_eq!(with(|d| d.icon_url = "https://example.com/a.png".into()), ["只接受整合包发布网页的图标链接"]);
    assert_eq!(with(|d| d.icon_url = "media.forgecdn.net/a.png".into()), ["链接必须以http或https开头"]);
    assert_eq!(with(|d| d.icon_url = "ftp://modrinth.com/a.png".into()), ["链接必须以http或https开头"]);
    assert!(with(|d| d.icon_url = "http://i0.hdslb.com/a.png".into()).is_empty());
    assert!(with(|d| d.icon_url = "https://modrinth.com/a.png".into()).is_empty());
    assert_eq!(with(|d| d.icon_url = "https://evilmodrinth.com/a.png".into()), ["只接受整合包发布网页的图标链接"]);
    assert_eq!(with(|d| d.categories = vec![]), ["至少选择1个分类"]);
    assert_eq!(
        with(|d| d.categories = ["TECH", "MAGIC", "RPG", "WAR", "OTHER"].map(String::from).to_vec()),
        ["分类最多选择4个"]
    );
    assert!(with(|d| d.categories = ["TECH", "TECH", "MAGIC", "RPG", "WAR"].map(String::from).to_vec()).is_empty());
    assert_eq!(with(|d| d.categories = vec!["科技".into()]), ["未知的分类：科技"]);
    // A new version keeps the pack's own fields, so only name and version are checked.
    let update = Draft { name: "包".into(), version: "2".into(), ..Default::default() };
    assert!(draft::problems(&update, true).is_empty());
    assert_eq!(draft::normalize_categories(&["A", "B", "A", "C", "D", "E"].map(String::from)), ["A", "B", "C", "D"]);
    assert_eq!(draft::version_name("1.0 beta 2"), "1.0_beta_2");
}

#[test]
fn pack_type_and_overrides_follow_the_entry_names() {
    assert_eq!(source::detect_for_test(&["manifest.json", "overrides/", "overrides/config/a.txt"]), (Some(Kind::CurseForge), true));
    assert_eq!(source::detect_for_test(&["pack/manifest.json", "pack/overrides/mods/a.jar"]), (Some(Kind::CurseForge), true));
    assert_eq!(source::detect_for_test(&["pack/manifest.json", "overrides/a.txt"]), (Some(Kind::CurseForge), false));
    assert_eq!(source::detect_for_test(&["manifest.json", "overrides"]), (Some(Kind::CurseForge), true));
    assert_eq!(source::detect_for_test(&["manifest.json", "modrinth.index.json"]).0, Some(Kind::Modrinth));
    assert_eq!(source::detect_for_test(&["\\pack\\manifest.json", "pack\\overrides\\x"]), (Some(Kind::CurseForge), true));
    assert_eq!(source::detect_for_test(&["readme.txt"]).0, None);
}

fn zip(dir: &TestDir, name: &str, files: &[(&str, &[u8])]) -> std::path::PathBuf {
    let path = dir.join(name);
    let mut out = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
    for (entry, bytes) in files {
        if entry.ends_with('/') {
            out.add_directory(entry.trim_end_matches('/'), zip::write::SimpleFileOptions::default()).unwrap();
        } else {
            out.start_file(*entry, zip::write::SimpleFileOptions::default()).unwrap();
            out.write_all(bytes).unwrap();
        }
    }
    out.finish().unwrap();
    path
}

fn cf(mc: &str, loader: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({"name": "CF包", "version": "", "minecraft": {"version": mc,
        "modLoaders": [{"id": loader, "primary": true}]}, "files": []}))
    .unwrap()
}

fn mr(mc: &str, deps: Value) -> Vec<u8> {
    let mut dependencies = deps;
    dependencies["minecraft"] = json!(mc);
    serde_json::to_vec(&json!({"game": "minecraft", "formatVersion": 1, "name": "MR包", "versionId": "2.0 beta",
        "files": [], "dependencies": dependencies}))
    .unwrap()
}

fn error(path: &std::path::Path) -> String {
    format!("{:#}", source::summary(path).unwrap_err())
}

#[test]
fn manifests_are_read_from_zips_and_folders() {
    let dir = TestDir::new("rdi-upload-test");
    let path = zip(&dir, "cf.zip", &[("manifest.json", &cf("1.20.1", "forge-47.4.0")), ("overrides/", b"")]);
    let summary = source::summary(&path).unwrap();
    assert_eq!(
        summary,
        source::Summary { kind: Kind::CurseForge, name: "CF包".into(), version: "1.0".into(), mc_version: "V201".into(), loader: "forge".into() }
    );
    let path = zip(&dir, "mr.zip", &[("modrinth.index.json", &mr("1.20.1", json!({"fabric-loader": "0.16.0"})))]);
    let summary = source::summary(&path).unwrap();
    assert_eq!((summary.kind, summary.loader.as_str(), summary.version.as_str()), (Kind::Modrinth, "Fabric", "2.0 beta"));
    let path = zip(&dir, "mr21.zip", &[("modrinth.index.json", &mr("1.21.1", json!({"neoforge": "21.1.1"})))]);
    assert_eq!(source::summary(&path).unwrap().mc_version, "V211");

    let folder = dir.join("folder");
    std::fs::create_dir_all(folder.join("pack/overrides/config")).unwrap();
    std::fs::write(folder.join("pack/manifest.json"), cf("1.21.1", "neoforge-21.1.100")).unwrap();
    let summary = source::summary(&folder).unwrap();
    assert_eq!((summary.mc_version.as_str(), summary.loader.as_str()), ("V211", "neoforge"));

    assert_eq!(error(&zip(&dir, "a.zip", &[("manifest.json", &cf("1.20.1", "forge-47.4.0"))])), "找不到包中overrides目录");
    assert_eq!(error(&zip(&dir, "b.zip", &[("readme.txt", b"x")])), "找不到此包的概要文件(manifest.json/modrinth.index.json)");
    assert_eq!(error(&zip(&dir, "c.zip", &[("manifest.json", &cf("1.19.2", "forge-43.0.0")), ("overrides/", b"")])), "暂不支持MC版本1.19.2");
    assert_eq!(
        error(&zip(&dir, "d.zip", &[("manifest.json", &cf("1.7.10", "forge-10.13.4.1614")), ("overrides/", b"")])),
        "目前只支持上传MC1.20.1和MC1.21.1整合包"
    );
    assert_eq!(error(&zip(&dir, "e.zip", &[("modrinth.index.json", &mr("1.19.2", json!({"forge": "1"})))])), "不支持的MC版本: 1.19.2");
    assert_eq!(
        error(&zip(&dir, "f.zip", &[("modrinth.index.json", &mr("1.21.1", json!({"fabric-loader": "0.16.0"})))])),
        "已识别为Minecraft1.21.1／Fabric，当前版本暂不支持导入"
    );
    let mut wrong_game: Value = serde_json::from_slice(&mr("1.20.1", json!({"forge": "47"}))).unwrap();
    wrong_game["game"] = json!("terraria");
    assert_eq!(error(&zip(&dir, "g.zip", &[("modrinth.index.json", &serde_json::to_vec(&wrong_game).unwrap())])), "不支持的游戏类型: terraria");
    assert!(error(&zip(&dir, "h.zip", &[("manifest.json", b"{"), ("overrides/", b"")])).starts_with("manifest.json 解析失败"));
    assert!(error(&dir.join("missing.zip")).starts_with("找不到整合包文件"));
    assert!(error(&{
        let p = dir.join("not.zip");
        std::fs::write(&p, b"not a zip").unwrap();
        p
    })
    .starts_with("读取整合包文件失败"));
}

#[test]
fn check_fills_the_form_and_runs_the_preflight_for_an_update() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let dir = TestDir::new("rdi-upload-test");
    let path = zip(&dir, "cf.zip", &[("manifest.json", &cf("1.20.1", "forge-47.4.0")), ("overrides/", b"")]);
    let pack = "66d000000000000000000003";
    let server = FakeServer::new(vec![
        ("/modpack".into(), json!([])),
        (format!("/modpack/{pack}/detail"), json!({"_id": pack, "name": "已有包", "icon": "https://modrinth.com/i.png",
            "info": "已有的简介文字已有的简介", "categories": ["MAGIC"], "canUploadVersion": true, "modCount": 0,
            "modloader": "forge", "mcVer": "V201", "authorId": pack})),
        ("/modpack/preflight".into(), Value::Null),
    ]);
    let api = server.client();
    let request = super::Request {
        path: path.clone(),
        draft: Draft { name: "别的名字".into(), version: "2.0 rc".into(), ..Default::default() },
        update_modpack_id: Some(pack.into()),
        ..Default::default()
    };
    let check = runtime.block_on(super::check(&api, request)).unwrap();
    assert!(check.problems.is_empty(), "{:?}", check.problems);
    assert_eq!(check.preflight, Some(Ok(())));
    assert_eq!(check.draft.name, "已有包", "an update keeps the pack's name");
    assert_eq!(check.draft.version, "2.0_rc");
    assert_eq!(check.draft.categories, ["MAGIC"]);
    assert!(server.hits.lock().unwrap().iter().any(|h| h == "/modpack/preflight"));

    // A new pack with an incomplete form: only the plaza lookup runs.
    let before = server.hits.lock().unwrap().len();
    let check = runtime
        .block_on(super::check(&api, super::Request { path, draft: Draft::default(), ..Default::default() }))
        .unwrap();
    assert_eq!(check.draft.name, "CF包");
    assert_eq!(check.draft.version, "1.0");
    assert_eq!(check.problems, ["简介不能为空", "图标链接不能为空", "至少选择1个分类"]);
    assert_eq!(check.preflight, None);
    assert_eq!(server.hits.lock().unwrap().len(), before + 1);

    // A pack the player may not add versions to.
    let locked = "66d000000000000000000004";
    let server = FakeServer::new(vec![(format!("/modpack/{locked}/detail"), json!({"_id": locked, "name": "别人的包", "mcVer":"V201","modloader":"forge", "canUploadVersion": false}))]);
    let request = super::Request { path: dir.join("cf.zip"), draft: Draft::default(), update_modpack_id: Some(locked.into()), ..Default::default() };
    let error = runtime.block_on(super::check(&server.client(), request)).unwrap_err();
    assert!(error.to_string().contains("没有上传「别人的包」新版本的权限"));
    assert_eq!(super::api::check_pack_id("../x").unwrap_err().to_string(), "整合包编号无效：../x");
}

#[test]
fn plaza_match_routes_the_draft_before_asking_for_metadata() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let dir = TestDir::new("rdi-upload-match");
    let path = zip(&dir, "cf.zip", &[("manifest.json", &cf("1.20.1", "forge-47.4.0")), ("overrides/", b"")]);
    let id = "66d000000000000000000003";
    let check = |name: &str, allowed: bool, loader: &str, confirmed_new: bool, versions: Value| {
        let server = FakeServer::new(vec![
            ("/modpack".into(), json!([{"id":id, "name":name, "authorName":"玩家甲"}])),
            (format!("/modpack/{id}/detail"), json!({"name":name, "mcVer":"V201", "modloader":loader,
                "versions":versions, "canUploadVersion":allowed})),
            ("/modpack/preflight".into(), Value::Null),
        ]);
        runtime.block_on(super::check(&server.client(), super::Request {
            path: path.clone(), confirmed_new, ..Default::default()
        }))
    };
    let updated = check("CF包", true, "forge", false, json!([])).unwrap();
    assert_eq!(updated.update.unwrap().id, id);
    assert_eq!(updated.preflight, Some(Ok(())));
    assert!(check("CF包", false, "forge", true, json!([])).unwrap_err().to_string().contains("权限"));
    assert!(check("CF包", true, "Fabric", false, json!([])).unwrap_err().to_string().contains("不兼容"));
    assert!(check("CF包", true, "forge", false, json!([{"name":"1.0"}])).unwrap_err().to_string().contains("已有版本"));
    let ambiguous = check("CF包拓展", true, "forge", false, json!([])).unwrap_err().to_string();
    assert!(ambiguous.contains(id) && ambiguous.contains("玩家甲"));
    assert!(check("CF包拓展", true, "forge", true, json!([])).unwrap().update.is_none());
    let missing = FakeServer::new(vec![]);
    let error = runtime.block_on(super::check(&missing.client(), super::Request { path, ..Default::default() })).unwrap_err();
    assert!(error.to_string().contains("读取整合广场失败"));
}

const UPDATE_A: &str = "66d000000000000000000003";
const UPDATE_B: &str = "66d000000000000000000004";

fn form_summary() -> source::Summary {
    source::Summary {
        kind: Kind::CurseForge,
        name: "清单包".into(),
        version: "1.0".into(),
        mc_version: "V201".into(),
        loader: "forge".into(),
    }
}

fn upload_detail(name: &str) -> Value {
    json!({"name": name, "mcVer": "V201", "modloader": "forge", "canUploadVersion": true,
        "icon": "published icon", "info": "published description", "categories": ["RPG"]})
}

#[test]
fn switch_targets_restores_new_form_with_latest_version_and_source() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let server = FakeServer::new(vec![
        (format!("/modpack/{UPDATE_A}/detail"), upload_detail("更新甲")),
        (format!("/modpack/{UPDATE_B}/detail"), upload_detail("更新乙")),
        ("/modpack/preflight".into(), Value::Null),
        ("/modpack".into(), json!([])),
    ]);
    let summary = form_summary();
    let mut form = good();
    form.icon_url.clear();
    form.source_url = "https://modrinth.com/modpack/original".into();
    let current = FormState { source: Source::V1, form: form.clone(), update: None, new_form: None };
    let api = server.client();
    let updated = runtime.block_on(prepare_form(&api, &summary, &current, &FormChange {
        version: Some(" 2.0 beta ".into()), ..Default::default()
    }, TargetChange::Update(UPDATE_A.into()))).unwrap();
    assert_eq!(updated.state.new_form.as_ref(), Some(&form));
    assert_eq!(updated.state.update.as_ref().unwrap().id, UPDATE_A);
    assert_eq!(updated.state.form.name, "更新甲");
    assert_eq!(updated.state.form.icon_url, "published icon");
    assert_eq!(updated.state.form.version, "2.0_beta");
    assert_eq!(updated.state.form.source_url, form.source_url);
    assert_eq!(updated.preflight, Some(Ok(())));

    let new_source = "https://modrinth.com/modpack/new";
    let updated = runtime.block_on(prepare_form(&api, &summary, &updated.state, &FormChange {
        source_url: Some(format!(" {new_source} ")), ..Default::default()
    }, TargetChange::Update(UPDATE_B.into()))).unwrap();
    assert_eq!(updated.state.new_form.as_ref(), Some(&form));
    assert_eq!(updated.state.update.as_ref().unwrap().id, UPDATE_B);
    assert_eq!(updated.state.form.name, "更新乙");

    let change = FormChange { name: Some(" 独立首发 ".into()), version: Some(" 3.0 rc ".into()), ..Default::default() };
    let restored = runtime.block_on(prepare_form(&api, &summary, &updated.state, &change, TargetChange::New)).unwrap();
    assert_eq!(restored.state, FormState {
        source: Source::V1,
        form: Draft { name: "独立首发".into(), version: "3.0_rc".into(), source_url: new_source.into(), ..form },
        update: None,
        new_form: None,
    });
    assert_eq!(restored.problems, ["图标链接不能为空"]);
    assert_eq!(restored.preflight, None);

    let same = runtime.block_on(prepare_form(&api, &summary, &restored.state, &FormChange::default(), TargetChange::New)).unwrap();
    assert_eq!(same.state, restored.state);
    assert_eq!(same.problems, restored.problems);
}

#[test]
fn switch_to_new_checks_explicit_name_and_can_start_from_manifest() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let summary = form_summary();
    let target = super::api::Target {
        id: UPDATE_A.into(), name: "广场包".into(), categories: vec!["TECH".into()],
        icon: "published icon".into(), info: "published description".into(),
    };
    let mut form = good();
    target.apply_metadata(&mut form);
    let current = FormState { source: Source::V1, form, update: Some(target), new_form: None };
    let server = FakeServer::new(vec![("/modpack".into(), json!([
        {"id": UPDATE_A, "name": "广场包", "authorName": "玩家甲"},
        {"id": UPDATE_B, "name": "清单包扩展", "authorName": "玩家乙"},
    ]))]);
    let api = server.client();

    let error = runtime.block_on(prepare_form(&api, &summary, &current, &FormChange {
        name: Some(" 广场包 ".into()), ..Default::default()
    }, TargetChange::New)).unwrap_err().to_string();
    assert!(error.contains("同名整合包") && error.contains(UPDATE_A));
    assert_eq!(*server.hits.lock().unwrap(), ["/modpack"]);

    let new = runtime.block_on(prepare_form(&api, &summary, &current, &FormChange {
        categories: Some(vec!["ADVENTURE".into()]), ..Default::default()
    }, TargetChange::New)).unwrap();
    assert_eq!(new.state.form, Draft {
        name: summary.name.clone(), version: current.form.version.clone(), categories: vec!["ADVENTURE".into()],
        ..Default::default()
    });
    assert_eq!(new.problems, ["简介不能为空", "图标链接不能为空"]);
    assert_eq!(new.preflight, None);
    assert!(new.state.update.is_none());

    let offline = FakeServer::new(vec![]);
    let error = runtime.block_on(prepare_form(&offline.client(), &summary, &current, &FormChange::default(), TargetChange::New)).unwrap_err();
    assert!(error.to_string().contains("读取整合广场失败"));
}

#[test]
fn switch_to_update_checks_normalized_version_and_rejects_preflight_failure() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let summary = form_summary();
    let current = FormState { source: Source::V1, form: good(), update: None, new_form: None };
    let change = FormChange { version: Some(" 2.0 BETA ".into()), ..Default::default() };
    for (field, invalid, expected) in [
        ("versions", json!([{"name": "2.0_beta"}]), "已有版本2.0_BETA"),
        ("canUploadVersion", json!(false), "权限"),
        ("modloader", json!("Fabric"), "不兼容"),
        ("mcVer", json!("V211"), "不兼容"),
    ] {
        let mut detail = upload_detail("更新甲");
        detail[field] = invalid;
        let server = FakeServer::new(vec![(format!("/modpack/{UPDATE_A}/detail"), detail)]);
        let error = runtime.block_on(prepare_form(&server.client(), &summary, &current, &change, TargetChange::Update(UPDATE_A.into()))).unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
        assert_eq!(server.hits.lock().unwrap().len(), 1);
    }

    let server = FakeServer::new(vec![
        (format!("/modpack/{UPDATE_A}/detail"), upload_detail("更新甲")),
        ("/modpack/preflight".into(), json!({"__error": "服务器检查失败"})),
    ]);
    let api = server.client();
    let error = runtime.block_on(prepare_form(&api, &summary, &current, &change, TargetChange::Update(UPDATE_A.into()))).unwrap_err();
    assert!(error.to_string().contains("服务器检查失败"));

    let error = runtime.block_on(prepare_form(&api, &summary, &current, &FormChange {
        version: Some(" ".into()), ..Default::default()
    }, TargetChange::Update(UPDATE_A.into()))).unwrap_err();
    assert_eq!(error.to_string(), "版本号不能为空");
    assert_eq!(server.hits.lock().unwrap().len(), 2);

    let target = super::api::Target {
        id: UPDATE_A.into(), name: "更新甲".into(), categories: vec![], icon: String::new(), info: String::new(),
    };
    let mut form = current.form;
    target.apply_metadata(&mut form);
    let current = FormState { source: Source::V1, form, update: Some(target), new_form: None };
    let kept = runtime.block_on(prepare_form(&api, &summary, &current, &change, TargetChange::Keep)).unwrap();
    assert_eq!(kept.state.form.version, "2.0_BETA");
    assert!(matches!(kept.preflight, Some(Err(error)) if error.contains("服务器检查失败")));

    let error = runtime.block_on(prepare_form(&api, &summary, &current, &FormChange {
        info: Some("修改现有简介".into()), ..Default::default()
    }, TargetChange::Keep)).unwrap_err();
    assert!(error.to_string().contains("modpack_release_manage action=edit_info"));
    assert_eq!(server.hits.lock().unwrap().len(), 3);
}

#[test]
fn preflight_body_matches_the_kotlin_dto() {
    let mut d = good();
    d.categories = ["TECH", "TECH", "RPG"].map(String::from).to_vec();
    d.info = "  一个用来测试上传的整合包  ".into();
    assert_eq!(
        super::api::preflight_body(&d, "V211", "neoforge", None),
        json!({"modpackId": null, "name": "测试包", "verName": "1.0", "mcVer": "V211", "modLoader": "neoforge",
            "iconUrl": "https://media.forgecdn.net/avatars/1/2/icon.png", "sourceUrl": null,
            "info": "一个用来测试上传的整合包", "categories": ["TECH", "RPG"]})
    );
}

/// A real pack from disk: `RDI_UPLOAD_SAMPLE=<zip or folder>`; run with `--ignored`.
#[test]
#[ignore = "reads a real modpack named by RDI_UPLOAD_SAMPLE"]
fn real_pack_summary() {
    let path = std::env::var("RDI_UPLOAD_SAMPLE").expect("RDI_UPLOAD_SAMPLE");
    let summary = source::summary(std::path::Path::new(&path)).unwrap();
    eprintln!("{summary:?}");
}

// ---- Stage A2: mod list rules ----

use super::mods::{self as upload_mods, EntryPath};
use crate::pack_install::mods::{Mod, Side};

fn entry(path: &str, unprefixed: bool) -> Option<(String, u8)> {
    upload_mods::client_entry_path(path, unprefixed).map(|EntryPath { relative, priority }| (relative, priority))
}

#[test]
fn client_entry_paths_follow_the_layers() {
    let some = |p: &str, n: u8| Some((p.to_owned(), n));
    assert_eq!(entry("overrides/mods/a.jar", false), some("mods/a.jar", 1));
    assert_eq!(entry("client-overrides/mods/a.jar", false), some("mods/a.jar", 2));
    assert_eq!(entry("pack/overrides/config/x.toml", false), some("config/x.toml", 1));
    assert_eq!(entry("client-overrides/overrides/x", false), some("overrides/x", 2));
    assert_eq!(entry("server-overrides/mods/a.jar", false), None);
    assert_eq!(entry("server/mods/a.jar", true), None);
    assert_eq!(entry("a/server/overrides/x", false), None);
    assert_eq!(entry("overrides", false), None);
    assert_eq!(entry("mods/a.jar", false), None);
    assert_eq!(entry("mods/a.jar", true), some("mods/a.jar", 0));
    assert_eq!(entry("resourcepacks/a.zip", false), some("resourcepacks/a.zip", 0));
    assert_eq!(entry("manifest.json", true), None);
    assert_eq!(entry("../evil", true), None);
}

fn m(slug: &str, side: Side) -> Mod {
    serde_json::from_value(json!({"platform": "cf", "projectId": format!("p-{slug}"), "slug": slug, "fileId": "1", "hash": "h", "side": side})).unwrap()
}

#[test]
fn sides_merge_and_follow_the_kotlin_overrides() {
    let merged = upload_mods::distinct(vec![m("a", Side::Unknown), m("a", Side::Client), m("b", Side::Client), m("b", Side::Server)]);
    assert_eq!(merged.iter().map(|x| x.side).collect::<Vec<_>>(), [Side::Client, Side::Both]);
    let mut mods = vec![m("ftb-quests", Side::Client), m("modern-ui", Side::Both), m("the-twilight-forest", Side::Server), m("jei", Side::Client)];
    let mut over = m("x", Side::Both);
    over.client_override_replaced = true;
    mods.push(over);
    mods.push(upload_mods::embedded_side(m("y", Side::Both), true));
    upload_mods::post_process_sides(&mut mods);
    assert_eq!(
        mods.iter().map(|x| x.side).collect::<Vec<_>>(),
        [Side::Both, Side::Client, Side::Both, Side::Client, Side::Server, Side::Client]
    );
    assert!(mods[5].client_only_override);
}

#[test]
fn loose_versions_and_file_names() {
    use std::cmp::Ordering::*;
    assert_eq!(upload_mods::compare_loose("1.10", "1.9"), Greater);
    assert_eq!(upload_mods::compare_loose("1.0", "1.0a"), Greater);
    assert_eq!(upload_mods::compare_loose("1.0", "1.0.1"), Less);
    assert_eq!(upload_mods::compare_loose("2.0", "2.0"), Equal);
    assert_eq!(upload_mods::names_for_test("jei-1.20.1-15.2.0.27"), ("jei".into(), "1.20.1-15.2.0.27".into()));
    assert_eq!(upload_mods::names_for_test("create"), ("create".into(), "0".into()));
    // A name that starts with a digit is all version, as in Kotlin.
    assert_eq!(upload_mods::names_for_test("1kmod"), ("1kmod".into(), "1kmod".into()));
}

#[test]
fn jar_metadata_is_read_in_kotlin_order() {
    use super::jar_meta::parse_for_test as parse;
    let toml = parse("toml", "modLoader=\"javafml\"\n[[mods]]\nmodId=\"Create\"\nversion=\"0.5.1\"\n").unwrap();
    assert_eq!((toml.mod_id.as_deref(), toml.version.as_deref()), (Some("create"), Some("0.5.1")));
    assert_eq!(parse("toml", "[[mods]]\nmodId=\" \"\n"), None);
    let fabric = parse("fabric", r#"{"id":"Sodium","version":"0.5","environment":"client"}"#).unwrap();
    assert_eq!((fabric.mod_id.as_deref(), fabric.side), (Some("sodium"), Some(Side::Client)));
    assert_eq!(parse("fabric", r#"{"id":"x","environment":"*"}"#).unwrap().side, None);
    let legacy = parse("legacy", r#"{"modList":[{"modid":"NEI","version":"2.0"}]}"#).unwrap();
    assert_eq!(legacy.mod_id.as_deref(), Some("nei"));

    let dir = TestDir::new("rdi-upload-test");
    let jar = |name: &str, files: &[(&str, &[u8])]| zip(&dir, name, files);
    let old = jar("sodium-0.4.jar", &[("fabric.mod.json", br#"{"id":"sodium","version":"0.4.10"}"#)]);
    let new = jar("sodium-0.5.jar", &[("fabric.mod.json", br#"{"id":"sodium","version":"0.5.3"}"#)]);
    let other = jar("lithium.jar", &[("META-INF/mods.toml", b"[[mods]]\nmodId=\"lithium\"\nversion=\"1\"\n")]);
    let (kept, dropped) = upload_mods::preferred(vec![old.clone(), new.clone(), other.clone()]);
    assert_eq!(kept, [new, other]);
    assert_eq!(dropped, [old]);
    // The first mods.toml decides; neoforge.mods.toml comes first.
    let both = jar("both.jar", &[("META-INF/mods.toml", b"[[mods]]\nmodId=\"forge_id\"\n"), ("META-INF/neoforge.mods.toml", b"[[mods]]\nmodId=\"neo_id\"\n")]);
    assert_eq!(super::jar_meta::read(&both).unwrap().mod_id.as_deref(), Some("neo_id"));
}

#[test]
fn existing_v2_version_can_be_selected_before_explicit_revision_choice() {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let pack = uuid::Uuid::now_v7().to_string();
    let server = FakeServer::new(vec![
        ("/player/dm-ticket".into(), json!("ticket")),
        ("/modpacks/check".into(), json!("revision_required")),
    ]);
    let summary = source::Summary { mc_version:"V211".into(), loader:"neoforge".into(), ..form_summary() };
    let current = FormState { source: Source::V1, form: good(), update: None, new_form: None };
    let implicit = runtime.block_on(prepare_form(&server.client(), &summary, &current, &FormChange::default(),
        TargetChange::Update(pack.clone()))).unwrap_err();
    assert!(implicit.to_string().contains("args.source=v2"));
    assert!(server.hits.lock().unwrap().is_empty());
    let change = FormChange { source: Some(Source::V2), ..Default::default() };
    let result = runtime.block_on(prepare_form(&server.client(), &summary, &current, &change,
        TargetChange::Update(pack.clone()))).unwrap();
    assert_eq!(result.state.source, Source::V2);
    assert_eq!(result.state.update.unwrap().id,pack);
    assert_eq!(result.problems, [super::v2::CHOOSE_REVISION]);
    assert!(result.preflight.is_none());
    assert!(server.hits.lock().unwrap().iter().all(|h| !h.starts_with("/modpack/")));
}
