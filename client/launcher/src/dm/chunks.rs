use super::{identity::Identity, remote::Http};
use crate::tasks::Cancellation;
use anyhow::{Context, Result, bail, ensure};
use rdi_dm::client::{
    remote::{Failure, Session, Transport},
    sync_chunks::{Action, Change, Controller, Key, Outcome, ResultState, Snapshot},
};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Default)]
pub(crate) struct Chunks {
    controller: Option<Controller>,
    pending: Option<Mutation>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Request {
    dm_session_id: Uuid,
    operation_id: Uuid,
    host_id: Uuid,
    session_id: Uuid,
    expected_revision: Option<i64>,
    player_id: Option<Uuid>,
    chunk: Option<Key>,
}

#[derive(PartialEq)]
struct Mutation {
    action: Action,
    revision: i64,
    player: Uuid,
    key: Key,
}

impl Chunks {
    pub(crate) fn run(
        &mut self,
        identity: &Identity,
        session: Session,
        method: &str,
        body: &Value,
        stop: &Cancellation,
    ) -> Result<Value> {
        let mut http = Http::new(identity.clone(), &identity.origin, Some(session))?;
        self.execute(&mut http, session, method, body, &|| stop.check())
    }

    fn execute(
        &mut self,
        http: &mut impl Transport,
        session: Session,
        method: &str,
        body: &Value,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<Value> {
        let request: Request = serde_json::from_value(body.clone())?;
        ensure!(
            request.dm_session_id.get_version_num() == 7
                && request.operation_id.get_version_num() == 7
                && request.host_id == session.host
                && request.session_id == session.session,
            "区块标记会话或操作编号无效"
        );
        check()?;
        if self.controller.is_none() {
            self.controller = Some(Controller::new(session)?);
        }
        let controller = self.controller.as_mut().unwrap();
        if method == "dm.chunks.get" {
            ensure!(
                request.expected_revision.is_none()
                    && request.player_id.is_none()
                    && request.chunk.is_none(),
                "读取标记列表时不能提交修改"
            );
            if controller.rebind(session)? {
                self.pending = None;
                tracing::warn!("切换网关时仍有未确认的区块标记");
            }
            if self.pending.is_some() {
                if controller.reconcile(http, session, check)? != ResultState::RetryPending {
                    self.pending = None;
                }
            } else if let Err(error) = controller.load(http, session, check) {
                return failure(error);
            }
            return Ok(snapshot(controller.current().context("缺少区块标记列表")?));
        }
        let mut mutation = Mutation {
            action: match method {
                "dm.chunks.add" => Action::Add,
                "dm.chunks.remove" => Action::Remove,
                _ => bail!("未知的区块标记操作"),
            },
            revision: request.expected_revision.context("缺少标记列表版本")?,
            player: request.player_id.context("缺少标记玩家")?,
            key: request.chunk.context("缺少区块坐标")?,
        };
        if controller.current().map(|s| s.revision) != Some(mutation.revision) {
            return failure(Failure::rejected("RevisionConflict", "标记列表版本已变化"));
        }
        if mutation.action == Action::Remove
            && mutation.player == session.account
            && controller
                .current()
                .and_then(|s| s.chunks.get(&mutation.key))
                .is_some_and(|owner| *owner != session.account)
        {
            mutation.action = Action::RemoveAsOwner;
        }
        let result = if let Some(pending) = &self.pending {
            ensure!(*pending == mutation, "请先确认上一项区块标记操作");
            controller.retry_pending(http, session, check)
        } else {
            let change = Change {
                action: mutation.action,
                player: mutation.player,
                key: mutation.key.clone(),
            };
            controller.mutate(http, session, change, check)
        };
        match result {
            Ok(ResultState::Accepted(outcome)) => {
                self.pending = None;
                let mut reply = snapshot(controller.current().context("缺少区块标记列表")?);
                reply["outcome"] = json!(match outcome {
                    Outcome::Added => "Added",
                    Outcome::AlreadyPresent => "AlreadyPresent",
                    Outcome::Removed => "Removed",
                    Outcome::AlreadyAbsent => "AlreadyAbsent",
                });
                Ok(reply)
            }
            Ok(ResultState::Reconciled { .. }) => {
                self.pending = None;
                // The game confirms the player's intent against a fresh list.
                bail!("标记列表已更新，请重新核对操作结果")
            }
            Ok(ResultState::RetryPending) => {
                self.pending = Some(mutation);
                bail!("区块标记结果待确认")
            }
            Err(error @ Failure::Unknown(_)) => {
                self.pending = Some(mutation);
                Err(error.into())
            }
            Err(error) => {
                self.pending = None;
                failure(error)
            }
        }
    }
}

fn failure(error: Failure) -> Result<Value> {
    match error {
        Failure::Rejected { reason, message } => Ok(json!({"reason": reason, "message": message})),
        other => Err(other.into()),
    }
}

fn snapshot(current: &Snapshot) -> Value {
    let chunks = current
        .chunks
        .iter()
        .map(|(key, owner)| {
            json!({
                "dimensionId": key.dimension_id,
                "chunkX": key.chunk_x,
                "chunkZ": key.chunk_z,
                "ownerId": owner,
            })
        })
        .collect::<Vec<_>>();
    json!({
        "revision": current.revision,
        "limits": {"maxTotal": current.max_total},
        "chunks": chunks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rdi_dm::client::remote::{Auth, Body, Method, Request as HttpRequest, Response};

    #[derive(Default)]
    struct Server {
        writes: Vec<Value>,
        reads: usize,
        existing_owner: Option<Uuid>,
    }

    impl Transport for Server {
        fn send(
            &mut self,
            request: HttpRequest<'_>,
            _: &dyn Fn() -> Result<()>,
        ) -> Result<Response, Failure> {
            let mut data = json!({"revision":4,"chunks":[],"limits":{"maxTotal":1}});
            if request.method == Method::Get {
                self.reads += 1;
                if let Some(owner) = self.existing_owner {
                    data["chunks"] = json!([{
                        "dimensionId":"minecraft:overworld","chunkX":-3,"chunkZ":8,"ownerId":owner
                    }]);
                }
            } else {
                let Body::Json(body) = request.body else {
                    panic!("missing mutation")
                };
                self.writes.push(body.clone());
                if let Auth::Api(_) = request.auth {
                    assert_eq!(request.method, Method::Delete);
                    assert!(request.path.ends_with("/owner/sync-chunks"));
                    assert!(body.get("sessionId").is_none());
                    assert!(body.get("playerId").is_none());
                    self.existing_owner = None;
                    data["revision"] = json!(5);
                    data["outcome"] = json!("Removed");
                    return Ok(Response {
                        status: 200,
                        body: json!({"code":0,"data":data}),
                        retry_after: None,
                    });
                }
                if self.writes.len() == 1 {
                    return Err(Failure::Unknown(anyhow::anyhow!("lost reply")));
                }
                data["revision"] = json!(5);
                data["outcome"] = json!("Added");
                let mut entry = body["chunk"].clone();
                entry["ownerId"] = body["playerId"].clone();
                data["chunks"] = json!([entry]);
            }
            Ok(Response {
                status: 200,
                body: json!({"code":0,"data":data}),
                retry_after: None,
            })
        }
    }

    #[test]
    fn only_the_launching_account_can_request_creator_moderation() -> Result<()> {
        let session = Session {
            account: Uuid::now_v7(),
            host: Uuid::now_v7(),
            session: Uuid::now_v7(),
        };
        let mut body = json!({
            "dmSessionId": Uuid::now_v7(), "operationId": Uuid::now_v7(),
            "hostId": session.host, "sessionId": session.session,
        });
        let mut server = Server {
            existing_owner: Some(Uuid::now_v7()),
            ..Server::default()
        };
        let mut chunks = Chunks::default();
        let mut call = |method: &str, body: &Value| {
            chunks.execute(&mut server, session, method, body, &|| Ok(()))
        };
        call("dm.chunks.get", &body)?;
        body["expectedRevision"] = json!(4);
        body["chunk"] = json!({"dimensionId":"minecraft:overworld","chunkX":-3,"chunkZ":8});
        body["playerId"] = json!(Uuid::now_v7());
        assert_eq!(call("dm.chunks.remove", &body)?["reason"], "OwnedByOther");
        body["playerId"] = json!(session.account);
        assert_eq!(call("dm.chunks.add", &body)?["reason"], "OwnedByOther");
        assert_eq!(call("dm.chunks.remove", &body)?["outcome"], "Removed");
        assert_eq!(server.writes.len(), 1);
        Ok(())
    }

    #[test]
    fn frozen_retry_requires_a_fresh_read_and_the_original_request() -> Result<()> {
        let session = Session {
            account: Uuid::now_v7(),
            host: Uuid::now_v7(),
            session: Uuid::now_v7(),
        };
        let read = json!({
            "dmSessionId": Uuid::now_v7(), "operationId": Uuid::now_v7(),
            "hostId": session.host, "sessionId": session.session,
        });
        let mut add = read.clone();
        add["expectedRevision"] = json!(4);
        add["playerId"] = json!(session.account);
        add["chunk"] = json!({"dimensionId":"minecraft:overworld","chunkX":-3,"chunkZ":8});
        let mut chunks = Chunks::default();
        let mut server = Server::default();
        let mut call = |method: &str, body: &Value| {
            chunks.execute(&mut server, session, method, body, &|| Ok(()))
        };
        assert_eq!(call("dm.chunks.get", &read)?["revision"], 4);
        assert!(call("dm.chunks.add", &add).is_err());
        assert_eq!(call("dm.chunks.get", &read)?["revision"], 4);
        assert!(call("dm.chunks.remove", &add).is_err());
        assert_eq!(call("dm.chunks.add", &add)?["outcome"], "Added");
        assert_eq!(call("dm.chunks.add", &add)?["reason"], "RevisionConflict");
        add["expectedRevision"] = json!(5);
        add["playerId"] = json!(Uuid::now_v7());
        assert_eq!(call("dm.chunks.remove", &add)?["reason"], "OwnedByOther");
        add["chunk"]["chunkZ"] = json!(9);
        assert_eq!(call("dm.chunks.add", &add)?["reason"], "TotalLimitReached");
        assert_eq!(server.reads, 4);
        assert_eq!(server.writes.len(), 2);
        assert_eq!(server.writes[0], server.writes[1]);
        Ok(())
    }
}
