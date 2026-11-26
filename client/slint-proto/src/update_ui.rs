//! J6c: the launcher update as an entry in the task list, then the restart question
//! (J6-PLAN.md section 6, "UX"). The work runs on the update thread; this only shows it.
use crate::update::{State, Status};
use crate::AppWindow;
use slint::ComponentHandle;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

const TASK_TITLE: &str = "更新启动器";
const TASK_KEY: &str = "launcher-update";

/// Keeps the polling timer alive.
pub struct UpdateUi {
    _timer: slint::Timer,
}

/// `restart` is set when the player chose 立即重启; `main` starts the new launcher after exit.
pub fn wire(ui: &AppWindow, status: Status, tasks: crate::tasks::Manager, restart: Rc<Cell<bool>>) -> UpdateUi {
    ui.on_restart_launcher(move || {
        restart.set(true);
        if let Err(error) = slint::quit_event_loop() {
            tracing::error!(error = ?error, "重启启动器失败");
        }
    });
    let weak = ui.as_weak();
    let task = RefCell::new(None::<crate::tasks::Context>);
    let settled = Cell::new(false);
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(500), move || {
        if settled.get() {
            return;
        }
        let Some(ui) = weak.upgrade() else { return };
        match status.get() {
            State::Idle | State::Checking | State::UpToDate => settled.set(status.settled()),
            State::Downloading { done, total, .. } => {
                let mut task = task.borrow_mut();
                if task.is_none() {
                    *task = tasks.begin(TASK_TITLE.into(), TASK_KEY.into());
                }
                if let Some(task) = task.as_ref() {
                    let fraction = (total > 0).then(|| (done as f64 / total as f64) as f32);
                    task.progress(format!("{}/{}", size(done), size(total)), fraction);
                }
            }
            State::Updated { version, restart } => {
                settled.set(true);
                if let Some(task) = task.borrow_mut().take() {
                    task.finish(if restart { format!("已更新到{version}，重启后生效") } else { format!("已更新到{version}") });
                    task.complete(Ok(()));
                }
                if restart {
                    // A restart now would end running games and tasks, so only offer it when idle.
                    if ui.get_game_running() || tasks.running() {
                        ui.invoke_notify(format!("启动器已更新到{version}，下次启动时生效").into());
                    } else {
                        ui.set_update_restart(version.into());
                    }
                }
            }
            State::Failed(message) => {
                settled.set(true);
                // A failed check before any download (offline, no release) stays in the log only.
                if let Some(task) = task.borrow_mut().take() {
                    task.complete(Err(anyhow::anyhow!(message)));
                }
            }
        }
    });
    UpdateUi { _timer: timer }
}

fn size(bytes: u64) -> String {
    format!("{:.1}MB", bytes as f64 / 1024.0 / 1024.0)
}
