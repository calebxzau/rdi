use super::*;

fn review_jar(version: &str) -> Vec<u8> {
    let buf = std::io::Cursor::new(Vec::new());
    let mut zip = zip::ZipWriter::new(buf);
    zip.start_file("META-INF/neoforge.mods.toml", zip::write::SimpleFileOptions::default())
        .unwrap();
    write!(&mut zip, "[[mods]]\nmodId=\"reviewmod\"\nversion=\"{version}\"").unwrap();
    zip.finish().unwrap().into_inner()
}

#[test]
#[ignore = "requires an isolated V201 Forge sample and ModpackIncrementalTest.exportRepairClientLayer"]
fn offline_republished_forge_sample() -> Result<()> {
    let sample = PathBuf::from(std::env::var("RDI_REPAIR_SAMPLE")?);
    let versions = sample.join("mc/versions");
    let source = std::fs::read_dir(&versions)?.next().context("missing sample")??;
    let name = source.file_name().to_string_lossy().to_string();
    let (id, version) = tx::validate_id(&name)?;
    let src = diff::safe(&versions, &name)?;
    let old = diff::exact(&src, &id, &version)?.context("sample receipt mismatch")?;
    let e = env("unused");
    let root = e.deps.versions.join(&name);
    for rel in old.official_client_files.iter().chain(&old.launcher_generated_files).map(|f| &f.path)
        .chain(old.official_mods.iter().map(|m| &m.relative_path)) {
        if policy::classify(rel, true) == Some(policy::Ownership::WorldDirectory) {
            continue;
        }
        let out = diff::safe(&root, rel)?;
        std::fs::create_dir_all(out.parent().unwrap())?;
        std::fs::copy(diff::safe(&src, rel)?, &out).with_context(|| rel.clone())?;
    }
    tx::atomic(&root.join(diff::BASELINE), &old)?;
    diff::register(&e.deps.versions, &old)?;
    put(&root, "saves/check/level.dat", b"sample world");
    let mut manifest: manifest::ClientManifest = serde_json::from_slice(&std::fs::read(sample.join("client-fixture/manifest.json"))?)?;
    manifest.validate()?;
    manifest.modpack_id = id.clone();
    manifest.version = version.clone();
    manifest.revision = manifest.content_revision();
    let mut mods: Vec<mods::Mod> = serde_json::from_slice(&std::fs::read(sample.join("mods.json"))?)?;
    for m in &mut mods {
        m.download_urls.clear();
        let digest = m.digest()?;
        let cache = content_store::cache_file(&sample.join("dlc"), &digest);
        if cache.is_file() {
            std::fs::create_dir_all(&e.deps.store.root)?;
            std::fs::copy(&cache, content_store::cache_file(&e.deps.store.root, &digest))?;
        }
    }
    let mut snap = InstallSnapshot {
        publication_id: Some("republished".into()), modpack_id: id.clone(), version: version.clone(),
        status: "OK".into(), mc_ver: "V201".into(), modloader: "forge".into(),
        install_revision: String::new(), manifest, mods: mods::process_mods(&mods, false), client_extras: vec![],
    };
    snap.install_revision = snap.revision();
    let path = format!("/modpack/{id}/version/{}", encode_segment(&version));
    e.server.routes.json(&format!("{path}/install-snapshot"), json!(snap));
    let archive = sample.join("client-fixture/client.tar.zst");
    let cached = e.data.join("client.tar.zst");
    std::fs::copy(&archive, &cached)?;
    let digest = Digest::new(Algorithm::Sha1, snap.manifest.client_archive_sha1.as_deref().unwrap())?;
    assert!(diff::matches(&cached, &digest, &Default::default())?);
    content_store::adopt(&e.deps.store.root, &cached, &[digest])?;
    let ctx = || e.deps.tasks.test_context();
    assert!(install_published(&e.deps, &ctx(), snapshot(&e.deps, &id, &version)?)?);
    let new = diff::exact(&root, &id, &version)?.context("missing new baseline")?;
    let removed = old.official_mods.iter().filter(|o| !new.official_mods.iter().any(|n| o.relative_path == n.relative_path)).collect::<Vec<_>>();
    for m in &removed {
        assert!(!root.join(&m.relative_path).exists());
        assert!(root.join(diff::BACKUPS).join(&version).join(&m.relative_path).is_file());
    }
    let count = std::fs::read_dir(root.join(diff::BACKUPS))?.count();
    let gets = e.server.gets(&format!("{path}/client"));
    assert!(install_published(&e.deps, &ctx(), snapshot(&e.deps, &id, &version)?)?);
    assert_eq!(gets, e.server.gets(&format!("{path}/client")));
    assert_eq!(count, std::fs::read_dir(root.join(diff::BACKUPS))?.count());
    assert_eq!(std::fs::read(root.join("saves/check/level.dat"))?, b"sample world");
    let added = new.official_mods.iter().filter(|n| !old.official_mods.iter().any(|o| o.relative_path == n.relative_path));
    println!("files={} mods={} removed={:?} added={:?} backups={count} archive_requests={gets}",
        new.official_client_files.len(), new.official_mods.len(), removed.iter().map(|m| &m.relative_path).collect::<Vec<_>>(),
        added.map(|m| &m.relative_path).collect::<Vec<_>>());
    Ok(())
}

