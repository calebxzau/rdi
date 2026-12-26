//! Exercise one authenticated gateway session against the isolated live service.
use crate::dm::{identity::Identity, remote::Http};
use anyhow::{Context, Result, bail, ensure};
use rdi_dm::{
    client::{
        builder::Sealed,
        cache::{SessionState, WorldPool},
        remote::{self, Failure, Method, Receipt, Session, Transport},
        submit::{self, FinalBudget, Reconciled},
        sync_chunks::{Action, Change, Controller, Key, Outcome, ResultState},
    },
    wire::Version,
};
use std::time::Duration;

struct UploadProbe {
    http: Http,
    target: Version,
    drop_reply: bool,
    discarded: bool,
    posts: usize,
}

impl Transport for UploadProbe {
    fn send(
        &mut self,
        request: remote::Request<'_>,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<remote::Response, Failure> {
        if request.method != Method::Post || !request.path.ends_with("/world-checkpoint/upload") {
            return self.http.send(request, check);
        }
        self.posts += 1;
        if self.posts != 1 {
            return Err(Failure::rejected(
                "UnexpectedReplay",
                "duplicate checkpoint POST",
            ));
        }
        let response = self.http.send(request, check)?;
        if self.drop_reply && response.status == 200 && response.body["code"] == 0 {
            let accepted: Version = serde_json::from_value(response.body["data"].clone())
                .map_err(|error| Failure::Unknown(error.into()))?;
            if accepted != self.target {
                return Err(Failure::rejected(
                    "WrongReceipt",
                    "unexpected checkpoint version",
                ));
            }
            self.discarded = true;
            return Err(Failure::Unknown(anyhow::anyhow!(
                "discarded successful checkpoint reply"
            )));
        }
        Ok(response)
    }
}

pub(super) fn commit(
    identity: Identity,
    pool: &WorldPool,
    session: Session,
    sealed: &Sealed,
    final_upload: bool,
) -> Result<()> {
    let paths = pool.paths();
    ensure!(paths.origin() == identity.origin && paths.account() == session.account);
    ensure!(paths.host() == session.host && sealed.target().host == session.host);
    let base = pool
        .current(true)?
        .context("missing verified checkpoint base")?
        .version()?;
    let target = sealed.target().version()?;
    let mut transport = UploadProbe {
        http: Http::new(identity, paths.origin(), Some(session))?,
        target,
        drop_reply: !final_upload,
        discarded: false,
        posts: 0,
    };
    let check = || pool.active();
    let before = remote::status(&mut transport, session, &check)?;
    ensure!(before.version == base, "checkpoint base changed");
    let ready = submit::ready(pool, session, base)?;
    submit::stage(pool, sealed, final_upload)?;
    let expected = Receipt {
        version: target,
        upload_sha1: Some(sealed.digest()),
    };
    if final_upload {
        let budget = FinalBudget::from_remaining(Duration::from_secs(20));
        remote::leaving(&mut transport, session, &check)?;
        ensure!(ready.finish_final(&mut transport, budget)? == target);
    } else {
        let Reconciled::Upload(request) = ready.reconcile(before, false)? else {
            bail!("expected a pending periodic checkpoint");
        };
        let mut body = request.open_body()?;
        let len = body.metadata()?.len();
        let result = remote::upload(
            &mut transport,
            request.session(),
            &mut body,
            len,
            request.sha1(),
            request.target(),
            &check,
        );
        drop(body);
        ensure!(
            transport.discarded && matches!(result, Err(Failure::Unknown(_))),
            "periodic reply was not lost"
        );
        let receipt = remote::status(&mut transport, session, &check)?;
        ensure!(receipt == expected, "periodic upload receipt mismatch");
        ensure!(matches!(
            submit::ready(pool, session, base)?.reconcile(receipt, false)?,
            Reconciled::Confirmed(version) if version == target
        ));
    }
    ensure!(transport.posts == 1, "expected exactly one checkpoint POST");
    ensure!(remote::status(&mut transport, session, &check)? == expected);
    ensure!(pool.current(true)?.as_ref() == Some(sealed.target()));
    let meta = pool
        .read_session_meta()?
        .context("missing checkpoint metadata")?;
    let expected_state = if final_upload {
        SessionState::Clean
    } else {
        SessionState::Hosting
    };
    ensure!(meta.last_confirmed == target && meta.pending_upload.is_none());
    ensure!(meta.state == expected_state && !paths.hosting().join("pending-upload").exists());
    println!(
        "checkpoint {:?} {target:?} posts={}",
        meta.state, transport.posts
    );
    Ok(())
}

pub(super) fn chunks(identity: Identity, session: Session) -> Result<()> {
    let origin = identity.origin.clone();
    let mut http = Http::new(identity, &origin, Some(session))?;
    let mut current = Controller::new(session)?;
    let mut stale = Controller::new(session)?;
    let initial = current.load(&mut http, session, &|| Ok(()))?.clone();
    ensure!(stale.load(&mut http, session, &|| Ok(()))? == &initial);
    ensure!(
        initial.chunks.len() < initial.max_total,
        "no free test sync chunk"
    );
    let key = (0..=i32::MAX)
        .map(|x| Key {
            dimension_id: "minecraft:overworld".into(),
            chunk_x: x,
            chunk_z: -1,
        })
        .find(|key| !initial.chunks.contains_key(key))
        .context("no unused test sync chunk")?;
    let change = |action| Change {
        player: session.account,
        key: key.clone(),
        action,
    };
    let test = (|| -> Result<()> {
        let added = current.mutate(&mut http, session, change(Action::Add), &|| Ok(()))?;
        ensure!(added == ResultState::Accepted(Outcome::Added));
        let mut marked = initial.clone();
        marked.revision += 1;
        marked.chunks.insert(key.clone(), session.account);
        ensure!(current.load(&mut http, session, &|| Ok(()))? == &marked);
        let duplicate = current.mutate(&mut http, session, change(Action::Add), &|| Ok(()))?;
        ensure!(duplicate == ResultState::Accepted(Outcome::AlreadyPresent));
        marked.revision += 1;
        ensure!(current.load(&mut http, session, &|| Ok(()))? == &marked);
        let conflict = stale.mutate(&mut http, session, change(Action::Remove), &|| Ok(()));
        ensure!(matches!(conflict, Err(error) if error.reason() == Some("RevisionConflict")));
        ensure!(stale.current().is_none());
        ensure!(current.load(&mut http, session, &|| Ok(()))? == &marked);
        Ok(())
    })();
    // Even when a check fails, only remove the newly selected, owner-bound key.
    let snapshot = current.load(&mut http, session, &|| Ok(()))?;
    if snapshot.chunks.get(&key) == Some(&session.account) {
        let removed = current.mutate(&mut http, session, change(Action::Remove), &|| Ok(()))?;
        ensure!(removed == ResultState::Accepted(Outcome::Removed));
    }
    let restored = current.load(&mut http, session, &|| Ok(()))?;
    ensure!(restored.chunks == initial.chunks && restored.max_total == initial.max_total);
    test?;
    ensure!(initial.revision.checked_add(3) == Some(restored.revision));
    println!(
        "sync chunks restored at revision {} after duplicate and stale requests",
        restored.revision
    );
    Ok(())
}
