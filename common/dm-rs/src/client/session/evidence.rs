use crate::client::cache::{WorldPool, fs};
use anyhow::{Result, ensure};
use rdi_anvilrw::SaveSnapshot;
use sha1::{Digest, Sha1};
use std::{fs::OpenOptions, io::Read};

/// Include content, not just timestamps, to detect same-size edits during a prompt.
#[derive(PartialEq, Eq)]
pub(super) struct Evidence(Option<[u8; 20]>);

impl Evidence {
    pub(super) fn empty(&self) -> bool {
        self.0.is_none()
    }

    pub(super) fn read(pool: &WorldPool) -> Result<Self> {
        let root = pool.paths().hosting();
        if !fs::checked_dir(root)? {
            return Ok(Self(None));
        }
        let snapshot = SaveSnapshot::take(root)?;
        if snapshot.files().is_empty() && snapshot.directories().is_empty() {
            return Ok(Self(None));
        }
        let mut digest = Sha1::new();
        for dir in snapshot.directories() {
            digest.update(b"d");
            digest.update((dir.len() as u64).to_le_bytes());
            digest.update(dir.as_bytes());
        }
        let mut buffer = vec![0; 128 * 1024];
        for (name, state) in snapshot.files() {
            pool.active()?;
            if name == "world/session.lock" {
                continue;
            }
            digest.update(b"f");
            digest.update((name.len() as u64).to_le_bytes());
            digest.update(name.as_bytes());
            digest.update(state.size.to_le_bytes());
            let path = root.join(name);
            let mut file = fs::no_follow(OpenOptions::new().read(true)).open(&path)?;
            fs::check_file_handle(&file, &path)?;
            let mut size = 0u64;
            loop {
                pool.active()?;
                let count = file.read(&mut buffer)?;
                if count == 0 {
                    break;
                }
                size += count as u64;
                ensure!(size <= state.size, "local DM file grew during inspection");
                digest.update(&buffer[..count]);
            }
            ensure!(size == state.size, "local DM file shrank during inspection");
        }
        snapshot.verify()?;
        Ok(Self(Some(digest.finalize().into())))
    }
}
