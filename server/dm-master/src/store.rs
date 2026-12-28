use crate::snapshot_io::{atomic_write, sync_parent};
use anyhow::{Context, Result, bail};
use std::{
    fs,
    io::ErrorKind,
    path::{Path, PathBuf},
};
use uuid::Uuid;

#[derive(Clone)]
pub struct HostDiskStore {
    hosts: PathBuf,
    staging: PathBuf,
    pending_create: PathBuf,
}

impl HostDiskStore {
    pub fn open(root: impl AsRef<Path>) -> Result<Self> {
        let root = root.as_ref();
        let store = Self {
            hosts: root.join("hosts"),
            staging: root.join("staging"),
            pending_create: root.join("pending-create"),
        };
        for dir in [&store.hosts, &store.staging, &store.pending_create] {
            fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        }
        crate::snapshot_io::clean_temps(&store.pending_create)?;
        Ok(store)
    }

    pub fn staging_path(&self) -> &Path {
        &self.staging
    }

    pub fn hosts_path(&self) -> &Path {
        &self.hosts
    }

    pub fn begin_creation(&self, id: Uuid, creator: Uuid) -> Result<()> {
        atomic_write(
            &self.pending_create.join(id.to_string()),
            creator.to_string().as_bytes(),
        )?;
        fs::create_dir(self.host_root(id))?;
        sync_parent(&self.hosts)
    }

    pub fn pending_creations(&self) -> Result<Vec<(Uuid, Uuid)>> {
        let mut pending = Vec::new();
        for entry in fs::read_dir(&self.pending_create)? {
            let entry = entry?;
            let Ok(id) = Uuid::parse_str(&entry.file_name().to_string_lossy()) else {
                continue;
            };
            let creator = fs::read_to_string(entry.path())?.parse()?;
            pending.push((id, creator));
        }
        Ok(pending)
    }

    pub fn finish_creation(&self, id: Uuid, committed: bool) -> Result<()> {
        if !committed {
            self.remove_world(id)?;
        }
        remove_dir(&self.staging.join(format!("host-{id}")))?;
        match fs::remove_file(self.pending_create.join(id.to_string())) {
            Ok(()) => sync_parent(&self.pending_create),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    pub fn remove_world(&self, id: Uuid) -> Result<()> {
        remove_dir(&self.host_root(id))?;
        sync_parent(&self.hosts)
    }

    pub fn host_root(&self, id: Uuid) -> PathBuf {
        self.hosts.join(id.to_string())
    }
}

fn remove_dir(path: &Path) -> Result<()> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

pub fn validate_name(name: &str) -> Result<()> {
    if name.trim().is_empty() || name.contains(['\n', '\r', '\0']) || name.chars().count() > 256 {
        bail!("房间名称需为1到256个字符，且不能包含换行");
    }
    Ok(())
}
