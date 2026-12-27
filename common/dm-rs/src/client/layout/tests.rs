use std::collections::HashMap;

use super::*;
use crate::client::cache::{CachePaths, WorldPool};

#[derive(Default)]
struct Fixture(HashMap<Key, Vec<u8>>);

impl Fixture {
    fn insert(&mut self, kind: Kind, bytes: Vec<u8>) -> Object {
        let object = Object::of(&bytes).unwrap();
        self.0.insert(Key(kind, object), bytes);
        object
    }
}

impl ObjectSource for Fixture {
    fn get(&self, key: Key) -> Result<Vec<u8>> {
        self.0.get(&key).cloned().context("missing test object")
    }

    fn payload(&self, key: Key) -> Result<Vec<u8>> {
        wire::pack(&self.get(key)?, 7, &[], MAX_FRAME)
    }
}

fn parent() -> Result<TempDir> {
    Ok(tempfile::tempdir_in(std::env::temp_dir().canonicalize()?)?)
}

fn manifest() -> Manifest {
    let host = uuid::Uuid::from_u128(0x01900000_0000_7000_8000_000000000001);
    let cycle = uuid::Uuid::from_u128(0x01900000_0000_7000_8000_000000000002);
    Manifest {
        host,
        sequence: 7,
        cycle,
        records: Default::default(),
    }
}

const LEVEL: &[u8] = b"\x0a\x00\x00\x0a\x00\x04Data\x0a\x00\x06Player\x01\x00\x03foo\x11\x00\x03\x00\x04Seed\x00\x00\x00\x07\x00\x0a\x00\x06Player\x00\x00";
const SANITIZED: &[u8] =
    b"\x0a\x00\x00\x0a\x00\x04Data\x03\x00\x04Seed\x00\x00\x00\x07\x00\x0a\x00\x06Player\x00\x00";

fn ungzip(path: &Path) -> Result<Vec<u8>> {
    let bytes = fs::read(path)?;
    let mut uncompressed = Vec::new();
    GzDecoder::new(bytes.as_slice()).read_to_end(&mut uncompressed)?;
    Ok(uncompressed)
}

#[test]
fn restores_levels_keep_unrelated_tags_and_players() -> Result<()> {
    for layout in [WorldLayout::Anvil1201, WorldLayout::Anvil1211] {
        check_restored_levels(layout)?;
    }
    Ok(())
}

fn check_restored_levels(layout: WorldLayout) -> Result<()> {
    let mut fixture = Fixture::default();
    let mut manifest = manifest();
    let level = fixture.insert(Kind::Nbt, LEVEL.to_vec());
    let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
    encoder.write_all(LEVEL)?;
    let old = fixture.insert(Kind::Raw, encoder.finish()?);
    let player = fixture.insert(Kind::Nbt, b"\x0a\x00\x00\x00".to_vec());
    let config = fixture.insert(Kind::Raw, b"option=true".to_vec());
    manifest.records.files.extend([
        ("level.dat".into(), Record::Nbt(level)),
        ("level.dat_old".into(), Record::Raw(old)),
        ("playerdata/fixture.dat".into(), Record::Nbt(player)),
        ("config/mod.toml".into(), Record::Raw(config)),
        ("config/empty".into(), Record::Raw(Object::of(&[])?)),
        ("empty/nested".into(), Record::Dir),
    ]);
    let parent = parent()?;
    let dir = materialize(layout, &manifest, &fixture, parent.path(), || Ok(()))?;
    let root = dir.path();
    // Read the result independently of the materializer, comparing all uncompressed bytes.
    assert_eq!(ungzip(&root.join("level.dat"))?, SANITIZED);
    assert_eq!(ungzip(&root.join("level.dat_old"))?, SANITIZED);
    assert_eq!(
        ungzip(&root.join("playerdata/fixture.dat"))?,
        fixture.get(Key(Kind::Nbt, player))?
    );
    assert_eq!(fs::read(root.join("config/mod.toml"))?, b"option=true");
    assert_eq!(fs::read(root.join("config/empty"))?, b"");
    assert!(root.join("empty/nested").is_dir());
    Ok(())
}

