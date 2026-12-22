//! Text for agents, independent of the player's UI language.
use super::{list, s};
use serde_json::{Value, json};
use std::fmt::Write as _;

pub(super) fn size(bytes: u64) -> String {
    crate::upload::publish::human_speed(bytes as f64).trim_end_matches("/s").to_owned()
}

pub(super) fn english(text: &str) -> String {
    let known = match text {
        "准备中" => "Preparing",
        "任务已取消" => "Cancelled",
        "安装完成" => "Completed",
        "进行中" => "In progress",
        "下载测试服务端" => "Download the test server",
        "准备服务端和客户端" => "Prepare the server and client",
        "启动服务端" | "启动服务器" => "Start the server",
        "启动客户端并进服" => "Start the client and join",
        "停留" => "Check in-game responses",
        "准备测试服务器" => "Prepare the test server",
        "运行服务端测试" => "Run the server test",
        "上传整合包" => "Upload the modpack",
        "下载剩余客户端Mod" => "Download the remaining client mods",
        "本地安装整合包" => "Install the modpack locally",
        "测试服务器启动中" | "正在启动服务器" => "Starting the server",
        "安装测试服" => "Install the test server",
        "测试客户端启动中，会自动进入测试服务器" => "Launching the client to join the test server",
        "已进服，等待客户端加载世界" => "Joined the server and waiting for the world to load",
        "已进入世界，检查客户端是否正常" => "Checking in-game responses",
        "服务端测试" => "Server test",
        "进服测试" => "Join test",
        "下载Mod" => "Download mods",
        "网络错误" => "Network error",
        "请先在启动器登录" => "Sign in to the launcher first.",
        "没有正在运行的游戏" => "No game is running.",
        "任务已结束，无法取消" => "The task has ended and cannot be cancelled.",
        "这个游戏已经结束" => "The game has ended.",
        "这个游戏不能重新启动" => "This game cannot be restarted.",
        "开始上传整合包" => "Preparing the modpack archive",
        "客户端Mod已齐全" => "All client mods are available.",
        "测试服务端已就绪" => "The test server is ready.",
        "任务失败" => "Task failed",
        "整合包读取完成" => "Finished reading the modpack.",
        "服务端整合包读取完成" => "Finished reading the server pack.",
        "请先完成进服测试并通过" => "Pass the join test before uploading.",
        "进服测试已经在运行中" => "The join test is already running.",
        "测试服务器已经在运行中" => "The test server is already running.",
        "测试客户端崩溃" => "The test client crashed.",
        "测试服务器崩溃" => "The test server crashed.",
        "客户端连接不上测试服务器" => "The client could not connect to the test server.",
        "客户端15分钟内没有进入测试服务器，可能停在某个界面或加载卡住了" => {
            "The client did not join within 15 minutes. Check for a dialog or stalled loading."
        }
        "上传文件不存在或为空" => "The upload file is missing or empty.",
        "服务器响应超时" => "The server timed out.",
        "草稿命令参数无效" => "Invalid command arguments.",
        "草稿命令执行失败" => "Could not run the draft command.",
        _ => {
            for (prefix, test) in [("进服测试通过，用时", "Join"), ("服务端测试通过，用时", "Server")] {
                if let Some(seconds) = text.strip_prefix(prefix).and_then(|v| v.strip_suffix("秒")) {
                    return format!("{test} test passed in {seconds} seconds.");
                }
            }
            if let Some(pack) = text.strip_prefix("整合包").and_then(|v| v.strip_suffix("已上传并安装")) {
                return format!("Uploaded and installed {pack}.");
            }
            if let Some(count) = text.strip_suffix("个Mod已下载") {
                return format!("Downloaded {count} mods.");
            }
            for (prefix, translated) in [
                ("进服测试 ", "Join test for "),
                ("服务端测试 ", "Server test for "),
                ("上传并安装整合包 ", "Upload and install "),
                ("完整下载整合包 ", "Download "),
                ("找不到这个任务：", "Unknown task "),
                ("找不到这个游戏：", "Unknown game "),
                ("缺少参数", "Missing argument "),
                ("房间编号无效：", "Invalid host ID "),
                ("游戏返回错误：", "Game error: "),
                ("阅读整合包 ", "Read modpack "),
                ("读取整合包 ", "Read modpack "),
                ("上传新版本 ", "Uploading version "),
                ("启动客户端阶段失败：", "Client startup failed. "),
                ("启动服务端阶段失败：", "Server startup failed. "),
                ("进入世界阶段失败：", "Could not enter the world. "),
                ("停留阶段失败：", "In-game checks failed. "),
            ] {
                if let Some(rest) = text.strip_prefix(prefix) {
                    if prefix.ends_with("阶段失败：") {
                        return format!("{translated}{}", english(rest));
                    }
                    return format!("{translated}{rest}");
                }
            }
            for (prefix, verb) in [("已加载", "Loaded"), ("已下载", "Downloaded"), ("下载", "Download")] {
                if let Some(count) = text.strip_prefix(prefix).and_then(|v| v.strip_suffix("个Mod")) {
                    return format!("{verb} {count} mods");
                }
            }
            if text.starts_with("正在上传整合包 ") {
                return text
                    .replace("正在上传整合包 ", "Uploading ")
                    .replace("进度：", "Progress ")
                    .replace("速度：", "Speed ");
            }
            return text.to_owned();
        }
    };
    known.to_owned()
}

