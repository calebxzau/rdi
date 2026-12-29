use super::super::reader_tests::{with_ctx, zip_bytes};
use super::{
    maps::{Scan, Selection},
    stage::Prepared,
    *,
};
use crate::{tasks::Cancellation, test_dir::TestDir};
use std::fs;
use std::io::Write;
use std::path::Path;

fn write(root: &Path, path: &str, data: &[u8]) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, data).unwrap();
}

fn archive(root: &Path, path: &str, entries: &[(&str, &[u8])]) {
    let target = root.join(path);
    fs::create_dir_all(target.parent().unwrap()).unwrap();
    let mut zip = zip::ZipWriter::new(fs::File::create(target).unwrap());
    for (name, data) in entries {
        zip.start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.write_all(data).unwrap();
    }
    zip.finish().unwrap();
}

#[test]
fn v2_requires_explicit_selection_and_a_compatible_pack_and_runtime() {
    let mut summary = super::super::source::Summary {
        kind: super::super::source::Kind::CurseForge,
        name: "pack".into(),
        version: "1.0".into(),
        mc_version: "V211".into(),
        loader: "neoforge".into(),
    };
    assert!(target(&summary, "pack", None, None).unwrap().is_none());
    assert!(matches!(
        target(&summary, "pack", None, Some(Source::V2)).unwrap(),
        Some(Target::NewPack { .. })
    ));
    let legacy = Some("0123456789abcdef01234567");
    assert!(target(&summary, "pack", legacy, None).unwrap().is_none());
    assert!(target(&summary, "pack", legacy, Some(Source::V2)).is_err());
    let id = Uuid::now_v7().to_string();
    assert!(target(&summary, "pack", Some(&id), None).is_err());
    assert!(target(&summary, "pack", Some(&id), Some(Source::V1)).is_err());
    assert!(matches!(
        target(&summary, "pack", Some(&id), Some(Source::V2)).unwrap(),
        Some(Target::NewVersion { .. })
    ));
    summary.mc_version = "V201".into();
    summary.loader = "forge".into();
    assert!(target(&summary, "pack", Some(&id), Some(Source::V2)).is_err());
    assert!(target(&summary, "pack", None, Some(Source::V2)).is_err());
    assert!(target(&summary, "pack", None, None).unwrap().is_none());
}

#[test]
fn v2_mod_list_includes_every_side_and_respects_both_kinds_of_override() -> Result<()> {
    use crate::pack_install::mods::{Mod, Side};
    let make = |id: u32, side: Side| -> Mod {
        serde_json::from_value(json!({
            "platform":"cf", "projectId":id.to_string(), "fileId":id.to_string(),
            "hash":id.to_string(), "slug":format!("mod-{id}"), "side":side
        }))
        .unwrap()
    };
    let mut mods = vec![
        make(1, Side::Server),
        make(2, Side::Client),
        make(3, Side::Both),
        make(4, Side::Unknown),
        make(5, Side::Server),
        make(6, Side::Server),
    ];
    mods[4].client_override_replaced = true;
    let mut replacement = make(7, Side::Client);
    replacement.project_id = "6".into();
    replacement.client_only_override = true;
    mods.push(replacement);
    let items = stage::Input::platform_items(&mods, &[])?;
    assert_eq!(
        items.iter().map(|m| m.file_id.as_str()).collect::<Vec<_>>(),
        ["1", "2", "3", "4", "7"]
    );
    for item in &items {
        item.validate()?;
        assert!(json!(item).get("side").is_none());
    }
    for m in &mut mods {
        m.side = Side::Both;
    }
    assert_eq!(items, stage::Input::platform_items(&mods, &[])?);
    Ok(())
}

#[test]
fn v2_test_overlay_preserves_embedded_zstd_jni() -> Result<()> {
    let root = TestDir::new("mpv2-test-runtime");
    let bytes = crate::zstd_jni::test_jar()?;
    write(&root, "original.jar", &bytes);
    let stage = Prepared::new(&root)?;
    let name = "mods/test.jar";
    let entry = stage.overlay(name, &root.join("original.jar"), &Cancellation::default())?;
    assert_eq!(fs::read(root.join("original.jar"))?, bytes);
    let copy = stage.game.join(name);
    assert_eq!(crate::mc_install::sha1_file(&copy)?, entry.sha1);
    let mut jar = zip::ZipArchive::new(fs::File::open(copy)?)?;
    let metadata: Value = serde_json::from_reader(jar.by_name("META-INF/jarjar/metadata.json")?)?;
    assert_eq!(metadata["jars"][0]["identifier"]["artifact"], "zstd-jni");
    assert!(jar.index_for_name("META-INF/jarjar/z.jar").is_some());
    Ok(())
}

