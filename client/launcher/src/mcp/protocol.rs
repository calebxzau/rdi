//! Streamable HTTP binding shared by both generations of launcher clients.
use base64::{Engine as _, engine::general_purpose::STANDARD};
use hyper::{HeaderMap, StatusCode};
use serde_json::{Value, json};

pub const MODERN: &str = "2026-07-28";
pub const LEGACY: &str = "2025-11-25";
const SUPPORTED: [&str; 2] = [MODERN, LEGACY];
pub const VERSION: &str = "io.modelcontextprotocol/protocolVersion";
pub const CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
pub const CLIENT: &str = "io.modelcontextprotocol/clientInfo";
const SERVER: &str = "io.modelcontextprotocol/serverInfo";

pub const PARSE_ERROR: i64 = -32700;
pub const INVALID_REQUEST: i64 = -32600;
pub const METHOD_NOT_FOUND: i64 = -32601;
pub const INVALID_PARAMS: i64 = -32602;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Edition {
    Modern,
    Legacy,
}

#[derive(Debug)]
pub struct RpcError {
    code: i64,
    message: String,
    data: Option<Value>,
}

impl RpcError {
    pub fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    pub fn invalid_params(message: impl Into<String>) -> Self {
        Self::new(INVALID_PARAMS, message)
    }

    fn header(name: &str) -> Self {
        Self::new(-32020, format!("Missing, malformed or mismatched {name}"))
    }

    fn unsupported(version: &str) -> Self {
        Self {
            code: -32022,
            message: "Unsupported protocol version".into(),
            data: Some(json!({"requested":version,"supported":SUPPORTED})),
        }
    }

    pub fn reply(self, id: &Value) -> Reply {
        let status = if self.code == METHOD_NOT_FOUND {
            StatusCode::NOT_FOUND
        } else {
            StatusCode::BAD_REQUEST
        };
        let mut error = json!({"code":self.code,"message":self.message});
        if let Some(data) = self.data {
            error["data"] = data;
        }
        (status, Some(json!({"jsonrpc":"2.0", "id":id, "error":error})))
    }
}

pub type Reply = (StatusCode, Option<Value>);

fn header<'a>(headers: &'a HeaderMap, key: &str) -> Result<Option<&'a str>, RpcError> {
    let mut values = headers.get_all(key).iter();
    let first = values
        .next()
        .map(|v| v.to_str().map_err(|_| RpcError::header(key)))
        .transpose()?;
    if values.next().is_some() || first == Some("") {
        return Err(RpcError::header(key));
    }
    Ok(first)
}

fn name_matches(value: &str, name: &str) -> bool {
    if let Some(encoded) = value.strip_prefix("=?base64?").and_then(|v| v.strip_suffix("?=")) {
        return STANDARD.decode(encoded).is_ok_and(|bytes| bytes == name.as_bytes());
    }
    value == name
}

pub struct Request<'a> {
    pub edition: Edition,
    pub method: &'a str,
    pub params: &'a Value,
    pub id: Option<&'a Value>,
}

