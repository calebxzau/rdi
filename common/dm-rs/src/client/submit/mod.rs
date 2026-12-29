//! Checkpoint journal and receipt reconciliation under the account and host locks.
use super::{
    builder::Sealed,
    cache::{PendingUpload, SessionMeta, SessionState, WorldPool, fs},
    remote::{Receipt, Session},
    session::archive,
};
use crate::wire::{Digest20, Kind, Version};
use anyhow::{Context, Result, ensure};
use sha1::{Digest, Sha1};
use std::{
    fs::File,
    io::{Read, Write},
    path::{Path, PathBuf},
};
use uuid::Uuid;

mod final_sync;
mod settlement;
pub use final_sync::FinalBudget;
pub(super) use settlement::finish as finish_settled;

#[cfg(test)]
mod tests;

fn metadata(pool: &WorldPool) -> Result<SessionMeta> {
    pool.read_session_meta()?
        .context("missing DM session metadata")
}

fn registration(pool: &WorldPool) -> Result<std::sync::MutexGuard<'_, Option<Session>>> {
    pool.active()?;
    let guard = pool
        .registered
        .lock()
        .map_err(|_| anyhow::anyhow!("DM registration interrupted"))?;
    pool.active()?;
    Ok(guard)
}

fn body(pool: &WorldPool) -> PathBuf {
    pool.paths().hosting().join("pending-upload/upload.dmup")
}

fn retry(pool: &WorldPool) -> PathBuf {
    pool.paths().hosting().join("pending-upload/retry.dmup")
}

