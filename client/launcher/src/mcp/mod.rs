//! The launcher MCP (`LAUNCHER-MCP-PLAN.md`): a local MCP server a player's agent uses to operate
//! the launcher and, through it, the games it started. No Slint types here; `crate::mcp_ui` holds
//! the title bar icon and the copy step.
pub mod agent;
pub mod bridge;
pub mod game;
pub mod protocol;
pub mod render;
pub mod server;
pub mod tools;
pub(crate) mod dispatch;
mod help;
mod host_creation;
mod host_members;
mod hosts;
mod modpack_archive;
mod modpack_play;
mod modpack_query;
mod catalog_cursor;
mod mod_ops;
mod draft_mods;
mod mod_catalog;
mod mod_dependency;
mod mod_get;
mod inspect;
mod pixel;
#[cfg(test)]
mod pixel_tests;
#[cfg(test)]
mod inspect_tests;
#[cfg(test)]
mod mod_dependency_tests;
#[cfg(test)]
mod mod_get_tests;
#[cfg(test)]
mod mod_search_tests;
mod preflight;
mod versions;
#[cfg(test)]
mod versions_tests;
#[cfg(test)]
pub(crate) mod tests;
#[cfg(test)]
mod render_tests;

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};

/// The saved address, so the agent is configured once.
pub const SETTINGS_FILE: &str = "launcher_mcp.json";

#[derive(Clone, Debug, PartialEq)]
pub enum State {
    Stopped,
    Running { port: u16 },
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Saved {
    port: u16,
    /// Whether the launcher turns the assistant on when it starts; off once the player turned it
    /// off (owner, 2026-12-02: on by default).
    #[serde(default = "on")]
    enabled: bool,
    /// An agent has connected to this port, even if it is now idle.
    #[serde(default)]
    configured: bool,
}

fn on() -> bool {
    true
}

/// What a successful start tells the player.
#[derive(Debug, PartialEq)]
pub struct Started {
    pub port: u16,
    /// The saved port was busy, so the prompt differs from the one copied before.
    pub port_changed: bool,
}

/// Starts and stops the server; lives on the UI thread.
pub struct Controller {
    settings: PathBuf,
    runtime: tokio::runtime::Handle,
    context: tools::Context,
    state: State,
    running: Option<server::Running>,
    configured: bool,
}

impl Controller {
    pub fn new(settings: PathBuf, runtime: tokio::runtime::Handle, context: tools::Context) -> Self {
        Self { settings, runtime, context, state: State::Stopped, running: None, configured: false }
    }

    pub fn state(&self) -> &State {
        &self.state
    }

    /// The text to copy while running.
    pub fn prompt(&self) -> Option<String> {
        match self.state {
            State::Running { port } => Some(prompt(port)),
            _ => None,
        }
    }

    /// Starts the server on the saved port, or on a new one when that port is busy.
    pub fn start(&mut self) -> Result<Started> {
        if let State::Running { port } = self.state {
            return Ok(Started { port, port_changed: false });
        }
        match self.try_start() {
            Ok(started) => {
                self.state = State::Running { port: started.port };
                tracing::info!(port = started.port, changed = started.port_changed, "AI助手已开启");
                Ok(started)
            }
            Err(error) => {
                tracing::error!(error = %format!("{error:#}"), "AI助手开启失败");
                self.state = State::Failed(format!("{error:#}"));
                Err(error)
            }
        }
    }

    /// Whether the launcher start turns the assistant on.
    pub fn starts_by_itself(&self) -> bool {
        load(&self.settings).is_none_or(|saved| saved.enabled)
    }

    /// The player turned the assistant off: it stays off at the next launcher start, until the
    /// player starts it again. The address is kept.
    pub fn turn_off(&mut self) -> Result<()> {
        self.stop();
        match load(&self.settings) {
            Some(saved) if saved.enabled => save(&self.settings, &Saved { enabled: false, ..saved }),
            _ => Ok(()),
        }
    }

    fn try_start(&mut self) -> Result<Started> {
        let saved = load(&self.settings);
        let listener = saved
            .as_ref()
            .filter(|s| s.port != 0)
            .and_then(|s| match std::net::TcpListener::bind(("127.0.0.1", s.port)) {
                Ok(listener) => Some(listener),
                Err(error) => {
                    tracing::warn!(port = s.port, %error, "AI助手原来的端口不可用，改用新端口");
                    None
                }
            });
        let port_changed = saved.is_some() && listener.is_none();
        let listener = match listener {
            Some(listener) => listener,
            None => std::net::TcpListener::bind(("127.0.0.1", 0)).context("AI助手无法开始监听")?,
        };
        let port = listener.local_addr().context("AI助手无法开始监听")?.port();
        // Rewrite legacy settings without the old bearer token.
        self.configured = saved.is_some_and(|s| s.port == port && s.configured);
        save(&self.settings, &Saved { port, enabled: true, configured: self.configured })?;
        listener.set_nonblocking(true).context("AI助手无法开始监听")?;
        let _guard = self.runtime.enter();
        let listener = tokio::net::TcpListener::from_std(listener).context("AI助手无法开始监听")?;
        let context = self.context.clone();
        let handler: server::Handler = std::sync::Arc::new(move |headers, body| {
            let context = context.clone();
            Box::pin(async move { handle(&context, &headers, &body).await })
        });
        self.running = Some(server::spawn(listener, port, handler));
        Ok(Started { port, port_changed })
    }

