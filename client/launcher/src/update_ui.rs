//! J6c: the launcher update as an entry in the task list, then the restart prompt
//! (J6-PLAN.md section 6, "UX"). The work runs on the update thread; this only shows it.
use crate::update::{State, Status};
use crate::AppWindow;
use slint::ComponentHandle;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

const TASK_TITLE: &str = "更新启动器";
const TASK_KEY: &str = "launcher-update";

fn login_status(state: &State) -> &'static str {
    match state {
        State::Idle | State::Unverified => "",
        State::Checking => "正在检查更新…",
        State::UpToDate => "已是最新",
        State::Downloading { .. } => "正在更新…",
        State::Updated { restart: true, .. } => "重启后生效",
        State::Updated { restart: false, .. } => "已更新",
        State::Failed(_) => "更新失败",
    }
}

/// Keeps the polling timer alive.
pub struct UpdateUi {
    _timer: slint::Timer,
}

/// `restart` is set when the player chose 立即重启; `main` starts the new launcher after exit.
pub fn wire(ui: &AppWindow, status: Status, tasks: crate::tasks::Manager, restart: Rc<Cell<bool>>) -> UpdateUi {
    let closer = ui.as_weak();
    ui.on_restart_launcher(move || {
        restart.set(true);
        if let Some(ui) = closer.upgrade() {
            ui.invoke_close_launcher();
        }
    });
    let weak = ui.as_weak();
    let task = RefCell::new(None::<crate::tasks::Context>);
    let waiting = Cell::new(false);
    let settled = Cell::new(false);
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(500), move || {
        if settled.get() {
            return;
        }
        let Some(ui) = weak.upgrade() else { return };
        // Restarting terminates games and tasks. Wait for idle without replacing another dialog.
        let busy = || ui.get_game_running() || tasks.running() || ui.get_modal_open();
        if waiting.get() && busy() {
            return;
        }
        let state = status.get();
        ui.set_login_update_status(login_status(&state).into());
        match state {
            State::Idle | State::Checking => {}
            State::Unverified | State::UpToDate => settled.set(true),
            State::Downloading { version, done, total } => {
                let mut task = task.borrow_mut();
                if task.is_none() {
                    *task = tasks.begin(TASK_TITLE.into(), TASK_KEY.into());
                    if let Some(notice) = download_notice(&version, env!("RDI_APP_VERSION")) {
                        ui.invoke_notify(notice.into());
                    }
                }
                if let Some(task) = task.as_ref() {
                    let fraction = (total > 0).then(|| (done as f64 / total as f64) as f32);
                    task.progress(format!("{}/{}", size(done), size(total)), fraction);
                }
            }
            State::Updated { version, restart } => {
                let texts = Texts::new(&version, env!("RDI_APP_VERSION"), restart);
                if let Some(task) = task.borrow_mut().take() {
                    task.finish(texts.task);
                    task.complete(Ok(()));
                }
                if restart {
                    if busy() {
                        waiting.set(true);
                        ui.invoke_notify(texts.notice.into());
                        return;
                    }
                    ui.set_update_restart(texts.prompt.into());
                }
                settled.set(true);
            }
            State::Failed(message) => {
                settled.set(true);
                // Show only a short status on the login screen. Keep details in the log or task.
                if let Some(task) = task.borrow_mut().take() {
                    task.complete(Err(anyhow::anyhow!(message)));
                }
            }
        }
    });
    UpdateUi { _timer: timer }
}

/// What the player reads once an update is installed.
#[derive(Debug, PartialEq)]
struct Texts {
    task: String,
    /// The restart prompt when nothing runs.
    prompt: String,
    /// The toast when a game or task runs.
    notice: String,
}

impl Texts {
    /// `running`: this launcher's version. The same as the release when only files were missing,
    /// as at a Compose player's first start, which fills `runtime/` (J6d C2).
    fn new(version: &str, running: &str, restart: bool) -> Self {
        if version == running {
            return Self {
                task: if restart { "下载完成，重启后生效".into() } else { "下载完成".into() },
                prompt: "游戏运行库已下载完成，请立即重启启动器。".into(),
                notice: "游戏运行库已下载完成，稍后将提示重启启动器".into(),
            };
        }
        Self {
            task: if restart { format!("已更新到{version}，重启后生效") } else { format!("已更新到{version}") },
            prompt: format!("启动器已更新到{version}，请立即重启启动器。"),
            notice: format!("启动器已更新到{version}，稍后将提示重启启动器"),
        }
    }
}

/// The toast when a download starts. Only when this version's own files are missing, as at a
/// Compose player's first start: games cannot start until they arrive, and nothing else on screen
/// says why. A newer version downloads quietly; the 任务 button's dot shows it.
fn download_notice(version: &str, running: &str) -> Option<&'static str> {
    (version == running).then_some("正在下载游戏运行库，进度可在右上角的任务里查看")
}

fn size(bytes: u64) -> String {
    format!("{:.1}MB", bytes as f64 / 1024.0 / 1024.0)
}

#[cfg(test)]
mod tests {
    use super::{State, Texts, download_notice, login_status};

    #[test]
    fn login_shows_only_verified_update_results() {
        assert_eq!(login_status(&crate::update::Status::disabled().get()), "");
        assert_eq!(login_status(&State::Checking), "正在检查更新…");
        assert_eq!(login_status(&State::UpToDate), "已是最新");
        assert_eq!(login_status(&State::Downloading { version: "6.8.1".into(), done: 1, total: 2 }), "正在更新…");
        assert_eq!(login_status(&State::Updated { version: "6.8.1".into(), restart: true }), "重启后生效");
        assert_eq!(login_status(&State::Updated { version: "6.8.1".into(), restart: false }), "已更新");
        assert_eq!(login_status(&State::Failed("internal error".into())), "更新失败");
    }

    #[test]
    fn only_filling_the_running_version_shows_a_notice() {
        assert_eq!(download_notice("6.8.0", "6.8.0"), Some("正在下载游戏运行库，进度可在右上角的任务里查看"));
        assert_eq!(download_notice("6.8.1", "6.8.0"), None);
    }

    #[test]
    fn a_new_version_says_the_launcher_was_updated() {
        let texts = Texts::new("6.8.1", "6.8.0", true);
        assert_eq!(texts.prompt, "启动器已更新到6.8.1，请立即重启启动器。");
        assert_eq!(texts.notice, "启动器已更新到6.8.1，稍后将提示重启启动器");
        assert_eq!(texts.task, "已更新到6.8.1，重启后生效");
        assert_eq!(Texts::new("6.8.1", "6.8.0", false).task, "已更新到6.8.1");
    }

    #[test]
    fn filling_the_running_version_says_the_files_were_downloaded() {
        let texts = Texts::new("6.8.0", "6.8.0", true);
        assert_eq!(texts.prompt, "游戏运行库已下载完成，请立即重启启动器。");
        assert_eq!(texts.notice, "游戏运行库已下载完成，稍后将提示重启启动器");
        assert_eq!(texts.task, "下载完成，重启后生效");
    }
}
