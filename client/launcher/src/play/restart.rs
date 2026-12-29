//! Restarting a game from the 游戏 menu or the launcher MCP: the game is asked to close, then started the way it was started before. The new game takes the old one's
//! place in the list and the old log goes. No Slint types.
use super::room::{self, RoomDeps};
use super::{Admitted, Relaunch, Sessions};
use anyhow::{Context, Result, bail};
use std::process::Child;
use std::sync::Mutex;
use std::time::{Duration, Instant};

struct RestartGuard<'a> {
    sessions: &'a Sessions,
    id: &'a str,
    replaced: bool,
}

impl Drop for RestartGuard<'_> {
    fn drop(&mut self) {
        if !self.replaced {
            self.sessions.end_restart(self.id);
        }
    }
}

/// Restarts the game `id` and returns the new game's id. `on_link` gets the Microsoft sign-in page
/// when a 正版 local pack needs a new login. A failed restart leaves the old game as ended.
pub async fn restart(
    api: &crate::api::Client,
    deps: impl FnOnce() -> RoomDeps + Send + 'static,
    sessions: &Sessions,
    id: &str,
    window: (u32, u32),
    on_link: impl FnOnce(String) + Send,
) -> Result<String> {
    restart_with(sessions, id, |relaunch| start_again(api, deps, relaunch, window, on_link)).await
}

