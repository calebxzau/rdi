//! The join test (进服测试) of an upload draft, without its processes: it replaced the client test
//! that the player completed by hand in a singleplayer world (owner decision 2026-12-02).
//!
//! The test server starts first; then the game starts with `--quickPlayMultiplayer` and joins it
//! by itself. The launcher writes `tellraw` with a random code to the server's console, and the
//! game's main thread prints the code as a chat line: that proves the game is in the world and
//! not hung (keep-alive answers do not, they never reach the main thread). Codes follow for
//! [`STAY`]; the run passes when all of them came back.
//!
//! [`Join`] decides from console lines and the clock alone, so its rules are tested without a game.
use super::testrun::{self, Line};
use anyhow::Result;
use std::path::Path;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

/// The player of the test. Servers refuse names that are not ASCII (RDI names may be Chinese) and
/// 1.21.1 refuses more than 16 characters.
pub const PLAYER: &str = "RDITest";
const SERVER_LIMIT: Duration = Duration::from_secs(15 * 60);
const CLIENT_LIMIT: Duration = Duration::from_secs(15 * 60);
/// From the server letting the player in to the first code coming back.
const ENTER_LIMIT: Duration = Duration::from_secs(3 * 60);
pub const STAY: Duration = Duration::from_secs(30);
const CODE_EVERY: Duration = Duration::from_secs(5);
const CODE_LIMIT: Duration = Duration::from_secs(120);
/// After a failure the processes keep running this long: a crash report is written, and a
/// disconnect that was caused by a crash is reported as the crash.
const FAILURE_GRACE: Duration = Duration::from_secs(3);

const REASON_LIMIT: usize = 300;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Peer {
    Server,
    Client,
}

impl Peer {
    /// The prefix of the side's lines in the test console.
    pub fn tag(self) -> &'static str {
        match self {
            Self::Server => "[server]",
            Self::Client => "[client]",
        }
    }
    fn process(self) -> &'static str {
        match self {
            Self::Server => "测试服务器",
            Self::Client => "测试客户端",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// The server starts, until its `Done`.
    Server,
    /// The client starts, until the server lets the player in.
    Client,
    /// The player joined, until the first code comes back.
    Enter,
    /// In the world, until the last code came back.
    Stay,
}

impl Stage {
    pub fn label(self) -> &'static str {
        match self {
            Self::Server => "启动服务端",
            Self::Client => "启动客户端",
            Self::Enter => "进入世界",
            Self::Stay => "停留",
        }
    }
    /// The stage in tool results.
    pub fn name(self) -> &'static str {
        match self {
            Self::Server => "server_start",
            Self::Client => "client_start",
            Self::Enter => "enter_world",
            Self::Stay => "stay",
        }
    }
}

/// What the runner does next.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Wait,
    /// The server is up: start the client.
    StartClient,
    /// Write this line to the server's console.
    Send(String),
    Passed,
    Failed(String),
}

/// How much a failure says: a disconnect is often the effect of an exit or a crash, so a more
/// telling one within the grace time replaces it.
#[derive(Clone, Copy, PartialEq, PartialOrd)]
enum Cause {
    Disconnect,
    /// The client's own reason; the server often knows no more than `Disconnected`.
    Reason,
    Exit,
    Crash,
}

struct Failure {
    message: String,
    cause: Cause,
    at: Instant,
    specific: bool,
}

/// The state of one run.
pub struct Join {
    stage: Stage,
    since: Instant,
    client_started: bool,
    /// Codes sent and not back yet.
    waiting: Vec<(String, Instant)>,
    last_sent: Option<Instant>,
    sent: u32,
    last_code_sent: bool,
    /// The slowest code that came back.
    slowest: Duration,
    failure: Option<Failure>,
    /// Registry entries of the server the client lacks, as its console names them.
    missing: Vec<String>,
    /// Forge lists them on lines of their own.
    listing: bool,
}

