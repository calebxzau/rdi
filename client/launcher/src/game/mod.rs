//! Game data and actions for a single negotiated connection. No MCP envelopes here.
mod recipe;
mod resource_index;

use crate::ipc::{
    Session,
    wire::{Codec, split_json_bin},
};
use anyhow::{Result, ensure};
pub(crate) use resource_index::Cache;
use serde_json::Value;
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) struct GameClient<'a> {
    link: &'a Session,
    cache: &'a Cache,
}

impl<'a> GameClient<'a> {
    pub fn new(link: &'a Session, cache: &'a Cache) -> Self {
        Self { link, cache }
    }

    fn cache(&self) -> &Cache {
        self.cache
    }

    /// Check again for every batch. A stale tool list must never authorize a call.
    async fn call(&self, method: &str, args: &Value) -> Result<(Codec, Vec<u8>)> {
        ensure!(
            supports(self.link, method),
            "当前游戏不支持操作{method}，请刷新游戏工具列表"
        );
        self.link
            .call(method, Codec::Json, serde_json::to_vec(args)?, TIMEOUT)
            .await
    }

    pub async fn request(&self, method: &str, args: &Value) -> Result<Value> {
        let (codec, body) = self.call(method, args).await?;
        ensure!(codec == Codec::Json, "游戏响应编码错误");
        Ok(serde_json::from_slice(&body)?)
    }

    pub async fn screenshot(&self) -> Result<Vec<u8>> {
        let (codec, mut body) = self
            .call("screenshot.capture", &serde_json::json!({}))
            .await?;
        ensure!(codec == Codec::JsonBin, "游戏截图格式无效");
        let (meta, data) = split_json_bin(&body)?;
        let info: Value = serde_json::from_str(meta)?;
        ensure!(
            info["mimeType"] == "image/png" && data.starts_with(b"\x89PNG\r\n\x1a\n"),
            "游戏截图不是PNG"
        );
        let offset = body.len() - data.len();
        body.drain(..offset);
        Ok(body)
    }

    pub async fn recipes(&self, query: &str, args: &Value) -> Result<String> {
        recipe::run(self, query, args).await
    }

    pub async fn resolve_resource(&self, args: &Value) -> Result<String> {
        resource_index::run(self, "res_id_resolve", args).await
    }
}

pub(crate) fn supports(link: &Session, method: &str) -> bool {
    let events = link.events();
    let status = events.borrow();
    status.ready
        && status.responsive
        && !status.closed
        && link.supports("game.v1")
        && (method != "screenshot.capture" || link.supports("screenshot.v1"))
        && status.operations.iter().any(|op| op == method)
}
