use super::super::election::Election;
use crate::tasks::Cancellation;
use anyhow::{Context, Result, ensure};
use rdi_dm::client::takeover::Lease;
use std::{
    sync::mpsc,
    time::{Duration, Instant},
};
use tokio::{runtime::Handle, task::JoinHandle};
use uuid::Uuid;

const LIMIT: Duration = Duration::from_secs(300);

enum Command {
    Verify(mpsc::SyncSender<Result<()>>),
    Finish { registered: bool },
}

/// The worker owns the lease even while a recovery dialog is open. It never
/// holds a cache lock or the game session mutex.
pub(super) struct Guard {
    pub id: Uuid,
    pub lost: Cancellation,
    command: mpsc::Sender<Command>,
    worker: JoinHandle<Result<()>>,
}

impl Guard {
    pub fn start(lease: Lease, mut http: Election) -> Self {
        let id = lease.claim_id();
        let (command, receiver) = mpsc::channel();
        let lost = Cancellation::default();
        let flag = lost.clone();
        let worker = tokio::task::spawn_blocking(move || {
            let result = supervise(lease, &mut http, receiver, &flag);
            flag.cancel();
            result
        });
        Self {
            id,
            lost,
            command,
            worker,
        }
    }

    pub fn active(&self) -> Result<()> {
        ensure!(
            !self.lost.cancelled() && !self.worker.is_finished(),
            "接管资格已失效"
        );
        Ok(())
    }

    pub fn verify(&self, stop: &Cancellation) -> Result<()> {
        stop.check()?;
        self.active()?;
        let (tx, rx) = mpsc::sync_channel(1);
        self.command
            .send(Command::Verify(tx))
            .map_err(|_| anyhow::anyhow!("接管租约已结束"))?;
        loop {
            stop.check()?;
            self.active()?;
            match rx.recv_timeout(Duration::from_millis(50)) {
                Ok(result) => return result,
                Err(mpsc::RecvTimeoutError::Disconnected) => anyhow::bail!("接管租约已结束"),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
        }
    }

    pub fn finish(self, registered: bool) -> Result<()> {
        let _ = self.command.send(Command::Finish { registered });
        Handle::current()
            .block_on(self.worker)
            .context("接管续租任务中断")?
    }
}

fn supervise(
    mut lease: Lease,
    http: &mut Election,
    commands: mpsc::Receiver<Command>,
    lost: &Cancellation,
) -> Result<()> {
    let deadline = Instant::now() + LIMIT;
    let check = || {
        ensure!(Instant::now() < deadline, "接管等待已超时");
        Ok(())
    };
    let result = loop {
        let timeout = lease
            .renew_in()
            .min(deadline.saturating_duration_since(Instant::now()));
        let reply = match commands.recv_timeout(timeout) {
            Ok(Command::Finish { registered: true }) => return Ok(()),
            Ok(Command::Finish { registered: false })
            | Err(mpsc::RecvTimeoutError::Disconnected) => break Ok(()),
            Ok(Command::Verify(reply)) => Some(reply),
            Err(mpsc::RecvTimeoutError::Timeout) => None,
        };
        let mut renewal = check().and_then(|_| lease.renew(http, &check));
        for delay in [200, 500, 1000] {
            if !renewal
                .as_ref()
                .is_err_and(super::super::transport::transient)
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(delay));
            renewal = check().and_then(|_| lease.renew(http, &check));
        }
        if let Some(reply) = reply {
            let _ = reply.send(
                renewal
                    .as_ref()
                    .map(|_| ())
                    .map_err(|error| anyhow::anyhow!("{error:#}")),
            );
        }
        if let Err(error) = renewal {
            break Err(error);
        }
    };
    lost.cancel();
    let released = lease.release(http);
    if let Err(error) = &released {
        tracing::warn!(%error, "本机房间接管资格释放失败");
    }
    result.and(released)
}
