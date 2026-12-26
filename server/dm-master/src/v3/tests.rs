use super::{
    Envelope, File, Key, Kind, Manifest, Object, Records, StreamType,
    storage::{ObjectStore, Prepared},
};
use uuid::Uuid;

#[test]
fn reader_does_not_recreate_deleted_host() {
    let root = std::env::temp_dir().join(Uuid::now_v7().to_string());
    let reader = ObjectStore::reader(&root);
    let object = Object::of(b"nonempty").unwrap();
    assert!(!reader.exists(Key(Kind::Raw, object)).unwrap());
    assert!(!root.exists());
}

#[test]
fn initial_upload_owns_only_one_scratch_directory() -> anyhow::Result<()> {
    let temp = tempfile::tempdir()?;
    let stage = temp.path().join("staging");
    let path = temp.path().join("initial.dmin");
    let initial = Envelope::Initial {
        meta: serde_json::to_vec(&serde_json::json!({
            "name": "local", "hostPlayerId": Uuid::now_v7(), "createRequestId": Uuid::now_v7(),
            "modpackId": Uuid::now_v7(), "packVer": "1", "capturedAtMs": 1, "modFingerprint": {}
        }))?,
        manifest: Manifest {
            host: Uuid::nil(),
            sequence: 1,
            cycle: Uuid::now_v7(),
            records: Records {
                files: [("level.dat".to_owned(), File::Raw(Object::of(b"init")?))].into(),
                ..Records::default()
            },
        },
    };
    initial.encode(
        std::fs::File::create(&path)?,
        None,
        |_| Ok(b"init".to_vec()),
    )?;
    let host = Uuid::now_v7();
    let prepared = Prepared::decode(&stage, host, &path, StreamType::Initial, None)?;
    let entries = std::fs::read_dir(&stage)?.collect::<std::io::Result<Vec<_>>>()?;
    assert_eq!(entries.len(), 1);
    assert!(
        entries[0]
            .file_name()
            .to_string_lossy()
            .starts_with("transfer-")
    );
    assert!(entries[0].path().join("objects").is_dir());
    assert!(!stage.join("objects").exists());
    let revision = prepared.install(&temp.path().join("host"), None)?;
    assert_eq!(revision.manifest.host, host);
    assert_eq!(std::fs::read_dir(stage)?.count(), 0);
    Ok(())
}
