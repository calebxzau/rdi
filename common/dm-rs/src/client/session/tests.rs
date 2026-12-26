use super::*;
use crate::wire::{Delta, Envelope, File, Kind, Object, Records, Upload};
use flate2::{Compression, write::GzEncoder};
use std::{fs as stdfs, io::Write};
use tempfile::tempdir;
use uuid::Uuid;

const ORIGIN: &str = "https://rdi.calebxzhou.cn:15566/";
const FIRST: &[u8] = b"first revision";
const NEXT: &[u8] = b"second revision";

fn id(suffix: u128) -> Uuid {
    Uuid::from_u128(0x01900000_0000_7000_8000_000000000000 + suffix)
}

fn paths(game: &Path) -> Result<CachePaths> {
    CachePaths::new(game, ORIGIN, id(1), id(2))
}

fn cache(paths: &CachePaths) -> Result<(WorldPool, Manifest)> {
    let pool = WorldPool::open(paths.clone(), || false)?;
    let record = File::Raw(Object::of(FIRST)?);
    let base = Manifest {
        host: paths.host(),
        sequence: 127,
        cycle: id(3),
        records: Records {
            groups: Default::default(),
            files: [("level.dat".into(), record)].into(),
        },
    };
    pool.put(Key(Kind::Raw, Object::of(FIRST)?), FIRST, None)?;
    pool.publish(&base)?;
    pool.finish_publication(&base)?;
    Ok((pool, base))
}

fn pending(pool: &WorldPool, base: &Manifest, player: Uuid) -> Result<Manifest> {
    let directory = pool.paths().hosting();
    stdfs::create_dir_all(directory.join("pending-upload"))?;
    let target = Manifest {
        host: base.host,
        sequence: base.sequence + 1,
        cycle: id(4),
        records: Records {
            groups: Default::default(),
            files: [("level.dat".into(), File::Raw(Object::of(NEXT)?))].into(),
        },
    };
    let envelope = Envelope::Upload(
        Upload {
            session: id(5),
            player,
            captured_at: 1700000000000,
            mods: Vec::new(),
        },
        Delta {
            host: base.host,
            base: base.version()?,
            target: target.version()?,
            records: target.records.clone(),
        },
    );
    let mut body = Vec::new();
    let digest = envelope.encode(&mut body, Some(base), |_| Ok(NEXT.to_vec()))?;
    stdfs::write(directory.join("pending-upload/upload.dmup"), body)?;
    let metadata = serde_json::json!({
        "hostId": pool.paths().host(), "accountId": pool.paths().account(), "origin": ORIGIN,
        "state": "FinalUploadTimedOut", "openedBase": base.version()?, "lastConfirmed": base.version()?,
        "pendingUpload": { "target": target.version()?, "sha1": hex::encode(digest), "final": true }
    });
    stdfs::write(
        directory.join("session-meta.json"),
        serde_json::to_vec(&metadata)?,
    )?;
    Ok(target)
}

fn local_world(pool: &WorldPool, base: &Manifest) -> Result<()> {
    let root = pool.paths().hosting();
    let world = root.join("world");
    stdfs::create_dir_all(&world)?;
    let mut encoded = GzEncoder::new(Vec::new(), Compression::fast());
    encoded.write_all(b"\x0a\0\0\x0a\0\x04Data\0\0")?;
    stdfs::write(world.join("level.dat"), encoded.finish()?)?;
    stdfs::write(world.join("data.bin"), b"original")?;
    let meta = serde_json::json!({
        "hostId": pool.paths().host(), "accountId": pool.paths().account(), "origin": ORIGIN,
        "state": "FinalSaveFailed", "openedBase": base.version()?, "lastConfirmed": base.version()?
    });
    stdfs::write(root.join("session-meta.json"), serde_json::to_vec(&meta)?)?;
    Ok(())
}

#[test]
fn complete_upload_is_verified_in_a_private_overlay() -> Result<()> {
    let game = tempdir()?;
    let paths = paths(game.path())?;
    let (pool, base) = cache(&paths)?;
    let target = pending(&pool, &base, id(1))?;
    let version = base.version()?;
    let prompt = inspect(&pool, version)?;
    assert_eq!(prompt.choice(), Choice::CompleteUpload);
    drop(pool);
    let pool = WorldPool::open(paths, || false)?;
    let plan = prompt.confirm(&pool, version, Decision::RestoreUpload)?;
    assert_eq!(plan.manifest(), &target);
    let key = Key(Kind::Raw, Object::of(NEXT)?);
    assert_eq!(plan.get(key)?, NEXT);
    assert!(pool.get(key).is_err());
    assert_eq!(pool.current(true)?, Some(base));
    assert!(
        pool.paths()
            .hosting()
            .join("pending-upload/upload.dmup")
            .is_file()
    );
    Ok(())
}

