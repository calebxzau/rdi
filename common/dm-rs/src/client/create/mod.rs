//! Durable DMIN requests. An unknown result is retried using the original bytes.
use super::cache::{SessionMeta, SessionState};
use super::{
    builder::Sealed,
    cache::{CachePaths, Cancelled, WorldPool, fs, lock::Lock},
    remote::Created,
};
use crate::wire::{Digest20, Envelope, Manifest, StreamType, Version, check_id};
use anyhow::{Context, Result, bail, ensure};
use rdi_anvilrw::{NbtDocument, SaveSnapshot, SaveSourceLock};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::BufReader,
    path::{Path, PathBuf},
};
use uuid::Uuid;

#[cfg(test)]
mod tests;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    origin: String,
    account: Uuid,
    request: Uuid,
    sha1: Digest20,
    first: Option<FirstVersion>,
    #[serde(default)]
    installed: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct FirstVersion {
    host: Uuid,
    version: Version,
}

/// Holds the creation lock across retry and installation. This workspace is
/// separate from the game's original single-player world and its full copy.
pub struct Creation {
    directory: PathBuf,
    record: Record,
    cancelled: Box<dyn Fn() -> bool + Send + Sync>,
    _lock: Lock,
}

struct Workspace {
    directory: PathBuf,
    guard: Lock,
}

fn workspace(game: &Path, request: Uuid) -> Result<Workspace> {
    check_id(request)?;
    let game = game.canonicalize()?;
    let dm = game.join("rdi/dm");
    let locks = dm.join("locks/create");
    fs::checked_chain(&game, &locks, true)?;
    let guard = Lock::acquire(&locks)?;
    Ok(Workspace {
        directory: dm.join(format!("create-{request}")),
        guard,
    })
}

fn request_id(meta: &[u8], account: Uuid) -> Result<Uuid> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Identity {
        create_request_id: Uuid,
        host_player_id: Uuid,
    }
    let identity: Identity = serde_json::from_slice(meta)?;
    ensure!(
        identity.host_player_id == account,
        "DMIN belongs to another account"
    );
    check_id(identity.create_request_id)?;
    Ok(identity.create_request_id)
}

