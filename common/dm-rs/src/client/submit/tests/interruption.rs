//! Kill the writer without running destructors, then reopen its actual files.
use super::*;
use std::{fs as disk, process::Command};

const CHILD: &str = "client::submit::tests::interruption::child";
const WORKSPACE: &str = "RDI_DM_CRASH_TEST_WORKSPACE";
const PHASE: &str = "RDI_DM_CRASH_TEST_PHASE";
const INTERRUPTED: i32 = 87;

fn paths(game: &Path) -> Result<CachePaths> {
    CachePaths::new(game, "https://rdi.calebxzhou.cn:15566/", id(1), id(2))
}

fn at_boundary(paths: &CachePaths, phase: &str, target: Version) -> bool {
    let pending = paths.hosting().join("pending-upload");
    let body = pending.join("upload.dmup").is_file();
    let retry = pending.join("retry.dmup").is_file();
    let proof = pending.join("settled.json").is_file();
    let meta = disk::read(paths.hosting().join("session-meta.json")).unwrap();
    let meta: serde_json::Value = serde_json::from_slice(&meta).unwrap();
    let recorded = meta.get("pendingUpload").is_some();
    let target_manifest = paths
        .root()
        .join("manifests")
        .join(format!("{}_{}.bin", target.sequence, target.cycle))
        .is_file();
    let pointer = disk::read(paths.root().join("current.bin")).unwrap();
    let published = pointer[16..18] == [0x80, 1];
    match phase {
        "orphan" => body && !recorded,
        "manifest" => target_manifest && !published,
        "pointer" => published && recorded && !proof,
        "proof" => published && recorded && proof,
        "metadata" => published && !recorded && proof && body && retry,
        "retry-removed" => published && !recorded && proof && body && !retry,
        "body-removed" => published && !recorded && proof && !body,
        _ => false,
    }
}

#[test]
fn child() -> Result<()> {
    let Some(game) = std::env::var_os(WORKSPACE) else {
        return Ok(());
    };
    let phase = std::env::var(PHASE)?;
    let game = Path::new(&game);
    let base = manifest(127, b"old")?.version()?;
    let target = manifest(128, b"new")?.version()?;
    let paths = paths(game)?;
    let monitor = paths.clone();
    let pool = WorldPool::open(paths, move || {
        if at_boundary(&monitor, &phase, target) {
            std::process::exit(INTERRUPTED);
        }
        false
    })?;
    let packet = game.join("candidate.dmup");
    let digest = Sha1::digest(disk::read(&packet)?).into();
    stage_file(&pool, &packet, target, digest, true)?;
    if std::env::var(PHASE)? == "pending" {
        std::process::exit(INTERRUPTED);
    }
    let upload = request(&pool, base, session(8))?;
    upload.accept(target, true)?;
    bail!("expected a process interruption")
}