impl<'a> Request<'a> {
    pub fn parse(body: &'a Value, headers: &HeaderMap) -> Result<Self, RpcError> {
        if body.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return Err(RpcError::new(INVALID_REQUEST, "Expected one JSON-RPC 2.0 request"));
        }
        let method = body["method"]
            .as_str()
            .ok_or_else(|| RpcError::new(INVALID_REQUEST, "Missing method"))?;
        let id = body.get("id");
        if id.is_some_and(|id| !(id.is_string() || id.is_i64() || id.is_u64())) {
            return Err(RpcError::new(INVALID_REQUEST, "Expected a string or integer id"));
        }
        if body.get("params").is_some_and(|p| !p.is_object()) {
            return Err(RpcError::invalid_params("params must be an object"));
        }
        let params = &body["params"];
        if params.get("_meta").is_some_and(|meta| !meta.is_object()) {
            return Err(RpcError::invalid_params("params._meta must be an object"));
        }
        let meta = &params["_meta"];
        let version = header(headers, "mcp-protocol-version")?;
        // Never reinterpret a malformed modern call as a legacy call.
        let modern = method == "server/discover"
            || version == Some(MODERN)
            || [VERSION, CAPABILITIES, CLIENT].iter().any(|key| meta.get(*key).is_some());
        let edition = if modern {
            let version = version.ok_or_else(|| RpcError::header("MCP-Protocol-Version"))?;
            let requested = meta[VERSION]
                .as_str()
                .ok_or_else(|| RpcError::invalid_params("Missing protocolVersion in params._meta"))?;
            if requested != version {
                return Err(RpcError::header("MCP-Protocol-Version"));
            }
            if version != MODERN {
                return Err(if version == LEGACY {
                    RpcError::invalid_params("Legacy version with modern metadata")
                } else {
                    RpcError::unsupported(version)
                });
            }
            if header(headers, "mcp-method")? != Some(method) {
                return Err(RpcError::header("Mcp-Method"));
            }
            if !meta[CAPABILITIES].is_object() {
                return Err(RpcError::invalid_params("Expected clientCapabilities object in params._meta"));
            }
            if meta.get(CLIENT).is_some_and(|value| !value.is_object()) {
                return Err(RpcError::invalid_params("Expected clientInfo object in params._meta"));
            }
            if method == "tools/call" {
                let name = params["name"]
                    .as_str()
                    .ok_or_else(|| RpcError::invalid_params("Missing tool name"))?;
                if !header(headers, "mcp-name")?.is_some_and(|value| name_matches(value, name)) {
                    return Err(RpcError::header("Mcp-Name"));
                }
            }
            Edition::Modern
        } else {
            match version {
                Some(LEGACY) => (),
                None if method == "initialize" => (),
                Some(v) => return Err(RpcError::unsupported(v)),
                None => return Err(RpcError::header("MCP-Protocol-Version")),
            }
            if method == "initialize"
                && (!params["protocolVersion"].is_string()
                    || !params["capabilities"].is_object()
                    || !params["clientInfo"].is_object())
            {
                return Err(RpcError::invalid_params(
                    "Expected protocolVersion, capabilities and clientInfo",
                ));
            }
            Edition::Legacy
        };
        Ok(Self {
            edition,
            method,
            params,
            id,
        })
    }

    pub fn discovery(&self, version: &str) -> Value {
        let mut result = json!({"capabilities":{"tools":{"listChanged":false}}, "instructions":INSTRUCTIONS});
        match self.edition {
            Edition::Modern => result["supportedVersions"] = json!(SUPPORTED),
            Edition::Legacy => {
                result["protocolVersion"] = json!(LEGACY);
                result["serverInfo"] = server_info(version);
            }
        }
        result
    }

    pub fn finish(&self, id: &Value, mut result: Value, version: &str) -> Reply {
        if self.edition == Edition::Modern {
            result["resultType"] = json!("complete");
            result["_meta"][SERVER] = server_info(version);
            if matches!(self.method, "server/discover" | "tools/list") {
                // Connected games contribute methods dynamically.
                result["ttlMs"] = json!(if self.method == "tools/list" { 0 } else { 300_000 });
                result["cacheScope"] = json!("private");
            }
        }
        (StatusCode::OK, Some(json!({"jsonrpc":"2.0","id":id,"result":result})))
    }
}

fn server_info(version: &str) -> Value {
    json!({"name":"rdi-launcher","title":"RDI启动器","description":"Operate the RDI Minecraft launcher and the games it started.","version":version})
}

const INSTRUCTIONS: &str = "Tools of the RDI Minecraft launcher. Talk to the player in Chinese using 房间 (host), 整合包 (modpack) and 游戏 (game). Call launcher_status_get first. Refresh tools/list when games change. Use game_tool_list for the selected session and game_tool_call if discovery is cached. mod_catalog_query, mod_jar_inspect and standalone pixel_* tools need no sign-in; other tools use the signed-in account. Check host_query(action=creation_options) before host_create. Default to cloud (云端房间), including Minecraft 1.21.1. Use host_type=dm only if the player explicitly requests DM or hosting on their own computer. Keep the same host_type for both calls. Never switch types on failure or run /rdi host create for the player. For uploads, keep edits in the active draft and preserve the source export and shared cache. Ask for explicit player approval before large downloads, duplicate game launches, stopping/restarting games, migrating/recycling versions, host/member mutations, publishing or deleting versions. Follow task_get with after_event for async tasks and verify final state before claiming success.";

/// A tool result as MCP expects it: text content, optionally marked as an error.
pub fn text_result(text: impl Into<String>, is_error: bool) -> Value {
    json!({"content": [{"type": "text", "text": text.into()}], "isError": is_error})
}

pub fn png_result(text: &str, data: &str) -> Value {
    json!({"content": [
        {"type": "text", "text": text},
        {"type": "image", "data": data, "mimeType": "image/png"}
    ], "isError": false})
}