#[test]
fn retry_after_lost_publication_response_never_reposts_or_requires_the_upload_archive() {
    use crate::upload::submit;
    let e = env("r");
    let (drafts, id, needs) = submit::restored_for_test(&e.deps, PACK, "r", "publication");
    let retry = || {
        let deps = e.deps.clone();
        let needs = submit::Needs { api: crate::api::Client::for_test(deps.server.clone(), "tester", "tester"),
            deps, runtime_dir: PathBuf::new(), tools: PathBuf::new() };
        let submit::Started::Task(task) = e.deps.runtime.block_on(submit::start(&drafts, &id, needs)).unwrap()
            else { panic!("expected retry") };
        wait(&e.deps, &task)
    };
    drop(needs);
    let detail = |status: &str, publication: &str| e.server.routes.json(&format!("/modpack/{PACK}/detail"),
        json!({"_id":PACK,"versions":[{"name":"r","status":status,"publicationId":publication}]}));
    detail("FAIL", "publication");
    let failed = retry();
    assert_eq!(failed["status"], 3, "{failed}");
    assert_eq!(failed["publication"]["status"], "published");
    assert_eq!(failed["rows"][1]["status"], 2);
    assert_eq!(e.server.gets(&format!("/modpack/{PACK}/version/r/install-snapshot")), 0);
    detail("OK", "different");
    assert_eq!(retry()["status"], 3);
    assert!(!e.deps.versions.join(version_id(PACK, "r")).exists());
    detail("OK", "publication");
    publish(&e.server, "r", &[], json!({"publicationId":"publication"}));
    let result = retry();
    assert_eq!(result["publication"]["local_status"], "installed", "{result}");
    assert!(!e.server.log.lock().unwrap().iter().any(|line| line.contains("from-upload")));
}

#[test]
fn published_version_reconciles_old_official_mods_preserving_player_files_and_siblings() {
    let e = env("r");
    let run = || {
        let snap = snapshot(&e.deps, PACK, "r")?;
        install_published(&e.deps, &e.deps.tasks.test_context(), snap)
    };
    publish(&e.server, "r", &[("mods/ruok.jar", b"removed"), ("mods/kotlin.jar", b"old"),
        ("config/player.toml", b"default")], json!({"publicationId":"first"}));
    assert!(!run().unwrap());
    let root = e.deps.versions.join(version_id(PACK, "r"));
    let sibling = e.deps.versions.join("sibling.jar");
    std::fs::hard_link(root.join("mods/kotlin.jar"), &sibling).unwrap();
    put(&root, "config/player.toml", b"player");
    put(&root, "saves/world/level.dat", b"untouched");
    put(&root, "mods/mine.jar", &review_jar("1"));
    put(&root, "mods/mine2.jar", &review_jar("2"));
    publish(&e.server, "r", &[("mods/kotlin.jar", b"new"), ("config/player.toml", b"default")],
        json!({"publicationId":"second"}));
    assert!(run().unwrap());
    assert!(run().unwrap());
    assert!(diff::exact(&root, PACK, "r").unwrap().unwrap().include_extras);
    assert!(!root.join("mods/ruok.jar").exists());
    assert_eq!(std::fs::read(root.join(".rdi/update-backups/r/mods/ruok.jar")).unwrap(), b"removed");
    assert_eq!(std::fs::read(root.join("mods/kotlin.jar")).unwrap(), b"new");
    assert_eq!(std::fs::read(sibling).unwrap(), b"old");
    assert_eq!(std::fs::read(root.join("config/player.toml")).unwrap(), b"player");
    assert_eq!(std::fs::read(root.join("saves/world/level.dat")).unwrap(), b"untouched");
    assert!(root.join("mods/mine.jar").exists() && root.join("mods/mine2.jar").exists());
    assert_eq!(std::fs::read_dir(root.join(diff::BACKUPS)).unwrap().count(), 1);
}

#[test]
fn neither_automatic_nor_manual_repair_adopts_an_untrusted_install() {
    let e = env("r");
    let root = e.deps.versions.join(version_id(PACK, "r"));
    put(&root, "mods/old.jar", b"mine");
    publish(&e.server, "r", &[("mods/old.jar", b"new")], json!({"publicationId":"new"}));
    assert!(install_published(&e.deps, &e.deps.tasks.test_context(), snapshot(&e.deps, PACK, "r").unwrap()).is_err());
    let task = start(&e.deps, repair_request("r", false)).unwrap();
    assert_eq!(wait(&e.deps, &task)["status"], 3);
    assert_eq!(std::fs::read(root.join("mods/old.jar")).unwrap(), b"mine");
    assert!(!root.join(diff::BASELINE).exists());
}

