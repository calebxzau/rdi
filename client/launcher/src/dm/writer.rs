//! One managed DM attachment owns disk and network writes. The supervisor
//! serializes these operations and runs them on a blocking worker.
use super::{election::Election, identity::Identity, remote::Http};
use crate::tasks::Cancellation;
use anyhow::{Context, Result, ensure};
use rdi_dm::{
    client::{
        builder::Sealed,
        cache::{CachePaths, SessionState, WorldPool},
        create::Creation,
        remote::{self, Failure, Session},
        submit::{self, FinalBudget},
    },
    wire::Version,
};
use serde_json::{Value, json};
use std::{path::Path, time::Duration};
use uuid::Uuid;

#[cfg(test)]
mod tests;

struct Registration {
    paths: CachePaths,
    base: Version,
    session: Option<Session>,
    upload_dictionary: bool,
}

#[derive(Default)]
pub(crate) struct Writer {
    creation: Option<Uuid>,
    installed: Option<(Uuid, Uuid)>,
    registration: Option<Registration>,
    takeover: Option<Uuid>,
    unsettled: bool,
    leaving: Option<Session>,
    final_upload: Option<(Version, FinalBudget)>,
}

fn pool(paths: CachePaths, stop: &Cancellation) -> Result<WorldPool> {
    let stop = stop.clone();
    WorldPool::open(paths, move || stop.cancelled())
}

fn paths(identity: &Identity, root: &Path, host: Uuid) -> Result<CachePaths> {
    ensure!(identity.managed, "当前游戏没有启用启动器托管");
    ensure!(!host.is_nil(), "房间编号无效");
    CachePaths::new(root, &identity.origin, identity.account_id, host)
}

fn http(identity: &Identity, session: Option<Session>) -> Result<Http> {
    ensure!(identity.managed, "当前游戏没有启用启动器托管");
    Http::new(identity.clone(), &identity.origin, session)
}

impl Writer {
    // A replacement session must confirm support before its first upload.
    pub(super) fn upload_dictionary(&self, session: Session) -> bool {
        self.registration.as_ref().is_some_and(|registration| {
            registration.session == Some(session) && registration.upload_dictionary
        })
    }

    pub(crate) fn awaiting_creation(&self, id: Uuid) -> bool {
        self.creation == Some(id)
    }

    pub(crate) fn uncertain(&self) -> bool {
        self.creation.is_some() || self.unsettled
    }

    pub(super) fn confirmed(&self, session: Session) -> Option<Version> {
        self.registration
            .as_ref()
            .filter(|registration| registration.session == Some(session))
            .map(|registration| registration.base)
    }

    pub(crate) fn final_pending(&self) -> bool {
        self.unsettled
            && self
                .final_upload
                .is_some_and(|(_, budget)| !budget.remaining().is_zero())
    }

    pub(crate) fn final_confirmed(&self) -> bool {
        self.final_upload.is_some() && !self.unsettled
    }

    pub(crate) fn create(
        &mut self,
        identity: &Identity,
        root: &Path,
        sealed: &Sealed,
        stop: &Cancellation,
    ) -> Result<Value> {
        ensure!(
            self.creation.is_none() && self.registration.is_none(),
            "已有建房或托管操作"
        );
        let transport = http(identity, None)?;
        let token = stop.clone();
        let creation = Creation::stage(
            root,
            &identity.origin,
            identity.account_id,
            sealed,
            move || token.cancelled(),
        )?;
        self.create_or_resume(identity, root, creation, transport, stop)
    }

    pub(crate) fn resume_creation(
        &mut self,
        identity: &Identity,
        root: &Path,
        request: Uuid,
        stop: &Cancellation,
    ) -> Result<Value> {
        ensure!(
            self.creation.is_none_or(|id| id == request) && self.registration.is_none(),
            "建房请求已切换"
        );
        let transport = http(identity, None)?;
        let token = stop.clone();
        let creation = Creation::resume(
            root,
            &identity.origin,
            identity.account_id,
            request,
            move || token.cancelled(),
        )?;
        self.create_or_resume(identity, root, creation, transport, stop)
    }