impl Join {
    pub fn new(now: Instant) -> Self {
        Self {
            stage: Stage::Server,
            since: now,
            client_started: false,
            waiting: Vec::new(),
            last_sent: None,
            sent: 0,
            last_code_sent: false,
            slowest: Duration::ZERO,
            failure: None,
            missing: Vec::new(),
            listing: false,
        }
    }

    /// Reuse only the server process. A new client must complete every proof again.
    pub(super) fn ready_server(now: Instant) -> Self {
        let mut join = Self::new(now);
        join.enter(Stage::Client, now);
        join
    }

    pub fn stage(&self) -> Stage {
        self.stage
    }

    pub fn slowest(&self) -> Duration {
        self.slowest
    }

    fn enter(&mut self, stage: Stage, now: Instant) {
        self.stage = stage;
        self.since = now;
    }

    fn fail(&mut self, message: String, cause: Cause, now: Instant) {
        self.fail_with_evidence(message, cause, now, false);
    }

    fn fail_with_evidence(&mut self, message: String, cause: Cause, now: Instant, specific: bool) {
        match &mut self.failure {
            Some(first) if cause > first.cause => {
                first.message = message;
                first.cause = cause;
                first.specific = specific;
            }
            Some(_) => {}
            None => self.failure = Some(Failure { message, cause, at: now, specific }),
        }
    }

    pub(super) fn failure_evidence(&self) -> Option<String> {
        self.failure.as_ref().filter(|failure| failure.specific).map(|failure| super::diagnostics::safe(&failure.message))
            .filter(|message| message != "[Sensitive line omitted]")
    }

    /// One console line of a process.
    pub fn line(&mut self, side: Peer, line: &str, now: Instant) {
        match side {
            Peer::Server => self.server_line(line, now),
            Peer::Client => self.client_line(line, now),
        }
    }

    fn server_line(&mut self, line: &str, now: Instant) {
        match testrun::server_line(line) {
            Line::Passed(_) if self.stage == Stage::Server => return self.enter(Stage::Client, now),
            Line::Crashed => return self.fail("测试服务器崩溃".into(), Cause::Crash, now),
            Line::MissingServerFiles => return self.fail("缺少测试服务端文件，请重新开始测试".into(), Cause::Crash, now),
            _ => {}
        }
        if self.stage == Stage::Server {
            return;
        }
        self.channels(line, now);
        if let Some((_, reason)) = line.split_once(" lost connection: ") {
            self.fail(format!("客户端与服务端断开连接：{reason}"), Cause::Disconnect, now);
        } else if self.stage == Stage::Client && line.contains(&format!("{PLAYER}[")) && line.contains("logged in with entity id") {
            self.enter(Stage::Enter, now);
        }
    }

    fn client_line(&mut self, line: &str, now: Instant) {
        if testrun::client_line(line) == Line::Crashed {
            return self.fail("测试客户端崩溃".into(), Cause::Crash, now);
        }
        // Only a connection that never reached the server has no server line of its own.
        if self.stage == Stage::Client && line.contains("Couldn't connect to server") {
            return self.fail("客户端连接不上测试服务器".into(), Cause::Disconnect, now);
        }
        // NeoForge 1.21.1; the reason may name thousands of registry entries.
        if let Some((_, reason)) = line.split_once("Client disconnected with reason: ") {
            return self.fail(format!("客户端与服务端断开连接：{}", short(reason)), Cause::Reason, now);
        }
        self.channels(line, now);
        self.registries(line, now);
        if let Some(index) = self.waiting.iter().position(|(code, _)| line.contains(code.as_str())) {
            let (_, sent) = self.waiting.remove(index);
            self.slowest = self.slowest.max(now.saturating_duration_since(sent));
            if self.stage == Stage::Enter {
                self.enter(Stage::Stay, now);
            }
        }
    }

