//! Offline inspection and revalidation of a local DM session.

pub(super) mod archive;
mod evidence;
mod install;
pub mod rescue;
pub use install::resume_install;
#[cfg(test)]
mod tests;

use super::{
    ObjectSource,
    cache::{CachePaths, Cancelled, SessionMeta, SessionState, WorldPool, fs},
};
use crate::wire::{Key, Manifest, Version};
use anyhow::{Context, Result, ensure};
use archive::Overlay;
use evidence::Evidence;
use rdi_anvilrw::{NbtDocument, SaveSourceLock};
use std::path::Path;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Choice {
    /// There is no local recovery decision to make.
    Current,
    /// A complete, independently verified final upload can be restored.
    CompleteUpload,
    /// The local world is eligible for explicit rescue.
    DamagedWorld,
    /// A pending upload or local world failed validation. Preserve the evidence.
    PreserveLocal,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Decision {
    RestoreUpload,
    RescueLocal,
    UseHost,
    Cancel,
}

/// Only immutable evidence crosses the player prompt. Both DM locks and the
/// Minecraft world lock are released before this value is returned.
pub struct Recovery {
    paths: CachePaths,
    authoritative: Version,
    evidence: Evidence,
    choice: Choice,
    meta: Option<SessionMeta>,
}

struct Checked {
    recovery: Recovery,
    manifest: Manifest,
    overlay: Option<Overlay>,
    world_lock: Option<SaveSourceLock>,
}

/// A checked recovery plan borrows the locked pool for its lifetime. The caller
/// may prepare a private candidate from this source before handing it to the game.
pub struct RecoveryPlan<'a> {
    pool: &'a WorldPool,
    recovery: Recovery,
    decision: Decision,
    manifest: Manifest,
    overlay: Option<Overlay>,
    world_lock: Option<SaveSourceLock>,
}

pub fn inspect(pool: &WorldPool, authoritative: Version) -> Result<Recovery> {
    Ok(check(pool, authoritative)?.recovery)
}

impl Recovery {
    pub fn choice(&self) -> Choice {
        self.choice
    }

    pub fn metadata(&self) -> Option<&SessionMeta> {
        self.meta.as_ref()
    }

    pub fn confirm<'a>(
        self,
        pool: &'a WorldPool,
        authoritative: Version,
        decision: Decision,
    ) -> Result<RecoveryPlan<'a>> {
        ensure!(decision != Decision::Cancel, Cancelled);
        ensure!(
            self.paths == *pool.paths() && self.authoritative == authoritative,
            "DM player, host or authoritative version changed during recovery"
        );
        ensure!(
            decision == Decision::UseHost
                || matches!(
                    (self.choice, decision),
                    (Choice::CompleteUpload, Decision::RestoreUpload)
                        | (Choice::DamagedWorld, Decision::RescueLocal)
                ),
            "invalid recovery choice for local DM state"
        );
        let checked = check(pool, authoritative)?;
        ensure!(
            checked.recovery.evidence == self.evidence
                && checked.recovery.meta == self.meta
                && checked.recovery.choice == self.choice,
            "DM local state changed during recovery"
        );
        let overlay = if decision == Decision::RestoreUpload {
            Some(checked.overlay.context("missing verified upload")?)
        } else {
            None
        };
        let manifest = match &overlay {
            Some(upload) => upload.target.clone(),
            None => checked.manifest,
        };
        pool.active()?;
        Ok(RecoveryPlan {
            pool,
            recovery: self,
            decision,
            manifest,
            overlay,
            world_lock: checked.world_lock,
        })
    }
}

impl RecoveryPlan<'_> {
    pub fn decision(&self) -> Decision {
        self.decision
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    pub fn local_world(&self) -> Option<&Path> {
        self.world_lock.as_ref().map(SaveSourceLock::world)
    }
}

impl ObjectSource for RecoveryPlan<'_> {
    fn get(&self, key: Key) -> Result<Vec<u8>> {
        self.pool.active()?;
        if let Some(upload) = &self.overlay
            && upload.contains(key)
        {
            return upload.get(key);
        }
        self.pool.get(key)
    }

    fn payload(&self, key: Key) -> Result<Vec<u8>> {
        self.pool.active()?;
        if let Some(upload) = &self.overlay
            && upload.contains(key)
        {
            return upload.payload(key);
        }
        self.pool.payload(key)
    }
}

fn check(pool: &WorldPool, authoritative: Version) -> Result<Checked> {
    pool.active()?;
    let registered = pool
        .registered
        .lock()
        .map_err(|_| anyhow::anyhow!("DM registration interrupted"))?;
    ensure!(registered.is_none(), "cannot recover an active DM world");
    install::ensure_idle(pool)?;
    let paths = pool.paths();
    let manifest = pool.current(true)?.context("missing verified DM cache")?;
    ensure!(
        manifest.version()? == authoritative,
        "DM cache version changed"
    );
    let mut meta = pool.read_session_meta()?;
    if let Some(meta) = &meta {
        ensure!(
            meta.last_confirmed == authoritative
                || meta.last_confirmed.sequence < authoritative.sequence,
            "local DM version is newer or conflicts with the authoritative version"
        );
    }
    let hosting = paths.hosting();
    let exists = fs::checked_chain(paths.dm(), hosting, false)?;
    let world = hosting.join("world");
    let world_lock = if exists {
        install::world_lock(hosting)?
    } else {
        None
    };
    if let Some(meta) = &mut meta
        && meta.last_confirmed == authoritative
    {
        super::submit::finish_settled(pool, meta)?;
        super::submit::recover_stage(pool, meta, &manifest)?;
    }
    let evidence = Evidence::read(pool)?;
    let mut overlay = None;
    let pending = hosting.join("pending-upload");
    let choice = match &meta {
        None if evidence.empty() => Choice::Current,
        None => Choice::PreserveLocal,
        Some(meta)
            if meta.state == SessionState::Clean
                && meta.pending_upload.is_none()
                && !fs::checked_dir(&pending)? =>
        {
            Choice::Current
        }
        Some(meta)
            if meta
                .pending_upload
                .as_ref()
                .is_some_and(|upload| upload.final_upload && upload.target == authoritative) =>
        {
            Choice::Current
        }
        Some(meta)
            if meta.state == SessionState::FinalUploadTimedOut
                && meta.last_confirmed == authoritative
                && meta
                    .pending_upload
                    .as_ref()
                    .is_some_and(|upload| upload.final_upload) =>
        {
            let upload = meta
                .pending_upload
                .as_ref()
                .context("missing final upload")?;
            overlay = archive::verify(pool, &manifest, upload)?;
            if overlay.is_some() {
                Choice::CompleteUpload
            } else {
                Choice::PreserveLocal
            }
        }
        Some(meta)
            if meta.last_confirmed == authoritative
                && world_lock.is_some()
                && valid_level(&world)? =>
        {
            Choice::DamagedWorld
        }
        Some(_) => Choice::PreserveLocal,
    };
    pool.active()?;
    Ok(Checked {
        recovery: Recovery {
            paths: paths.clone(),
            authoritative,
            evidence,
            choice,
            meta,
        },
        manifest,
        overlay,
        world_lock,
    })
}

fn valid_level(world: &Path) -> Result<bool> {
    let level = world.join("level.dat");
    if fs::plain_file(&level)?.is_none() {
        return Ok(false);
    }
    Ok(NbtDocument::open_gzip_file(&level)
        .is_ok_and(|document| document.compound_payload(&["Data"]).is_some()))
}