#[test]
fn damaged_or_foreign_upload_cannot_be_restored() -> Result<()> {
    let game = tempdir()?;
    let (pool, base) = cache(&paths(game.path())?)?;
    let version = base.version()?;
    pending(&pool, &base, id(6))?;
    assert_eq!(inspect(&pool, version)?.choice(), Choice::PreserveLocal);
    pending(&pool, &base, id(1))?;
    let path = pool.paths().hosting().join("pending-upload/upload.dmup");
    let mut body = stdfs::read(&path)?;
    *body.last_mut().unwrap() ^= 1;
    stdfs::write(&path, &body)?;
    let prompt = inspect(&pool, version)?;
    assert_eq!(prompt.choice(), Choice::PreserveLocal);
    assert!(
        prompt
            .confirm(&pool, version, Decision::RestoreUpload)
            .is_err()
    );
    assert_eq!(stdfs::read(path)?, body);
    assert_eq!(pool.current(true)?, Some(base));
    Ok(())
}

#[test]
fn changed_local_files_or_authority_reject_stale_prompt() -> Result<()> {
    let game = tempdir()?;
    let paths = paths(game.path())?;
    let (pool, base) = cache(&paths)?;
    local_world(&pool, &base)?;
    let version = base.version()?;
    let prompt = inspect(&pool, version)?;
    assert_eq!(prompt.choice(), Choice::DamagedWorld);
    let world = paths.hosting().join("world");
    drop(pool);
    let lock = SaveSourceLock::acquire(&world)?;
    let pool = WorldPool::open(paths.clone(), || false)?;
    assert!(inspect(&pool, version).is_err());
    drop(lock);
    stdfs::write(world.join("data.bin"), b"modified")?;
    assert!(
        prompt
            .confirm(&pool, version, Decision::RescueLocal)
            .is_err()
    );
    let prompt = inspect(&pool, version)?;
    assert!(
        prompt
            .confirm(
                &pool,
                Version {
                    cycle: id(9),
                    ..version
                },
                Decision::UseHost
            )
            .is_err()
    );
    let prompt = inspect(&pool, version)?;
    let plan = prompt.confirm(&pool, version, Decision::RescueLocal)?;
    assert_eq!(plan.local_world(), Some(world.as_path()));
    assert!(SaveSourceLock::acquire(&world).is_err());
    drop(plan);
    SaveSourceLock::acquire(&world)?;
    Ok(())
}

#[test]
fn cancellation_and_identity_changes_never_reuse_the_prompt() -> Result<()> {
    let game = tempdir()?;
    let paths = paths(game.path())?;
    let (pool, base) = cache(&paths)?;
    let version = base.version()?;
    let cancel = inspect(&pool, version)?;
    let Err(error) = cancel.confirm(&pool, version, Decision::Cancel) else {
        anyhow::bail!("cancelled recovery was accepted");
    };
    assert!(error.is::<Cancelled>());
    drop(pool);
    for (account, host) in [(id(5), id(2)), (id(1), id(3))] {
        let pool = WorldPool::open(paths.clone(), || false)?;
        let prompt = inspect(&pool, version)?;
        drop(pool);
        let foreign = CachePaths::new(game.path(), ORIGIN, account, host)?;
        let other = WorldPool::open(foreign, || false)?;
        assert!(prompt.confirm(&other, version, Decision::UseHost).is_err());
        drop(other);
    }
    Ok(())
}

#[test]
fn damaged_local_level_and_unrecorded_upload_require_preservation() -> Result<()> {
    let game = tempdir()?;
    let (pool, base) = cache(&paths(game.path())?)?;
    let version = base.version()?;
    let hosting = pool.paths().hosting();
    stdfs::create_dir_all(hosting.join("pending-upload"))?;
    assert_eq!(inspect(&pool, version)?.choice(), Choice::PreserveLocal);
    local_world(&pool, &base)?;
    let level = hosting.join("world/level.dat");
    stdfs::write(&level, b"broken")?;
    let prompt = inspect(&pool, version)?;
    assert_eq!(prompt.choice(), Choice::PreserveLocal);
    assert!(
        prompt
            .confirm(&pool, version, Decision::RescueLocal)
            .is_err()
    );
    Ok(())
}