#[test]
fn pinned_upload_stops_instead_of_following_a_republication() {
    let e = env("r");
    publish(&e.server, "r", &[], json!({"publicationId":"first"}));
    let snap = snapshot(&e.deps, PACK, "r").unwrap();
    publish(&e.server, "r", &[], json!({"publicationId":"second"}));
    let error = install_published(&e.deps, &e.deps.tasks.test_context(), snap).unwrap_err();
    assert!(error.to_string().contains("广场版本已变化"));
    assert!(!e.deps.versions.join(version_id(PACK, "r")).exists());
}

#[test]
fn refetch_rebuilds_missing_copies_only_for_the_original_revision() {
    let mut e = env("old");
    crash_at(&e.data, "repair-10");
    let v = e.data.join("mc/versions");
    e.deps.versions = v.clone();
    let root = v.join(version_id(PACK, "old"));
    for dir in std::fs::read_dir(root.join(".rdi")).unwrap().flatten() {
        if dir.file_name().to_string_lossy().starts_with("repair-") {
            std::fs::remove_file(dir.path().join("mods/14.jar")).unwrap();
        }
    }
    let report = tx::recover(&v, &e.deps.sessions, None);
    let id = report.refetch.unwrap();
    put(&root, "config/fancymenu/options.txt", b"changed after the interruption");
    let ctx = e.deps.tasks.test_context();
    assert!(tx::refetch(&e.deps, &ctx, &id).is_err());
    assert!(e.deps.sessions.blocked_reason().is_some());
    let files = (0..20).map(|i| format!("mods/{i:02}.jar")).collect::<Vec<_>>();
    let entries = files.iter().map(|p| (p.as_str(), b"ok".as_slice())).collect::<Vec<_>>();
    publish(&e.server, "old", &entries, json!({}));
    let cancelled = e.deps.tasks.test_context();
    cancelled.cancel.cancel();
    assert!(tx::refetch(&e.deps, &cancelled, &id).is_err());
    tx::refetch(&e.deps, &ctx, &id).unwrap();
    assert!(e.deps.sessions.blocked_reason().is_none());
    assert_eq!(std::fs::read(root.join("mods/14.jar")).unwrap(), b"ok");
    assert_eq!(std::fs::read(root.join("config/fancymenu/options.txt")).unwrap(), FANCYMENU_OPTIONS);
    assert_eq!(std::fs::read(root.join("saves/A/level.dat")).unwrap(), b"world");
}

#[test]
fn review_repair_duplicate() {
    let e = env("r");
    publish(&e.server, "r", &[], json!({}));
    complete(&e, request("r", false));
    let root = e.deps.versions.join(version_id(PACK, "r"));
    let jar = review_jar("2.0");
    put(&root, "mods/personal.jar", &review_jar("1.0"));
    put(
        &root,
        ".rdi/content-installations.json",
        json!({"entries":[{"type":"MOD","source":"mr","projectId":"me","versionId":"1","fileName":"personal.jar"}]})
            .to_string()
            .as_bytes(),
    );
    publish(&e.server, "r", &[("mods/official.jar", jar.as_slice())], json!({}));
    complete(&e, repair_request("r", false));
    let jars = ["personal.jar", "official.jar"].map(|p| crate::upload::jar_meta::read(&root.join("mods").join(p)).and_then(|v| v.mod_id));
    assert!(jars[1].is_some() && jars[0].is_none());
    assert!(diff::records_in(&root).unwrap().is_empty());
    assert!(root.join(".rdi/update-backups/r/mods/personal.jar").is_file());
}

#[test]
fn review_extras() {
    let e = env("r");
    complete(&e, request("r", true));
    let root = e.deps.versions.join(version_id(PACK, "r"));
    let extra = format!("resourcepacks/res_mr_{}.zip", sha1(RES));
    assert!(root.join(&extra).is_file());
    let lease = e.deps.sessions.reserve_pack_removal(&version_id(PACK, "r")).unwrap();
    assert!(preview::estimate(&e.deps, PACK, "r", None, true, &Default::default()).is_err());
    drop(lease);
    let keep = preview::installed_extras(&root, PACK, "r");
    complete(&e, repair_request("r", keep));
    let b = diff::exact(&root, PACK, "r").unwrap().unwrap();
    assert!(root.join(&extra).exists() && b.include_extras);
}

#[test]
fn review_post_commit_new_world() {
    let d = temp();
    let v = d.join("mc/versions");
    crash_at(&d, "PostCommit");
    let old = v.join(version_id(PACK, "old"));
    let new = v.join(version_id(PACK, "new"));
    let p = "saves/B/level.dat";
    put(&old, p, b"world added before recovery");
    let report = tx::recover(&v, &Default::default(), None);
    assert!(!report.message.is_empty() && !new.join(p).exists());
    assert_eq!(std::fs::read(old.join(p)).unwrap(), b"world added before recovery");
}

