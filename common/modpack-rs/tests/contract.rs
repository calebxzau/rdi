use rdi_modpack::*;
use std::time::Duration;
use uuid::Uuid;

fn manifest() -> InstallManifest {
    serde_json::from_str(include_str!("fixtures/installed.json")).unwrap()
}

fn publication() -> Publish {
    let draft = Draft {
        target: Target::NewPack {
            name: "测试".into(),
            visibility: Visibility::Listed,
        },
        version_name: "1.0".into(),
        start: Start::Create,
        worlds: vec![],
        content: manifest().content,
    };
    Publish {
        metadata: None,
        publication_id: Uuid::now_v7(),
        test: PublicationTest::Passed(TestResult {
            test_key: draft.test_key().unwrap(),
            healthy_millis: 10000,
        }),
        draft,
        changelog: String::new(),
        note: String::new(),
    }
}

#[test]
fn uploads_default_to_v1_even_when_v2_is_supported() {
    use Source::*;
    for mc in ["1.21.1", "V211"] {
        assert_eq!(Source::resolve(None, mc, "NeoForge").unwrap(), V1);
        assert_eq!(Source::resolve(Some(V1), mc, "NeoForge").unwrap(), V1);
        assert_eq!(Source::resolve(Some(V2), mc, "NeoForge").unwrap(), V2);
    }
    for (mc, loader) in [
        ("1.20.1", "neoforge"),
        ("1.21.1", "Forge"),
        ("1.21.1", "fabric"),
    ] {
        assert_eq!(Source::resolve(None, mc, loader).unwrap(), V1);
        assert!(Source::resolve(Some(V2), mc, loader).is_err());
    }
    assert!(Source::resolve(None, "", "neoforge").is_err());
}

#[test]
fn revision_pair_and_access() {
    let r = manifest().revision;
    assert_eq!(
        Revision::from_host(Source::V1, r.modpack_id, None, None).unwrap(),
        None
    );
    assert_eq!(
        Revision::from_host(Source::V2, r.modpack_id, Some(r.version_id), Some(1)).unwrap(),
        Some(r)
    );
    for (version, rev) in [
        (None, None),
        (None, Some(1)),
        (Some(r.version_id), None),
        (Some(r.version_id), Some(0)),
    ] {
        assert!(Revision::from_host(Source::V2, r.modpack_id, version, rev).is_err());
    }
    assert!(!Status::Yanked.permits_install(false));
    assert!(Status::Yanked.permits_install(true));
    for s in [
        Status::Blocked,
        Status::Purged,
        Status::Building,
        Status::Failed,
    ] {
        assert!(!s.permits_install(true));
    }
}

#[test]
fn platform_has_one_hash_and_one_cache_key() {
    for (p, value, suffix) in [
        (Platform::CurseForge, "4294967295".into(), "murmur2"),
        (Platform::Modrinth, "a".repeat(40), "sha1"),
        (Platform::GitHub, "f".repeat(64), "sha256"),
    ] {
        assert!(p.valid_hash(&value));
        assert_eq!(p.cache_suffix(), suffix);
        assert!(!p.valid_hash(&(value + "0")));
    }
    assert!(!Platform::CurseForge.valid_hash("4294967296"));
    assert!(!Platform::Modrinth.valid_hash(&"C".repeat(40)));
    let mut item = manifest().content.items.remove(0);
    item.platform = Platform::GitHub;
    item.hash = "a".repeat(64);
    item.project_id = "rdi/foo".into();
    item.file_id = "v1/file.jar".into();
    item.validate().unwrap();
    item.file_id = "v1/foo/file.jar".into();
    assert!(item.validate().is_err());
}

#[test]
fn no_file_traversal_private_files_or_case_conflicts() {
    let mut m = manifest().content;
    for bad in [
        "../bad",
        "/abs",
        "a//b",
        "a/./b",
        "dir/..",
        "C:/foo",
        "x\\y",
        "a\0b",
        "nul.txt",
        "AUX",
        "dir./a",
        "Logs/x",
        "options.txt",
        "servers.dat",
        "crash-reports/x",
        ".rdi/x",
        "saves/my/level.dat",
        "Mods/ABC.jar",
        "mods/abc.jar/dir",
        "mods",
    ] {
        m.files[0].path = bad.into();
        assert!(m.check(DEFAULT_BYTES, &[]).is_err(), "{bad}");
    }
}

#[test]
fn world_inclusion_is_explicit_and_never_managed() {
    let mut d = publication().draft;
    let world = "saves/作者提供".to_string();
    d.start = Start::Bundled {
        directory: world.clone(),
    };
    d.content.files[0].path = format!("{world}/level.dat");
    assert!(d.validate(DEFAULT_BYTES).is_err());
    d.worlds.push(world);
    assert!(d.validate(DEFAULT_BYTES).is_err());
    d.content.files[0].policy = Policy::IfMissing;
    d.validate(DEFAULT_BYTES).unwrap();
    d.content.files.clear();
    assert!(d.validate(DEFAULT_BYTES).is_err());
}

