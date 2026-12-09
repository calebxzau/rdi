//! Closing the launcher (player report 2026-12-09: started again right after closing, it said it
//! was still running, because the window went seconds before the process let go of its lock).
//! Every way out (the red dot, the exit question, Alt+F4, 立即重启) comes here: the window stays,
//! saying 正在关闭启动器, while games end and background work stops; `main` then shuts the async
//! runtime down and releases the lock before it hides the window. A launcher started while this
//! one closes waits for the lock (`startup::lock_instance`).
use crate::AppWindow;
use std::cell::Cell;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Background work gets as long to stop as before the closing screen.
const TASK_WAIT: Duration = Duration::from_secs(3);

pub const CLOSING_TEXT: &str = "正在关闭启动器…";
pub const RESTARTING_TEXT: &str = "正在重启启动器…";

pub struct Closing {
    data: PathBuf,
    started: Cell<bool>,
    timer: slint::Timer,
}

impl Closing {
    pub fn new(data: PathBuf) -> Self {
        Self { data, started: Cell::new(false), timer: slint::Timer::default() }
    }

    /// Shows the closing screen, ends the games and stops background work off the UI thread, so
    /// the window keeps drawing; the event loop quits once the work stopped. Later calls do nothing.
    pub fn begin(&self, ui: &AppWindow, app: &crate::app::App, restart: bool) {
        if self.started.replace(true) {
            return;
        }
        tracing::info!(restart, "Launcher closing");
        ui.set_closing_text(if restart { RESTARTING_TEXT } else { CLOSING_TEXT }.into());
        if let Err(error) = crate::startup::mark_closing(&self.data) {
            tracing::warn!(error = %format!("{error:#}"), "A launcher started now will say this one still runs");
        }
        app.end_games();
        let tasks = app.tasks();
        let done = Arc::new(AtomicBool::new(false));
        let stopped = done.clone();
        let spawned = std::thread::Builder::new().name("launcher-closing".into()).spawn(move || {
            tasks.shutdown(TASK_WAIT);
            dev_delay();
            stopped.store(true, Ordering::Release);
        });
        if let Err(error) = spawned {
            tracing::error!(%error, "Background work is not waited for before closing");
            done.store(true, Ordering::Release);
        }
        let quit = Cell::new(false);
        self.timer.start(slint::TimerMode::Repeated, Duration::from_millis(30), move || {
            if done.load(Ordering::Acquire) && !quit.replace(true) {
                tracing::info!("Background work stopped; leaving the event loop");
                if let Err(error) = slint::quit_event_loop() {
                    tracing::error!(?error, "Closing window failed");
                }
            }
        });
    }
}

/// Development only: `RDI_CLOSE_TEST_MS` keeps the closing screen up that long, to try starting
/// a second launcher meanwhile.
fn dev_delay() {
    #[cfg(not(feature = "release-layout"))]
    if let Some(ms) = std::env::var("RDI_CLOSE_TEST_MS").ok().and_then(|v| v.parse::<u64>().ok()) {
        tracing::warn!(ms, "RDI_CLOSE_TEST_MS: holding the closing screen");
        std::thread::sleep(Duration::from_millis(ms));
    }
}