#[test]
fn review_repair_no_stage() {
    let d = temp();
    let v = d.join("mc/versions");
    crash_at(&d, "repair-10");
    let id = version_id(PACK, "old");
    let s = crate::play::Sessions::default();
    let stage = std::fs::read_dir(v.join(&id).join(".rdi"))
        .unwrap()
        .flatten()
        .find(|f| f.file_name().to_string_lossy().starts_with("repair-") && !f.file_name().to_string_lossy().starts_with("repair-copy"))
        .unwrap()
        .path();
    std::fs::remove_file(stage.join("mods/15.jar")).unwrap();
    let r1 = tx::recover(&v, &s, None);
    let r2 = tx::recover(&v, &s, None);
    assert!(r1.message.is_empty() && r2.message.is_empty(), "{r1:?} {r2:?}");
    assert_eq!(std::fs::read(v.join(&id).join("mods/15.jar")).unwrap(), b"ok");
    assert!(s.reserve_pack_mutation(&[&id], crate::play::MutationKind::Repair).is_ok());
}

#[test]
fn review_dedupe() {
    let e = env("r");
    let path = format!("/modpack/{PACK}/version/r/client");
    let body = e.server.routes.0.lock().unwrap()[&path].body.clone();
    e.server.routes.file(&path, body, Duration::from_millis(300));
    let a = start(&e.deps, request("r", false)).unwrap();
    let mut other = upgrade("old", "r");
    other.update.remove_old_version = true;
    other.include_extras = true;
    assert!(start(&e.deps, other).is_err());
    assert!(start(&e.deps, request("r", true)).is_err());
    let status = wait(&e.deps, &a);
    assert_eq!(status["status"], 2);
}

#[test]
fn review_stale_baseline() {
    let e = env("r");
    publish(&e.server, "r", &[], json!({}));
    complete(&e, request("r", false));
    let root = e.deps.versions.join(version_id(PACK, "r"));
    put(&root, "screenshots/player.png", b"player bytes");
    let mut local: Value = serde_json::from_slice(&std::fs::read(root.join(diff::BASELINE)).unwrap()).unwrap();
    local["emptyClientPack"] = json!(false);
    local["officialClientFiles"] = json!([{"path":"screenshots/player.png","size":12,"sha1":sha1(b"player bytes")}]);
    put(&root, diff::BASELINE, &serde_json::to_vec(&local).unwrap());
    assert!(diff::exact(&root, PACK, "r").unwrap().is_none());
    let task = start(&e.deps, repair_request("r", false)).unwrap();
    assert_eq!(wait(&e.deps, &task)["status"], 3);
    assert!(diff::exact(&root, PACK, "r").unwrap().is_none());
    assert_eq!(std::fs::read(root.join("screenshots/player.png")).unwrap(), b"player bytes");
}

#[test]
fn review_approximate_unknown_jar() {
    let e = env("r");
    let root = e.deps.versions.join(version_id(PACK, "r"));
    let jar = review_jar("2.0");
    put(&root, "mods/old.jar", &review_jar("1.0"));
    publish(&e.server, "r", &[("mods/current.jar", jar.as_slice())], json!({}));
    let task = start(&e.deps, repair_request("r", false)).unwrap();
    assert_eq!(wait(&e.deps, &task)["status"], 3);
    assert!(root.join("mods/old.jar").exists() && !root.join("mods/current.jar").exists());
}

#[test]
fn review_history() {
    let e = env("r");
    publish(&e.server, "r", &[], json!({}));
    complete(&e, request("r", false));
    let root = e.deps.versions.join(version_id(PACK, "r"));
    for i in 0..5 {
        put(&root, &format!(".rdi/update-backups/v{i}/config/old"), b"before");
    }
    put(&root, "mods/mine.jar", &review_jar("1.0"));
    let jar = review_jar("2.0");
    publish(&e.server, "s", &[("mods/other.jar", jar.as_slice())], json!({}));
    complete(&e, upgrade("r", "s"));
    let dest = e.deps.versions.join(version_id(PACK, "s"));
    let n = std::fs::read_dir(dest.join(diff::BACKUPS)).unwrap().count();
    assert_eq!(n, 5);
}

#[test]
fn review2_layered_metadata() {
    let e = env("s");
    publish(&e.server, "s", &[], json!({}));
    complete(&e, request("s", false));
    let src = e.deps.versions.join(version_id(PACK, "s"));
    let mut b: Value = serde_json::from_slice(&std::fs::read(src.join(diff::BASELINE)).unwrap()).unwrap();
    b["version"] = json!("r");
    b["emptyClientPack"] = json!(false);
    b["officialClientFiles"] = json!([{"path":"screenshots/player.png","size":12,"sha1":sha1(b"player bytes")}]);
    let file = e.data.join("upload.tar.zst");
    let bytes = serde_json::to_vec(&b).unwrap();
    std::fs::write(&file, tar_zst(&[("overrides/.rdi/installed-manifest.json", bytes.as_slice())])).unwrap();
    let local = LocalInstall {
        modpack_id: PACK.to_string(),
        version: "r".into(),
        mc_version: "V211".into(),
        fabric: false,
        mods: vec![],
        extras: vec![],
        archive: file,
        embedded_names: Default::default(),
    };
    let worker = e.deps.clone();
    let run = e
        .deps
        .tasks
        .submit(&e.deps.runtime, "upload".into(), "upload-test".into(), move |ctx| {
            install_local(&worker, &ctx, local)
        });
    let snap = wait(&e.deps, &run);
    assert_eq!(snap["status"], 2, "{snap}");
    let root = e.deps.versions.join(version_id(PACK, "r"));
    let exact = diff::exact(&root, PACK, "r").unwrap().is_some();
    put(&root, "screenshots/player.png", b"player bytes");
    publish(&e.server, "r", &[], json!({}));
    let task = start(&e.deps, repair_request("r", false)).unwrap();
    assert_eq!(wait(&e.deps, &task)["status"], 3);
    assert!(!exact && root.join("screenshots/player.png").exists());
    assert!(diff::exact(&root, PACK, "r").unwrap().is_none());
}

