//! Same snapshot for local and platform analysis. The inspection cache owns only
//! verified platform downloads, never local files or upload drafts.
mod remote;
use super::{InspectError, MAX_JAR, Report};
use crate::catalog::search::Handle;
use remote::Release;
use serde_json::{Value, json};
use sha2::{Digest, Sha256, Sha512};
use std::{
    collections::{HashMap, VecDeque},
    fs::{self, File},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
};
use tokio::{
    sync::{Semaphore, watch},
    time::Instant,
};

type Result<T> = std::result::Result<T, InspectError>;
const DISK_BUDGET: u64 = 1 << 30;
const INDEX_BUDGET: usize = 128 << 20;
type Downloads = Mutex<HashMap<String, Weak<Flight>>>;
type Reports = Mutex<VecDeque<(String, Arc<Report>)>>;

pub(crate) struct InspectStore {
    pub slots: Arc<Semaphore>,
    downloads: Downloads,
    reports: Reports,
    pub directory: PathBuf,
    disk: Mutex<()>,
    #[cfg(test)]
    pub fetch: Option<Arc<dyn Fn() -> Result<Vec<u8>> + Send + Sync>>,
}

impl Default for InspectStore {
    fn default() -> Self {
        Self {
            slots: Arc::new(Semaphore::new(2)),
            downloads: Default::default(),
            reports: Default::default(),
            directory: crate::paths::data_dir().join("cache").join("mod-inspect"),
            disk: Mutex::new(()),
            #[cfg(test)]
            fetch: None,
        }
    }
}

pub(crate) struct VerifiedJar {
    pub data: Arc<Vec<u8>>,
    pub file: Value,
}

struct Snapshot {
    data: Arc<Vec<u8>>,
    sha1: String,
    sha256: String,
    sha512: Option<String>,
}

fn too_large() -> InspectError {
    InspectError::new(
        "limit_exceeded",
        "JAR exceeds the 256 MiB inspection limit.",
    )
}
fn mismatch() -> InspectError {
    InspectError::new(
        "digest_mismatch",
        "The file did not match the expected digest.",
    )
}
fn local_error() -> InspectError {
    InspectError::new(
        "local_unavailable",
        "Provide an accessible regular local JAR file.",
    )
}
fn cache_error() -> InspectError {
    InspectError::new(
        "cache_unavailable",
        "Cannot store a verified inspection copy.",
    )
}
pub(crate) fn internal() -> InspectError {
    InspectError::new("inspection_failed", "Inspection worker did not finish.")
}

pub(crate) fn local_path(path: &Path) -> bool {
    if !path.is_absolute()
        || !path
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("jar"))
    {
        return false;
    }
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        if !matches!(path.components().next(),Some(Component::Prefix(p)) if matches!(p.kind(),Prefix::Disk(_)))
            || path
                .components()
                .any(|c| matches!(c,Component::Normal(s) if s.to_string_lossy().contains(':')))
        {
            return false;
        }
    }
    true
}

fn read_snapshot(path: &Path) -> Result<Vec<u8>> {
    let meta = fs::symlink_metadata(path).map_err(|_| local_error())?;
    if !meta.is_file() {
        return Err(local_error());
    }
    if meta.len() > MAX_JAR as u64 {
        return Err(too_large());
    }
    let file = File::open(path).map_err(|_| local_error())?;
    if !file.metadata().is_ok_and(|m| m.is_file()) {
        return Err(local_error());
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_JAR as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| local_error())?;
    if bytes.len() > MAX_JAR {
        return Err(too_large());
    }
    if bytes.len() as u64 != meta.len() {
        return Err(local_error());
    }
    Ok(bytes)
}

impl Snapshot {
    fn verify(data: Vec<u8>, release: Option<&Release>) -> Result<Self> {
        if let Some(release) = release {
            release.check_size(data.len() as u64, true)?;
        }
        let sha1 = format!("{:x}", sha1::Sha1::digest(&data));
        let sha256 = format!("{:x}", Sha256::digest(&data));
        let sha512 = release
            .and_then(|r| r.sha512.as_ref())
            .map(|_| format!("{:x}", Sha512::digest(&data)));
        if let Some(release) = release {
            if release.sha1.as_ref().is_some_and(|s| s != &sha1) || release.sha512 != sha512 {
                return Err(mismatch());
            }
        }
        Ok(Self {
            data: Arc::new(data),
            sha1,
            sha256,
            sha512,
        })
    }
}