#[test]
fn count_paths_before_dedup_and_sort_for_hashing() {
    let mut p = publication();
    let mut b = p.draft.content.files[0].clone();
    b.path = "config/b.txt".into();
    p.draft.content.files.push(b);
    let sum = p.draft.content.check(6, &[]).unwrap();
    assert_eq!(sum.total_raw_size, 6);
    assert!(p.draft.content.check(5, &[]).is_err());
    let key = p.draft.test_key().unwrap();
    p.draft.content.files.reverse();
    assert_eq!(p.draft.content.check(6, &[]).unwrap(), sum);
    assert_eq!(p.draft.test_key().unwrap(), key);
    let pre = p.preflight().unwrap();
    assert!(pre.unique_files(Some(5)).is_err());
    assert_eq!(pre.unique_files(Some(6)).unwrap().len(), 1);
    p.draft.content.files[0].raw_size = 7;
    assert!(p.preflight().unwrap().unique_files(None).is_err());
    assert!(p.draft.content.check(DEFAULT_BYTES, &[]).is_err());
}

#[test]
fn exact_file_and_byte_limits() {
    let mut p = publication().preflight().unwrap();
    p.files[0].1 = DEFAULT_BYTES;
    p.unique_files(None).unwrap();
    p.files[0].1 += 1;
    assert!(p.unique_files(None).is_err());
    p.unique_files(Some(DEFAULT_BYTES + 1)).unwrap();
    p.files[0].1 = 0;
    p.files.resize(MAX_FILES, p.files[0].clone());
    p.unique_files(None).unwrap();
    p.files.push(p.files[0].clone());
    assert!(p.unique_files(None).is_err());
}

#[test]
fn skipping_is_explicit_and_never_waives_content_checks() {
    let mut p = publication();
    let normal = serde_json::to_value(&p).unwrap();
    assert_eq!(normal["test"]["healthyMillis"], 10000);
    assert!(normal["test"]["testKey"].is_string());
    p.test = PublicationTest::Skipped;
    let skipped = serde_json::to_value(&p).unwrap();
    assert_eq!(skipped["test"], "skipped");
    assert_eq!(serde_json::from_value::<Publish>(skipped).unwrap(), p);
    assert!(p.check(DEFAULT_BYTES).is_err());
    p.check_for_player(DEFAULT_BYTES, true).unwrap();
    p.draft.version_name.clear();
    assert!(p.check_for_player(DEFAULT_BYTES, true).is_err());
}

#[test]
fn test_evidence_tracks_only_the_playable_draft() {
    let mut p = publication();
    let raw = serde_json::to_string(&p).unwrap();
    assert_eq!(serde_json::from_str::<Publish>(&raw).unwrap(), p);
    p.check(DEFAULT_BYTES).unwrap();
    let key = p.fingerprint().unwrap();
    p.note = "修复脚本".into();
    p.check(DEFAULT_BYTES).unwrap();
    assert_ne!(p.fingerprint().unwrap(), key);
    let PublicationTest::Passed(test) = &mut p.test else {
        unreachable!()
    };
    test.healthy_millis = 9999;
    assert!(p.check(DEFAULT_BYTES).is_err());
    assert!(p.check_for_player(DEFAULT_BYTES, true).is_err());
    let PublicationTest::Passed(test) = &mut p.test else {
        unreachable!()
    };
    test.healthy_millis = 10000;
    p.draft.content.loader_version = "21.1.266".into();
    assert!(p.check(DEFAULT_BYTES).is_err());
    p.draft.content.loader_version = "21.1.265".into();
    p.draft.target = Target::NewVersion {
        modpack_id: Uuid::now_v7(),
    };
    assert!(p.check(DEFAULT_BYTES).is_err());
}

#[test]
fn ten_continuous_seconds_need_both_client_and_server() {
    let mut h = WorldHealth::default();
    let s = Duration::from_secs;
    assert_eq!(h.observe(s(0), false, true, Some(1)), s(0));
    for i in 1..=10 {
        assert!(h.observe(s(i), true, true, Some(i)) < HEALTHY_FOR);
    }
    assert_eq!(h.observe(s(11), true, true, Some(11)), HEALTHY_FOR);
    assert_eq!(h.observe(s(12), true, true, Some(11)), s(0));
    assert_eq!(h.observe(s(13), true, false, Some(13)), s(0));
    assert_eq!(h.observe(s(14), true, true, Some(14)), s(0));
    assert_eq!(h.observe(s(25), true, true, Some(25)), s(0));
    assert_eq!(h.observe(s(26), true, true, None), s(0));
}

#[test]
fn metadata_changes_publication_but_keeps_world_test() {
    let mut p = publication();
    let original = p.fingerprint().unwrap();
    p.metadata = Some(PackInfo {
        summary: Some("简介".into()),
        categories: Some(vec!["TECH".into()]),
        ..Default::default()
    });
    p.check(DEFAULT_BYTES).unwrap();
    assert_ne!(original, p.fingerprint().unwrap());
    assert_eq!(
        p.draft
            .preflight(p.publication_id, p.metadata.as_ref(), "", "")
            .unwrap(),
        p.preflight().unwrap()
    );
    p.metadata.as_mut().unwrap().name = Some("另一个包".into());
    assert!(p.check(DEFAULT_BYTES).is_err());
    p.metadata.as_mut().unwrap().name = None;
    p.draft.target = Target::NewVersion {
        modpack_id: Uuid::now_v7(),
    };
    let PublicationTest::Passed(test) = &mut p.test else {
        unreachable!()
    };
    test.test_key = p.draft.test_key().unwrap();
    assert!(p.check(DEFAULT_BYTES).is_err());
    assert!(
        PackInfo {
            categories: Some(vec!["TECH".into(), "TECH".into()]),
            ..Default::default()
        }
        .check()
        .is_err()
    );
}