#[test]
fn review2_slug_prefix() {
    let e = env("s");
    publish(&e.server, "r", &[], json!({}));
    complete(&e, request("r", false));
    let src = e.deps.versions.join(version_id(PACK, "r"));
    let personal = "alpha_extra_mr_abc.jar";
    put(&src, &format!("mods/{personal}"), &review_jar("1.0"));
    put(
        &src,
        ".rdi/content-installations.json",
        json!({"entries":[{"type":"MOD","source":"mr","projectId":"other","versionId":"1","fileName":personal}]})
            .to_string()
            .as_bytes(),
    );
    complete(&e, upgrade("r", "s"));
    let dest = e.deps.versions.join(version_id(PACK, "s"));
    assert!(dest.join("mods").join(personal).exists());
    assert_eq!(diff::records_in(&dest).unwrap().len(), 1);
}

#[test]
fn review2_changed_while_repairing() {
    let e = env("r");
    publish(&e.server, "r", &[("config/player.toml", b"was-original")], json!({}));
    complete(&e, request("r", false));
    let root = e.deps.versions.join(version_id(PACK, "r"));
    let path = format!("/modpack/{PACK}/version/r/client");
    let prev = e.server.gets(&path);
    let response = publish(&e.server, "r", &[("mods/new.jar", b"new")], json!({}));
    e.server.routes.file(&path, response, Duration::from_millis(650));
    let run = start(&e.deps, repair_request("r", false)).unwrap();
    let start_time = Instant::now();
    while e.server.gets(&path) == prev && start_time.elapsed().as_secs() < 10 {
        std::thread::sleep(Duration::from_millis(4));
    }
    assert!(e.server.gets(&path) > prev && e.deps.tasks.running());
    put(&root, "config/player.toml", b"changed by player");
    let status = wait(&e.deps, &run);
    assert_eq!(status["status"], 2, "{status}");
    assert_eq!(
        std::fs::read(root.join(diff::BACKUPS).join("r/config/player.toml")).unwrap(),
        b"changed by player"
    );
}

#[test]
fn post_commit_checks_both_trees() {
    for (version, file) in [("old", "journeymap/mine"), ("new", "saves/A/level.dat"), ("new", "journeymap/mine")] {
        let d = temp();
        let v = d.join("mc/versions");
        crash_at(&d, "PostCommit");
        std::fs::remove_file(v.join(version_id(PACK, version)).join(file)).unwrap();
        let report = tx::recover(&v, &Default::default(), None);
        assert!(!report.message.is_empty());
        assert!(v.join(version_id(PACK, "old")).exists());
    }
}
#[test]
fn repairs_already_applied_and_damaged_payloads() {
    let d = temp();
    let v = d.join("mc/versions");
    crash_at(&d, "repair-10");
    let root = v.join(version_id(PACK, "old"));
    let stage = std::fs::read_dir(root.join(".rdi"))
        .unwrap()
        .flatten()
        .find(|f| f.file_name().to_string_lossy().starts_with("repair-") && !f.file_name().to_string_lossy().starts_with("repair-copy"))
        .unwrap()
        .path();
    put(&stage, "mods/14.jar", b"damaged");
    put(&root, "mods/02.jar", b"edited");
    let report = tx::recover(&v, &Default::default(), None);
    assert!(report.message.is_empty(), "{report:?}");
    for file in ["mods/02.jar", "mods/14.jar"] {
        assert_eq!(std::fs::read(root.join(file)).unwrap(), b"ok");
    }
}

