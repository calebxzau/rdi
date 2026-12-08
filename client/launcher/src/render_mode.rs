//! 兼容模式显示 (2026-12-08): Slint's software renderer when the GPU cannot show the window.
//!
//! - 设置's 兼容模式显示 (`compatRender` in `config.toml`) always uses it.
//! - Automatic fallback after one failed start: a GPU start writes [`GUARD`] and removes it at its
//!   first frame. A start that still finds it (a crash, hang or error before the first frame)
//!   uses the software renderer and writes [`FALLBACK`]. A window that fails before its first
//!   frame writes the same record and relaunches the launcher at once.
//! - The record belongs to one launcher version, so the next version tries the GPU again.
//! - No usable GPU (only a software adapter, or no DX12 device): software for this start only.
//! - `--renderer` (development) decides alone and never falls back.
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

pub const GUARD: &str = "render-guard.json";
pub const FALLBACK: &str = "render-fallback.json";
/// Slint renderer names.
pub const GPU: &str = "femtovg-wgpu";
pub const SOFTWARE: &str = "software";
/// The toast after an automatic fallback.
pub const NOTICE: &str = "上次启动时显卡出错，已改用兼容模式显示，可在设置里关闭";
const PREVIOUS_START: &str = "上次启动没有画出第一帧";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub version: String,
    /// Why, for the log and for whoever looks at the folder.
    pub reason: String,
    /// The toast for this record was shown.
    #[serde(default)]
    pub shown: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    CommandLine,
    Setting,
    /// An earlier start of this version fell back.
    Fallback,
    /// The previous start never drew its first frame.
    PreviousStart,
    Default,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Choice {
    /// The Slint renderer name.
    pub renderer: String,
    pub reason: Reason,
    /// A GPU start that falls back on its own failure: it holds [`GUARD`] until the first frame.
    pub guarded: bool,
    /// Show [`NOTICE`] this start.
    pub notice: bool,
}

impl Choice {
    pub fn software(&self) -> bool {
        self.renderer == SOFTWARE
    }
}

/// What to do with [`FALLBACK`].
#[derive(Debug, PartialEq, Eq)]
enum Action {
    Keep,
    Write(Record),
    Remove,
}

/// The rules of the module comment, without files. `fallback` and `guard` may be of any version.
fn decide(explicit: Option<&str>, setting: bool, fallback: Option<Record>, guard: Option<&Record>, version: &str) -> (Choice, Action) {
    let choice = |renderer: &str, reason, guarded, notice| Choice { renderer: renderer.into(), reason, guarded, notice };
    if let Some(name) = explicit {
        return (choice(name, Reason::CommandLine, false, false), Action::Keep);
    }
    if setting {
        return (choice(SOFTWARE, Reason::Setting, false, false), Action::Keep);
    }
    if let Some(record) = fallback.filter(|r| r.version == version) {
        let notice = !record.shown;
        let action = if notice { Action::Write(Record { shown: true, ..record }) } else { Action::Keep };
        return (choice(SOFTWARE, Reason::Fallback, false, notice), action);
    }
    if guard.is_some_and(|g| g.version == version) {
        let record = Record { version: version.into(), reason: PREVIOUS_START.into(), shown: true };
        return (choice(SOFTWARE, Reason::PreviousStart, false, true), Action::Write(record));
    }
    // A record of another version: try the GPU again.
    (choice(GPU, Reason::Default, true, false), Action::Remove)
}

/// Decides this start's renderer from the data folder and writes the files the decision needs.
/// File errors are logged: they cannot stop the launcher, only its fallback.
pub fn start(dir: &Path, explicit: Option<&str>, setting: bool, version: &str) -> Choice {
    let fallback = read(&dir.join(FALLBACK));
    let guard = read(&dir.join(GUARD));
    let (choice, action) = decide(explicit, setting, fallback, guard.as_ref(), version);
    let result = match action {
        Action::Keep => Ok(()),
        Action::Write(record) => write(&dir.join(FALLBACK), &record),
        Action::Remove => remove(&dir.join(FALLBACK)),
    };
    if let Err(error) = result {
        tracing::error!(error = %format!("{error:#}"), "更新兼容模式记录失败");
    }
    let guard_result = if choice.guarded {
        write(&dir.join(GUARD), &Record { version: version.into(), reason: "starting".into(), shown: false })
    } else {
        remove(&dir.join(GUARD))
    };
    if let Err(error) = guard_result {
        tracing::error!(error = %format!("{error:#}"), "更新显卡启动标记失败");
    }
    tracing::info!(renderer = %choice.renderer, reason = ?choice.reason, notice = choice.notice, "Render mode");
    choice
}

/// The first frame was drawn: this start did not fail. Also when a start leaves the GPU.
pub fn confirm(dir: &Path) {
    if let Err(error) = remove(&dir.join(GUARD)) {
        tracing::error!(error = %format!("{error:#}"), "删除显卡启动标记失败");
    }
}

/// The window failed before its first frame: the next start (a relaunch) uses the software
/// renderer and shows [`NOTICE`].
pub fn fall_back(dir: &Path, version: &str, reason: &str) -> Result<()> {
    write(&dir.join(FALLBACK), &Record { version: version.into(), reason: reason.into(), shown: false })?;
    remove(&dir.join(GUARD))
}

/// 设置 shows 兼容模式显示 on while this version runs on a fallback.
pub fn fallback_active(dir: &Path, version: &str) -> bool {
    read(&dir.join(FALLBACK)).is_some_and(|r| r.version == version)
}