fn interrupt(game: &Path, phase: &str) -> Result<(WorldPool, Version, Version, Vec<u8>)> {
    let (pool, base, target, bytes) = unsubmitted(game)?;
    let rescue = pool.paths().dm().join("rescue").join(id(2).to_string());
    disk::create_dir_all(rescue.join("world"))?;
    disk::write(rescue.join("world/local.bin"), b"only rescue copy")?;
    disk::write(
        pool.paths().hosting().join("world/live.bin"),
        b"local player data",
    )?;
    drop(pool);
    let output = Command::new(std::env::current_exe()?)
        .args(["--exact", CHILD, "--nocapture"])
        .env(WORKSPACE, game)
        .env(PHASE, phase)
        .output()?;
    assert_eq!(
        output.status.code(),
        Some(INTERRUPTED),
        "{phase}: {} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let pool = WorldPool::open(paths(game)?, || false)?;
    assert_eq!(
        disk::read(rescue.join("world/local.bin"))?,
        b"only rescue copy"
    );
    assert_eq!(
        disk::read(pool.paths().hosting().join("world/live.bin"))?,
        b"local player data"
    );
    assert_eq!(pool.get(Key(Kind::Raw, Object::of(b"old")?))?, b"old");
    Ok((pool, base, target, bytes))
}

#[test]
fn interrupted_body_requires_verified_intent_and_recovery_choice() -> Result<()> {
    let game = tempdir()?;
    let (pool, base, target, bytes) = interrupt(game.path(), "orphan")?;
    assert_eq!(metadata(&pool)?.last_confirmed, base);
    assert!(metadata(&pool)?.pending_upload.is_none());
    assert_eq!(pool.current(true)?.unwrap().version()?, base);
    assert!(request(&pool, base, session(7)).is_err());
    assert!(
        stage_file(
            &pool,
            &game.path().join("candidate.dmup"),
            target,
            Sha1::digest(&bytes).into(),
            true
        )
        .is_err()
    );
    assert_eq!(disk::read(body(&pool))?, bytes);
    use crate::client::session::{Choice, inspect};
    drop(pool);
    let pool = WorldPool::open(paths(game.path())?, || false)?;
    assert_eq!(inspect(&pool, base)?.choice(), Choice::CompleteUpload);
    assert_eq!(metadata(&pool)?.pending_upload.unwrap().target, target);
    Ok(())
}

#[test]
fn durable_pending_can_be_retried_with_identical_bytes_after_restart() -> Result<()> {
    let game = tempdir()?;
    let (pool, base, target, bytes) = interrupt(game.path(), "pending")?;
    let meta = metadata(&pool)?;
    assert_eq!(meta.state, SessionState::FinalUploadTimedOut);
    assert_eq!(meta.last_confirmed, base);
    assert_eq!(meta.pending_upload.unwrap().target, target);
    let upload = request(&pool, base, session(7))?;
    let mut actual = Vec::new();
    upload.open_body()?.read_to_end(&mut actual)?;
    assert_eq!(actual, bytes);
    assert_eq!(upload.accept(target, true)?, target);
    assert_eq!(metadata(&pool)?.state, SessionState::Clean);
    Ok(())
}

#[test]
fn publication_and_cleanup_are_recoverable_without_a_second_post() -> Result<()> {
    for phase in [
        "manifest",
        "pointer",
        "proof",
        "metadata",
        "retry-removed",
        "body-removed",
    ] {
        let game = tempdir()?;
        let (pool, base, target, bytes) = interrupt(game.path(), phase)?;
        let prior = metadata(&pool)?;
        let published = pool.current(true)?.unwrap().version()?;
        assert_eq!(
            published,
            if phase == "manifest" { base } else { target },
            "{phase}"
        );
        let settled = matches!(phase, "metadata" | "retry-removed" | "body-removed");
        assert_eq!(
            prior.last_confirmed,
            if settled { target } else { base },
            "{phase}"
        );
        assert_eq!(prior.pending_upload.is_none(), settled, "{phase}");
        if phase != "body-removed" {
            assert_eq!(disk::read(body(&pool))?, bytes);
        }
        assert_eq!(registration_base(&pool, target)?, target);
        assert_eq!(registration_base(&pool, target)?, target);
        assert_eq!(pool.current(true)?.unwrap().version()?, target);
        let meta = metadata(&pool)?;
        assert_eq!(meta.last_confirmed, target);
        assert!(meta.pending_upload.is_none());
        assert!(!body(&pool).parent().unwrap().exists());
        // The rescue contains a complete world and no pending packet.
        assert!(!pool.verify(Key(Kind::Raw, Object::of(b"old")?))?);
        assert_eq!(pool.get(Key(Kind::Raw, Object::of(b"new")?))?, b"new");
        assert_eq!(
            disk::read(
                pool.paths()
                    .dm()
                    .join("rescue")
                    .join(id(2).to_string())
                    .join("world/local.bin")
            )?,
            b"only rescue copy"
        );
    }
    Ok(())
}

#[test]
fn reopening_a_clean_world_finishes_only_its_proven_cleanup() -> Result<()> {
    use crate::client::session::{self, Choice};
    let game = tempdir()?;
    let (pool, _, target, _) = interrupt(game.path(), "metadata")?;
    let world = pool.paths().hosting().join("world");
    let lock = rdi_anvilrw::SaveSourceLock::acquire(&world)?;
    assert!(session::inspect(&pool, target).is_err());
    assert!(body(&pool).is_file());
    drop(lock);
    assert_eq!(session::inspect(&pool, target)?.choice(), Choice::Current);
    assert!(!body(&pool).exists());
    assert_eq!(metadata(&pool)?.state, SessionState::Clean);
    Ok(())
}

#[test]
fn a_replaced_body_must_not_be_deleted_from_an_old_settlement_record() -> Result<()> {
    let game = tempdir()?;
    let (pool, _, target, _) = interrupt(game.path(), "metadata")?;
    disk::write(body(&pool), b"different pending packet")?;
    assert!(registration_base(&pool, target).is_err());
    assert_eq!(disk::read(body(&pool))?, b"different pending packet");
    assert!(retry(&pool).exists());
    assert_eq!(metadata(&pool)?.last_confirmed, target);
    Ok(())
}
