use super::*;
use serde_json::Value;
use std::collections::VecDeque;

struct Script {
    session: Session,
    responses: VecDeque<(Method, Option<Value>, Result<Value, Failure>)>,
}

impl Script {
    fn new() -> Self {
        Self {
            session: Session {
                host: Uuid::now_v7(),
                account: Uuid::now_v7(),
                session: Uuid::now_v7(),
            },
            responses: VecDeque::new(),
        }
    }

    fn load(&mut self, data: Value) {
        self.responses.push_back((Method::Get, None, Ok(data)));
    }

    fn write(&mut self, change: &Change, revision: i64, data: Result<Value, Failure>) {
        let method = match change.action {
            Action::Add => Method::Put,
            Action::Remove | Action::RemoveAsOwner => Method::Delete,
        };
        let mut request = json!({"expectedRevision":revision, "chunk": change.key});
        if change.action != Action::RemoveAsOwner {
            request["sessionId"] = json!(self.session.session);
            request["playerId"] = json!(change.player);
        }
        self.responses.push_back((method, Some(request), data));
    }
}

impl Transport for Script {
    fn send(
        &mut self,
        request: Request<'_>,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<remote::Response, Failure> {
        check().map_err(Failure::Unknown)?;
        let (method, body, data) = self.responses.pop_front().expect("unexpected request");
        let route = if matches!(request.auth, Auth::Api(_)) {
            "owner/sync-chunks"
        } else {
            "sync-chunks"
        };
        assert_eq!(
            request.path,
            format!("/hosts/{}/{route}", self.session.host)
        );
        assert_eq!(request.method, method);
        match request.body {
            Body::Empty => {
                assert_eq!(request.auth, Auth::Session(self.session.session));
                assert!(body.is_none());
            }
            Body::Json(json) => {
                if json.get("sessionId").is_some() {
                    assert_eq!(request.auth, Auth::Mutation);
                } else {
                    assert_eq!(request.auth, Auth::Api(self.session.account));
                    assert_eq!(request.method, Method::Delete);
                }
                assert_eq!(*json, body.unwrap());
            }
            _ => panic!("unexpected binary payload"),
        }
        Ok(remote::Response {
            status: 200,
            body: json!({"code":0,"data":data?}),
            retry_after: None,
        })
    }
}

fn change(action: Action, player: Uuid) -> Change {
    Change {
        action,
        player,
        key: Key {
            dimension_id: "test:custom/world".into(),
            chunk_x: -3,
            chunk_z: 17,
        },
    }
}

fn snapshot(revision: i64, owner: Option<Uuid>) -> Value {
    let chunks = owner.map(|owner| json!({"dimensionId":"test:custom/world", "chunkX":-3, "chunkZ":17, "ownerId":owner})).into_iter().collect::<Vec<_>>();
    json!({"revision":revision, "chunks":chunks, "limits":{"maxTotal":1}})
}

#[test]
fn owner_removal_uses_ticket_and_does_not_retry_over_a_replacement() -> Result<()> {
    let mut transport = Script::new();
    let session = transport.session;
    let mut controller = Controller::new(session)?;
    let owner = Uuid::now_v7();
    transport.load(snapshot(1, Some(owner)));
    controller.load(&mut transport, session, &|| Ok(()))?;
    assert_eq!(
        controller
            .mutate(
                &mut transport,
                session,
                change(Action::RemoveAsOwner, owner),
                &|| Ok(())
            )
            .unwrap_err()
            .reason(),
        Some("OwnedByOther")
    );
    let remove = change(Action::RemoveAsOwner, session.account);
    transport.write(
        &remove,
        1,
        Err(Failure::Unknown(anyhow::anyhow!("timeout"))),
    );
    transport.load(snapshot(3, Some(Uuid::now_v7())));
    assert_eq!(
        controller.mutate(&mut transport, session, remove, &|| Ok(()))?,
        ResultState::Reconciled { achieved: false }
    );
    assert!(transport.responses.is_empty());
    Ok(())
}

#[test]
fn duplicate_add_uses_revision_and_quota_is_room_wide() -> Result<()> {
    let mut transport = Script::new();
    let session = transport.session;
    let mut controller = Controller::new(session)?;
    let owner = Uuid::now_v7();
    transport.load(snapshot(1, Some(owner)));
    controller.load(&mut transport, session, &|| Ok(()))?;
    let add = change(Action::Add, owner);
    let mut data = snapshot(2, Some(owner));
    data["outcome"] = json!("AlreadyPresent");
    transport.write(&add, 1, Ok(data));
    assert_eq!(
        controller.mutate(&mut transport, session, add, &|| Ok(()))?,
        ResultState::Accepted(Outcome::AlreadyPresent)
    );
    let other = Uuid::now_v7();
    let remove = change(Action::Remove, other);
    assert_eq!(
        controller
            .mutate(&mut transport, session, remove, &|| Ok(()))
            .unwrap_err()
            .reason(),
        Some("OwnedByOther")
    );
    let mut add = change(Action::Add, other);
    add.key.chunk_x = 4;
    assert_eq!(
        controller
            .mutate(&mut transport, session, add, &|| Ok(()))
            .unwrap_err()
            .reason(),
        Some("TotalLimitReached")
    );
    assert!(transport.responses.is_empty());
    Ok(())
}