    fn create_or_resume(
        &mut self,
        identity: &Identity,
        root: &Path,
        mut creation: Creation,
        mut transport: Http,
        stop: &Cancellation,
    ) -> Result<Value> {
        self.creation = Some(creation.request_id());
        if creation.receipt().is_none() {
            let mut input = creation.open_body()?;
            let len = input.metadata()?.len();
            let mut result = remote::create(
                &mut transport,
                identity.account_id,
                &mut input,
                len,
                &|| stop.check(),
            );
            drop(input);
            if result
                .as_ref()
                .is_err_and(|e| e.reason() == Some("Unauthorized"))
            {
                stop.check()?;
                // Reopen the same verified request only on explicit authentication rejection.
                let mut retry = creation.open_body()?;
                result = remote::create(
                    &mut transport,
                    identity.account_id,
                    &mut retry,
                    len,
                    &|| stop.check(),
                );
            }
            if matches!(result, Err(Failure::Rejected { .. })) {
                self.creation = None;
            }
            creation.accept(result?)?;
        }
        let receipt = creation.receipt().context("缺少建房回执")?;
        let mut election = Election::new(identity.clone(), receipt.host)?;
        let pool = pool(creation.paths(root)?, stop)?;
        let version = election.owner_version(&|| stop.check())?;
        creation.publish(&pool, version, true)?;
        Ok(json!({"hostId":receipt.host,"confirmed":version}))
    }

    pub(crate) fn install_creation(
        &mut self,
        identity: &Identity,
        root: &Path,
        request: Uuid,
        host: Uuid,
        stop: &Cancellation,
    ) -> Result<Value> {
        ensure!(
            (self.awaiting_creation(request) || self.installed == Some((request, host)))
                && self.registration.is_none(),
            "建房请求已切换"
        );
        let paths = paths(identity, root, host)?;
        let token = stop.clone();
        let creation = Creation::resume(
            root,
            &identity.origin,
            identity.account_id,
            request,
            move || token.cancelled(),
        )?;
        ensure!(creation.paths(root)? == paths, "建房回执与本地副本不符");
        let pool = pool(paths, stop)?;
        let mut election = Election::new(identity.clone(), host)?;
        let confirmed =
            creation.install_copy(&pool, || election.owner_version(&|| stop.check()))?;
        self.creation = None;
        self.installed = Some((request, host));
        Ok(json!({"hostId":host,"confirmed":confirmed}))
    }

    pub(crate) fn set_takeover(&mut self, host: Uuid) {
        self.takeover = Some(host);
        self.registration = None;
    }

    pub(crate) fn disconnected(&mut self, session: Session) {
        if self
            .registration
            .as_ref()
            .is_some_and(|registration| registration.session == Some(session))
        {
            self.registration = None;
            self.leaving = None;
        }
    }

    /// Ask visitors to wait for the final save before the game disconnects them.
    pub(crate) fn leaving(
        &mut self,
        identity: &Identity,
        session: Session,
        stop: &Cancellation,
    ) -> Result<()> {
        ensure!(
            self.registration.as_ref().and_then(|r| r.session) == Some(session),
            "网关会话已切换"
        );
        if self.leaving != Some(session) {
            let mut transport = http(identity, Some(session))?;
            remote::leaving(&mut transport, session, &|| stop.check())?;
            self.leaving = Some(session);
        }
        Ok(())
    }

    /// Only the pre-registration host query may establish this base. Session
    /// routes become available after the gateway acknowledges registration.
    pub(crate) fn registration(
        &mut self,
        identity: &Identity,
        root: &Path,
        host: Uuid,
        stop: &Cancellation,
    ) -> Result<Version> {
        ensure!(self.creation.is_none(), "完整本机副本尚未安装");
        self.registration = None;
        let paths = paths(identity, root, host)?;
        let pool = pool(paths.clone(), stop)?;
        let meta = pool.read_session_meta()?.context("缺少本机房间记录")?;
        self.unsettled = self.final_upload.is_some()
            || meta.pending_upload.is_some()
            || meta.state == SessionState::FinalSaveFailed;
        let mut election = Election::new(identity.clone(), host)?;
        let authority = if self.takeover == Some(host) {
            election.offline_version(&|| stop.check())?
        } else {
            election.owner_version(&|| stop.check())?
        };
        let base = if let Some((target, budget)) = self.final_upload {
            let base = submit::final_registration_base(&pool, authority, target, budget)?;
            self.unsettled = base != target;
            base
        } else {
            submit::registration_base(&pool, authority)?
        };
        self.registration = Some(Registration {
            paths,
            base,
            session: None,
            upload_dictionary: false,
        });
        Ok(base)
    }

