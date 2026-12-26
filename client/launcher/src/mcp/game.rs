//! Launcher-owned game tools. The game supplies data and executes concrete operations.
pub(super) mod catalog;
mod format;

use super::protocol;
use crate::game::GameClient;
use crate::ipc::{Session, wire::Codec};
use anyhow::{Result, ensure};
use base64::Engine;
use serde_json::{Value, json};
use std::time::Duration;

pub(super) async fn dm_status(link: &Session) -> Result<Value> {
    let (codec, body) = link
        .call(
            "dm.query",
            Codec::Json,
            b"{}".to_vec(),
            Duration::from_secs(2),
        )
        .await?;
    ensure!(codec == Codec::Json, "房间状态格式无效");
    let status: Value = serde_json::from_slice(&body)?;
    ensure!(
        status["writer"] == "game" && status["layout"] == "1.21.1",
        "房间存档布局或写入方不符"
    );
    Ok(status)
}

pub(super) fn tools(link: &Session) -> Vec<&'static Value> {
    catalog::supported(link)
}

pub(super) async fn execute(client: GameClient<'_>, tool: &str, args: &Value) -> Result<Value> {
    let route = catalog::find(tool)?;
    route.validate(args)?;
    let text = match route.tool {
        "screenshot" => {
            let png = client.screenshot().await?;
            let scale = args["scale"].as_f64().unwrap_or(1.0);
            let data = tokio::task::spawn_blocking(move || encode_screenshot(png, scale)).await??;
            return Ok(
                json!({"content":[{"type":"image","data":data,"mimeType":"image/png"}],"isError":false}),
            );
        }
        "recipe" | "recipe_tree" => client.recipes(route.tool, args).await?,
        "res_id_resolve" => client.resolve_resource(args).await?,
        _ => {
            let data = client.request(route.method, args).await.map_err(|error| {
                let reason = error.to_string();
                if !route.read_only()
                    && (reason.contains("TIMEOUT") || reason.contains("connection closed"))
                {
                    error.context("Operation outcome unknown. Check game state before repeating it")
                } else {
                    error
                }
            })?;
            format::render(route.tool, &data)?
        }
    };
    Ok(protocol::text_result(text, false))
}

fn encode_screenshot(mut png: Vec<u8>, scale: f64) -> Result<String> {
    if scale < 1.0 {
        let mut reader =
            image::ImageReader::with_format(std::io::Cursor::new(&png), image::ImageFormat::Png);
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(16384);
        limits.max_image_height = Some(16384);
        limits.max_alloc = Some(128 * 1024 * 1024);
        reader.limits(limits);
        let frame = reader.decode()?;
        let dim = |v| ((v as f64 * scale).round() as u32).max(1);
        let small = frame.resize_exact(
            dim(frame.width()),
            dim(frame.height()),
            image::imageops::FilterType::Triangle,
        );
        png.clear();
        small.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)?;
    }
    Ok(base64::engine::general_purpose::STANDARD.encode(png))
}