    /// Forge 1.20.1: channels one side has and the other lacks or has in another version. The server
    /// list's ping says the same and refuses nothing.
    fn channels(&mut self, line: &str, now: Instant) {
        static REJECTED: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"Channels \[(.+)\] rejected their \w+ side version number$").unwrap());
        if let Some(found) = REJECTED.captures(line.trim_end()) {
            self.fail_with_evidence(
                format!("两端的网络channel不匹配：{}", short(&found[1])),
                Cause::Reason,
                now,
                found[1].chars().count() <= REASON_LIMIT,
            );
        }
    }

    /// Fabric and Forge 1.20.1 list the entries first, then say that they give up.
    fn registries(&mut self, line: &str, now: Instant) {
        static FABRIC: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"Registry entry \((\S+)\) is missing from local registry").unwrap());
        static FORGE: LazyLock<regex::Regex> = LazyLock::new(|| regex::Regex::new(r"^\t[\w.:/-]+: ([\w.-]+:[\w./-]+)\s*$").unwrap());
        if let Some(found) = FABRIC.captures(line) {
            return self.missing.push(found[1].to_owned());
        }
        if line.contains("Missing registry data for impl connection") {
            self.listing = true;
            return;
        }
        if self.listing {
            match FORGE.captures(line) {
                Some(found) => return self.missing.push(found[1].to_owned()),
                None => self.listing = false,
            }
        }
        let gave_up = line.contains("Registry remapping failed!") || line.contains("Failed to load registry, closing connection");
        if gave_up && !self.missing.is_empty() {
            let entries = self.missing.join(", ");
            let specific = entries.chars().count() <= REASON_LIMIT;
            self.fail_with_evidence(format!("客户端缺少服务端的注册项：{}", short(&entries)), Cause::Reason, now, specific);
        }
    }

    /// A process ended by itself, which is never right before the run passed.
    pub fn exited(&mut self, side: Peer, code: Option<i32>, now: Instant) {
        let code = code.map(|c| c.to_string()).unwrap_or_else(|| "未知".into());
        self.fail(format!("{}意外退出，退出代码{code}", side.process()), Cause::Exit, now);
    }

    fn code(&mut self, now: Instant) -> Action {
        self.sent += 1;
        let code = format!("rdi-join-{}", uuid::Uuid::now_v7().simple());
        let command = format!("tellraw {PLAYER} {{\"text\":\"{code}\"}}");
        self.waiting.push((code, now));
        self.last_sent = Some(now);
        Action::Send(command)
    }

    pub fn tick(&mut self, now: Instant) -> Action {
        if let Some(failure) = &self.failure {
            if now.saturating_duration_since(failure.at) >= FAILURE_GRACE {
                return Action::Failed(failure.message.clone());
            }
            return Action::Wait;
        }
        let passed = now.saturating_duration_since(self.since);
        match self.stage {
            Stage::Server => {
                if passed >= SERVER_LIMIT {
                    return Action::Failed(format!("测试服务器{}分钟内没有启动完成", SERVER_LIMIT.as_secs() / 60));
                }
            }
            Stage::Client => {
                if !self.client_started {
                    self.client_started = true;
                    return Action::StartClient;
                }
                if passed >= CLIENT_LIMIT {
                    return Action::Failed(format!("客户端{}分钟内没有进入测试服务器，可能停在某个界面或加载卡住了", CLIENT_LIMIT.as_secs() / 60));
                }
            }
            Stage::Enter => {
                if self.last_sent.is_none() {
                    return self.code(now);
                }
                if passed >= ENTER_LIMIT {
                    return Action::Failed(format!("客户端进服后{}秒没有回应，可能卡死了", ENTER_LIMIT.as_secs()));
                }
            }
            Stage::Stay => {
                if self.waiting.iter().any(|(_, sent)| now.saturating_duration_since(*sent) >= CODE_LIMIT) {
                    return Action::Failed(format!("进服{}秒时客户端超过{}秒没有回应，可能卡死了", passed.as_secs(), CODE_LIMIT.as_secs()));
                }
                if self.last_code_sent {
                    if self.waiting.is_empty() {
                        return Action::Passed;
                    }
                } else if self.last_sent.is_none_or(|at| now.saturating_duration_since(at.max(self.since)) >= CODE_EVERY) {
                    self.last_code_sent = passed >= STAY;
                    return self.code(now);
                }
            }
        }
        Action::Wait
    }
}

