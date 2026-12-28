//! A confirmed metadata record outlives the packet. Keep the identity and
//! digests needed to finish interrupted cleanup before removing its reference.
use super::{body, retry, write_resealed};
use crate::{
    client::cache::{PendingUpload, SessionMeta, WorldPool, fs},
    wire::{Digest20, MAX_UPLOAD, Version},
};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha1::{Digest, Sha1};
use std::{
    io::Read,
    path::{Path, PathBuf},
};
use uuid::Uuid;

#[derive(Serialize, Deserialize)]
struct Settlement {
    host: Uuid,
    account: Uuid,
    origin: String,
    confirmed: Version,
    original: Digest20,
    retry: Option<Digest20>,
}

fn marker(pool: &WorldPool) -> PathBuf {
    pool.paths().hosting().join("pending-upload/settled.json")
}

fn digest(pool: &WorldPool, path: &Path) -> Result<Option<Digest20>> {
    let Some(meta) = fs::plain_file(path)? else {
        return Ok(None);
    };
    ensure!(
        (1..=MAX_UPLOAD).contains(&meta.len()),
        "invalid DMUP length"
    );
    let mut file = fs::open_file(path)?;
    let mut hash = Sha1::new();
    let mut buffer = vec![0; 128 << 10];
    loop {
        pool.active()?;
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    Ok(Some(hash.finalize().into()))
}

/// Write the cleanup proof while the original pending metadata still exists.
pub(super) fn commit(pool: &WorldPool, next: &SessionMeta, upload: &PendingUpload) -> Result<()> {
    ensure!(next.pending_upload.is_none(), "DM upload still pending");
    let paths = pool.paths();
    let original = digest(pool, &body(pool))?;
    ensure!(
        original == Some(upload.sha1),
        "pending DMUP changed before settlement"
    );
    let retry_digest = digest(pool, &retry(pool))?;
    if let Some(retry_digest) = retry_digest {
        ensure!(upload.final_upload, "unexpected periodic DMUP retry");
        let mut file = fs::open_file(&retry(pool))?;
        let mut header = [0; 37];
        file.read_exact(&mut header)?;
        let session = Uuid::from_slice(&header[21..37])?;
        ensure!(
            retry_digest == write_resealed(pool, session, upload.sha1, &mut std::io::sink())?,
            "DMUP retry changed before settlement"
        );
    }
    let proof = Settlement {
        host: paths.host(),
        account: paths.account(),
        origin: paths.origin().into(),
        confirmed: next.last_confirmed,
        original: upload.sha1,
        retry: retry_digest,
    };
    fs::publish(&marker(pool), &serde_json::to_vec(&proof)?, || {
        pool.active()
    })?;
    pool.save_session_meta(next)?;
    finish(pool, next)
}

/// Without a matching proof the packet is an orphan. In particular, never
/// infer settlement from the filename, an empty upload record or a sequence.
pub(in crate::client) fn finish(pool: &WorldPool, meta: &SessionMeta) -> Result<()> {
    if meta.pending_upload.is_some() {
        return Ok(());
    }
    let paths = pool.paths();
    let pending = paths.hosting().join("pending-upload");
    if !fs::checked_chain(paths.dm(), &pending, false)? {
        return Ok(());
    }
    let marker = marker(pool);
    let bytes = match fs::read_bounded(&marker, 1, 16 << 10)? {
        fs::Bounded::Missing => return Ok(()),
        fs::Bounded::InvalidSize => bail!("invalid DM settlement record length"),
        fs::Bounded::Bytes(bytes) => bytes,
    };
    let proof: Settlement = serde_json::from_slice(&bytes)?;
    ensure!(
        proof.host == paths.host()
            && proof.account == paths.account()
            && proof.origin == paths.origin()
            && proof.confirmed == meta.last_confirmed,
        "DM settlement identity or confirmed version changed"
    );
    let current = pool
        .current(true)?
        .context("missing confirmed cache during DM cleanup")?;
    ensure!(
        current.version()? == proof.confirmed,
        "DM cache changed during cleanup"
    );
    let files = [
        (retry(pool), proof.retry),
        (body(pool), Some(proof.original)),
    ];
    for (path, expected) in &files {
        if let Some(actual) = digest(pool, path)? {
            ensure!(
                *expected == Some(actual),
                "unrecognized DMUP, preserving evidence"
            );
        }
    }
    for (path, _) in files {
        pool.active()?;
        fs::remove_file(&path)?;
    }
    fs::sync_dir(&pending)?;
    pool.active()?;
    fs::remove_file(&pending.join("intent.json"))?;
    fs::remove_file(&marker)?;
    if std::fs::read_dir(&pending)?.next().is_none() {
        std::fs::remove_dir(&pending)?;
        fs::sync_dir(paths.hosting())?;
    }
    Ok(())
}
