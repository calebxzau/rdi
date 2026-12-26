//! Modpack V2 CAS. Publication creation and submission belong to the repository.
mod codec;
mod gc;
mod space;
#[cfg(test)]
mod tests;
mod upload;

pub use gc::{Collection, Damage, coordinate_backup};

use anyhow::{Context, Result, ensure};
use space::Space;
use sqlx::{PgConnection, PgPool};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::sync::Semaphore;
use uuid::Uuid;

pub type Digest = [u8; 20];
const RAW: i16 = 0;
const ZSTD: i16 = 1;
const DELTA: i16 = 2;

#[derive(Clone, Copy)]
pub struct Upload {
    pub publication_id: Uuid,
    pub uploader_id: Uuid,
}

/// Only pass a baseline already authorized for this publication by the repository.
pub struct Baseline {
    pub modpack_id: Uuid,
    pub version_id: Uuid,
    pub rev_id: i32,
    pub path: String,
}

#[derive(Clone, Copy)]
struct FileSpec {
    sha1: Digest,
    raw_size: u64,
    zip_profile: Option<i16>,
    compress: bool,
}

#[derive(sqlx::FromRow, Clone)]
struct Blob {
    sha1: Vec<u8>,
    raw_size: i64,
    content_size: i64,
    stored_size: i64,
    codec: i16,
    zip_profile: Option<i16>,
    base_sha1: Option<Vec<u8>>,
    trashed_at: Option<String>,
}

impl Blob {
    fn digest(&self) -> Result<Digest> {
        self.sha1
            .as_slice()
            .try_into()
            .context("invalid blob digest")
    }

    fn spec(&self) -> Result<FileSpec> {
        Ok(FileSpec {
            sha1: self.digest()?,
            raw_size: self.raw_size.try_into()?,
            zip_profile: self.zip_profile,
            compress: false,
        })
    }
}

async fn lookup(db: &mut PgConnection, sha1: Digest) -> Result<Option<Blob>> {
    Ok(sqlx::query_as(
        "SELECT sha1, raw_size, content_size, stored_size, codec, zip_profile,
        base_sha1, trashed_at::text AS trashed_at FROM modpack_blob WHERE sha1 = $1",
    )
    .bind(sha1.as_slice())
    .fetch_optional(db)
    .await?)
}

async fn base(db: &mut PgConnection, blob: &Blob) -> Result<Option<Blob>> {
    let Some(sha1) = &blob.base_sha1 else {
        return Ok(None);
    };
    Ok(Some(
        lookup(db, sha1.as_slice().try_into()?)
            .await?
            .context("missing delta base")?,
    ))
}

// The digest is stored as BYTEA. Advisory locks use a separate namespace from publication locks.
async fn lock_blob(db: &mut PgConnection, sha1: Digest) -> Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(192675, hashtext(encode($1, 'hex')))")
        .bind(sha1.as_slice())
        .execute(db)
        .await?;
    Ok(())
}

#[derive(Clone)]
pub struct BlobStore {
    pool: PgPool,
    root: PathBuf,
    space: Arc<Space>,
    workers: Arc<Semaphore>,
    _directory_lock: Arc<File>,
}

impl BlobStore {
    pub fn open(pool: PgPool, settings: &dm_config::Modpack) -> Result<Self> {
        fs::create_dir_all(&settings.data_dir)?;
        let root = settings.data_dir.canonicalize()?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(root.join(".lock"))?;
        lock.try_lock()
            .context("modpack directory already in use")?;
        for name in ["blobs", "staging", "trash", "quarantine"] {
            let path = root.join(name);
            fs::create_dir_all(&path)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                ensure!(
                    path.metadata()?.dev() == root.metadata()?.dev(),
                    "modpack directories must share a filesystem"
                );
            }
        }
        Ok(Self {
            pool,
            space: Space::new(root.clone(), settings.min_free_bytes()?),
            workers: Arc::new(Semaphore::new(2)),
            root,
            _directory_lock: Arc::new(lock),
        })
    }

    fn path(&self, sha1: Digest, trashed: bool) -> PathBuf {
        let hex = hex::encode(sha1);
        self.root
            .join(if trashed { "trash" } else { "blobs" })
            .join(&hex[..2])
            .join(&hex[2..4])
            .join(hex)
    }

    fn staging(&self, publication_id: Uuid) -> PathBuf {
        self.root.join("staging").join(publication_id.to_string())
    }

    fn quarantine(&self, path: &Path) -> Result<()> {
        let name = path
            .file_name()
            .context("missing blob name")?
            .to_string_lossy();
        let target = self
            .root
            .join("quarantine")
            .join(format!("{name}.{}", Uuid::now_v7()));
        move_file(path, &target)?;
        tracing::error!(path = %target.display(), "quarantined modpack blob");
        Ok(())
    }

    /// The caller checks the player's access to the manifest before opening a blob.
    /// ZIP uploads return a Zstd-wrapped STORE archive. Other files return installation bytes.
    pub async fn read(
        &self,
        sha1: Digest,
        output: impl Write + Send + 'static,
    ) -> Result<Option<i16>> {
        let worker = self.workers.clone().acquire_owned().await?;
        let mut tx = self.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock_shared(192675, hashtext(encode($1, 'hex')))")
            .bind(sha1.as_slice())
            .execute(&mut *tx)
            .await?;
        let blob = lookup(&mut tx, sha1).await?.context("missing blob")?;
        ensure!(blob.trashed_at.is_none(), "blob is in trash");
        let base = base(&mut tx, &blob).await?;
        let store = self.clone();
        let profile = blob.zip_profile;
        let path = self.path(sha1, false);
        let tx = tokio::task::spawn_blocking(move || {
            let _worker = worker;
            ensure!(
                !store.path(sha1, true).try_exists()?,
                "blob also present in trash"
            );
            if profile.is_some() {
                let mut encoder = zstd::stream::write::Encoder::new(output, 3)?;
                store.decode(&blob, base.as_ref(), &path, &mut encoder)?;
                encoder.finish()?;
            } else {
                let mut writer = HashWriter {
                    output,
                    hash: sha1::Sha1::default(),
                };
                store.decode(&blob, base.as_ref(), &path, &mut writer)?;
                use sha1::Digest as _;
                ensure!(
                    writer.hash.finalize().as_slice() == sha1,
                    "modpack installation hash mismatch"
                );
            }
            Ok::<_, anyhow::Error>(tx)
        })
        .await??;
        tx.commit().await?;
        Ok(profile)
    }
}

struct HashWriter<W> {
    output: W,
    hash: sha1::Sha1,
}

impl<W: Write> Write for HashWriter<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        use sha1::Digest as _;
        let written = self.output.write(data)?;
        self.hash.update(&data[..written]);
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.output.flush()
    }
}

fn sync_parent(_path: &Path) -> Result<()> {
    #[cfg(unix)]
    File::open(_path.parent().context("missing parent directory")?)?.sync_all()?;
    Ok(())
}

fn move_file(source: &Path, target: &Path) -> Result<()> {
    fs::create_dir_all(target.parent().context("missing target directory")?)?;
    #[cfg(target_os = "linux")]
    rustix::fs::renameat_with(
        rustix::fs::CWD,
        source,
        rustix::fs::CWD,
        target,
        rustix::fs::RenameFlags::NOREPLACE,
    )?;
    #[cfg(not(target_os = "linux"))]
    {
        ensure!(!target.try_exists()?, "blob destination already exists");
        fs::rename(source, target)?;
    }
    sync_parent(target)?;
    sync_parent(source)?;
    Ok(())
}

fn remove_file(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => sync_parent(path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}