#[test]
fn maps_are_excluded_by_default_and_selection_binds_all_source_bytes() {
    let root = TestDir::new("rdi-modpack-maps");
    write(&root, "overrides/saves/world/level.dat", b"author");
    write(&root, "overrides/saves/world/region/r.0.0.mca", b"chunks");
    write(&root, "overrides/saves/player/level.dat", b"played");
    write(&root, "overrides/saves/player/playerdata/p.dat", b"private");
    write(&root, "overrides/other/region/r.0.0.mca", b"backup");
    write(&root, "overrides/kubejs/startup_scripts/main.js", b"world");
    write(&root, "overrides/options.txt", b"private");
    archive(
        &root,
        "overrides/config/mixed.jar",
        &[("a/level.dat", b"one"), ("b/level.dat", b"two")],
    );
    let cancel = Cancellation::default();
    let scan = Scan::run("draft", &root, &cancel).unwrap();
    assert_eq!(scan.candidates.len(), 4);
    let (worlds, files) = scan.select(&[]).unwrap();
    assert!(worlds.is_empty());
    assert_eq!(files.len(), 1);
    let author = scan
        .candidates
        .iter()
        .find(|c| c.path == "saves/world")
        .unwrap();
    assert!(author.selectable);
    assert_eq!(
        json!(author)["references"],
        json!(["overrides/kubejs/startup_scripts/main.js"])
    );
    let choices = [Selection {
        id: author.id.clone(),
        evidence: "原始发行包".into(),
    }];
    let (worlds, files) = scan.select(&choices).unwrap();
    assert_eq!(worlds, ["saves/world"]);
    assert_eq!(files.len(), 3);
    write(&root, "overrides/saves/world/region/r.0.0.mca", b"edited");
    assert!(
        Scan::run("draft", &root, &cancel)
            .unwrap()
            .select(&choices)
            .is_err()
    );
    assert!(
        Scan::run("other", &root, &cancel)
            .unwrap()
            .select(&choices)
            .is_err()
    );
}

#[test]
fn jarjar_dependencies_and_ordinary_resources_are_not_worlds() -> Result<()> {
    let dir = TestDir::new("mpv2-assets");
    archive(
        &dir,
        "overrides/mods/lib.jar",
        &[
            (
                "META-INF/jarjar/dependency.jar",
                b"never decoded by map scan",
            ),
            ("dev/example/render/region/Chunk.class", b"code"),
            ("data/mod/advancements/recipes/item.json", b"{}"),
            ("stats/Counter.class", b"code"),
            ("dm/Handler.class", b"code"),
            ("playerdata/Player.class", b"code"),
            ("region/model.mca", b"model"),
        ],
    );
    archive(
        &dir,
        "overrides/resourcepacks/gui.zip",
        &[(
            "assets/minecraft/textures/gui/advancements/window.png",
            b"png",
        )],
    );
    write(&dir, "overrides/config/playerdata/format.json", b"{}");
    let scan = Scan::run("draft", &dir, &Cancellation::default())?;
    assert!(scan.candidates.is_empty());
    assert!(scan.excluded_sources().is_empty());
    assert_eq!(scan.select(&[])?.1.len(), 3);
    Ok(())
}