fn make_group(dimension: &str, x: i32, z: i32, folder: u8) -> Group {
    Group {
        dimension: dimension.to_owned(),
        x,
        z,
        folder,
    }
}

#[test]
fn maps_dimensions_and_rejects_unknown_layouts() -> Result<()> {
    let layout = WorldLayout::from_id("1.21.1")?;
    let legacy = WorldLayout::from_id("1.20.1")?;
    assert_eq!(legacy, WorldLayout::Anvil1201);
    assert_eq!(layout, WorldLayout::Anvil1211);
    for (group, path) in [
        (make_group("", -2, 1, 0), "region/r.-2.1.mca"),
        (make_group("DIM-1", 0, 7, 1), "DIM-1/entities/r.0.7.mca"),
        (make_group("DIM1", 10, 0, 2), "DIM1/poi/r.10.0.mca"),
        (
            make_group("dimensions/probe/path/nested", -1, -3, 0),
            "dimensions/probe/path/nested/region/r.-1.-3.mca",
        ),
    ] {
        assert_eq!(layout.region_path(&group)?, Path::new(path));
        assert_eq!(legacy.region_path(&group)?, Path::new(path));
    }
    assert!(WorldLayout::from_id("26.1").is_err());
    assert!(
        layout
            .region_path(&make_group("dimensions/probe/../escape", 0, 0, 0))
            .is_err()
    );
    assert!(
        layout
            .region_path(&make_group("dimensions/probe/aux", 0, 0, 0))
            .is_err()
    );
    assert!(layout.region_path(&make_group("", 0, 0, 3)).is_err());
    Ok(())
}

fn random_bytes(len: usize) -> Vec<u8> {
    let mut state = 0xffc9_0023_u32;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            (state >> 16) as u8
        })
        .collect()
}