/// Record the initial base only once a verified candidate has been installed.
pub fn open(pool: &WorldPool, base: Version) -> Result<()> {
    let _registration = registration(pool)?;
    let current = pool.current(true)?.context("missing verified DM base")?;
    ensure!(current.version()? == base, "DM opening base changed");
    ensure!(
        pool.read_session_meta()?.is_none(),
        "DM session already exists"
    );
    ensure!(
        fs::checked_dir(&pool.paths().hosting().join("world"))?,
        "missing local DM world"
    );
    ensure!(
        !fs::checked_dir(&pool.paths().hosting().join("pending-upload"))?,
        "orphaned DM upload"
    );
    pool.save_session_meta(&SessionMeta {
        opened_base: base,
        last_confirmed: base,
        state: SessionState::Hosting,
        pending_upload: None,
    })
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Intent {
    account: Uuid,
    origin: String,
    host: Uuid,
    base: Version,
    target: Version,
    sha1: Digest20,
    final_upload: bool,
}

// Called only during inspection under both DM locks and the save lock.
// Never infer finality or ownership from an old packet alone.
pub(super) fn recover_stage(
    pool: &WorldPool,
    meta: &mut SessionMeta,
    base: &crate::wire::Manifest,
) -> Result<()> {
    let paths = pool.paths();
    let dir = paths.hosting().join("pending-upload");
    if meta.pending_upload.is_some()
        || !fs::checked_dir(&dir)?
        || meta.last_confirmed != base.version()?
    {
        return Ok(());
    }
    let marker = dir.join("intent.json");
    let fs::Bounded::Bytes(bytes) = fs::read_bounded(&marker, 1, 16 << 10)? else {
        return Ok(());
    };
    let intent: Intent = serde_json::from_slice(&bytes)?;
    if intent.host != paths.host()
        || intent.account != paths.account()
        || intent.origin != paths.origin()
        || intent.base != meta.last_confirmed
        || !matches!(
            meta.state,
            SessionState::Hosting | SessionState::FinalSaveFailed
        )
        || fs::plain_file(&dir.join("settled.json"))?.is_some()
    {
        return Ok(());
    }
    let upload = PendingUpload {
        target: intent.target,
        sha1: intent.sha1,
        final_upload: intent.final_upload,
    };
    if archive::verify(pool, base, &upload)?.is_some() {
        if upload.final_upload {
            meta.state = SessionState::FinalUploadTimedOut;
        }
        meta.pending_upload = Some(upload);
        pool.save_session_meta(meta)?;
        fs::remove_file(&marker)?;
    }
    Ok(())
}

pub fn stage(pool: &WorldPool, sealed: &Sealed, final_upload: bool) -> Result<()> {
    stage_file(
        pool,
        sealed.path(),
        sealed.target().version()?,
        sealed.digest(),
        final_upload,
    )
}

fn stage_file(
    pool: &WorldPool,
    path: &Path,
    target: Version,
    sha1: Digest20,
    final_upload: bool,
) -> Result<()> {
    let registered = registration(pool)?;
    let mut meta = metadata(pool)?;
    ensure!(
        meta.state == SessionState::Hosting && meta.pending_upload.is_none(),
        "DM session cannot stage another upload"
    );
    let base = pool.current(true)?.context("missing confirmed DM cache")?;
    ensure!(
        base.version()? == meta.last_confirmed
            && base.sequence.checked_add(1) == Some(target.sequence),
        "invalid DM upload base"
    );
    settlement::finish(pool, &meta)?;
    let pending = PendingUpload {
        target,
        sha1,
        final_upload,
    };
    let mut input = fs::open_file(path)?;
    let destination = body(pool);
    let directory = destination.parent().unwrap();
    if fs::checked_dir(directory)? && fs::plain_file(&destination)?.is_none() {
        fs::clean_object_parts(directory)?;
        fs::remove_file(&directory.join("intent.json"))?;
    }
    if fs::checked_dir(directory)? && std::fs::read_dir(directory)?.next().is_some() {
        // Preserve unproven legacy bytes separately. Never submit them by filename.
        ensure!(
            std::fs::read_dir(directory)?.count() == 1 && fs::plain_file(&destination)?.is_some(),
            "DM upload directory contains unconfirmed data"
        );
        archive::verify(pool, &base, &pending)?.context("unrecognized legacy DM upload")?;
        let rescue = pool.paths().dm().join("rescue");
        fs::create_dir(&rescue)?;
        fs::move_directory(
            directory,
            &rescue.join(format!("{}-orphan-{}", pool.paths().host(), Uuid::now_v7())),
        )?;
    }
    fs::create_dir(directory)?;
    let intent = Intent {
        account: pool.paths().account(),
        origin: pool.paths().origin().into(),
        host: pool.paths().host(),
        base: meta.last_confirmed,
        target,
        sha1,
        final_upload,
    };
    let marker = directory.join("intent.json");
    fs::publish(&marker, &serde_json::to_vec(&intent)?, || pool.active())?;
    fs::publish_stream(
        &destination,
        || pool.active(),
        |output| fs::copy_stream(&mut input, output, || pool.active()),
    )?;
    let decoded = archive::verify(pool, &base, &pending)?.context("invalid staged DMUP")?;
    ensure!(
        registered.is_none_or(|session| session.session == decoded.session),
        "upload belongs to a previous session"
    );
    meta.pending_upload = Some(pending);
    if final_upload {
        meta.state = SessionState::FinalUploadTimedOut;
    }
    pool.save_session_meta(&meta)?;
    fs::remove_file(&marker)
}

/// A failed save must retain a final packet that may already be committed remotely.
pub fn save_failed(pool: &WorldPool) -> Result<()> {
    let _registration = registration(pool)?;
    let mut meta = metadata(pool)?;
    if meta.state == SessionState::Hosting
        && !meta
            .pending_upload
            .as_ref()
            .is_some_and(|upload| upload.final_upload)
    {
        meta.state = SessionState::FinalSaveFailed;
        pool.save_session_meta(&meta)?;
    }
    Ok(())
}

fn confirm(pool: &WorldPool, mut meta: SessionMeta, clean: bool) -> Result<Version> {
    let pending = meta
        .pending_upload
        .take()
        .context("missing pending DM upload")?;
    let current = pool.current(true)?.context("missing verified DM cache")?;
    let published = if current.version()? != pending.target {
        ensure!(
            current.version()? == meta.last_confirmed,
            "DM cache moved to another version"
        );
        let overlay = archive::verify(pool, &current, &pending)?.context("invalid pending DMUP")?;
        for key in overlay.keys.iter().copied() {
            let frame = if key.0 == Kind::Raw {
                None
            } else {
                Some(overlay.payload(key)?)
            };
            pool.put(key, &overlay.get(key)?, frame.as_deref())?;
        }
        pool.publish(&overlay.target)?;
        overlay.target
    } else {
        current
    };
    meta.last_confirmed = pending.target;
    if pending.final_upload {
        meta.state = if clean {
            SessionState::Clean
        } else {
            SessionState::Hosting
        };
    }
    settlement::commit(pool, &meta, &pending)?;
    // GC is retryable. Never turn a durable receipt into an ambiguous upload.
    if let Err(error) = pool.finish_publication(&published) {
        eprintln!("DM cache cleanup deferred: {error:#}");
    }
    Ok(pending.target)
}

/// Before registering a tunnel the host query can settle a known target, but
/// cannot authorize the caller to query session-scoped status or submit bytes.
pub fn registration_base(pool: &WorldPool, authoritative: Version) -> Result<Version> {
    resolve_registration(pool, authoritative, None)
}

/// Reconnect during the same shutdown. Only the exact sealed final target
/// can complete this exit, even if an earlier cleanup was interrupted.
pub fn final_registration_base(
    pool: &WorldPool,
    authoritative: Version,
    target: Version,
    budget: FinalBudget,
) -> Result<Version> {
    budget.check()?;
    resolve_registration(pool, authoritative, Some(target))
}

fn resolve_registration(
    pool: &WorldPool,
    authoritative: Version,
    final_target: Option<Version>,
) -> Result<Version> {
    let mut registered = registration(pool)?;
    *registered = None;
    let meta = metadata(pool)?;
    if let Some(target) = final_target {
        ensure!(
            match &meta.pending_upload {
                Some(upload) => upload.final_upload && upload.target == target,
                None => meta.state == SessionState::Clean && meta.last_confirmed == target,
            },
            "DM final upload changed during reconnection"
        );
    }
    if let Some(upload) = &meta.pending_upload
        && upload.target == authoritative
    {
        return confirm(pool, meta, final_target.is_some());
    }
    ensure!(
        meta.last_confirmed == authoritative,
        "DM host has advanced to another version"
    );
    let current = pool.current(true)?.context("missing confirmed DM cache")?;
    ensure!(
        current.version()? == authoritative,
        "local DM cache has advanced unexpectedly"
    );
    settlement::finish(pool, &meta)?;
    if let Err(error) = pool.finish_publication(&current) {
        eprintln!("DM cache cleanup deferred: {error:#}");
    }
    Ok(authoritative)
}

/// Only constructed following a gateway Ready for the selected registration base.
pub struct Ready<'a> {
    pool: &'a WorldPool,
    session: Session,
    base: Version,
}