impl Creation {
    pub fn stage(
        game: &Path,
        origin: &str,
        account: Uuid,
        sealed: &Sealed,
        cancelled: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<Self> {
        Self::stage_file(
            game,
            origin,
            account,
            sealed.path(),
            sealed.digest(),
            cancelled,
        )
    }

    fn stage_file(
        game: &Path,
        origin: &str,
        account: Uuid,
        path: &Path,
        sha1: Digest20,
        cancelled: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<Self> {
        ensure!(!cancelled(), Cancelled);
        let mut input = fs::open_file(path)?;
        let Envelope::Initial { meta, .. } =
            Envelope::read_header(&mut input, StreamType::Initial)?
        else {
            bail!("expected DMIN")
        };
        let request = request_id(&meta, account)?;
        let workspace = workspace(game, request)?;
        let temporary =
            super::layout::private_dir(workspace.directory.parent().unwrap(), "building-")?;
        let mut creation = Self {
            directory: temporary.path().to_owned(),
            record: Record {
                account,
                origin: origin.to_owned(),
                request,
                sha1,
                first: None,
                installed: false,
            },
            cancelled: Box::new(cancelled),
            _lock: workspace.guard,
        };
        let mut input = fs::open_file(path)?;
        fs::publish_stream(
            &creation.body(),
            || creation.active(),
            |output| fs::copy_stream(&mut input, output, || creation.active()),
        )?;
        creation.verify(None)?;
        creation.save()?;
        creation.active()?;
        let directory = workspace.directory;
        if fs::checked_dir(&directory)? {
            // A legacy interruption has no origin record. Only bind it to a
            // fresh local request when its entire sealed content agrees.
            ensure!(
                std::fs::read_dir(&directory)?.count() == 1
                    && fs::plain_file(&directory.join("initial.dmin"))?.is_some(),
                "DM creation already exists, resume it"
            );
            creation.directory = directory;
            creation.verify(None)?;
            creation.save()?;
        } else {
            fs::move_directory(temporary.path(), &directory)?;
            creation.directory = directory;
        }
        Ok(creation)
    }

    pub fn resume(
        game: &Path,
        origin: &str,
        account: Uuid,
        request: Uuid,
        cancelled: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<Self> {
        ensure!(!cancelled(), Cancelled);
        let workspace = workspace(game, request)?;
        ensure!(
            fs::checked_dir(&workspace.directory)?,
            "DM creation not found"
        );
        let fs::Bounded::Bytes(bytes) =
            fs::read_bounded(&workspace.directory.join("request.json"), 1, 64 << 10)?
        else {
            bail!("DM creation lacks a complete request record")
        };
        let record: Record = serde_json::from_slice(&bytes)?;
        ensure!(
            record.origin == origin && record.account == account && record.request == request,
            "DM creation identity mismatch"
        );
        let creation = Self {
            directory: workspace.directory,
            record,
            cancelled: Box::new(cancelled),
            _lock: workspace.guard,
        };
        if creation.record.installed {
            let first = creation
                .record
                .first
                .context("missing completed DM receipt")?;
            check_id(first.host)?;
            ensure!(first.version.sequence == 1, "invalid completed DM receipt");
            creation.cleanup_body();
        } else {
            creation.verify(None)?;
        }
        Ok(creation)
    }

    // A locked file can be retried on reopen without invalidating the durable receipt.
    fn cleanup_body(&self) {
        if let Err(error) =
            fs::remove_file(&self.body()).and_then(|_| fs::sync_dir(&self.directory))
        {
            eprintln!("DM creation cleanup deferred: {error:#}");
        }
    }

    fn body(&self) -> PathBuf {
        self.directory.join("initial.dmin")
    }

    fn active(&self) -> Result<()> {
        ensure!(!(self.cancelled)(), Cancelled);
        Ok(())
    }

    fn save(&self) -> Result<()> {
        fs::publish(
            &self.directory.join("request.json"),
            &serde_json::to_vec(&self.record)?,
            || self.active(),
        )
    }

    pub fn request_id(&self) -> Uuid {
        self.record.request
    }

    pub fn receipt(&self) -> Option<Created> {
        self.record.first.map(|first| Created {
            host: first.host,
            version: first.version,
        })
    }

    pub fn open_body(&self) -> Result<File> {
        ensure!(self.record.first.is_none(), "DM creation already confirmed");
        self.verify(None)?;
        fs::open_file(&self.body())
    }

    fn verify(&self, pool: Option<&WorldPool>) -> Result<Manifest> {
        self.active()?;
        let mut file = fs::open_file(&self.body())?;
        let header = Envelope::decode_frames(
            BufReader::new(&mut file),
            StreamType::Initial,
            None,
            |_| bail!("DMIN cannot depend on a base"),
            |key, raw, frame| {
                self.active()?;
                if let Some(pool) = pool {
                    pool.put(key, raw, frame)?;
                }
                Ok(())
            },
        )?;
        let Envelope::Initial { meta, manifest } = header else {
            bail!("expected DMIN")
        };
        ensure!(
            request_id(&meta, self.record.account)? == self.record.request,
            "DMIN request ID changed"
        );
        ensure!(manifest.sequence == 1, "initial DM version must be one");
        use std::io::{Read, Seek, SeekFrom};
        file.seek(SeekFrom::End(-20))?;
        let mut digest = [0; 20];
        file.read_exact(&mut digest)?;
        ensure!(digest == self.record.sha1, "DMIN digest changed");
        if let Some(first) = self.record.first {
            check_id(first.host)?;
            let manifest = Manifest {
                host: first.host,
                ..manifest
            };
            ensure!(
                manifest.version()? == first.version,
                "DM creation receipt mismatch"
            );
            return Ok(manifest);
        }
        Ok(manifest)
    }

    pub fn accept(&mut self, receipt: Created) -> Result<()> {
        let Created { host, version } = receipt;
        check_id(host)?;
        let first = FirstVersion { host, version };
        ensure!(
            self.record.first.is_none_or(|old| old == first),
            "conflicting DM creation receipt"
        );
        let initial = self.verify(None)?;
        let manifest = Manifest { host, ..initial };
        ensure!(
            manifest.version()? == version,
            "DM creation receipt mismatch"
        );
        let before = self.record.first;
        self.record.first = Some(first);
        if let Err(error) = self.save() {
            self.record.first = before;
            return Err(error);
        }
        Ok(())
    }

    /// Require a fresh host query and an affirmative eligibility check before
    /// installing the initial version, including after an idempotent retry.
    pub fn publish(
        &self,
        pool: &WorldPool,
        authoritative: Version,
        eligible: bool,
    ) -> Result<Manifest> {
        let first = self.record.first.context("missing DM creation receipt")?;
        let paths = pool.paths();
        ensure!(
            eligible
                && first.version == authoritative
                && first.host == paths.host()
                && self.record.account == paths.account()
                && self.record.origin == paths.origin()
                && self.directory.parent() == Some(paths.dm()),
            "DM creation no longer eligible for installation"
        );
        ensure!(
            pool.current(true)?
                .is_none_or(|m| m.version().is_ok_and(|v| v == first.version)),
            "DM cache has advanced"
        );
        if self.record.installed {
            return pool.current(true)?.context("missing installed DM cache");
        }
        let manifest = self.verify(Some(pool))?;
        pool.stage(&manifest)?;
        pool.publish(&manifest)?;
        pool.finish_publication(&manifest)?;
        Ok(manifest)
    }

    pub fn paths(&self, game: &Path) -> Result<CachePaths> {
        let first = self.record.first.context("missing DM creation receipt")?;
        let paths = CachePaths::new(game, &self.record.origin, self.record.account, first.host)?;
        ensure!(
            self.directory.parent() == Some(paths.dm()),
            "wrong game installation"
        );
        Ok(paths)
    }

    /// Install the complete single-player copy only after the game has finished
    /// preparing it in create-<request>/copy/world. The initial network snapshot
    /// is deliberately smaller than this copy.
    pub fn install_copy(
        &self,
        pool: &WorldPool,
        mut refresh: impl FnMut() -> Result<Version>,
    ) -> Result<Version> {
        let paths = pool.paths();
        let receipt = self.receipt().context("missing DM creation receipt")?;
        ensure!(
            receipt.host == paths.host()
                && self.record.account == paths.account()
                && self.record.origin == paths.origin()
                && self.directory.parent() == Some(paths.dm()),
            "DM creation identity mismatch"
        );
        let registered = pool
            .registered
            .lock()
            .map_err(|_| anyhow::anyhow!("DM registration interrupted"))?;
        ensure!(registered.is_none(), "cannot replace an active DM world");
        let base = pool.current(true)?.context("missing DM creation cache")?;
        ensure!(
            base.version()? == receipt.version,
            "DM creation cache changed"
        );
        let copy = self.directory.join("copy");
        let hosting = paths.hosting();
        let installed = fs::checked_chain(paths.dm(), hosting, false)?;
        let source = if installed { hosting } else { &copy };
        ensure!(
            installed != fs::checked_dir(&copy)?,
            "missing or conflicting DM creation copy"
        );
        let world = source.join("world");
        ensure!(
            fs::checked_dir(&world)?,
            "missing complete single-player copy"
        );
        fs::plain_file(&world.join("session.lock"))?;
        let _lock = SaveSourceLock::acquire(&world)?;
        let snapshot = SaveSnapshot::take(&world)?;
        for name in ["level.dat", "level.dat_old"] {
            let path = world.join(name);
            if name == "level.dat_old" && fs::plain_file(&path)?.is_none() {
                continue;
            }
            let doc = NbtDocument::open_gzip_file(&path)?;
            let data = doc
                .root()
                .unique_child("Data")?
                .context("missing level Data")?;
            ensure!(
                data.kind == rdi_anvilrw::tag::COMPOUND && data.unique_child("Player")?.is_none(),
                "invalid single-player data in DM copy"
            );
        }
        let meta = SessionMeta {
            opened_base: receipt.version,
            last_confirmed: receipt.version,
            state: SessionState::Hosting,
            pending_upload: None,
        };
        if installed {
            ensure!(
                pool.read_session_meta()?.as_ref() == Some(&meta),
                "DM installation no longer matches the original receipt"
            );
        } else {
            for entry in std::fs::read_dir(&copy)? {
                let name = entry?.file_name();
                ensure!(
                    name == "world" || name == "session-meta.json",
                    "unexpected file in DM creation copy"
                );
            }
            for relative in snapshot.files().keys() {
                self.active()?;
                let path = world.join(relative);
                let file = fs::no_follow(std::fs::OpenOptions::new().write(true)).open(&path)?;
                fs::check_file_handle(&file, &path)?;
                file.sync_all()?;
            }
            for relative in snapshot.directories().iter().rev() {
                self.active()?;
                fs::sync_dir(&world.join(relative))?;
            }
            fs::sync_dir(&world)?;
            pool.write_session_meta(&copy, &meta)?;
        }
        ensure!(
            refresh()? == receipt.version,
            "DM host advanced before installing the full copy"
        );
        snapshot.verify()?;
        self.active()?;
        pool.active()?;
        if !installed {
            fs::checked_chain(paths.dm(), hosting.parent().unwrap(), true)?;
            #[cfg(windows)]
            drop(_lock);
            fs::move_directory(&copy, hosting)?;
            #[cfg(windows)]
            let _lock = SaveSourceLock::acquire(&hosting.join("world"))?;
            ensure!(
                pool.read_session_meta()?.as_ref() == Some(&meta),
                "DM installation record changed"
            );
            #[cfg(windows)]
            drop(_lock);
        }
        if !self.record.installed {
            let completed = Record {
                installed: true,
                ..self.record.clone()
            };
            fs::publish(
                &self.directory.join("request.json"),
                &serde_json::to_vec(&completed)?,
                || self.active(),
            )?;
        }
        self.cleanup_body();
        Ok(receipt.version)
    }
}
