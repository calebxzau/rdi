use crate::snapshot_io::{atomic_write, publish_file, rename_replace, sync_parent};
use anyhow::{Context, Result, bail};
use std::{
    fs,
    io::{self, ErrorKind},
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
        Ok(store)
    }

    pub fn staging_path(&self) -> &Path {
        &self.staging
    }

    pub fn hosts_path(&self) -> &Path {
        &self.hosts
    }

    pub fn publish_world_init(&self, id: Uuid, creator: Uuid, upload: &Path) -> Result<()> {
        validate_zip(upload)?;
        atomic_write(
            &self.pending_create.join(id.to_string()),
            creator.to_string().as_bytes(),
        )?;
        let stage = self.staging.join(format!("host-{id}"));
        fs::create_dir(&stage)?;
        publish_file(upload, &stage.join("world-init.zip"))?;
        rename_replace(&stage, &self.host_root(id), false)?;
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

    pub fn world_init(&self, id: Uuid) -> PathBuf {
        self.host_root(id).join("world-init.zip")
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

pub fn validate_zip(path: &Path) -> Result<()> {
    let file = fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    let mut archive = zip::ZipArchive::new(file).context("invalid ZIP archive")?;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).context("invalid ZIP entry")?;
        validate_entry_path(entry.name())?;
        io::copy(&mut entry, &mut io::sink()).context("invalid ZIP entry data")?;
    }
    Ok(())
}

pub fn validate_entry_path(name: &str) -> Result<()> {
    if name.is_empty() || name.contains('\0') || name.contains('\\') {
        bail!("invalid ZIP entry path")
    }
    let path = Path::new(name);
    if path.is_absolute()
        || path.components().any(|component| {
            matches!(
                component,
                std::path::Component::ParentDir | std::path::Component::Prefix(_)
            )
        })
    {
        bail!("invalid ZIP entry path: {name}")
    }
    Ok(())
}

pub fn validate_name(name: &str) -> Result<()> {
    if name.trim().is_empty() || name.contains(['\n', '\r', '\0']) || name.chars().count() > 256 {
        bail!("房间名称需为1到256个字符，且不能包含换行");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_traversal_and_backslash_paths() {
        assert!(validate_entry_path("../outside").is_err());
        assert!(validate_entry_path("folder\\outside").is_err());
        assert!(validate_entry_path("world/level.dat").is_ok());
    }
}