    pub fn configured(&self) -> bool {
        self.configured
    }

    /// Save once per address. An idle agent still has the same connection settings.
    pub fn remember_connection(&mut self) -> Result<()> {
        let State::Running { port } = self.state else { return Ok(()) };
        if !self.configured && self.agent().is_some() {
            self.configured = true;
            save(&self.settings, &Saved { port, enabled: true, configured: true })?;
        }
        Ok(())
    }

    /// The agent using the assistant, while it runs.
    pub fn agent(&self) -> Option<agent::Agent> {
        match self.state {
            State::Running { .. } => self.context.agent.current(),
            _ => None,
        }
    }

    pub fn stop(&mut self) {
        if let Some(running) = self.running.take() {
            running.stop();
        }
        self.context.agent.clear();
        self.state = State::Stopped;
    }
}

/// One request chooses its own binding. Never retry a failed operation on the other one.
pub async fn handle(context: &tools::Context, headers: &hyper::HeaderMap, body: &[u8]) -> protocol::Reply {
    use protocol::{Edition::*, RpcError};
    let body: Value = match serde_json::from_slice(body) {
        Ok(value) => value,
        Err(_) => return RpcError::new(protocol::PARSE_ERROR, "parse error").reply(&Value::Null),
    };
    let request = match protocol::Request::parse(&body, headers) {
        Ok(request) => request,
        Err(error) => return error.reply(&body["id"]),
    };
    let agent = headers.get(hyper::header::USER_AGENT).and_then(|v| v.to_str().ok());
    let params = request.params;
    let Some(id) = request.id else {
        // Notifications must never start work, even if the method names a tool.
        return if request.edition == Legacy && request.method.starts_with("notifications/") {
            (hyper::StatusCode::ACCEPTED, None)
        } else {
            (hyper::StatusCode::BAD_REQUEST, None)
        };
    };
    match (request.edition, request.method) {
        (Modern, _) => context.agent.identify(&params["_meta"][protocol::CLIENT], agent, Modern),
        (Legacy, "initialize") => context.agent.identify(&params["clientInfo"], agent, Legacy),
        (Legacy, _) => context.agent.request(agent),
    }
    let result = match (request.edition, request.method) {
        (Legacy, "initialize") | (Modern, "server/discover") => Ok(request.discovery(&context.launcher_version)),
        (Legacy, "ping") => Ok(serde_json::json!({})),
        (_, "tools/list") => Ok(tools::list(context)),
        (_, "tools/call") => match params["name"].as_str() {
            Some(name) => {
                let empty = serde_json::json!({});
                tools::call(context, name, params.get("arguments").unwrap_or(&empty)).await
            }
            None => Err(RpcError::invalid_params("missing parameter name")),
        },
        (_, method) => Err(RpcError::new(protocol::METHOD_NOT_FOUND, format!("method not found: {method}"))),
    };
    match result {
        Ok(result) => request.finish(id, result, &context.launcher_version),
        Err(error) => error.reply(id),
    }
}

/// Setup instructions copied from both the AI menu and the upload guide.
pub fn prompt(port: u16) -> String {
    format!(
        "请帮我把RDI启动器接入当前AI软件。如果你能修改当前软件的设置，请直接添加并启用以下自定义连接器（MCP）。已有相同配置时请复用，不要重复添加。

名称：rdi
类型：Streamable HTTP
支持的协议版本：2026-07-28、2025-11-25
地址：http://127.0.0.1:{port}/mcp
无需认证

如果已有的rdi指向其他地址，请先向我确认再更改。如果你无法直接配置，请一步步指导我手动添加。若当前软件不支持连接本机的自定义连接器（MCP），请直接告诉我。

配置后请刷新工具清单，调用launcher_status_get确认连接。只有调用成功后才告诉我已连接。如需重启AI软件，请提醒我重启后再验证。"
    )
}

/// The last line of the English upload request.
pub const MANDARIN: &str = "Always talk to me in Mandarin Chinese (简体中文).";

pub fn settings_path() -> PathBuf {
    crate::paths::data_dir().join(SETTINGS_FILE)
}

fn load(path: &Path) -> Option<Saved> {
    match std::fs::read_to_string(path) {
        Ok(text) => match serde_json::from_str(&text) {
            Ok(saved) => Some(saved),
            Err(error) => {
                tracing::warn!(%error, "AI助手设置无法读取，重新生成");
                None
            }
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            tracing::warn!(%error, "AI助手设置无法读取，重新生成");
            None
        }
    }
}

fn save(path: &Path, saved: &Saved) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).context("保存AI助手设置失败")?;
    }
    let temporary = path.with_extension("json.tmp");
    std::fs::write(&temporary, serde_json::to_vec_pretty(saved)?).context("保存AI助手设置失败")?;
    std::fs::rename(&temporary, path).context("保存AI助手设置失败")?;
    Ok(())
}