#[test]
fn guarded_host_start_checks_version_account_task_and_lease_before_post() {
    use crate::play::room::{ExpectedPack, HostPack, RoomDeps, RoomStart, start_checked};
    let e = env("A");
    let run = start(&e.deps, request("A", false)).unwrap();
    assert_eq!(wait(&e.deps, &run)["status"], 2);
    let room = RoomDeps {
        play: crate::play::Deps {
            sessions: e.deps.sessions.clone(),
            runtime: e.deps.runtime.clone(),
            install: crate::mc_install::Deps {
                downloader: e.deps.store.downloader.clone(),
                server_base: None,
                auth_headers: Arc::new(|_| Default::default()),
                prefer_mirror: false,
                mc_dir: e.data.join("mc"),
                java: Default::default(),
                host: crate::mc_launch::manifest::Host::current(),
            },
            database: e.data.join("data.db"),
            max_memory_mb: 0,
            launcher_version: "test".into(),
        },
        install: e.deps.clone(),
        endpoint: crate::route::Endpoint::new(&e.server.url),
        runtime_dir: e.data.join("runtime"),
        tools: e.data.join("tools"),
        account_name: "player".into(),
        uid: PACK.into(),
    };
    let attempt = |version: &str, task: &str, cancelled: bool| {
        let cancel = Cancellation::default();
        if cancelled {
            cancel.cancel();
        }
        let request = RoomStart {
            host_id: PACK.into(),
            allow_duplicate: false,
            window: (800, 600),
            expected: Some(ExpectedPack {
                id: PACK.into(),
                version: "A".into(),
                run: task.into(),
                cancel,
            }),
        };
        let pack = HostPack {
            detail: serde_json::from_value(json!({"_id":PACK,"name":"test","port":25565,"modpack":{"id":PACK},"packVer":version})).unwrap(),
            mc_version: "V211",
            loader: "neoforge",
            version_name: version.into(),
            version_id: version_id(PACK, version),
            version_dir: e.deps.versions.join(version_id(PACK, version)),
            state: State::Installed,
            active: vec![],
        };
        // Fake server deliberately returns 404 for POST, so no real game is launched.
        assert!(e._runtime.block_on(start_checked(&room, request, pack)).is_err());
    };
    let posts = || {
        e.server
            .log
            .lock()
            .unwrap()
            .iter()
            .filter(|l| l.starts_with(&format!("POST /host/{PACK}/start ")))
            .count()
    };
    attempt("B", &run, false);
    attempt("A", "wrong", false);
    attempt("A", &run, true);
    let lease = e.deps.sessions.reserve_pack_removal(&version_id(PACK, "A")).unwrap();
    attempt("A", &run, false);
    assert_eq!(posts(), 0);
    drop(lease);
    attempt("A", &run, false);
    assert_eq!(posts(), 1);
    assert_eq!(e.deps.sessions.alive_count(&version_id(PACK, "A")), 0);
}

#[test]
fn archive_mod_overlap_verifies_platform_bytes() {
    use sha2::Digest as _;
    let e = env("same");
    for (platform, hash) in [
        ("cf", murmur2(CF_JAR).to_string()),
        ("github", format!("{:x}", sha2::Sha256::digest(CF_JAR))),
        ("mr", sha1(CF_JAR)),
    ] {
        let path = format!("mods/example_{platform}_{hash}.jar");
        let metadata = json!({"mods":[{"platform":platform,"projectId":"2","slug":"example","fileId":"200","hash":hash,"side":"BOTH"}]});
        publish(&e.server, platform, &[(&path, CF_JAR)], metadata.clone());
        complete(&e, request(platform, false));
        let bad = format!("{platform}-bad");
        publish(&e.server, &bad, &[(&path, b"different")], metadata);
        if let Ok(run) = start(&e.deps, request(&bad, false)) {
            assert_eq!(wait(&e.deps, &run)["status"], 3);
        }
        assert!(!e.deps.versions.join(version_id(PACK, &bad)).exists());
    }
}

#[cfg(windows)]
#[test]
fn junction_cache_probe_cannot_remove_target() {
    let mut e = env("link");
    let target = e.data.join("real-cache");
    std::fs::create_dir(&target).unwrap();
    let junction = e.data.join("junction");
    let status = std::process::Command::new("cmd.exe")
        .args(["/D", "/C", "mklink", "/J"])
        .arg(&junction)
        .arg(&target)
        .status()
        .unwrap();
    assert!(status.success());
    e.deps.store.root = junction.clone();
    let d = Digest::new(Algorithm::Sha1, &sha1(b"ok")).unwrap();
    let original = crate::content_store::cache_file(&target, &d);
    std::fs::write(&original, b"no").unwrap();
    let result = e.deps.store.verified_cache(&d, 2, &Default::default());
    std::fs::remove_dir(&junction).unwrap();
    assert!(result.is_err());
    assert_eq!(std::fs::read(original).unwrap(), b"no");
}

#[test]
#[cfg(windows)]
#[ignore = "moves only an isolated test fixture to the Windows Recycle Bin"]
fn real_recycle_after_retirement_before_log_update() {
    let d = temp();
    let v = d.join("mc/versions");
    crash_at(&d, "retired");
    let retired = std::fs::read_dir(v.join(".rdi-retired")).unwrap().next().unwrap().unwrap().path();
    assert!(retired.starts_with(&v) && retired.join(".rdi/installed-manifest.json").is_file());
    trash::delete(&retired).unwrap();
    assert!(!retired.exists());
    let report = tx::recover(&v, &Default::default(), None);
    assert!(report.message.is_empty(), "{report:?}");
    assert_eq!(
        std::fs::read(v.join(version_id(PACK, "new")).join("saves/A/level.dat")).unwrap(),
        b"world"
    );
}

