//! Forward JSON-RPC over the registered game's IPC connection. Only the outer MCP
//! response needs a Base64 image. No per-game HTTP listener is required.
use crate::ipc::{
    Session,
    wire::{Codec, split_json_bin},
};
use anyhow::{Context as _, Result, bail, ensure};
use base64::Engine;
use serde_json::{Value, json};
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(30);

pub(super) async fn dm_status(link: &Session) -> Result<Value> {
    let (codec, body) = link
        .call("dm.query", Codec::Json, b"{}".to_vec(), Duration::from_secs(2))
        .await?;
    ensure!(codec == Codec::Json, "房间状态格式无效");
    let status: Value = serde_json::from_slice(&body)?;
    ensure!(
        status["writer"] == "game" && status["layout"] == "1.21.1",
        "房间存档布局或写入方不符"
    );
    Ok(status)
}

#[derive(Clone, Default)]
pub struct Forwarder;

impl Forwarder {
    pub fn new() -> Self {
        Self
    }

    pub async fn request(&self, link: &Session, method: &str, params: Value) -> Result<Value> {
        if method == "tools/call" && params["name"] == "screenshot" {
            ensure!(link.supports("screenshot.v1"), "游戏不支持截图");
            let (codec, body) = link
                .call(
                    "screenshot.capture",
                    Codec::Json,
                    serde_json::to_vec(&params["arguments"])?,
                    TIMEOUT,
                )
                .await?;
            ensure!(codec == Codec::JsonBin, "游戏截图格式无效");
            let (meta, data) = split_json_bin(&body)?;
            let info: Value = serde_json::from_str(meta)?;
            ensure!(
                info["mimeType"] == "image/png" && data.starts_with(b"\x89PNG\r\n\x1a\n"),
                "游戏截图不是PNG"
            );
            let data = base64::engine::general_purpose::STANDARD.encode(data);
            return Ok(json!({"content":[{"type":"image","data":data,"mimeType":"image/png"}],"isError":false}));
        }
        let request = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        let (codec, body) = link
            .call("mcp.call", Codec::Json, serde_json::to_vec(&request)?, TIMEOUT)
            .await?;
        ensure!(codec == Codec::Json, "游戏的回应格式无效");
        let answer: Value = serde_json::from_slice(&body).context("游戏的回应无法读取")?;
        if let Some(error) = answer.get("error") {
            bail!("游戏返回错误：{}", error["message"].as_str().unwrap_or("未知错误"));
        }
        answer.get("result").cloned().context("游戏的回应缺少结果")
    }
}
