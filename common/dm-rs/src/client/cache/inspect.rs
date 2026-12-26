//! Read a game's frozen final checkpoint without opening a cache writer.
//! The game owns both locks and makes the recovery decision.
use super::{CachePaths, SessionState, fs, objects::FileObjects};
use crate::wire::{Envelope, MAX_UPLOAD, StreamType, Version};
use anyhow::{Context, Result, ensure};
use std::io::BufReader;

impl CachePaths {
    /// Check the exact local transaction described by dm.inspect. This verifies
    /// the upload against its base, not its acceptance by the server.
    pub fn inspect_pending(
        &self,
        base: Version,
        target: Version,
        bytes: u64,
        sha1: &str,
        check: impl Fn() -> Result<()>,
    ) -> Result<()> {
        check()?;
        ensure!((1..=MAX_UPLOAD).contains(&bytes), "invalid DMUP length");
        let game = self
            .dm
            .parent()
            .and_then(|p| p.parent())
            .context("missing game path")?;
        let directory = self.hosting.join("pending-upload");
        ensure!(
            fs::checked_chain(game, &directory, false)?
                && fs::checked_chain(game, &self.cache.join("manifests"), false)?,
            "missing DM recovery data"
        );
        let before = self.read_session_meta()?.context("missing DM session")?;
        let pending = before
            .pending_upload
            .as_ref()
            .context("missing DM upload")?;
        ensure!(
            before.state == SessionState::FinalUploadTimedOut
                && before.last_confirmed == base
                && pending.final_upload
                && pending.target == target
                && hex::encode(pending.sha1) == sha1,
            "DM recovery record changed"
        );
        ensure!(self.read_pointer()? == Some(base), "DM cache moved");
        let manifest = self
            .read_manifest(&self.manifest(base))?
            .context("missing DM base")?;
        let get = FileObjects::reader(&self.cache)?;
        let file = fs::open_file(&directory.join("upload.dmup"))?;
        ensure!(file.metadata()?.len() == bytes, "DMUP length changed");
        Envelope::decode_frames_checked(
            BufReader::new(file),
            StreamType::Upload(pending.sha1),
            Some(&manifest),
            |key| {
                check()?;
                get(key)
            },
            |header| {
                check()?;
                let Envelope::Upload(info, delta) = header else {
                    anyhow::bail!("expected DMUP")
                };
                ensure!(
                    info.player == self.account
                        && delta.host == self.host
                        && delta.base == base
                        && delta.target == target,
                    "DMUP identity or version mismatch"
                );
                Ok(())
            },
            |_, _, _| check(),
        )?;
        check()?;
        ensure!(
            self.read_pointer()? == Some(base)
                && self.read_session_meta()?.as_ref() == Some(&before),
            "DM transaction changed during inspection"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        client::cache::{PendingUpload, SessionMeta, WorldPool},
        wire::{Delta, Key, Kind, Manifest, Object},
    };
    use sha1::{Digest, Sha1};
    use std::{collections::BTreeMap, fs};
    use uuid::Uuid;

    #[test]
    fn inspect_kotlin_dmup_never_repairs_or_replaces_the_games_files() -> Result<()> {
        let vectors = include_str!("../../../../dm-v3-vectors/kotlin.txt")
            .lines()
            .map(|line| line.split_once('=').unwrap())
            .collect::<BTreeMap<_, _>>();
        let base = Manifest::decode(&hex::decode(vectors["base"])?)?;
        let delta = Delta::decode(&hex::decode(vectors["delta"])?)?;
        let raw = hex::decode(vectors["upload"])?;
        let game = tempfile::tempdir()?;
        let account = Uuid::parse_str("01900000-0000-7000-8000-000000000003")?;
        let paths = CachePaths::new(
            game.path(),
            "https://rdi.calebxzhou.cn:15566/",
            account,
            base.host,
        )?;
        let pool = WorldPool::open(paths.clone(), || false)?;
        for (key, _) in base.records.entries(None) {
            let bytes = match key.1.size {
                0 => vec![],
                512 => {
                    let mut data: Vec<_> =
                        (0..512u32).map(|i| (i * i / 13 + i * 3) as u8).collect();
                    data[200] = 1;
                    data
                }
                _ if key.1 == Object::of(&[3, 0, 254])? => vec![3, 0, 254],
                _ => vec![4, 0, 254],
            };
            pool.put(key, &bytes, None)?;
        }
        pool.publish(&base)?;
        let mut meta = SessionMeta {
            state: SessionState::FinalUploadTimedOut,
            opened_base: delta.base,
            last_confirmed: delta.base,
            pending_upload: Some(PendingUpload {
                target: delta.target,
                final_upload: true,
                sha1: Sha1::digest(&raw).into(),
            }),
        };
        pool.save_session_meta(&meta)?;
        let record = paths.hosting().join("session-meta.json");
        let legacy = fs::read_to_string(&record)?.replace("https://rdi.", "https://bkrdi.");
        fs::write(&record, &legacy)?;
        let directory = paths.hosting().join("pending-upload");
        fs::create_dir(&directory)?;
        let file = directory.join("upload.dmup");
        fs::write(&file, &raw)?;
        let verify = |sha: &str| {
            paths.inspect_pending(delta.base, delta.target, raw.len() as u64, sha, || Ok(()))
        };
        verify(vectors["uploadSha1"])?;
        let link = directory.join("extra.dmup");
        fs::hard_link(&file, &link)?;
        assert!(verify(vectors["uploadSha1"]).is_err());
        fs::remove_file(link)?;
        let object = Key(Kind::Raw, Object::of(&[3, 0, 254])?);
        let path = paths.root().join(format!(
            "objects/{:x}/{}_{:016x}_3.obj",
            object.1.hash >> 60,
            Kind::Raw as u8,
            object.1.hash
        ));
        let pointer = fs::read(pool.pointer())?;
        fs::write(&path, [0; 3])?;
        assert!(verify(vectors["uploadSha1"]).is_err());
        assert_eq!(fs::read(path)?, [0; 3]);
        assert_eq!(fs::read(pool.pointer())?, pointer);
        assert!(!pool.repair().exists());
        assert_eq!(fs::read_to_string(record)?, legacy);
        assert_eq!(fs::read(&file)?, raw);
        // A matching SHA-1 over an unrelated file cannot pass as a checkpoint.
        let fake = vec![0; raw.len()];
        let digest: [u8; 20] = Sha1::digest(&fake).into();
        meta.pending_upload.as_mut().unwrap().sha1 = digest;
        pool.save_session_meta(&meta)?;
        fs::write(&file, &fake)?;
        assert!(verify(&hex::encode(digest)).is_err());
        assert_eq!(fs::read(&file)?, fake);
        Ok(())
    }
}
