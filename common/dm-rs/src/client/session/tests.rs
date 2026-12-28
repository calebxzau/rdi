use super::*;
use crate::wire::{Delta, Envelope, File, Kind, Object, Records, Upload};
use flate2::{Compression, write::GzEncoder};
use std::{fs as stdfs, io::Write};
use tempfile::tempdir;
use uuid::Uuid;

const ORIGIN: &str = "https://rdi.calebxzhou.cn:15566/";
const FIRST: &[u8] = b"\x0a\0\0\x0a\0\x04Data\x01\0\x01N\x01\0\0";
const NEXT: &[u8] = b"\x0a\0\0\x0a\0\x04Data\x01\0\x01N\x02\0\0";

fn id(suffix: u128) -> Uuid {
    Uuid::from_u128(0x01900000_0000_7000_8000_000000000000 + suffix)
}

fn paths(game: &Path) -> Result<CachePaths> {
    CachePaths::new(game, ORIGIN, id(1), id(2))
}

fn cache(paths: &CachePaths) -> Result<(WorldPool, Manifest)> {
    let pool = WorldPool::open(paths.clone(), || false)?;
    let record = File::Nbt(Object::of(FIRST)?);
    let base = Manifest {
        host: paths.host(),
        sequence: 127,
        cycle: id(3),
        records: Records {
            groups: Default::default(),
            files: [("level.dat".into(), record)].into(),
        },
    };
    pool.put(Key(Kind::Nbt, Object::of(FIRST)?), FIRST, None)?;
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
            files: [("level.dat".into(), File::Nbt(Object::of(NEXT)?))].into(),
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
    let key = Key(Kind::Nbt, Object::of(NEXT)?);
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

fn rescue_directory(pool: &WorldPool) -> Result<std::path::PathBuf> {
    let prefix = format!("{}-", pool.paths().host());
    let mut matching = stdfs::read_dir(pool.paths().dm().join("rescue"))?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(&prefix)
        });
    let path = matching.next().unwrap();
    assert!(matching.next().is_none());
    Ok(path)
}

#[test]
fn session_lock_creation_and_contents_are_not_world_changes() -> Result<()> {
    let game = tempdir()?;
    let (pool, base) = cache(&paths(game.path())?)?;
    local_world(&pool, &base)?;
    let previous = Evidence::read(&pool)?;
    let world = pool.paths().hosting().join("world");
    let lock = SaveSourceLock::acquire(&world)?;
    assert!(world.join("session.lock").exists());
    assert!(Evidence::read(&pool)? == previous);
    drop(lock);
    stdfs::write(world.join("session.lock"), b"new lock bytes")?;
    assert!(Evidence::read(&pool)? == previous);
    Ok(())
}

#[test]
fn changed_published_world_is_not_handed_over_or_overwritten() -> Result<()> {
    use crate::client::layout::WorldLayout;
    let game = tempdir()?;
    let (pool, base) = cache(&paths(game.path())?)?;
    local_world(&pool, &base)?;
    let version = base.version()?;
    let plan = inspect(&pool, version)?.confirm(&pool, version, Decision::UseHost)?;
    let world = pool.paths().hosting().join("world");
    let mut calls = 0;
    let result = plan.install(WorldLayout::Anvil1211, || {
        calls += 1;
        if calls == 4 {
            stdfs::write(world.join("late.bin"), b"foreign")?;
        }
        Ok(version)
    });
    assert!(result.is_err());
    assert!(resume_install(&pool, || Ok(version)).is_err());
    assert_eq!(stdfs::read(world.join("late.bin"))?, b"foreign");
    assert_eq!(
        stdfs::read(rescue_directory(&pool)?.join("world/data.bin"))?,
        b"original"
    );
    Ok(())
}

