use super::Client;
use anyhow::{Context, Result, ensure};
use rdi_dm::client::sync_chunks::{Key, Outcome, Response, Snapshot};
use reqwest::Method;
use serde_json::{Value, json};
use uuid::Uuid;

impl Client {
    // The creator may be offline or playing as a guest. Use their API ticket,
    // independently of the session running the game.
    async fn owner_chunks(&self, id: Uuid, method: Method, body: Option<Value>) -> Result<Response> {
        let path = format!("/hosts/{id}/owner/sync-chunks");
        // Failure envelopes carry a reason instead of a snapshot.
        let data = self.dm_request::<Value>(method, &path, body).await?.context("缺少同步区块数据")?;
        serde_json::from_value(data).context("同步区块数据无效")
    }

    pub(crate) async fn dm_owner_chunks(&self, id: Uuid) -> Result<Snapshot> {
        self.owner_chunks(id, Method::GET, None).await?.snapshot()
    }

    pub(crate) async fn dm_remove_chunk(&self, id: Uuid, revision: i64, key: &Key) -> Result<(Outcome, i64)> {
        key.validate()?;
        ensure!((0..i64::MAX).contains(&revision), "同步区块版本号无效");
        let body = json!({"expectedRevision": revision, "chunk": key});
        let reply = self.owner_chunks(id, Method::DELETE, Some(body)).await?;
        let outcome = reply.outcome.context("缺少移除同步标记的结果")?;
        let snapshot = reply.snapshot()?;
        ensure!(
            matches!(outcome, Outcome::Removed | Outcome::AlreadyAbsent)
                && snapshot.revision == revision + 1
                && !snapshot.chunks.contains_key(key),
            "无法确认移除结果，请重新读取同步区块列表"
        );
        Ok((outcome, snapshot.revision))
    }
}