// Weak registry + one abort handle per in-flight request. Dropping one waiting
// MCP call leaves the download alive until its last consumer goes away.
struct Flight {
    task: tokio::task::AbortHandle,
    rx: watch::Receiver<Option<Result<Arc<Snapshot>>>>,
}
impl Drop for Flight {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl InspectStore {
    pub fn report(&self, key: &str) -> Option<Arc<Report>> {
        let mut reports = self.reports.lock().unwrap();
        let pos = reports.iter().position(|(k, _)| k == key)?;
        let hit = reports.remove(pos)?;
        let report = hit.1.clone();
        reports.push_back(hit);
        Some(report)
    }
    pub fn remember(&self, key: String, value: Arc<Report>) {
        if !value.coverage.complete || value.weight > INDEX_BUDGET / 2 {
            return;
        }
        let mut reports = self.reports.lock().unwrap();
        reports.retain(|(k, _)| k != &key);
        reports.push_back((key, value));
        let mut used: usize = reports.iter().map(|(_, r)| r.weight).sum();
        while used > INDEX_BUDGET || reports.len() > 64 {
            used -= reports.pop_front().unwrap().1.weight;
        }
    }
    pub async fn open(
        self: &Arc<Self>,
        handle: &Handle,
        args: &Value,
        end: Instant,
    ) -> Result<VerifiedJar> {
        let pin = args["sha1"].as_str();
        let (snapshot, filename, source) = if let Some(path) = args["jar_path"].as_str() {
            let path = PathBuf::from(path);
            let name = path
                .file_name()
                .ok_or_else(local_error)?
                .to_string_lossy()
                .into_owned();
            let local =
                tokio::task::spawn_blocking(move || Snapshot::verify(read_snapshot(&path)?, None))
                    .await
                    .map_err(|_| internal())??;
            (Arc::new(local), name, "local")
        } else {
            let release = remote::resolve(handle, args, end).await?;
            if let (Some(pin), Some(expected)) = (pin, &release.sha1) {
                if !pin.eq_ignore_ascii_case(expected) {
                    return Err(mismatch());
                }
            }
            let name = release.filename.clone();
            (self.shared(release).await?, name, "platform")
        };
        if pin.is_some_and(|s| !s.eq_ignore_ascii_case(&snapshot.sha1)) {
            return Err(mismatch());
        }
        let mut hashes = json!({"sha1":snapshot.sha1,"sha256":snapshot.sha256});
        if let Some(value) = &snapshot.sha512 {
            hashes["sha512"] = json!(value);
        }
        let file = json!({"source":source,"filename":filename,"size":snapshot.data.len(),"digests":hashes,
            "platform":args["platform"],"project_id":args["project_id"],"file_id":args["file_id"]});
        Ok(VerifiedJar {
            data: snapshot.data.clone(),
            file,
        })
    }
    async fn shared(self: &Arc<Self>, release: Release) -> Result<Arc<Snapshot>> {
        let key = format!(
            "{:?}/{:?}/{:?}/{:?}/{:?}",
            release.platform, release.sha1, release.sha512, release.size, release.url
        );
        let flight = {
            let mut active = self.downloads.lock().unwrap();
            active.retain(|_, v| v.strong_count() > 0);
            if let Some(flight) = active.get(&key).and_then(Weak::upgrade) {
                flight
            } else {
                let (tx, rx) = watch::channel(None);
                let store = self.clone();
                let job = tokio::spawn(async move {
                    let result = store.acquire(release).await;
                    let _ = tx.send(Some(result.map(Arc::new)));
                });
                let flight = Arc::new(Flight {
                    task: job.abort_handle(),
                    rx,
                });
                active.insert(key, Arc::downgrade(&flight));
                flight
            }
        };
        let mut rx = flight.rx.clone();
        let result = rx
            .wait_for(Option::is_some)
            .await
            .map_err(|_| internal())?
            .clone();
        result.ok_or_else(internal)?
    }
    async fn acquire(self: &Arc<Self>, release: Release) -> Result<Snapshot> {
        let hash = release
            .sha1
            .as_ref()
            .or(release.sha512.as_ref())
            .ok_or_else(mismatch)?;
        let path = self.directory.join(format!("{hash}.jar"));
        let saved = path.clone();
        let expected = release.clone();
        if let Some(found) = tokio::task::spawn_blocking(move || {
            let bytes = read_snapshot(&saved).ok()?;
            let found = Snapshot::verify(bytes, Some(&expected)).ok()?;
            // Touch only our digest-keyed cache entry, never a player's local input.
            if let Ok(file) = File::options().write(true).open(&saved) {
                let _ = file.set_modified(std::time::SystemTime::now());
            }
            Some(found)
        })
        .await
        .map_err(|_| internal())?
        {
            return Ok(found);
        }

        let url = release.public_url()?;
        #[cfg(test)]
        let data = if let Some(fetch) = &self.fetch {
            fetch()?
        } else {
            release.download(url).await?
        };
        #[cfg(not(test))]
        let data = release.download(url).await?;
        let store = self.clone();
        tokio::task::spawn_blocking(move || {
            let snapshot = Snapshot::verify(data, Some(&release))?;
            let _guard = store.disk.lock().unwrap();
            store
                .publish(&path, &snapshot.data)
                .map_err(|_| cache_error())?;
            Ok(snapshot)
        })
        .await
        .map_err(|_| internal())?
    }

    fn publish(&self, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
        fs::create_dir_all(&self.directory)?;
        let mut files = vec![];
        let mut used = bytes.len() as u64;
        for item in fs::read_dir(&self.directory)? {
            let entry = item?;
            let path = entry.path();
            let hash = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default();
            if path.extension().is_none_or(|s| s != "jar")
                || !matches!(hash.len(), 40 | 128)
                || !hash.bytes().all(|b| b.is_ascii_hexdigit())
                || !entry.file_type()?.is_file()
            {
                continue;
            }
            let m = entry.metadata()?;
            used = used.saturating_add(m.len());
            files.push((m.modified()?, path, m.len()));
        }
        files.sort_by_key(|r| r.0);
        for (_, old, len) in files {
            if used <= DISK_BUDGET {
                break;
            }
            fs::remove_file(old)?;
            used -= len;
        }
        let temp = self
            .directory
            .join(format!("{}.part", uuid::Uuid::now_v7()));
        let mut file = File::create_new(&temp)?;
        let result = (|| {
            file.write_all(bytes)?;
            file.sync_all()?;
            drop(file);
            fs::rename(&temp, path)
        })();
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result
    }
}