pub enum Reconciled<'a> {
    Confirmed(Version),
    Recapture,
    Upload(Request<'a>),
}

pub struct Request<'a> {
    ready: Ready<'a>,
    path: PathBuf,
    sha1: Digest20,
    target: Version,
}

pub fn ready(pool: &WorldPool, session: Session, registration_base: Version) -> Result<Ready<'_>> {
    let mut registered = registration(pool)?;
    session.validate()?;
    ensure!(
        session.host == pool.paths().host() && session.account == pool.paths().account(),
        "wrong DM session identity"
    );
    ensure!(
        metadata(pool)?.last_confirmed == registration_base,
        "registration base changed"
    );
    *registered = Some(session);
    Ok(Ready {
        pool,
        session,
        base: registration_base,
    })
}

impl<'a> Ready<'a> {
    fn check(&self) -> Result<std::sync::MutexGuard<'a, Option<Session>>> {
        let current = registration(self.pool)?;
        ensure!(*current == Some(self.session), "stale DM gateway session");
        Ok(current)
    }

    /// Reconcile the latest status from this exact session before replaying a packet.
    pub fn reconcile(self, receipt: Receipt, clean: bool) -> Result<Reconciled<'a>> {
        self.reconcile_with_capabilities(receipt, clean, false)
    }

    pub fn reconcile_with_capabilities(
        self,
        receipt: Receipt,
        clean: bool,
        upload_dictionary: bool,
    ) -> Result<Reconciled<'a>> {
        let _registered = self.check()?;
        let latest = receipt.version;
        let pool = self.pool;
        let meta = metadata(pool)?;
        ensure!(
            meta.last_confirmed == self.base,
            "DM registration base changed"
        );
        let Some(pending) = meta.pending_upload.as_ref() else {
            ensure!(
                latest == self.base,
                "host version changed without pending upload"
            );
            settlement::finish(pool, &meta)?;
            return Ok(Reconciled::Confirmed(latest));
        };
        if latest == pending.target {
            ensure!(
                receipt.upload_sha1 == Some(pending.sha1)
                    || (pending.final_upload
                        && receipt.upload_sha1.is_some()
                        && receipt.upload_sha1
                            == Some(write_resealed(
                                pool,
                                self.session.session,
                                pending.sha1,
                                &mut std::io::sink(),
                            )?)),
                "DM upload receipt digest mismatch"
            );
            return Ok(Reconciled::Confirmed(confirm(pool, meta, clean)?));
        }
        ensure!(
            latest == self.base,
            "DM host advanced, preserving pending upload"
        );
        let base = pool.current(true)?.context("missing confirmed DM cache")?;
        ensure!(
            base.version()? == self.base,
            "local DM cache no longer matches the registered version"
        );
        let overlay = archive::verify(pool, &base, pending)?.context("invalid pending DMUP")?;
        if overlay.session != self.session.session && !pending.final_upload {
            let mut next = meta;
            let pending = next
                .pending_upload
                .take()
                .context("missing periodic DMUP")?;
            settlement::commit(pool, &next, &pending)?;
            return Ok(Reconciled::Recapture);
        }
        ensure!(
            !overlay.uses_dictionary || upload_dictionary,
            "server does not support the frozen DMUP dictionary, preserving pending upload"
        );
        let (path, sha1) = if overlay.session == self.session.session {
            (body(pool), pending.sha1)
        } else {
            let path = retry(pool);
            let mut digest = None;
            fs::publish_stream(
                &path,
                || pool.active(),
                |output| {
                    digest = Some(write_resealed(
                        pool,
                        self.session.session,
                        pending.sha1,
                        output,
                    )?);
                    Ok(())
                },
            )?;
            (path, digest.context("missing resealed DMUP")?)
        };
        Ok(Reconciled::Upload(Request {
            ready: self,
            path,
            sha1,
            target: pending.target,
        }))
    }
}

