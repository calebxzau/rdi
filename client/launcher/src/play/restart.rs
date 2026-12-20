//! Restarting a game from the 游戏 menu or the launcher MCP: the game is asked to close (killed
//! after a while), then started the way it was started before. The new game takes the old one's
//! place in the list and the old log goes. No Slint types.
use super::room::{self, RoomDeps};
use super::{Admitted, Relaunch, Sessions};
use anyhow::{Context, Result, bail};
use std::process::Child;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long a game asked to close may take before it is killed.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long to wait for confirmed exit before cancelling a restart.
const KILL_TIMEOUT: Duration = Duration::from_secs(5);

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
    let (relaunch, alive) = sessions.begin_restart(id)?;
    let started = async {
        if alive {
            stop_and_wait(sessions, id).await?;
        }
        anyhow::ensure!(
            !sessions.session_alive(id),
            "请等待游戏退出后再试"
        );
        start_again(api, deps, relaunch, window, on_link).await
    }
    .await;
    match started {
        Ok(new) => {
            sessions.replace(id, &new);
            Ok(new)
        }
        Err(error) => {
            tracing::warn!(error = %format!("{error:#}"), "重新启动游戏失败");
            sessions.end_restart(id);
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

/// Asks the game to close and waits for its process, killing it when it takes too long.
async fn stop_and_wait(sessions: &Sessions, id: &str) -> Result<()> {
    let child = sessions.child(id);
    sessions.stop(id, false)?;
    let Some(child) = child else {
        let deadline = Instant::now() + CLOSE_TIMEOUT;
        while sessions.session_alive(id) {
            if Instant::now() >= deadline {
                bail!("游戏还未停止，已取消重新启动");
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        return Ok(());
    };
    tokio::task::spawn_blocking(move || {
        if !wait_exit(&child, CLOSE_TIMEOUT) {
            tracing::warn!("游戏没有按时结束，改为强制结束");
            super::kill(&child, true);
            if !wait_exit(&child, KILL_TIMEOUT) {
                anyhow::bail!("游戏进程仍未结束，已取消重新启动");
            }
        }
        Ok::<_, anyhow::Error>(())
    })
    .await
    .context("等待游戏结束失败")??;
    sessions.mark_exited(id, Some("已停止".into()));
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
            let msid = api.msid.clone().context("请先在玩家信息里绑定微软账号")?;
            let resolver = crate::msa_play::Resolver::new(api.http.clone());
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
