//! Durable DMIN requests. An unknown result is retried using the original bytes.
use super::{
    builder::Sealed,
    cache::{CachePaths, Cancelled, WorldPool, fs, lock::Lock},
    remote::Created,
};
use crate::wire::{Digest20, Envelope, Manifest, StreamType, Version, check_id};
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::BufReader,
    path::{Path, PathBuf},
};
use uuid::Uuid;

#[cfg(test)]
mod tests;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    origin: String,
    account: Uuid,
    request: Uuid,
    sha1: Digest20,
    first: Option<FirstVersion>,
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
        ensure!(
            !fs::checked_dir(&workspace.directory)?,
            "DM creation already exists, resume it"
        );
        fs::create_dir(&workspace.directory)?;
        let creation = Self {
            directory: workspace.directory,
            record: Record {
                account,
                origin: origin.to_owned(),
                request,
                sha1,
                first: None,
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
        creation.verify(None)?;
        Ok(creation)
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
}