/// The player turned 兼容模式显示 off: the next start tries the GPU.
pub fn clear_fallback(dir: &Path) -> Result<()> {
    remove(&dir.join(FALLBACK))
}

/// What saving 设置 stores: `(compatRender, clear the fallback)`. A switch that is on only
/// because of a fallback stays a fallback, so the next version still tries the GPU.
pub fn saved_setting(switch: bool, from_fallback: bool) -> (bool, bool) {
    match (switch, from_fallback) {
        (false, _) => (false, true),
        (true, true) => (false, false),
        (true, false) => (true, false),
    }
}

fn read(path: &Path) -> Option<Record> {
    match std::fs::read(path) {
        Ok(bytes) => match serde_json::from_slice(&bytes) {
            Ok(record) => Some(record),
            Err(error) => {
                tracing::warn!(error = %error, path = %path.display(), "兼容模式记录无效，已忽略");
                None
            }
        },
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            tracing::warn!(error = %error, path = %path.display(), "读取兼容模式记录失败");
            None
        }
    }
}

fn write(path: &Path, record: &Record) -> Result<()> {
    let parent = path.parent().context("数据目录无效")?;
    std::fs::create_dir_all(parent).with_context(|| format!("创建{}失败", parent.display()))?;
    std::fs::write(path, serde_json::to_vec_pretty(record)?).with_context(|| format!("写入{}失败", path.display()))
}

fn remove(path: &Path) -> Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).with_context(|| format!("删除{}失败", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(version: &str, shown: bool) -> Record {
        Record { version: version.into(), reason: "test".into(), shown }
    }

    #[test]
    fn a_clean_start_uses_the_gpu_under_the_guard() {
        let (choice, action) = decide(None, false, None, None, "6.8.0");
        assert_eq!(choice, Choice { renderer: GPU.into(), reason: Reason::Default, guarded: true, notice: false });
        assert_eq!(action, Action::Remove);
    }

    #[test]
    fn one_start_without_a_first_frame_falls_back_with_a_notice() {
        let (choice, action) = decide(None, false, None, Some(&record("6.8.0", false)), "6.8.0");
        assert_eq!((choice.renderer.as_str(), choice.reason, choice.guarded, choice.notice), (SOFTWARE, Reason::PreviousStart, false, true));
        assert_eq!(action, Action::Write(Record { version: "6.8.0".into(), reason: PREVIOUS_START.into(), shown: true }));
    }

    #[test]
    fn the_fallback_stays_for_its_version_and_notices_once() {
        let (choice, action) = decide(None, false, Some(record("6.8.0", false)), None, "6.8.0");
        assert_eq!((choice.reason, choice.notice), (Reason::Fallback, true));
        assert_eq!(action, Action::Write(record("6.8.0", true)));
        let (choice, action) = decide(None, false, Some(record("6.8.0", true)), None, "6.8.0");
        assert_eq!((choice.renderer.as_str(), choice.notice), (SOFTWARE, false));
        assert_eq!(action, Action::Keep);
    }

    #[test]
    fn a_new_version_tries_the_gpu_again() {
        let (choice, action) = decide(None, false, Some(record("6.8.0", true)), Some(&record("6.8.0", false)), "6.8.1");
        assert_eq!((choice.renderer.as_str(), choice.guarded), (GPU, true));
        assert_eq!(action, Action::Remove);
    }

    #[test]
    fn the_setting_and_the_command_line_need_no_guard() {
        let (choice, action) = decide(None, true, None, Some(&record("6.8.0", false)), "6.8.0");
        assert_eq!((choice.renderer.as_str(), choice.reason, choice.guarded, choice.notice), (SOFTWARE, Reason::Setting, false, false));
        assert_eq!(action, Action::Keep);
        let (choice, _) = decide(Some(GPU), true, Some(record("6.8.0", false)), Some(&record("6.8.0", false)), "6.8.0");
        assert_eq!((choice.renderer.as_str(), choice.reason, choice.guarded), (GPU, Reason::CommandLine, false));
    }

    #[test]
    fn saving_keeps_a_fallback_a_fallback() {
        assert_eq!(saved_setting(false, true), (false, true));
        assert_eq!(saved_setting(false, false), (false, true));
        assert_eq!(saved_setting(true, true), (false, false));
        assert_eq!(saved_setting(true, false), (true, false));
    }

    #[test]
    fn files_round_trip_through_a_start() {
        let dir = std::env::temp_dir().join(format!("rdi-render-mode-{}", uuid::Uuid::now_v7()));
        let first = start(&dir, None, false, "6.8.0");
        assert!(first.guarded && dir.join(GUARD).is_file());
        // The first start died before its first frame.
        let second = start(&dir, None, false, "6.8.0");
        assert!(second.software() && second.notice && !dir.join(GUARD).exists());
        assert!(fallback_active(&dir, "6.8.0"));
        let third = start(&dir, None, false, "6.8.0");
        assert!(third.software() && !third.notice);
        clear_fallback(&dir).unwrap();
        let fourth = start(&dir, None, false, "6.8.0");
        assert!(fourth.guarded);
        confirm(&dir);
        assert!(!dir.join(GUARD).exists());
        fall_back(&dir, "6.8.0", "window failed").unwrap();
        let fifth = start(&dir, None, false, "6.8.0");
        assert!(fifth.software() && fifth.notice && fifth.reason == Reason::Fallback);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