pub(crate) fn failure(name: &str, reason: &str) -> String {
    let message = english(reason);
    if message == reason && reason.chars().any(|c| ('\u{3400}'..='\u{9fff}').contains(&c)) {
        return format!("{name} failed. The launcher reported the following error.\n{reason}");
    }
    message
}

pub(super) fn command_output(v: &Value) -> String {
    let code = v["exit_code"].as_i64().unwrap_or(-1);
    let status = if code == 0 { "completed successfully" } else { "failed" };
    let mut out = format!("The command {status} with exit code {code}.");
    if let Some(changed) = v["changed"].as_bool() {
        let _ = write!(out, " changed={changed}");
    }
    if v["truncated"] == true {
        out.push_str(" The output was truncated.");
    }
    for (key, label) in [("stdout", "Output"), ("stderr", "Standard error")] {
        if let Some(text) = v[key].as_str().filter(|v| !v.is_empty()) {
            write!(out, "\n{label}:\n{text}").unwrap();
        }
    }
    out
}

fn describe(value: &Value) -> String {
    match value {
        Value::Array(values) => values.iter().map(describe).collect::<Vec<_>>().join(", "),
        Value::Object(map) => map
            .iter()
            .map(|(key, v)| format!("{key} is {}", describe(v)))
            .collect::<Vec<_>>()
            .join(". "),
        Value::String(text) => text.clone(),
        Value::Null => "unspecified".into(),
        other => other.to_string(),
    }
}
pub(super) fn describe_arguments(out: &mut String, schema: &Value) {
    let Some(fields) = schema["properties"].as_object() else {
        if schema.as_object().is_some_and(|m| m.len() > 1) {
            let _ = write!(out, "\n  Arguments: {}", describe(schema));
        }
        return;
    };
    for (name, field) in fields {
        let required = if list(&schema["required"]).iter().any(|&v| s(v) == name) {
            "Required"
        } else {
            "Optional"
        };
        let _ = write!(out, "\n  {required} argument {name}. {}", describe(field));
    }
    for (key, value) in schema.as_object().unwrap() {
        if !matches!(key.as_str(), "properties" | "type" | "required" | "additionalProperties") {
            let _ = write!(out, "\n  {key} is {}.", describe(value));
        }
    }
}

/// Preserve non-text content such as screenshots and the game's error flag.
pub(crate) fn game_response(mut response: Value) -> Value {
    let Some(object) = response.as_object_mut() else { return response };
    let structured = object.remove("structuredContent");
    let Some(blocks) = object.entry("content").or_insert_with(|| json!([])).as_array_mut() else {
        return response;
    };
    let mut rendered = false;
    for block in blocks.iter_mut() {
        if block["type"] == "text" {
            let text = s(&block["text"]);
            if let Ok(value) = serde_json::from_str::<Value>(text)
                && (value.is_array() || value.is_object())
            {
                rendered |= structured.as_ref() == Some(&value);
                block["text"] = json!(format!("The game reported the following.\n{}", describe(&value)));
            }
        }
    }
    if !rendered && let Some(data) = structured {
        blocks.push(json!({"type":"text","text":format!("The game reported the following.\n{}",describe(&data))}));
    }
    response
}