    pub(crate) fn ready_checked(
        &mut self,
        identity: &Identity,
        root: &Path,
        session: Session,
        gateway_base: Version,
        stop: &Cancellation,
    ) -> Result<Version> {
        session.validate()?;
        let registration = self.registration.as_mut().context("房间尚未登记")?;
        ensure!(
            registration.paths == paths(identity, root, session.host)?
                && identity.account_id == session.account
                && registration.base == gateway_base
                && registration.session.is_none(),
            "网关注册或存档基准已切换"
        );
        let mut transport = http(identity, Some(session))?;
        let pool = pool(registration.paths.clone(), stop)?;
        let ready = submit::ready(&pool, session, registration.base)?;
        let version = if let Some((target, budget)) = self.final_upload {
            ensure!(registration.base != target, "最终存档已确认");
            let version = ready.finish_final(&mut transport, budget)?;
            ensure!(version == target, "最终存档回执与采集目标不符");
            version
        } else {
            ready.resume_pending(
                &mut transport,
                FinalBudget::from_remaining(Duration::from_secs(20)),
            )?
        };
        let meta = pool.read_session_meta()?.context("缺少本机房间记录")?;
        ensure!(
            meta.last_confirmed == version
                && meta.pending_upload.is_none()
                && (self.final_upload.is_none() || meta.state == SessionState::Clean),
            "挂起存档尚未结算"
        );
        registration.base = version;
        registration.session = Some(session);
        registration.upload_dictionary = transport.upload_dictionary;
        self.takeover = None;
        self.unsettled = meta.state == SessionState::FinalSaveFailed;
        Ok(version)
    }

    pub(crate) fn checkpoint(
        &mut self,
        identity: &Identity,
        root: &Path,
        session: Session,
        sealed: &Sealed,
        remaining: Option<Duration>,
        stop: &Cancellation,
    ) -> Result<Version> {
        let budget = remaining.map(FinalBudget::from_remaining);
        let registration = self.registration.as_mut().context("房间尚未登记")?;
        ensure!(
            registration.paths == paths(identity, root, session.host)?
                && registration.session == Some(session),
            "网关会话已切换"
        );
        let mut transport = http(identity, Some(session))?;
        let pool = pool(registration.paths.clone(), stop)?;
        let ready = submit::ready(&pool, session, registration.base)?;
        self.unsettled = true;
        submit::stage(&pool, sealed, budget.is_some())?;
        let version = if let Some(budget) = budget {
            self.final_upload = Some((sealed.target().version()?, budget));
            #[cfg(test)]
            if root.join("stall-final-upload").is_file() {
                std::thread::sleep(budget.remaining());
            }
            ensure!(!budget.remaining().is_zero(), "最终存档上传已超时");
            if self.leaving != Some(session) {
                if let Err(error) = remote::leaving(&mut transport, session, &|| {
                    stop.check()?;
                    ensure!(!budget.remaining().is_zero(), "最终存档上传已超时");
                    Ok(())
                }) {
                    tracing::warn!(%error, "房间退出通知未确认，继续核对最终存档");
                }
            }
            ready.finish_final(&mut transport, budget)?
        } else {
            ready.submit_periodic(&mut transport)?
        };
        ensure!(
            version == sealed.target().version()?,
            "房间存档回执与采集目标不符"
        );
        registration.base = version;
        registration.upload_dictionary = transport.upload_dictionary;
        self.unsettled = false;
        Ok(version)
    }

    /// A timeout may leave the periodic packet on disk while the tunnel stays
    /// ready. Settle that exact packet before the game freezes another base.
    pub(crate) fn before_capture(
        &mut self,
        identity: &Identity,
        root: &Path,
        session: Session,
        stop: &Cancellation,
    ) -> Result<Version> {
        let registration = self.registration.as_mut().context("房间尚未登记")?;
        ensure!(
            registration.paths == paths(identity, root, session.host)?
                && registration.session == Some(session),
            "网关会话已切换"
        );
        let pool = pool(registration.paths.clone(), stop)?;
        let meta = pool.read_session_meta()?.context("缺少本机房间记录")?;
        ensure!(meta.state == SessionState::Hosting, "房间已进入最终保存");
        if meta.pending_upload.is_none()
            && registration.base == meta.last_confirmed
            && !self.unsettled
        {
            return Ok(registration.base);
        }
        self.unsettled = true;
        let mut transport = http(identity, Some(session))?;
        let ready = submit::ready(&pool, session, meta.last_confirmed)?;
        let version = if meta.pending_upload.is_some() {
            ensure!(
                meta.last_confirmed == registration.base,
                "本机存档基准已切换"
            );
            ready.submit_periodic(&mut transport)?
        } else {
            // Metadata may already have advanced when cleanup was interrupted.
            let receipt = remote::status(&mut transport, session, &|| stop.check())?;
            let submit::Reconciled::Confirmed(version) = ready.reconcile(receipt, false)? else {
                anyhow::bail!("房间存档尚未确认")
            };
            version
        };
        registration.base = version;
        registration.upload_dictionary = transport.upload_dictionary;
        self.unsettled = false;
        Ok(version)
    }

    pub(crate) fn save_failed(
        &mut self,
        identity: &Identity,
        root: &Path,
        host: Uuid,
        stop: &Cancellation,
    ) -> Result<()> {
        let pool = pool(paths(identity, root, host)?, stop)?;
        self.unsettled = true;
        submit::save_failed(&pool)
    }
}