// A new gateway session changes exactly the session field of a final packet.
// Reconstruct that digest from the immutable original when a retry reply is lost.
fn write_resealed(
    pool: &WorldPool,
    session: Uuid,
    expected: Digest20,
    output: &mut impl Write,
) -> Result<Digest20> {
    let mut input = fs::open_file(&body(pool))?;
    let mut header = [0; 37];
    input.read_exact(&mut header)?;
    ensure!(&header[..5] == b"DMUP\x01", "invalid DMUP header");
    let mut original = Sha1::new();
    original.update(header);
    header[21..37].copy_from_slice(session.as_bytes());
    let mut digest = Sha1::new();
    output.write_all(&header)?;
    digest.update(header);
    let mut buffer = vec![0; 128 << 10];
    loop {
        pool.active()?;
        let count = input.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        output.write_all(&buffer[..count])?;
        original.update(&buffer[..count]);
        digest.update(&buffer[..count]);
    }
    ensure!(
        Digest20::from(original.finalize()) == expected,
        "original DMUP changed"
    );
    Ok(digest.finalize().into())
}

impl Request<'_> {
    pub fn session(&self) -> Session {
        self.ready.session
    }
    pub fn sha1(&self) -> Digest20 {
        self.sha1
    }
    pub fn target(&self) -> Version {
        self.target
    }

    pub fn open_body(&self) -> Result<File> {
        let _registered = self.ready.check()?;
        let pool = self.ready.pool;
        pool.active()?;
        let meta = metadata(pool)?;
        let pending = meta.pending_upload.context("DM upload already settled")?;
        ensure!(
            pending.target == self.target && meta.last_confirmed == self.ready.base,
            "DM upload no longer current"
        );
        let mut file = fs::open_file(&self.path)?;
        let mut digest = Sha1::new();
        let mut buffer = vec![0; 128 << 10];
        loop {
            pool.active()?;
            let count = file.read(&mut buffer)?;
            if count == 0 {
                break;
            }
            digest.update(&buffer[..count]);
        }
        let actual: Digest20 = digest.finalize().into();
        ensure!(actual == self.sha1, "DM upload bytes changed");
        use std::io::Seek;
        file.rewind()?;
        Ok(file)
    }

    pub fn accept(self, receipt: Version, clean: bool) -> Result<Version> {
        let _registered = self.ready.check()?;
        let pool = self.ready.pool;
        let meta = metadata(pool)?;
        let pending = meta
            .pending_upload
            .as_ref()
            .context("missing pending DM upload")?;
        ensure!(
            receipt == self.target
                && pending.target == receipt
                && meta.last_confirmed == self.ready.base,
            "DM upload receipt mismatch"
        );
        confirm(pool, meta, clean)
    }
}