#[test]
fn timeout_resolves_through_get_and_retries_only_the_frozen_revision() -> Result<()> {
    let mut transport = Script::new();
    let session = transport.session;
    let mut controller = Controller::new(session)?;
    let owner = Uuid::now_v7();
    transport.load(snapshot(1, Some(owner)));
    controller.load(&mut transport, session, &|| Ok(()))?;
    let remove = change(Action::Remove, owner);
    transport.write(
        &remove,
        1,
        Err(Failure::Unknown(anyhow::anyhow!("timeout"))),
    );
    transport.load(snapshot(1, Some(owner)));
    assert_eq!(
        controller.mutate(&mut transport, session, remove, &|| Ok(()))?,
        ResultState::RetryPending
    );
    transport.load(snapshot(1, Some(owner)));
    transport.write(
        &change(Action::Remove, owner),
        1,
        Err(Failure::Unknown(anyhow::anyhow!("reply lost"))),
    );
    transport.load(snapshot(2, None));
    assert_eq!(
        controller.retry_pending(&mut transport, session, &|| Ok(()))?,
        ResultState::Reconciled { achieved: true }
    );
    assert!(transport.responses.is_empty());
    Ok(())
}

#[test]
fn competing_add_between_recovery_read_and_retry_preserves_the_other_owner() -> Result<()> {
    let mut transport = Script::new();
    let session = transport.session;
    let mut controller = Controller::new(session)?;
    let player = Uuid::now_v7();
    let other = Uuid::now_v7();
    let add = change(Action::Add, player);
    transport.load(snapshot(7, None));
    controller.load(&mut transport, session, &|| Ok(()))?;
    transport.write(
        &add,
        7,
        Err(Failure::Unknown(anyhow::anyhow!("lost response"))),
    );
    transport.load(snapshot(7, None));
    assert_eq!(
        controller.mutate(&mut transport, session, add, &|| Ok(()))?,
        ResultState::RetryPending
    );
    transport.load(snapshot(7, None));
    transport.write(
        &change(Action::Add, player),
        7,
        Err(Failure::rejected(
            "RevisionConflict",
            "another player changed the list",
        )),
    );
    transport.load(snapshot(8, Some(other)));
    assert_eq!(
        controller.retry_pending(&mut transport, session, &|| Ok(()))?,
        ResultState::Reconciled { achieved: false }
    );
    assert_eq!(
        controller.current().unwrap().chunks.values().next(),
        Some(&other)
    );
    assert_eq!(
        controller
            .mutate(
                &mut transport,
                session,
                change(Action::Remove, player),
                &|| Ok(())
            )
            .unwrap_err()
            .reason(),
        Some("OwnedByOther")
    );
    assert!(transport.responses.is_empty());
    Ok(())
}

#[test]
fn stale_session_cannot_apply_a_delayed_reply_or_retry_an_old_operation() -> Result<()> {
    let mut transport = Script::new();
    let session = transport.session;
    let mut controller = Controller::new(session)?;
    transport.load(snapshot(0, None));
    controller.load(&mut transport, session, &|| Ok(()))?;
    let add = change(Action::Add, Uuid::now_v7());
    transport.write(&add, 0, Err(Failure::Unknown(anyhow::anyhow!("timeout"))));
    transport.load(snapshot(0, None));
    assert_eq!(
        controller.mutate(&mut transport, session, add, &|| Ok(()))?,
        ResultState::RetryPending
    );
    assert!(controller.rebind(Session {
        session: Uuid::now_v7(),
        ..session
    })?);
    assert_eq!(
        controller
            .retry_pending(&mut transport, session, &|| Ok(()))
            .unwrap_err()
            .reason(),
        Some("SessionUnavailable")
    );
    assert!(controller.current().is_none());
    assert!(transport.responses.is_empty());
    Ok(())
}

#[test]
fn invalid_snapshots_and_revision_rollback_are_not_installed() -> Result<()> {
    let mut transport = Script::new();
    let session = transport.session;
    let mut controller = Controller::new(session)?;
    let owner = Uuid::now_v7();
    transport.load(snapshot(3, None));
    controller.load(&mut transport, session, &|| Ok(()))?;
    let mut duplicate = snapshot(4, Some(owner));
    let first = duplicate["chunks"][0].clone();
    duplicate["chunks"].as_array_mut().unwrap().push(first);
    let mut obsolete = snapshot(4, None);
    obsolete["ownerUuid"] = json!(owner);
    let mut invalid = snapshot(4, Some(owner));
    invalid["chunks"][0]["dimensionId"] = json!("test:../world");
    for response in [
        duplicate,
        obsolete,
        invalid,
        snapshot(2, None),
        snapshot(3, Some(owner)),
    ] {
        transport.load(response);
        assert!(
            controller
                .load(&mut transport, session, &|| Ok(()))
                .is_err()
        );
    }
    assert_eq!(controller.current().unwrap().revision, 3);
    assert!(controller.current().unwrap().chunks.is_empty());
    Ok(())
}