#[test]
fn retirement_checks_for_late_changes() {
    let d = temp();
    let v = d.join("mc/versions");
    crash_at(&d, "retired");
    let retired = std::fs::read_dir(v.join(".rdi-retired")).unwrap().next().unwrap().unwrap().path();
    put(&retired, "screenshots/new.png", b"new");
    let sessions = crate::play::Sessions::default();
    let report = tx::recover(&v, &sessions, None);
    assert!(!report.message.is_empty() && report.unlock.is_none());
    assert_eq!(std::fs::read(retired.join("screenshots/new.png")).unwrap(), b"new");
    assert!(sessions.reserve_pack_removal(&version_id(PACK, "old")).is_err());
}

#[test]
#[cfg(windows)]
fn locked_source_does_not_get_recycled_or_marked_on_rename_failure() {
    use std::os::windows::fs::OpenOptionsExt;
    let d = temp();
    let v = d.join("mc/versions");
    crash_at(&d, "PostCommit");
    let old = v.join(version_id(PACK, "old"));
    let handle = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .custom_flags(0x02000000)
        .open(&old)
        .unwrap();
    let s = crate::play::Sessions::default();
    let report = tx::recover(&v, &s, None);
    assert!(
        !report.message.is_empty() && old.is_dir() && !old.join(".rdi/retired.json").exists(),
        "{report:?}"
    );
    drop(handle);
    assert!(tx::recover(&v, &s, None).message.is_empty());
}

