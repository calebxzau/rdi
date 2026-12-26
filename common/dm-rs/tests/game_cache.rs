#![cfg(feature = "client")]
//! Reopen a copy of a closed test game's cache. Never instantiate WorldPool
//! on the supplied path, since it is allowed to repair or clean that directory.
use anyhow::{Context, Result, ensure};
use rdi_dm::{
    client::{
        cache::{CachePaths, WorldPool},
        layout::WorldLayout,
        session::{self, Choice, Decision},
    },
    wire::unpack_manifest,
};
use std::{
    env, fs,
    path::{Path, PathBuf},
};
use uuid::Uuid;

fn copy_cache(from: &Path, to: &Path) -> Result<()> {
    ensure!(
        from.symlink_metadata()?.is_dir(),
        "expected a test cache directory"
    );
    fs::create_dir_all(to)?;
    for item in fs::read_dir(from)? {
        let item = item?;
        let kind = item.file_type()?;
        let dest = to.join(item.file_name());
        if kind.is_dir() {
            copy_cache(&item.path(), &dest)?;
        } else {
            ensure!(kind.is_file(), "unexpected link in test cache");
            fs::copy(item.path(), dest)?;
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires an offline NeoForge test cache and the matching dm-master manifest"]
fn install_game_checkpoint_in_a_fresh_instance() -> Result<()> {
    let source =
        PathBuf::from(env::var_os("RDI_DM_GAME_CACHE").context("missing RDI_DM_GAME_CACHE")?);
    let server = unpack_manifest(&fs::read(
        env::var_os("RDI_DM_SERVER_MANIFEST").context("missing RDI_DM_SERVER_MANIFEST")?,
    )?)?;
    let origin = env::var("RDI_DM_TEST_ORIGIN")?;
    let account = Uuid::parse_str(
        source
            .parent()
            .and_then(Path::file_name)
            .and_then(|id| id.to_str())
            .context("missing cache account")?,
    )?;
    let output = env::var_os("RDI_DM_RESTORE_PARENT");
    let game = match &output {
        Some(parent) => tempfile::Builder::new()
            .prefix("dm-restored-")
            .tempdir_in(parent)?,
        None => tempfile::tempdir()?,
    };
    let paths = CachePaths::new(game.path(), &origin, account, server.host)?;
    ensure!(
        source.ends_with(paths.root().strip_prefix(paths.dm().join("cache"))?),
        "cache identity mismatch"
    );
    ensure!(
        !paths.root().starts_with(source.canonicalize()?),
        "output inside input"
    );
    copy_cache(&source, paths.root())?;
    // Optional real interruption between publishing install.json and moving
    // the previous world to rescue. Work on a private copy of that host only.
    let interrupted = env::var_os("RDI_DM_INTERRUPTED_DM").map(PathBuf::from);
    if let Some(dm) = &interrupted {
        let host = server.host.to_string();
        ensure!(source.canonicalize()?.starts_with(dm.canonicalize()?));
        ensure!(!game.path().canonicalize()?.starts_with(dm.canonicalize()?));
        copy_cache(&dm.join("hosting").join(&host), paths.hosting())?;
        let locks = Path::new("locks").join(&host);
        copy_cache(&dm.join(&locks), &paths.dm().join(locks))?;
    }
    let pool = WorldPool::open(paths, || false)?;
    assert_eq!(pool.current(true)?.as_ref(), Some(&server));
    let version = server.version()?;
    let world = if let Some(dm) = interrupted {
        let original = dm.join("hosting").join(server.host.to_string());
        let old = pool
            .read_session_meta()?
            .context("missing original session")?;
        assert!(old.last_confirmed.sequence < version.sequence);
        assert!(session::inspect(&pool, version).is_err());
        let world = session::resume_install(&pool, || Ok(version))?.context("missing journal")?;
        assert!(session::resume_install(&pool, || Ok(version))?.is_none());
        let rescues =
            fs::read_dir(pool.paths().dm().join("rescue"))?.collect::<std::io::Result<Vec<_>>>()?;
        assert_eq!(rescues.len(), 1);
        for file in ["session-meta.json", "world/level.dat"] {
            assert_eq!(
                fs::read(original.join(file))?,
                fs::read(rescues[0].path().join(file))?
            );
        }
        println!("rescued original sequence {}", old.last_confirmed.sequence);
        world
    } else {
        let recovery = session::inspect(&pool, version)?;
        assert_eq!(recovery.choice(), Choice::Current);
        let plan = recovery.confirm(&pool, version, Decision::UseHost)?;
        plan.install(WorldLayout::Anvil1211, || Ok(version))?
    };
    assert!(world.join("level.dat").is_file());
    assert_eq!(pool.read_session_meta()?.unwrap().last_confirmed, version);
    assert_eq!(pool.current(true)?, Some(server));
    drop(pool);
    println!("confirmed {}", serde_json::to_string(&version)?);
    if output.is_some() {
        let _ = game.keep();
        println!("test world {}", world.display());
    }
    Ok(())
}