async fn restart_with<F, Fut>(sessions: &Sessions, id: &str, start: F) -> Result<String>
where
    F: FnOnce(Relaunch) -> Fut,
    Fut: Future<Output = Result<String>>,
{
    let (relaunch, alive) = sessions.begin_restart(id)?;
    let mut guard = RestartGuard { sessions, id, replaced: false };
    let started = async {
        if alive {
            stop_and_wait(sessions, id).await?;
        }
        while sessions.0.lock().unwrap().list.iter().any(|s| s.id == id && s.lifecycle.draining.pending()) {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        ensure_restart_safe(sessions, id)?;
        start(relaunch).await
    }
    .await;
    match started {
        Ok(new) => {
            sessions.replace(id, &new);
            guard.replaced = true;
            Ok(new)
        }
        Err(error) => {
            tracing::warn!(error = %format!("{error:#}"), "重新启动游戏失败");
            Err(error)
        }
    }
}

/// Opens the Microsoft sign-in page of a restart without waiting for the browser.
pub fn open_sign_in(link: String) {
    let spawned = std::thread::Builder::new().name("msa-sign-in-page".into()).spawn(move || {
        if let Err(error) = webbrowser::open(&link) {
            tracing::warn!(%error, "打开正版登录页面失败");
        }
    });
    if let Err(error) = spawned {
        tracing::warn!(%error, "打开正版登录页面失败");
    }
}

/// The child watcher releases ownership after exit. A stalled save is resolved by the player.
async fn stop_and_wait(sessions: &Sessions, id: &str) -> Result<()> {
    sessions.stop(id, false)?;
    while sessions.session_alive(id) {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Ok(())
}

fn ensure_restart_safe(sessions: &Sessions, id: &str) -> Result<()> {
    let inner = sessions.0.lock().unwrap();
    anyhow::ensure!(!inner.closing, "启动器正在关闭，已取消重启");
    let s = inner.list.iter().find(|s| s.id == id).context("找不到这个游戏")?;
    anyhow::ensure!(!s.occupied(), "请等待游戏和房间存档任务退出后再试");
    anyhow::ensure!(s.lifecycle.restart_safe(), "房间存档同步未确认，请核对存档后手动启动");
    Ok(())
}

/// Whether the process is gone within `timeout`.
pub(super) fn wait_exit(child: &Mutex<Child>, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    loop {
        match child.lock().unwrap().try_wait() {
            Ok(Some(_)) => return true,
            Ok(None) => {}
            Err(error) => {
                // Waiting longer cannot tell more.
                tracing::warn!(%error, "读取游戏进程状态失败");
                return false;
            }
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

async fn start_again(
    api: &crate::api::Client,
    deps: impl FnOnce() -> RoomDeps + Send + 'static,
    relaunch: Relaunch,
    window: (u32, u32),
    on_link: impl FnOnce(String) + Send,
) -> Result<String> {
    // A 正版 local pack signs in first, so a refused login starts nothing.
    let online = match &relaunch {
        Relaunch::Local { online: true, .. } => {
            let msid = api.msid().context("请先在玩家信息里绑定微软账号")?;
            let resolver = crate::msa_play::Resolver::new(api.server().clients.api());
            Some(resolver.resolve(&api.uid()?, &msid, on_link).await.context("正版登录失败")?)
        }
        _ => None,
    };
    let deps = tokio::task::spawn_blocking(deps).await.context("准备游玩失败")?;
    // The player restarts a game they started; another copy of the same pack may run beside it.
    let admitted = match relaunch {
        Relaunch::Room { host_id } => match room::start(
            &deps,
            room::RoomStart {
                expected: None,
                host_id,
                window,
                allow_duplicate: true,
            },
        )
        .await?
        {
            room::RoomOutcome::Admitted(admitted) => admitted,
        },
        Relaunch::DmHost { host_id } => room::start_dm(&deps, api.dm_host(host_id).await?, window, true).await?,
        Relaunch::Solo { version_id } => {
            room::start_solo(
                &deps,
                room::SoloStart {
                    version_id,
                    window,
                    allow_duplicate: true,
                },
            )
            .await?
        }
        Relaunch::Local {
            version_id,
            name,
            mc_version,
            loader,
            version_dir,
            nickname,
            ..
        } => super::start_local(
            &deps.play,
            super::LocalStart {
                version_id,
                name,
                mc_version,
                loader,
                version_dir,
                nickname,
                online,
                window,
                allow_duplicate: true,
            },
        )?,
    };
    match admitted {
        Admitted::Started(id) => Ok(id),
        Admitted::Duplicate => bail!("该整合包已在运行"),
    }
}

#[cfg(test)]
#[tokio::test]
async fn restart_waits_for_cancelled_preparation() {
    let sessions = Sessions::default();
    let id = sessions.admit("test", "test", false).unwrap().unwrap();
    let stop = stop_and_wait(&sessions, &id);
    tokio::pin!(stop);
    assert!(tokio::time::timeout(Duration::from_millis(75), &mut stop).await.is_err());
    assert!(sessions.stop_requested(&id));
    assert!(sessions.admit("next", "test", true).is_err());
    sessions.finish_cancelled_preparation(&id);
    stop.await.unwrap();
    assert!(sessions.admit("next", "test", false).unwrap().is_some());
}

#[cfg(test)]
#[tokio::test]
async fn dropping_restart_while_waiting_does_not_relaunch() {
    let sessions = Sessions::default();
    let id = sessions.admit_room("test", "test", false).unwrap().unwrap();
    sessions.set_relaunch(&id, Relaunch::Solo { version_id: "test".into() });
    let restart = restart_with(&sessions, &id, |_| async { panic!("unexpected relaunch") });
    assert!(tokio::time::timeout(Duration::from_millis(20), restart).await.is_err());
    assert!(sessions.stop_requested(&id));
    assert!(!sessions.views()[0].restarting);
    sessions.finish_cancelled_preparation(&id);
    assert!(sessions.successor(&id).is_none());
    assert!(sessions.remove(&id).is_ok());
}

#[cfg(test)]
#[tokio::test]
async fn ended_game_still_checks_restart_safety() {
    let sessions = Sessions::default();
    let id = sessions.admit_room("test", "test", false).unwrap().unwrap();
    sessions.set_relaunch(&id, Relaunch::Solo { version_id: "test".into() });
    sessions.mark_exited(&id, None);
    sessions.begin_close();
    let result = restart_with(&sessions, &id, |_| async { panic!("unexpected relaunch") }).await;
    assert!(result.unwrap_err().to_string().contains("关闭"));
    assert!(!sessions.views()[0].restarting);
}