#[test]
fn unlock_prompt_always_identifies_the_manual_transaction() {
    let a = temp();
    let b = temp();
    crash_at(&a, "before-swap");
    crash_at(&b, "repair-10");
    let v = a.join("mc/versions");
    let s = crate::play::Sessions::default();
    put(&v.join(version_id(PACK, "old")), "saves/A/late", b"keep");
    let repair = std::fs::read_dir(b.join("mc/versions/.rdi-tx")).unwrap().next().unwrap().unwrap();
    // Give the unrelated interrupted repair a different pack and no payload.
    let other = "aaaaaaaaaaaaaaaaaaaaaaaa";
    let log = std::fs::read_to_string(repair.path()).unwrap().replace(PACK, other);
    let path = v.join(".rdi-tx").join(repair.file_name());
    std::fs::write(&path, &log).unwrap();
    let report = tx::recover(&v, &s, None);
    assert_eq!(report.issues.len(), 2, "{report:?}");
    let id = report.unlock.unwrap();
    assert!(report.message.contains(PACK) && !report.message.contains(other));
    assert_eq!(report.issues[0].0, id);
    let after = tx::recover(&v, &s, Some(&id));
    assert!(after.unlock.is_none() && after.message.contains(other));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), log);
    assert!(s.reserve_pack_removal(&version_id(other, "old")).is_err());
    assert!(s.reserve_pack_removal(&version_id(PACK, "old")).is_ok());
}
#[test]
fn stopped_host_keeps_version_until_post_returns() {
    use crate::play::room::{HostPack, RoomDeps, RoomStart, start_checked};
    let e = env("A");
    let run = start(&e.deps, request("A", false)).unwrap();
    assert_eq!(wait(&e.deps, &run)["status"], 2);
    let room = RoomDeps {
        play: crate::play::Deps {
            sessions: e.deps.sessions.clone(),
            runtime: e.deps.runtime.clone(),
            install: crate::mc_install::Deps {
                downloader: e.deps.store.downloader.clone(),
                server_base: None,
                auth_headers: Arc::new(|_| Default::default()),
                prefer_mirror: false,
                mc_dir: e.data.join("mc"),
                java: Default::default(),
                host: crate::mc_launch::manifest::Host::current(),
            },
            database: e.data.join("data.db"),
            max_memory_mb: 0,
            launcher_version: "test".into(),
        },
        install: e.deps.clone(),
        endpoint: crate::route::Endpoint::new(&e.server.url),
        runtime_dir: e.data.join("runtime"),
        tools: e.data.join("tools"),
        account_name: "player".into(),
        uid: PACK.into(),
    };
    let v = version_id(PACK, "A");
    let root = e.deps.versions.join(&v);
    let hash = "a".repeat(40);
    let file = format!("mods/abc_mr_{hash}.jar");
    put(&root, &file, b"local-base-mod");
    let path = format!("/host/{PACK}/start");
    e.server.routes.json(&path, json!({}));
    e.server.routes.0.lock().unwrap().get_mut(&path).unwrap().delay = Duration::from_millis(750);
    e.server.routes.json(&format!("/modpack/{PACK}/play"), json!({}));
    let pack = HostPack {
        detail: serde_json::from_value(json!({"_id":PACK,"name":"test","port":25565,"modpack":{"id":PACK},"packVer":"A",
            "disabledMods":[{"platform":"mr","projectId":"abc","slug":"abc","fileId":"1","hash":hash,"side":"BOTH"}]}))
        .unwrap(),
        mc_version: "V211",
        loader: "neoforge",
        version_name: "A".into(),
        version_id: v.clone(),
        version_dir: root.clone(),
        state: State::Installed,
        active: vec![],
    };
    let request = RoomStart {
        host_id: PACK.into(),
        allow_duplicate: false,
        window: (800, 600),
        expected: None,
    };
    let fut = e._runtime.spawn(async move { start_checked(&room, request, pack).await.is_ok() });
    let started = Instant::now();
    while !e.server.log.lock().unwrap().iter().any(|l| l.starts_with(&format!("POST {path} "))) {
        assert!(started.elapsed() < Duration::from_secs(8));
        std::thread::sleep(Duration::from_millis(4));
    }
    let sessions = &e.deps.sessions;
    assert!(sessions.reserve_pack_removal(&v).is_err());
    let first = sessions.views()[0].id.clone();
    sessions.stop(&first, false).unwrap();
    assert!(sessions.reserve_pack_removal(&v).is_err());
    assert!(sessions.reserve_pack_mutation(&[&v], crate::play::MutationKind::Upgrade).is_err());
    assert!(!e._runtime.block_on(fut).unwrap());
    assert!(root.join(&file).exists());
    assert!(
        !e.server
            .log
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.starts_with(&format!("POST /modpack/{PACK}/play ")))
    );
    assert!(sessions.reserve_pack_removal(&v).is_ok());
}
#[test]
fn secondary_id_conflicts_are_backed_up() {
    let buf = std::io::Cursor::new(Vec::new());
    let mut zip = zip::ZipWriter::new(buf);
    zip.start_file("META-INF/neoforge.mods.toml", zip::write::SimpleFileOptions::default())
        .unwrap();
    write!(
        &mut zip,
        "[[mods]]\nmodId=\"bundle\"\nversion=\"2.0\"\n[[mods]]\nmodId=\"reviewmod\"\nversion=\"2.0\""
    )
    .unwrap();
    let jar = zip.finish().unwrap().into_inner();
    for repair in [false, true] {
        let e = env("r");
        publish(&e.server, "r", &[], json!({}));
        complete(&e, request("r", false));
        let src = e.deps.versions.join(version_id(PACK, "r"));
        let personal = review_jar("1.0");
        put(&src, "mods/personal.jar", &personal);
        put(&src, ".rdi/content-installations.json",
            json!({"entries":[{"type":"MOD","source":"mr","projectId":"me","versionId":"1","fileName":"personal.jar"}]}).to_string().as_bytes());
        assert_eq!(diff::records_in(&src).unwrap().len(), 1);
        let dest = if repair { "r" } else { "s" };
        publish(&e.server, dest, &[("mods/official.jar", jar.as_slice())], json!({}));
        complete(&e, if repair { repair_request("r", false) } else { upgrade("r", "s") });
        let dst = e.deps.versions.join(version_id(PACK, dest));
        assert!(!dst.join("mods/personal.jar").exists());
        assert_eq!(
            std::fs::read(dst.join(".rdi/update-backups/r/mods/personal.jar")).unwrap(),
            personal
        );
        assert!(diff::records_in(&dst).unwrap().is_empty());
        assert_eq!(std::fs::read(dst.join("mods/official.jar")).unwrap(), jar);
        assert!(diff::exact(&dst, PACK, dest).unwrap().is_some());
    }
}
#[test]
fn reject_duplicate_official_ids_before_commit() {
    let e = env("r");
    publish(&e.server, "r", &[], json!({}));
    complete(&e, request("r", false));
    publish(
        &e.server,
        "s",
        &[("mods/a.jar", &review_jar("1.0")), ("mods/b.jar", &review_jar("2.0"))],
        json!({}),
    );
    for req in [upgrade("r", "s"), request("s", false)] {
        let id = start(&e.deps, req).unwrap();
        let result = wait(&e.deps, &id);
        assert_eq!(result["status"], 3, "{result}");
        assert!(result.to_string().contains("官方模组重复"), "{result}");
        assert!(!e.deps.versions.join(version_id(PACK, "s")).exists());
    }
}
#[test]
fn preview_without_migration_uses_the_same_sibling_as_install() {
    let e = env("target");
    let v = &e.deps.versions;
    let a = v.join(version_id(PACK, "a"));
    let b = v.join(version_id(PACK, "b"));
    let bytes = vec![42u8; 123456];
    put(&a, "mods/old.jar", &bytes);
    put(&b, "mods/new.jar", b"irrelevant");
    filetime::set_file_mtime(&a, filetime::FileTime::from_unix_time(1700000000, 0)).unwrap();
    filetime::set_file_mtime(&b, filetime::FileTime::from_unix_time(1700001000, 0)).unwrap();
    publish(&e.server, "target", &[("mods/only.jar", &bytes)], json!({}));
    let preview = preview::estimate_update(&e.deps, PACK, "target", Update::default(), &Default::default()).unwrap();
    filetime::set_file_mtime(&a, filetime::FileTime::from_unix_time(1700002000, 0)).unwrap();
    let reused = preview::estimate_update(&e.deps, PACK, "target", Update::default(), &Default::default()).unwrap();
    assert!(reused.description.contains("下载约0B"));
    filetime::set_file_mtime(&a, filetime::FileTime::from_unix_time(1700000000, 0)).unwrap();
    let path = format!("/modpack/{PACK}/version/target/client");
    let n = e.server.gets(&path);
    complete(&e, request("target", false));

    assert!(e.server.gets(&path) > n);
    assert!(preview.description.contains("完整客户端包"));
}