fn short(text: &str) -> String {
    let short: String = text.chars().take(REASON_LIMIT).collect();
    if short.len() < text.len() { short + "…" } else { short }
}

/// `server.properties` of the test folder: the pack's own file with the values the join needs.
pub fn write_server_properties(dir: &Path, port: u16) -> Result<()> {
    let port = port.to_string();
    let values: [(&str, &str); 12] = [
        ("server-ip", "127.0.0.1"),
        ("server-port", &port),
        ("online-mode", "false"),
        ("enforce-secure-profile", "false"),
        ("white-list", "false"),
        ("enforce-whitelist", "false"),
        ("max-players", "20"),
        // The player may hang in the air while its chunks are made.
        ("allow-flight", "true"),
        // A resource pack prompt would stop the join.
        ("require-resource-pack", "false"),
        ("resource-pack", ""),
        ("enable-rcon", "false"),
        ("enable-query", "false"),
    ];
    let file = dir.join("server.properties");
    let original = read_or_empty(&file)?;
    let key = |line: &str| line.split(['=', ':']).next().unwrap_or("").trim().to_owned();
    let mut lines: Vec<String> = original.lines().filter(|line| !values.iter().any(|(k, _)| key(line) == *k)).map(str::to_owned).collect();
    lines.extend(values.iter().map(|(k, v)| format!("{k}={v}")));
    std::fs::write(&file, lines.join("\n") + "\n")?;
    Ok(())
}

/// Options and loader settings without which a screen would wait for the player before the join.
pub fn write_client_settings(dir: &Path, loader: &str) -> Result<()> {
    let options = dir.join("options.txt");
    let original = read_or_empty(&options)?;
    let overrides = [
        ("onboardAccessibility", "false"),
        ("skipMultiplayerWarning", "true"),
        ("chatVisibility", "0"),
        ("pauseOnLostFocus", "false"),
        ("fullscreen", "false"),
        ("tutorialStep", "none"),
    ];
    std::fs::write(&options, crate::pack_install::merge_options(&original, &overrides))?;
    let config = match loader.to_ascii_lowercase().as_str() {
        "forge" => "forge-client.toml",
        "neoforge" => "neoforge-client.toml",
        _ => return Ok(()),
    };
    let file = dir.join("config").join(config);
    std::fs::create_dir_all(dir.join("config"))?;
    let text = without_load_warnings(&read_or_empty(&file)?, loader.eq_ignore_ascii_case("forge"));
    std::fs::write(&file, text)?;
    Ok(())
}

/// Forge keeps `showLoadWarnings` under `[client]`, NeoForge 1.21.1 at the top.
fn without_load_warnings(text: &str, forge: bool) -> String {
    let re = regex::Regex::new(r"(?m)^([ \t]*showLoadWarnings[ \t]*=[ \t]*)\w+").unwrap();
    if re.is_match(text) {
        return re.replace(text, "${1}false").into_owned();
    }
    if !forge {
        return format!("showLoadWarnings = false\n{text}");
    }
    let section = regex::Regex::new(r"(?m)^[ \t]*\[client\][ \t]*\r?$").unwrap();
    match section.find(text) {
        Some(found) => format!("{}\nshowLoadWarnings = false{}", &text[..found.end()], &text[found.end()..]),
        None => format!("{text}\n[client]\nshowLoadWarnings = false\n"),
    }
}

fn read_or_empty(file: &Path) -> Result<String> {
    match std::fs::read(file) {
        Ok(bytes) => Ok(String::from_utf8_lossy(&bytes).into_owned()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(error) => Err(error.into()),
    }
}

/// A free loopback port for the test server.
pub fn free_port() -> Result<u16> {
    Ok(std::net::TcpListener::bind(("127.0.0.1", 0))?.local_addr()?.port())
}