fn integer(bytes: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

#[test]
fn region_slots_timestamps_and_external_threshold() -> Result<()> {
    for layout in [WorldLayout::Anvil1201, WorldLayout::Anvil1211] {
        check_region_slots(layout)?;
    }
    Ok(())
}

fn check_region_slots(layout: WorldLayout) -> Result<()> {
    let mut manifest = manifest();
    let mut fixture = Fixture::default();
    let internal = fixture.insert(Kind::Poi, random_bytes(254 * 4096 + 512));
    let external = fixture.insert(Kind::Poi, random_bytes(255 * 4096 + 512));
    let group = make_group("dimensions/probe/deep", -2, -3, 2);
    manifest.records.groups.insert(
        group,
        BTreeMap::from([
            (0, Chunk::Put(internal, 5)),
            (1023, Chunk::Put(external, u32::MAX)),
        ]),
    );
    let parent = parent()?;
    let dir = materialize(layout, &manifest, &fixture, parent.path(), || Ok(()))?;
    let root = dir.path().join("dimensions/probe/deep/poi");
    let bytes = fs::read(root.join("r.-2.-3.mca"))?;
    assert_eq!(bytes.len(), 258 * 4096);
    assert_eq!(integer(&bytes, 0), (2 << 8) | 255);
    assert_eq!(integer(&bytes, 4), 0);
    assert_eq!(integer(&bytes, 1023 * 4), (257 << 8) | 1);
    assert_eq!(integer(&bytes, 4096), 5);
    assert_eq!(integer(&bytes, 8192 - 4), u32::MAX);
    let internal_offset = 2 * 4096;
    let length = usize::try_from(integer(&bytes, internal_offset))?;
    assert_eq!(bytes[internal_offset + 4], 8);
    assert_eq!(
        zstd::decode_all(&bytes[internal_offset + 5..internal_offset + 4 + length])?,
        fixture.get(Key(Kind::Poi, internal))?
    );
    let external_offset = 257 * 4096;
    assert_eq!(
        &bytes[external_offset..external_offset + 5],
        &[0, 0, 0, 1, 0x88]
    );
    let frame = fs::read(root.join("c.-33.-65.mcc"))?;
    assert_eq!(
        zstd::decode_all(frame.as_slice())?,
        fixture.get(Key(Kind::Poi, external))?
    );
    Ok(())
}

#[test]
fn rejects_case_aliases_reserved_and_escaping_paths() -> Result<()> {
    let parent = parent()?;
    for names in [
        vec!["a/x", "A/y"],
        vec!["../escape"],
        vec!["rdi/host.json/child"],
        vec!["SESSION.LOCK"],
        vec!["level.dat/child"],
        vec!["Region/world.MCA"],
    ] {
        let mut manifest = manifest();
        manifest
            .records
            .files
            .extend(names.into_iter().map(|name| (name.into(), Record::Dir)));
        assert!(
            materialize(
                WorldLayout::Anvil1211,
                &manifest,
                &Fixture::default(),
                parent.path(),
                || Ok(())
            )
            .is_err()
        );
        assert_eq!(fs::read_dir(parent.path())?.count(), 0);
    }
    Ok(())
}

#[test]
fn rejects_malformed_levels_and_regions_and_cleans_partial_output() -> Result<()> {
    let mut fixture = Fixture::default();
    let parent = parent()?;
    let invalid_level = fixture.insert(Kind::Nbt, b"\x0a\x00\x00\x00".to_vec());
    let mut manifest = manifest();
    manifest.records.files.insert("config".into(), Record::Dir);
    manifest
        .records
        .files
        .insert("level.dat".into(), Record::Nbt(invalid_level));
    assert!(
        materialize(
            WorldLayout::Anvil1211,
            &manifest,
            &fixture,
            parent.path(),
            || Ok(())
        )
        .is_err()
    );
    assert_eq!(fs::read_dir(parent.path())?.count(), 0);

    let invalid = fixture.insert(Kind::Terrain, b"payload".to_vec());
    fixture
        .0
        .insert(Key(Kind::Terrain, invalid), b"corrupt".to_vec());
    manifest.records.files.remove("level.dat");
    manifest.records.groups.insert(
        make_group("", 0, 0, 0),
        BTreeMap::from([(0, Chunk::Put(invalid, 1))]),
    );
    assert!(
        materialize(
            WorldLayout::Anvil1211,
            &manifest,
            &fixture,
            parent.path(),
            || Ok(())
        )
        .is_err()
    );
    assert_eq!(fs::read_dir(parent.path())?.count(), 0);
    Ok(())
}

#[test]
fn cancellation_after_write_removes_candidate() -> Result<()> {
    let parent = parent()?;
    let bytes = b"fixture".to_vec();
    let mut fixture = Fixture::default();
    let object = fixture.insert(Kind::Raw, bytes.clone());
    let mut manifest = manifest();
    manifest
        .records
        .files
        .insert("written".into(), Record::Raw(object));
    let mut has_written = false;
    let result = materialize(
        WorldLayout::Anvil1211,
        &manifest,
        &fixture,
        parent.path(),
        || {
            for entry in fs::read_dir(parent.path())? {
                let path = entry?.path().join("written");
                if path.exists() && fs::metadata(path)?.len() == bytes.len() as u64 {
                    has_written = true;
                    bail!("cancelled");
                }
            }
            Ok(())
        },
    );
    assert!(has_written);
    assert_eq!(result.unwrap_err().to_string(), "cancelled");
    assert_eq!(fs::read_dir(parent.path())?.count(), 0);
    Ok(())
}

#[cfg(unix)]
#[test]
fn rejects_symlink_parent() -> Result<()> {
    let dir = parent()?;
    let real = dir.path().join("real");
    fs::create_dir(&real)?;
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&real, &link)?;
    assert!(
        materialize(
            WorldLayout::Anvil1211,
            &manifest(),
            &Fixture::default(),
            &link,
            || Ok(())
        )
        .is_err()
    );
    assert_eq!(fs::read_dir(real)?.count(), 0);
    Ok(())
}