#[test]
fn only_the_agent_decides_world_provenance_and_selected_worlds_are_whole() -> Result<()> {
    let dir = TestDir::new("mpv2-map-evidence");
    for name in [
        "level.dat",
        "advancements/start.json",
        "playerdata/p.dat",
        "stats/a.json",
        "session.lock",
    ] {
        write(&dir, &format!("overrides/saves/start/{name}"), b"original");
    }
    write(&dir, "overrides/backups/start/level.dat", b"reserved");
    write(&dir, "overrides/quests.txt", b"overridden");
    write(&dir, "client-overrides/quests.txt", b"Load start");
    let cancel = Cancellation::default();
    let state = State::new(Target::NewPack {
        name: "test".into(),
        visibility: Visibility::Listed,
    });
    let report = analyze("draft", &dir, &state, &cancel)?;
    let hint = report["guidance"].as_str().unwrap();
    assert!(
        hint.contains("read_only=true") && hint.contains("来源不明") && hint.contains("evidence")
    );
    assert_eq!(report["summary"]["files"], 1);
    let scan = Scan::run("draft", &dir, &cancel)?;
    let [backup, world] = &scan.candidates[..] else {
        panic!("unexpected candidates")
    };
    assert!(!backup.selectable);
    assert!(world.selectable);
    assert_eq!(json!(world)["source"], "overrides/saves/start");
    let refs = &json!(world)["references"];
    assert_eq!(refs, &json!(["client-overrides/quests.txt"]));
    assert_eq!(
        fs::read(dir.join(refs[0].as_str().unwrap()))?,
        b"Load start"
    );
    let mut choice = Selection {
        id: world.id.clone(),
        evidence: "  ".into(),
    };
    assert!(scan.select(std::slice::from_ref(&choice)).is_err());
    choice.evidence = "原始发行文件和任务说明".into();
    let (worlds, files) = scan.select(&[choice])?;
    assert_eq!(worlds, ["saves/start"]);
    assert_eq!(files.len(), 6);
    assert!(
        files
            .iter()
            .all(|(p, _)| *p == "quests.txt" || p.starts_with("saves/start/"))
    );
    Ok(())
}

#[test]
fn a_nested_map_is_reviewed_as_part_of_its_entire_archive() -> Result<()> {
    let dir = TestDir::new("mpv2-nested");
    let zip = zip_bytes(&[
        ("a/level.dat", b"world"),
        ("b/DIM-1/region/r.-2.5.mca", b"data"),
    ]);
    let jar = zip_bytes(&[("level.dat_old", b"world")]);
    archive(
        &dir,
        "overrides/mods/maps.jar",
        &[("META-INF/jarjar/maps.zip", &zip), ("maps/map.jar", &jar)],
    );
    let scan = Scan::run("draft", &dir, &Cancellation::default())?;
    assert!(scan.select(&[])?.1.is_empty());
    let [candidate] = &scan.candidates[..] else {
        panic!("expected one archive")
    };
    assert_eq!(
        json!(candidate)["archive_worlds"],
        json!([
            "META-INF/jarjar/maps.zip!/a",
            "META-INF/jarjar/maps.zip!/b",
            "maps/map.jar!/."
        ])
    );
    let (worlds, files) = scan.select(&[Selection {
        id: candidate.id.clone(),
        evidence: "作者原件，三张地图已核对".into(),
    }])?;
    assert!(worlds.is_empty());
    assert_eq!(files[0].0, "mods/maps.jar");
    Ok(())
}

#[test]
fn root_world_does_not_hide_unrelated_mods() -> Result<()> {
    let dir = TestDir::new("mpv2-root-world");
    write(&dir, "overrides/level.dat", b"level");
    write(&dir, "overrides/region/r.1.1.mca", b"region");
    write(&dir, "overrides/stats/a.json", b"stats");
    archive(&dir, "overrides/mods/test.jar", &[("test.class", b"class")]);
    let scan = Scan::run("draft", &dir, &Cancellation::default())?;
    let (_, files) = scan.select(&[])?;
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].0, "mods/test.jar");
    Ok(())
}

#[test]
#[ignore = "Set RDI_TEST_V2_DRAFT to a saved V2 draft with server mods. Only reads the Mod list."]
fn v2_mods_from_existing_draft_include_server_gameplay() -> Result<()> {
    use crate::pack_install::mods::{Mod, Side};
    let input: Value = serde_json::from_slice(&fs::read(std::env::var("RDI_TEST_V2_DRAFT")?)?)?;
    let mods: Vec<Mod> = serde_json::from_value(input["pack"]["mods"].clone())?;
    let extras = serde_json::from_value::<Vec<_>>(input["pack"]["loaded"]["extras"].clone())?;
    let items = stage::Input::platform_items(&mods, &extras)?;
    let mut server = 0;
    for m in crate::pack_install::mods::v2_mods(&mods).filter(|m| m.side == Side::Server) {
        server += 1;
        assert!(items.iter().any(
            |item| item.target_path == format!("mods/{}", m.file_name()) && item.hash == m.hash
        ));
    }
    assert!(server > 0);
    for item in &items {
        item.validate()?;
    }
    println!("{} items, including {server} server mods", items.len());
    Ok(())
}

