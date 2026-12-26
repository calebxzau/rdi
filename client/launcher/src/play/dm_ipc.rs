//! Instance-bound DM operations. The game never supplies a local path.
use crate::{ipc::wire::Codec, tasks::Cancellation};
use anyhow::{Context, Result, ensure};
use rdi_dm::{client::cache::CachePaths, wire::Version};
use serde::Deserialize;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::Semaphore;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Inspect {
    dm_session_id: Option<uuid::Uuid>,
    operation_id: uuid::Uuid,
    host_id: uuid::Uuid,
    account_id: uuid::Uuid,
    origin: String,
    base: Version,
    target: Version,
    bytes: u64,
    sha1: String,
}

struct StopOnDrop(Cancellation);
impl Drop for StopOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

pub(super) async fn handle(
    dm: Arc<crate::dm::session::Session>,
    root: PathBuf,
    slot: Arc<Semaphore>,
    method: String,
    codec: Codec,
    body: Vec<u8>,
) -> Result<(Codec, Vec<u8>)> {
    ensure!(
        codec == Codec::Json && body.len() <= 8192,
        "非法房间查询请求"
    );
    if dm.managed()
        && !matches!(
            method.as_str(),
            "dm.ticket" | "dm.attach" | "dm.detach" | "dm.operation" | "dm.cancel" | "dm.tunnel.status"
        )
    {
        ensure!(method != "dm.inspect", "启动器托管时不能核验游戏端上传");
        let result = dm.submit(root, method, &body)?;
        return Ok((Codec::Json, serde_json::to_vec(&result)?));
    }
    if method == "dm.prefetch" {
        return Ok((Codec::Json, serde_json::to_vec(&dm.prefetch(root, &body)?)?));
    }
    if method != "dm.inspect" {
        let result = dm.control(&method, &body).await?;
        return Ok((Codec::Json, serde_json::to_vec(&result)?));
    }
    let request: Inspect = serde_json::from_slice(&body)?;
    dm.verify_identity(request.account_id, &request.origin)?;
    if let Some(id) = request.dm_session_id {
        let raw = serde_json::from_slice(&body)?;
        let result = dm
            .inspect(
                id,
                request.operation_id,
                request.host_id,
                raw,
                move |cancel| {
                    let _permit = slot.try_acquire_owned().context("正在核对本地存档")?;
                    inspect(&root, &request, &cancel)
                },
            )
            .await?;
        return Ok((Codec::Json, serde_json::to_vec(&result)?));
    }
    let permit = slot.try_acquire_owned().context("正在核对本地存档")?;
    let stop = StopOnDrop(Cancellation::default());
    let cancel = stop.0.clone();
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        inspect(&root, &request, &cancel)
    })
    .await??;
    Ok((Codec::Json, serde_json::to_vec(&result)?))
}

fn inspect(root: &Path, req: &Inspect, cancel: &Cancellation) -> Result<Value> {
    CachePaths::new(root, &req.origin, req.account_id, req.host_id)?
        .inspect_pending(req.base, req.target, req.bytes, &req.sha1, || {
            cancel.check()
        })
        .context("待上传的房间存档未通过校验")?;
    Ok(
        json!({"operationId":req.operation_id,"hostId":req.host_id,"target":req.target,
        "verified":true,"bytes":req.bytes,"writer":"game"}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use rdi_dm::client::cache::WorldPool;
    use rdi_dm::wire::{Delta, Envelope, File, Key, Kind, Manifest, Object, Records, Upload};
    use uuid::Uuid;

    #[test]
    fn only_a_complete_matching_pending_upload_can_be_verified() -> Result<()> {
        let root = crate::test_dir::TestDir::new("ipc-dm");
        let host = Uuid::now_v7();
        let account = Uuid::now_v7();
        let origin = "http://127.0.0.1:15566/";
        let paths = CachePaths::new(&root, origin, account, host)?;
        let pool = WorldPool::open(paths.clone(), || false)?;
        let object = Object::of(b"frozen")?;
        let mut records = Records::default();
        records.files.insert("data/one".into(), File::Raw(object));
        let base = Manifest {
            host,
            sequence: 8,
            cycle: Uuid::now_v7(),
            records,
        };
        pool.put(Key(Kind::Raw, object), b"frozen", None)?;
        pool.publish(&base)?;
        let mut target = base.clone();
        target.sequence += 1;
        target.cycle = Uuid::now_v7();
        target
            .records
            .files
            .insert("data/two".into(), File::Raw(object));
        let mut records = Records::default();
        records.files.insert("data/two".into(), File::Raw(object));
        let mut bytes = vec![];
        Envelope::Upload(
            Upload {
                session: Uuid::now_v7(),
                player: account,
                captured_at: 1700000000000,
                mods: vec![],
            },
            Delta {
                host,
                base: base.version()?,
                target: target.version()?,
                records,
            },
        )
        .encode(&mut bytes, Some(&base), |_| Ok(b"frozen".to_vec()))?;
        let dir = paths.hosting();
        std::fs::create_dir_all(dir.join("pending-upload"))?;
        let body = dir.join("pending-upload/upload.dmup");
        std::fs::write(&body, &bytes)?;
        let cancel = Cancellation::default();
        let mut req = Inspect {
            dm_session_id: None,
            operation_id: Uuid::now_v7(),
            host_id: host,
            account_id: account,
            origin: origin.into(),
            base: base.version()?,
            target: target.version()?,
            bytes: bytes.len() as u64,
            sha1: crate::digests::hash(&body, crate::digests::Algorithm::Sha1, &cancel)?,
        };
        let meta = json!({"hostId":host,"accountId":account,"origin":origin,
            "openedBase":req.base,"lastConfirmed":req.base,"state":"FinalUploadTimedOut",
            "pendingUpload":{"final":true,"target":req.target,"sha1":req.sha1}})
        .to_string();
        let record = dir.join("session-meta.json");
        std::fs::write(&record, &meta)?;
        let tmp = paths.root().join("objects/.tmp/object-live.tmp");
        std::fs::write(&tmp, "owned by game")?;
        assert_eq!(inspect(&root, &req, &cancel)?["verified"], true);
        req.base.cycle = Uuid::now_v7();
        assert!(inspect(&root, &req, &cancel).is_err());
        req.base = base.version()?;
        bytes[0] ^= 1;
        std::fs::write(&body, &bytes)?;
        assert!(inspect(&root, &req, &cancel).is_err());
        assert_eq!(std::fs::read(&body)?, bytes);
        assert_eq!(std::fs::read_to_string(record)?, meta);
        assert_eq!(std::fs::read_to_string(tmp)?, "owned by game");
        assert_eq!(pool.current(true)?, Some(base));
        Ok(())
    }
}
