//! Instance-bound DM operations. Only local debug visitors may opt into cache downloads.
//! The caller has no choice of path. The game's existing transaction remains authoritative.
use crate::{
    content_store::no_symlink_under,
    digests::{Algorithm, hash},
    ipc::wire::Codec,
    tasks::Cancellation,
};
use anyhow::{Context, Result, ensure};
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
    base: Value,
    target: Value,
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
        let result = dm.inspect(id, request.operation_id, request.host_id, raw, move |cancel| {
            let _permit = slot.try_acquire_owned().context("正在核对本地存档")?;
            inspect(&root, &request, &cancel)
        }).await?;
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
    let dir = root.join("rdi/dm/hosting").join(req.host_id.to_string());
    let meta = dir.join("session-meta.json");
    let upload = dir.join("pending-upload/upload.dmup");
    for path in [&meta, &upload] {
        no_symlink_under(root, path)?;
        ensure!(path.symlink_metadata()?.is_file(), "存档交接文件无效");
    }
    let snapshot = || -> Result<Vec<u8>> {
        use std::io::Read;
        let mut bytes = vec![];
        std::fs::File::open(&meta)?.take(65_537).read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= 65_536, "房间记录过大");
        Ok(bytes)
    };
    let before = snapshot()?;
    let record: Value = serde_json::from_slice(&before)?;
    let pending = &record["pendingUpload"];
    ensure!(
        record["hostId"] == req.host_id.to_string()
            && record["accountId"] == req.account_id.to_string()
            && record["origin"] == req.origin
            && record["state"] == "FinalUploadTimedOut",
        "房间记录已变化"
    );
    let base = req.base["sequence"].as_u64().context("缺少存档基准")?;
    ensure!(
        base < u32::MAX as u64
            && req.target["sequence"] == base + 1
            && record["lastConfirmed"] == req.base
            && pending["target"] == req.target
            && pending["final"] == true,
        "存档基准或目标版本已变化"
    );
    ensure!(
        (1..=512 << 20).contains(&req.bytes) && upload.metadata()?.len() == req.bytes && pending["sha1"] == req.sha1,
        "待上传存档已变化"
    );
    ensure!(hash(&upload, Algorithm::Sha1, cancel)? == req.sha1, "待上传存档校验失败");
    ensure!(before == snapshot()?, "校验期间房间记录已变化");
    Ok(
        json!({"operationId":req.operation_id,"hostId":req.host_id,"target":req.target,
        "verified":true,"bytes":req.bytes,"writer":"game"}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_complete_matching_pending_upload_can_be_verified() {
        let root = crate::test_dir::TestDir::new("ipc-dm");
        let host = uuid::Uuid::now_v7();
        let account = uuid::Uuid::now_v7();
        let dir = root.join("rdi/dm/hosting").join(host.to_string());
        std::fs::create_dir_all(dir.join("pending-upload")).unwrap();
        let body = dir.join("pending-upload/upload.dmup");
        std::fs::write(&body, b"frozen").unwrap();
        let cancel = Cancellation::default();
        let mut req = Inspect {
            dm_session_id: None,
            operation_id: uuid::Uuid::now_v7(),
            host_id: host,
            account_id: account,
            origin: "local".into(),
            base: json!({"sequence":8}),
            target: json!({"sequence":9}),
            bytes: 6,
            sha1: hash(&body, Algorithm::Sha1, &cancel).unwrap(),
        };
        let meta = json!({"hostId":host,"accountId":account,"origin":"local","lastConfirmed":req.base,
            "state":"FinalUploadTimedOut","pendingUpload":{"final":true,"target":req.target,"sha1":req.sha1}});
        std::fs::write(dir.join("session-meta.json"), meta.to_string()).unwrap();
        assert_eq!(inspect(&root, &req, &cancel).unwrap()["verified"], true);
        req.base = json!({"sequence":7});
        assert!(inspect(&root, &req, &cancel).is_err());
        req.base = json!({"sequence":8});
        std::fs::write(&body, b"broken").unwrap();
        assert!(inspect(&root, &req, &cancel).is_err());
        assert_eq!(std::fs::read(&body).unwrap(), b"broken");
        #[cfg(unix)]
        {
            let other = root.join("other");
            std::fs::rename(&body, &other).unwrap();
            std::fs::write(&other, b"frozen").unwrap();
            std::os::unix::fs::symlink(&other, &body).unwrap();
            assert!(inspect(&root, &req, &cancel).is_err());
        }
    }
}