#[test]
fn interrupted_install_rejects_an_active_world_and_another_account() -> Result<()> {
    use crate::client::layout::WorldLayout;
    let game = tempdir()?;
    let paths = paths(game.path())?;
    let (pool, base) = cache(&paths)?;
    local_world(&pool, &base)?;
    let version = base.version()?;
    let plan = inspect(&pool, version)?.confirm(&pool, version, Decision::UseHost)?;
    let mut calls = 0;
    assert!(
        plan.install(WorldLayout::Anvil1211, || {
            calls += 1;
            if calls == 2 {
                anyhow::bail!("interrupted before backup");
            }
            Ok(version)
        })
        .is_err()
    );
    drop(pool);
    let other = WorldPool::open(CachePaths::new(game.path(), ORIGIN, id(8), id(2))?, || {
        false
    })?;
    assert!(resume_install(&other, || Ok(version)).is_err());
    drop(other);
    let pool = WorldPool::open(paths, || false)?;
    let world = pool.paths().hosting().join("world");
    let active = SaveSourceLock::acquire(&world)?;
    assert!(resume_install(&pool, || Ok(version)).is_err());
    assert_eq!(stdfs::read(world.join("data.bin"))?, b"original");
    drop(active);
    assert_eq!(resume_install(&pool, || Ok(version))?, Some(world));
    Ok(())
}

#[test]
fn installs_only_a_revalidated_candidate_and_preserves_pending_and_older_rescues() -> Result<()> {
    use crate::client::layout::WorldLayout;
    let game = tempdir()?;
    let (pool, base) = cache(&paths(game.path())?)?;
    let target = pending(&pool, &base, id(1))?;
    let version = base.version()?;
    let old = pool.paths().hosting();
    let upload = stdfs::read(old.join("pending-upload/upload.dmup"))?;
    let older = pool.paths().dm().join("rescue").join(id(2).to_string());
    stdfs::create_dir_all(&older)?;
    stdfs::write(older.join("keep"), b"previous rescue")?;
    let plan = inspect(&pool, version)?.confirm(&pool, version, Decision::RestoreUpload)?;
    let world = plan.install(WorldLayout::Anvil1211, || Ok(version))?;
    assert_eq!(world, old.join("world"));
    assert_eq!(
        NbtDocument::open_gzip_file(&world.join("level.dat"))?.bytes(),
        NEXT
    );
    assert_eq!(stdfs::read(old.join("pending-upload/upload.dmup"))?, upload);
    assert_eq!(
        stdfs::read(rescue_directory(&pool)?.join("pending-upload/upload.dmup"))?,
        upload
    );
    assert_eq!(stdfs::read(older.join("keep"))?, b"previous rescue");
    let meta = pool.read_session_meta()?.unwrap();
    assert_eq!(meta.pending_upload.unwrap().target, target.version()?);
    assert_eq!(meta.last_confirmed, version);
    assert_eq!(pool.current(true)?, Some(base));
    assert_eq!(resume_install(&pool, || Ok(version))?, None);
    Ok(())
}

#[test]
fn restored_final_upload_survives_reopen_and_settles_against_the_new_session() -> Result<()> {
    use crate::client::{
        layout::WorldLayout,
        remote::{Receipt, Session},
        submit,
    };
    let game = tempdir()?;
    let paths = paths(game.path())?;
    let (pool, base) = cache(&paths)?;
    let target = pending(&pool, &base, id(1))?.version()?;
    let version = base.version()?;
    let original = stdfs::read(paths.hosting().join("pending-upload/upload.dmup"))?;
    let plan = inspect(&pool, version)?.confirm(&pool, version, Decision::RestoreUpload)?;
    let world = plan.install(WorldLayout::Anvil1211, || Ok(version))?;
    drop(pool);
    let pool = WorldPool::open(paths, || false)?;
    assert_eq!(inspect(&pool, version)?.choice(), Choice::CompleteUpload);
    let registered = submit::registration_base(&pool, version)?;
    let session = Session {
        account: id(1),
        host: id(2),
        session: id(7),
    };
    let ready = submit::ready(&pool, session, registered)?;
    let receipt = Receipt {
        version,
        upload_sha1: None,
    };
    let submit::Reconciled::Upload(request) = ready.reconcile(receipt, false)? else {
        anyhow::bail!("missing restored final upload")
    };
    let mut expected = original.clone();
    expected[21..37].copy_from_slice(session.session.as_bytes());
    let mut bytes = Vec::new();
    std::io::Read::read_to_end(&mut request.open_body()?, &mut bytes)?;
    assert_eq!(bytes, expected);
    assert_eq!(request.accept(target, false)?, target);
    let meta = pool.read_session_meta()?.unwrap();
    assert_eq!(meta.state, SessionState::Hosting);
    assert_eq!(meta.last_confirmed, target);
    assert!(meta.pending_upload.is_none());
    assert_eq!(pool.current(true)?.unwrap().version()?, target);
    assert_eq!(
        NbtDocument::open_gzip_file(&world.join("level.dat"))?.bytes(),
        NEXT
    );
    assert_eq!(
        stdfs::read(rescue_directory(&pool)?.join("pending-upload/upload.dmup"))?,
        original
    );
    Ok(())
}