fn import_world(game: &Path, manifest: &Manifest, bytes: &[u8]) -> Result<WorldPool> {
    let paths = CachePaths::new(game, "http://127.0.0.1:1/", manifest.cycle, manifest.host)?;
    let pool = WorldPool::open(paths.clone(), || false)?;
    let target = wire::read_world(bytes, manifest.version()?, |key, raw| {
        pool.put(key, raw, None)
    })?;
    assert_eq!(target, *manifest);
    pool.stage(&target)?;
    pool.publish(&target)?;
    pool.finish_publication(&target)?;
    drop(pool);
    WorldPool::open(paths, || false)
}

#[test]
fn restores_published_cache_after_reopen() -> Result<()> {
    let mut fixture = Fixture::default();
    let mut manifest = manifest();
    let level = fixture.insert(Kind::Nbt, LEVEL.to_vec());
    let terrain = fixture.insert(Kind::Terrain, b"frozen terrain".to_vec());
    manifest
        .records
        .files
        .insert("level.dat".into(), Record::Nbt(level));
    manifest.records.groups.insert(
        make_group("DIM-1", 1, -2, 0),
        BTreeMap::from([(0, Chunk::Put(terrain, 84))]),
    );

    let mut bytes = Vec::new();
    wire::write_world(&mut bytes, &manifest, |key| fixture.get(key))?;
    let game = parent()?;
    let parent = parent()?;
    let cache = import_world(game.path(), &manifest, &bytes)?;
    let current = cache.current(true)?.context("missing reopened DM cache")?;
    let candidate = materialize(
        WorldLayout::Anvil1211,
        &current,
        cache.store(),
        parent.path(),
        || cache.active(),
    )?;
    assert_eq!(ungzip(&candidate.path().join("level.dat"))?, SANITIZED);
    let region = fs::read(candidate.path().join("DIM-1/region/r.1.-2.mca"))?;
    assert_eq!(integer(&region, 0), (2 << 8) | 1);
    assert_eq!(integer(&region, 4096), 84);
    let end = HEADER_SIZE + 4 + integer(&region, HEADER_SIZE) as usize;
    assert_eq!(region[HEADER_SIZE + 4], 8);
    assert_eq!(
        zstd::decode_all(&region[HEADER_SIZE + 5..end])?,
        b"frozen terrain"
    );
    assert_eq!(cache.current(true)?, Some(manifest));
    Ok(())
}

#[test]
#[ignore = "requires the local synthetic output of plans/dm/tools/p0-replay.sh"]
fn p0_baseline_cache_replay() -> Result<()> {
    let root = PathBuf::from(std::env::var_os("DM_P0_REPLAY_DIR").context("DM_P0_REPLAY_DIR")?);
    let run = root.join("run-1");
    let manifest = Manifest::decode(&fs::read(run.join("v3.manifest"))?)?;
    assert_eq!(
        hex::encode(manifest.version()?.digest),
        "7a5235ad8b44c759de4a2862f6360e3b54cd6684"
    );
    let game = parent()?;
    let cache = import_world(game.path(), &manifest, &fs::read(run.join("cold.dmwd"))?)?;
    let current = cache.current(true)?.context("missing reopened DM cache")?;
    assert_eq!(current.encode()?, manifest.encode()?);
    for (key, _) in current
        .records
        .entries(None)
        .filter(|(key, _)| key.1.size != 0)
    {
        let path = run
            .join("cold-objects")
            .join(format!("{:?}-{:016x}-{}", key.0, key.1.hash, key.1.size));
        assert_eq!(cache.get(key)?, fs::read(path)?);
    }
    let parent = parent()?;
    // The pinned P0 fixture treats level.dat as opaque bytes. The real layout
    // must reject those bytes after an otherwise successful cache import.
    let result = materialize(
        WorldLayout::Anvil1211,
        &current,
        cache.store(),
        parent.path(),
        || cache.active(),
    );
    let error = result.unwrap_err();
    assert!(error.to_string().contains("restore world file level.dat"));
    assert!(
        error
            .root_cause()
            .to_string()
            .contains("Root tag must be a compound")
    );
    assert_eq!(fs::read_dir(parent.path())?.count(), 0);
    assert_eq!(cache.current(true)?, Some(current));
    Ok(())
}
