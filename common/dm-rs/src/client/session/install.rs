//! Publish a complete world by moving whole directories. The journal lives
//! beside the host lock so both the old and new names survive a restart.
use super::{Decision, Evidence, RecoveryPlan, SessionMeta, SessionState, WorldPool, fs};
use crate::{
    client::layout::{self, WorldLayout},
    wire::Version,
};
use anyhow::{Context, Result, bail, ensure};
use flate2::{Compression, write::GzEncoder};
use rdi_anvilrw::{NbtDocument, SaveSnapshot, SaveSourceLock};
use serde::{Deserialize, Serialize};
use std::{
    io::Write,
    path::{Path, PathBuf},
};
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
struct Journal {
    host: Uuid,
    account: Uuid,
    origin: String,
    authoritative: Version,
    operation: Uuid,
    previous: Option<Evidence>,
    candidate: Evidence,
}

fn transaction_dir(pool: &WorldPool) -> PathBuf {
    pool.paths()
        .dm()
        .join("locks")
        .join(pool.paths().host().to_string())
}

fn journal_path(pool: &WorldPool) -> PathBuf {
    transaction_dir(pool).join("install.json")
}

pub(super) fn ensure_idle(pool: &WorldPool) -> Result<()> {
    ensure!(
        fs::plain_file(&journal_path(pool))?.is_none(),
        "interrupted DM installation requires recovery"
    );
    Ok(())
}

fn check_authority(
    pool: &WorldPool,
    expected: Version,
    refresh: &mut impl FnMut() -> Result<Version>,
) -> Result<()> {
    pool.active()?;
    let cached = pool.current(true)?.context("missing verified DM cache")?;
    ensure!(
        cached.version()? == expected && refresh()? == expected,
        "DM host changed during installation"
    );
    pool.active()
}

pub(super) fn world_lock(directory: &Path) -> Result<Option<SaveSourceLock>> {
    let world = directory.join("world");
    if !fs::checked_dir(&world)? {
        return Ok(None);
    }
    fs::plain_file(&world.join("session.lock"))?;
    Ok(Some(SaveSourceLock::acquire(&world)?))
}

fn move_session(
    source: &Path,
    destination: &Path,
    lock: &mut Option<SaveSourceLock>,
) -> Result<()> {
    // Windows refuses to rename a directory containing an open session.lock.
    // Both DM locks stay held. A game opening the source during this interval
    // causes the rename to fail, leaving the journal ready for a later retry.
    #[cfg(windows)]
    drop(lock.take());
    fs::move_directory(source, destination)?;
    #[cfg(windows)]
    {
        *lock = world_lock(destination)?;
    }
    #[cfg(not(windows))]
    let _ = lock;
    Ok(())
}

fn copy_local(plan: &RecoveryPlan<'_>, destination: &Path) -> Result<()> {
    let local = plan
        .local_world()
        .context("missing locked local DM world")?;
    let snapshot = SaveSnapshot::take(local)?;
    snapshot.copy_to(
        destination,
        &|| {
            plan.pool
                .active()
                .map_err(|_| rdi_anvilrw::RemapError::Cancelled)
        },
        &mut |_| {},
    )?;
    for name in ["level.dat", "level.dat_old"] {
        let path = destination.join(name);
        if fs::plain_file(&path)?.is_none() {
            continue;
        }
        let input = NbtDocument::open_gzip_file(&path)?;
        let bytes = layout::strip_level_player(input.into_bytes())?;
        fs::publish_stream(
            &path,
            || plan.pool.active(),
            |output| {
                let mut gzip = GzEncoder::new(output, Compression::default());
                gzip.write_all(&bytes)?;
                gzip.finish()?;
                Ok(())
            },
        )?;
    }
    Ok(())
}

impl RecoveryPlan<'_> {
    fn prepare_candidate(&self, layout: WorldLayout, directory: &Path) -> Result<()> {
        let pool = self.pool;
        let world = directory.join("world");
        if self.decision == Decision::RescueLocal {
            copy_local(self, &world)?;
        } else {
            let candidate =
                layout::materialize(layout, &self.manifest, self, directory, || pool.active())?;
            fs::move_directory(candidate.path(), &world)?;
        }
        ensure!(
            super::valid_level(&world)?,
            "candidate lacks usable level.dat"
        );
        let mut meta = SessionMeta {
            opened_base: self.recovery.authoritative,
            last_confirmed: self.recovery.authoritative,
            state: SessionState::Hosting,
            pending_upload: None,
        };
        if self.decision == Decision::RestoreUpload {
            meta.pending_upload = self
                .recovery
                .meta
                .as_ref()
                .and_then(|m| m.pending_upload.clone());
            ensure!(meta.pending_upload.is_some(), "missing final upload record");
            let pending = directory.join("pending-upload");
            fs::create_dir(&pending)?;
            let mut input =
                fs::open_file(&pool.paths().hosting().join("pending-upload/upload.dmup"))?;
            fs::publish_stream(
                &pending.join("upload.dmup"),
                || pool.active(),
                |output| fs::copy_stream(&mut input, output, || pool.active()),
            )?;
        }
        pool.write_session_meta(directory, &meta)
    }

    /// The caller checks takeover eligibility and the live version in refresh.
    /// The returned path is handed to the game only after the journal is retired.
    pub fn install(
        self,
        layout: WorldLayout,
        mut refresh: impl FnMut() -> Result<Version>,
    ) -> Result<PathBuf> {
        let pool = self.pool;
        let registered = pool
            .registered
            .lock()
            .map_err(|_| anyhow::anyhow!("DM registration interrupted"))?;
        ensure!(registered.is_none(), "cannot replace an active DM world");
        ensure_idle(pool)?;
        check_authority(pool, self.recovery.authoritative, &mut refresh)?;
        let paths = pool.paths();
        let root = transaction_dir(pool);
        let operation = Uuid::now_v7();
        let temporary = layout::private_dir(&root, "candidate-")?;
        self.prepare_candidate(layout, temporary.path())?;
        let candidate = Evidence::at(pool, temporary.path(), true)?;
        ensure!(
            Evidence::read(pool)? == self.recovery.evidence,
            "DM local state changed during preparation"
        );
        let previous = fs::checked_dir(paths.hosting())?.then_some(self.recovery.evidence);
        let journal = Journal {
            host: paths.host(),
            account: paths.account(),
            origin: paths.origin().into(),
            authoritative: self.recovery.authoritative,
            operation,
            previous,
            candidate,
        };
        fs::move_directory(temporary.path(), &journal.staged(pool))?;
        fs::publish(&journal_path(pool), &serde_json::to_vec(&journal)?, || {
            pool.active()
        })?;
        journal.complete(pool, self.world_lock, &mut refresh)
    }
}