#[cfg(windows)]
#[test]
fn temporary_rename_denial_rechecks_authority_and_keeps_the_only_original() -> Result<()> {
    use crate::client::layout::WorldLayout;
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    for (release, lost) in [(true, false), (true, true), (false, false)] {
        let game = tempdir()?;
        let (pool, base) = cache(&paths(game.path())?)?;
        local_world(&pool, &base)?;
        let version = base.version()?;
        let old = pool.paths().hosting();
        let plan = inspect(&pool, version)?.confirm(&pool, version, Decision::UseHost)?;
        // A real directory reader without FILE_SHARE_DELETE blocks the first MoveFileExW.
        let mut reader = Some(
            stdfs::OpenOptions::new()
                .read(true)
                .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                .open(old)?,
        );
        let mut calls = 0;
        let result = plan.install(WorldLayout::Anvil1211, || {
            calls += 1;
            if calls == 3 {
                assert_eq!(stdfs::read(old.join("world/data.bin"))?, b"original");
                if release {
                    drop(reader.take());
                }
                if lost {
                    return Ok(Version {
                        cycle: id(9),
                        ..version
                    });
                }
            }
            Ok(version)
        });
        assert!(calls >= 3, "missing revalidation after the denied move");
        drop(reader);
        if release && !lost {
            assert_eq!(result?, old.join("world"));
        } else {
            assert!(result.is_err());
            assert_eq!(stdfs::read(old.join("world/data.bin"))?, b"original");
            assert!(resume_install(&pool, || Ok(version))?.is_some());
        }
        assert_eq!(
            stdfs::read(rescue_directory(&pool)?.join("world/data.bin"))?,
            b"original"
        );
        assert!(resume_install(&pool, || Ok(version))?.is_none());
    }
    Ok(())
}

#[test]
fn resumes_at_each_directory_boundary_without_replacing_the_only_rescue() -> Result<()> {
    use crate::client::layout::WorldLayout;
    for stop_at in [2, 3, 4] {
        let game = tempdir()?;
        let paths = paths(game.path())?;
        let (pool, base) = cache(&paths)?;
        local_world(&pool, &base)?;
        let version = base.version()?;
        let plan = inspect(&pool, version)?.confirm(&pool, version, Decision::UseHost)?;
        let mut calls = 0;
        assert!(
            plan.install(WorldLayout::Anvil1211, || {
                calls += 1;
                if calls == stop_at {
                    anyhow::bail!("simulated interruption");
                }
                Ok(version)
            })
            .is_err()
        );
        drop(pool);
        let pool = WorldPool::open(paths, || false)?;
        assert!(inspect(&pool, version).is_err());
        let other_version = Version {
            cycle: id(9),
            ..version
        };
        assert!(resume_install(&pool, || Ok(other_version)).is_err());
        let world = resume_install(&pool, || Ok(version))?.unwrap();
        let old = rescue_directory(&pool)?;
        assert_eq!(stdfs::read(old.join("world/data.bin"))?, b"original");
        assert_eq!(
            NbtDocument::open_gzip_file(&world.join("level.dat"))?.bytes(),
            FIRST
        );
        assert_eq!(pool.read_session_meta()?.unwrap().last_confirmed, version);
        assert_eq!(resume_install(&pool, || Ok(version))?, None);
    }
    Ok(())
}

#[test]
fn refuses_to_overwrite_changed_original_or_corrupted_staged_world() -> Result<()> {
    use crate::client::layout::WorldLayout;
    let game = tempdir()?;
    let (pool, base) = cache(&paths(game.path())?)?;
    local_world(&pool, &base)?;
    let version = base.version()?;
    let plan = inspect(&pool, version)?.confirm(&pool, version, Decision::UseHost)?;
    let world = pool.paths().hosting().join("world");
    stdfs::write(world.join("data.bin"), b"modified")?;
    assert!(
        plan.install(WorldLayout::Anvil1211, || Ok(version))
            .is_err()
    );
    assert_eq!(stdfs::read(world.join("data.bin"))?, b"modified");
    assert!(resume_install(&pool, || Ok(version))?.is_none());
    let plan = inspect(&pool, version)?.confirm(&pool, version, Decision::UseHost)?;
    let mut calls = 0;
    assert!(
        plan.install(WorldLayout::Anvil1211, || {
            calls += 1;
            if calls == 3 {
                anyhow::bail!("interrupted after backup");
            }
            Ok(version)
        })
        .is_err()
    );
    let dir = pool.paths().dm().join("locks").join(id(2).to_string());
    let staged = stdfs::read_dir(dir)?
        .map(|e| e.unwrap().path())
        .find(|path| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("opening-")
        })
        .unwrap();
    stdfs::write(staged.join("world/level.dat"), b"corrupt")?;
    assert!(resume_install(&pool, || Ok(version)).is_err());
    assert!(!world.exists());
    assert_eq!(
        stdfs::read(rescue_directory(&pool)?.join("world/data.bin"))?,
        b"modified"
    );
    Ok(())
}

