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
    let author = scan.candidates.iter().find(|c| c.selectable).unwrap();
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