/// Recheck the journal identity and all files under the same two DM locks.
/// A conflicting directory or a changed authority is left for explicit recovery.
pub fn resume_install(
    pool: &WorldPool,
    mut refresh: impl FnMut() -> Result<Version>,
) -> Result<Option<PathBuf>> {
    let registered = pool
        .registered
        .lock()
        .map_err(|_| anyhow::anyhow!("DM registration interrupted"))?;
    ensure!(registered.is_none(), "cannot recover an active DM world");
    let bytes = match fs::read_bounded(&journal_path(pool), 1, 64 << 10)? {
        fs::Bounded::Missing => return Ok(None),
        fs::Bounded::InvalidSize => bail!("invalid DM installation journal length"),
        fs::Bounded::Bytes(bytes) => bytes,
    };
    let journal: Journal = serde_json::from_slice(&bytes)?;
    let paths = pool.paths();
    ensure!(
        journal.host == paths.host()
            && journal.account == paths.account()
            && journal.origin == paths.origin(),
        "DM installation belongs to another account, host or server"
    );
    crate::wire::check_id(journal.operation)?;
    journal.complete(pool, None, &mut refresh).map(Some)
}

impl Journal {
    fn staged(&self, pool: &WorldPool) -> PathBuf {
        transaction_dir(pool).join(format!("opening-{}", self.operation))
    }

    fn backup(&self, pool: &WorldPool) -> PathBuf {
        pool.paths()
            .dm()
            .join("rescue")
            .join(format!("{}-{}", self.host, self.operation))
    }

    fn complete(
        &self,
        pool: &WorldPool,
        previous_lock: Option<SaveSourceLock>,
        refresh: &mut impl FnMut() -> Result<Version>,
    ) -> Result<PathBuf> {
        let paths = pool.paths();
        let staged = self.staged(pool);
        let backup = self.backup(pool);
        let hosting = paths.hosting();
        let staged_exists = fs::checked_dir(&staged)?;
        let hosting_exists = fs::checked_chain(paths.dm(), hosting, false)?;
        let backup_exists = fs::checked_chain(paths.dm(), &backup, false)?;
        let candidate = if staged_exists { &staged } else { hosting };
        let mut candidate_lock = world_lock(candidate)?;
        ensure!(candidate_lock.is_some(), "missing candidate world");
        ensure!(
            Evidence::at(pool, candidate, false)? == self.candidate,
            "DM candidate changed before publication"
        );
        let mut old_lock;
        if let Some(previous) = &self.previous {
            let old = if backup_exists { &backup } else { hosting };
            ensure!(
                backup_exists || (hosting_exists && staged_exists),
                "missing original DM session"
            );
            old_lock = match previous_lock {
                Some(lock) => Some(lock),
                None => world_lock(old)?,
            };
            ensure!(
                Evidence::at(pool, old, false)? == *previous,
                "previous DM session changed"
            );
            if !backup_exists {
                fs::checked_chain(paths.dm(), backup.parent().unwrap(), true)?;
                check_authority(pool, self.authoritative, refresh)?;
                move_session(hosting, &backup, &mut old_lock)?;
                #[cfg(windows)]
                ensure!(
                    Evidence::at(pool, &backup, false)? == *previous,
                    "original DM session changed during backup"
                );
            } else {
                ensure!(
                    !staged_exists || !hosting_exists,
                    "unexpected DM hosting directory"
                );
            }
        } else {
            ensure!(
                !backup_exists && (!staged_exists || !hosting_exists),
                "unexpected DM session"
            );
        }
        if staged_exists {
            fs::checked_chain(paths.dm(), hosting.parent().unwrap(), true)?;
            check_authority(pool, self.authoritative, refresh)?;
            move_session(&staged, hosting, &mut candidate_lock)?;
        }
        check_authority(pool, self.authoritative, refresh)?;
        ensure!(candidate_lock.is_some(), "installed DM world lock missing");
        ensure!(
            Evidence::read(pool)? == self.candidate,
            "DM candidate changed during publication"
        );
        pool.active()?;
        fs::remove_file(&journal_path(pool))?;
        fs::sync_dir(&transaction_dir(pool))?;
        Ok(hosting.join("world"))
    }
}