#[test]
fn rescue_local_copies_world_and_removes_singleplayer_identity_in_private_copy() -> Result<()> {
    use crate::client::layout::WorldLayout;
    let game = tempdir()?;
    let (pool, base) = cache(&paths(game.path())?)?;
    local_world(&pool, &base)?;
    let version = base.version()?;
    let world = pool.paths().hosting().join("world");
    let mut encoded = GzEncoder::new(Vec::new(), Compression::fast());
    encoded.write_all(b"\x0a\0\0\x0a\0\x04Data\x0a\0\x06Player\0\0\0")?;
    let original = encoded.finish()?;
    stdfs::write(world.join("level.dat"), &original)?;
    stdfs::write(world.join("level.dat_old"), &original)?;
    let plan = inspect(&pool, version)?.confirm(&pool, version, Decision::RescueLocal)?;
    let world = plan.install(WorldLayout::Anvil1211, || Ok(version))?;
    assert_eq!(stdfs::read(world.join("data.bin"))?, b"original");
    for name in ["level.dat", "level.dat_old"] {
        let doc = NbtDocument::open_gzip_file(&world.join(name))?;
        assert!(doc.root().child("Data").unwrap().child("Player").is_none());
        assert_eq!(
            stdfs::read(rescue_directory(&pool)?.join("world").join(name))?,
            original
        );
    }
    Ok(())
}

#[test]
fn newer_authority_rolls_back_at_each_move_and_after_another_interruption() -> Result<()> {
    use crate::client::layout::WorldLayout;
    for stop_at in [2, 3, 4] {
        let game = tempdir()?;
        let (pool, mut base) = cache(&paths(game.path())?)?;
        local_world(&pool, &base)?;
        let version = base.version()?;
        let plan = inspect(&pool, version)?.confirm(&pool, version, Decision::UseHost)?;
        let mut calls = 0;
        assert!(
            plan.install(WorldLayout::Anvil1211, || {
                calls += 1;
                if calls == stop_at {
                    anyhow::bail!("interrupted");
                }
                Ok(version)
            })
            .is_err()
        );
        base.sequence += 1;
        base.cycle = id(9);
        pool.publish(&base)?;
        let latest = base.version()?;
        let mut checks = 0;
        assert!(
            resume_install(&pool, || {
                checks += 1;
                if checks == 2 {
                    anyhow::bail!("lost lease");
                }
                Ok(latest)
            })
            .is_err()
        );
        assert_eq!(resume_install(&pool, || Ok(latest))?, None);
        assert_eq!(
            stdfs::read(pool.paths().hosting().join("world/data.bin"))?,
            b"original"
        );
        inspect(&pool, latest)?;
        assert_eq!(resume_install(&pool, || Ok(latest))?, None);
    }
    Ok(())
}

#[test]
fn export_preserves_unmarked_files_before_explicit_removal() -> Result<()> {
    let game = tempdir()?;
    let (pool, base) = cache(&paths(game.path())?)?;
    local_world(&pool, &base)?;
    let v = base.version()?;
    inspect(&pool, v)?
        .confirm(&pool, v, Decision::UseHost)?
        .install(crate::client::layout::WorldLayout::Anvil1211, || Ok(v))?;
    let copies = rescue::list(&pool)?;
    assert_eq!(copies.len(), 1);
    let dest = rescue::export(&pool, &copies[0].name, game.path(), true)?;
    assert!(!dest.join("world/session.lock").exists());
    assert_eq!(stdfs::read(dest.join("world/data.bin"))?, b"original");
    assert!(rescue::list(&pool)?.is_empty());
    Ok(())
}