#[test]
#[ignore = "set RDI_SKYEXPLORER_MRPACK to the original SkyExplorer v0.2.4fix client export"]
fn skyexplorer_original_export_preserves_all_embedded_archives() -> Result<()> {
    use super::super::reader;
    use std::io::Read;
    let input = std::path::PathBuf::from(
        std::env::var_os("RDI_SKYEXPLORER_MRPACK").context("missing sample")?,
    );
    let work = TestDir::new("mpv2-sky");
    let cancel = Cancellation::default();
    let before = maps::source_hash(&input, &cancel)?;
    // Simulate only the declared platform files. All embedded files stay in the extracted copy.
    let index: Value = serde_json::from_reader(
        zip::ZipArchive::new(fs::File::open(&input)?)?.by_name("modrinth.index.json")?,
    )?;
    let declared: std::collections::BTreeSet<_> = index["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|file| file["hashes"]["sha1"].as_str().unwrap().to_owned())
        .collect();
    let (loaded, _, _) = with_ctx(
        &work,
        move |path, _, sent| match path {
            "version_files" => {
                let hashes: Vec<String> = serde_json::from_value(sent["hashes"].clone()).unwrap();
                let mut versions = serde_json::Map::new();
                for hash in hashes.into_iter().filter(|h| declared.contains(h)) {
                    let file = json!({"url":format!("https://cdn.modrinth.com/{hash}.jar"), "hashes":{"sha1":hash}});
                    let version = json!({"id":hash,"project_id":hash,"files":[file]});
                    versions.insert(hash, version);
                }
                Value::Object(versions)
            }
            "projects" => {
                let ids: Vec<String> = serde_json::from_str(sent["ids"].as_str().unwrap()).unwrap();
                Value::Array(ids.iter().map(|id| {
                    json!({"id":id,"slug":id,"client_side":"required","server_side":"required"})
                }).collect())
            }
            "fingerprints/432" => json!({"data":{"exactMatches":[]}}),
            other => panic!("unexpected platform request {other}"),
        },
        |ctx| reader::load_for(ctx, &input, true),
    );
    let loaded = loaded?;
    let scan = Scan::run("draft", &loaded.source_dir, &cancel)?;
    assert!(scan.candidates.is_empty(), "{:?}", scan.candidates);
    let (_, files) = scan.select(&[])?;
    let paths = files
        .iter()
        .map(|(p, _)| *p)
        .collect::<std::collections::BTreeSet<_>>();
    for file in [
        "mods/compixel-neoforge-1.21.1-0.2.0.jar",
        "mods/biggerstorage1.21.1-neoforge-1.0.0.jar",
        "mods/sable-neoforge-1.21.1-2.0.5-phase1-skyphysics1.jar",
        "mods/voxy-server-side-neoforge.jar",
        "resourcepacks/create_mcGUI_1.0.0.zip",
    ] {
        assert!(paths.contains(file), "missing {file}");
    }
    let count = |suffix: &str| paths.iter().filter(|p| p.ends_with(suffix)).count();
    assert_eq!((count(".jar"), count(".zip")), (78, 15));
    let voxy = "mods/voxy-server-side-neoforge.jar";
    let dependency = "META-INF/jarjar/zstd-jni-1.5.7-3.jar";
    let original = files.iter().find(|(name, _)| *name == voxy).unwrap().1;
    let prepared = Prepared::new(&work)?;
    let entry = prepared.overlay(voxy, original, &cancel)?;
    let installed = prepared.game.join(voxy);
    assert_eq!(crate::mc_install::sha1_file(&installed)?, entry.sha1);
    // V2 can recompress the outer ZIP. Both the nested JAR and its declaration must survive intact.
    let mut source = zip::ZipArchive::new(fs::File::open(original)?)?;
    let mut jar = zip::ZipArchive::new(fs::File::open(&installed)?)?;
    for name in [dependency, "META-INF/jarjar/metadata.json"] {
        let mut expected = Vec::new();
        let mut actual = Vec::new();
        source.by_name(name)?.read_to_end(&mut expected)?;
        jar.by_name(name)?.read_to_end(&mut actual)?;
        assert!(actual == expected, "changed Voxy dependency {name}");
    }
    let meta: Value = serde_json::from_reader(jar.by_name("META-INF/jarjar/metadata.json")?)?;
    assert!(meta["jars"].as_array().unwrap().iter().any(|entry| entry["path"] == dependency));
    assert_eq!(before, maps::source_hash(&input, &cancel)?);
    println!(
        "SkyExplorer original sha256={before}, {} files, 78 JAR, 15 ZIP, zero map candidates",
        paths.len()
    );
    Ok(())
}

#[test]
fn archive_transport_restores_the_exact_test_bytes_without_changing_original() {
    let root = TestDir::new("rdi-modpack-zip");
    archive(
        &root,
        "pack.jar",
        &[
            ("META-INF/MANIFEST.MF", b"manifest"),
            ("world/region/r.0.0.mca", b"chunks"),
        ],
    );
    let original = fs::read(root.join("pack.jar")).unwrap();
    let prepared = Prepared::new(&root).unwrap();
    let entry = prepared
        .overlay(
            "mods/pack.jar",
            &root.join("pack.jar"),
            &Cancellation::default(),
        )
        .unwrap();
    let mut store = Vec::new();
    rdi_modpack_archive::zip_profile::decompress(
        fs::File::open(prepared.files.join("mods/pack.jar.zst")).unwrap(),
        &mut store,
        1 << 20,
    )
    .unwrap();
    let mut restored = Vec::new();
    rdi_modpack_archive::zip_profile::install(std::io::Cursor::new(store), &mut restored, 1 << 20)
        .unwrap();
    assert_eq!(
        restored,
        fs::read(prepared.game.join("mods/pack.jar")).unwrap()
    );
    assert_eq!(entry.raw_size, restored.len() as u64);
    assert_eq!(fs::read(root.join("pack.jar")).unwrap(), original);
}

#[test]
fn bundled_author_world_validates_as_one_initial_copy() -> Result<()> {
    let root = TestDir::new("mpv2-bundled-map");
    let path = "saves/world/level.dat";
    write(&root, path, b"author");
    let stage = Prepared::new(&root)?;
    let file = stage.overlay(path, &root.join(path), &Cancellation::default())?;
    assert_eq!(file.policy, rdi_modpack::Policy::IfMissing);
    let content = rdi_modpack::Content {
        mc_version: "1.21.1".into(),
        loader: "neoforge".into(),
        loader_version: "21.1.265".into(),
        items: vec![],
        files: vec![file],
    };
    content.check(rdi_modpack::DEFAULT_BYTES, &["saves/world".into()])?;
    assert!(content.check(rdi_modpack::DEFAULT_BYTES, &[]).is_err());
    Ok(())
}

#[test]
fn oversized_approval_binds_the_exact_publish_request() -> Result<()> {
    let root = TestDir::new("mpv2-allowance");
    let mut draft = rdi_modpack::Draft {
        target: Target::NewPack {
            name: "test".into(),
            visibility: Visibility::Listed,
        },
        version_name: "1.0".into(),
        start: Start::Create,
        worlds: vec![],
        content: serde_json::from_str::<rdi_modpack::InstallManifest>(include_str!(
            "../../../../../common/modpack-rs/tests/fixtures/installed.json"
        ))?
        .content,
    };
    draft.content.files.truncate(1);
    draft.content.files[0].raw_size = rdi_modpack::DEFAULT_BYTES;
    let check = |draft: &rdi_modpack::Draft| stage::oversize_request(&root, draft, None, None);
    assert!(check(&draft)?.is_none());
    draft.content.files[0].raw_size += 1;
    let request = check(&draft)?.unwrap();
    assert_eq!(request, check(&draft)?.unwrap());
    draft.version_name = "2.0".into();
    assert_ne!(
        request.publication_id,
        check(&draft)?.unwrap().publication_id
    );
    Ok(())
}
