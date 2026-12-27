//! Sync-chunk mutations are serialized within one gateway session. A lost
//! reply is reconciled against a fresh snapshot before a frozen retry.
use super::remote::{self, Auth, Body, Failure, Method, Request, Session, Transport};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;
use uuid::Uuid;

#[cfg(test)]
mod tests;

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Key {
    pub dimension_id: String,
    pub chunk_x: i32,
    pub chunk_z: i32,
}

impl Key {
    pub fn validate(&self) -> Result<()> {
        let (namespace, path) = self
            .dimension_id
            .split_once(':')
            .context("missing dimension namespace")?;
        let valid = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b"_-.".contains(&b);
        ensure!(
            !namespace.is_empty()
                && !matches!(namespace, "." | "..")
                && namespace.bytes().all(valid)
                && path.bytes().all(|b| valid(b) || b == b'/')
                && path
                    .split('/')
                    .all(|segment| !matches!(segment, "" | "." | "..")),
            "invalid sync-chunk dimension"
        );
        Ok(())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Snapshot {
    pub revision: i64,
    pub max_total: usize,
    pub chunks: BTreeMap<Key, Uuid>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Entry {
    dimension_id: String,
    chunk_x: i32,
    chunk_z: i32,
    owner_id: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Limits {
    max_total: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Response {
    revision: i64,
    limits: Limits,
    chunks: Vec<Entry>,
    pub outcome: Option<Outcome>,
}

impl Response {
    pub fn snapshot(self) -> Result<Snapshot> {
        ensure!(self.revision >= 0, "negative sync-chunk revision");
        ensure!(
            (1..=i32::MAX as usize).contains(&self.limits.max_total),
            "invalid sync-chunk quota"
        );
        let mut chunks = BTreeMap::new();
        for entry in self.chunks {
            let key = Key {
                dimension_id: entry.dimension_id,
                chunk_x: entry.chunk_x,
                chunk_z: entry.chunk_z,
            };
            key.validate()?;
            let owner = Uuid::parse_str(&entry.owner_id)?;
            ensure!(
                owner.to_string() == entry.owner_id && !owner.is_nil(),
                "invalid sync-chunk owner"
            );
            ensure!(
                chunks.insert(key, owner).is_none(),
                "duplicate sync-chunk coordinates"
            );
        }
        Ok(Snapshot {
            revision: self.revision,
            max_total: self.limits.max_total,
            chunks,
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize)]
pub enum Outcome {
    Added,
    AlreadyPresent,
    Removed,
    AlreadyAbsent,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Action {
    Add,
    Remove,
    /// Delete as the authenticated launching account, subject to the creator check.
    RemoveAsOwner,
}

#[derive(Debug)]
pub struct Change {
    pub action: Action,
    pub player: Uuid,
    pub key: Key,
}

impl Change {
    fn achieved(&self, snapshot: &Snapshot) -> bool {
        let owns = snapshot.chunks.get(&self.key) == Some(&self.player);
        match self.action {
            Action::Add => owns,
            Action::Remove => !owns,
            Action::RemoveAsOwner => !snapshot.chunks.contains_key(&self.key),
        }
    }

    fn validate(&self, snapshot: &Snapshot) -> Result<(), Failure> {
        self.key
            .validate()
            .map_err(|error| Failure::rejected("InvalidRequest", error.to_string()))?;
        if self.player.is_nil() || snapshot.revision == i64::MAX {
            return Err(Failure::rejected(
                "InvalidRequest",
                "invalid sync-chunk player or revision",
            ));
        }
        match snapshot.chunks.get(&self.key) {
            Some(owner) if *owner != self.player && self.action != Action::RemoveAsOwner => Err(
                Failure::rejected("OwnedByOther", "sync chunk belongs to another player"),
            ),
            None if self.action == Action::Add && snapshot.chunks.len() >= snapshot.max_total => {
                Err(Failure::rejected(
                    "TotalLimitReached",
                    "sync-chunk quota reached",
                ))
            }
            _ => Ok(()),
        }
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum ResultState {
    Accepted(Outcome),
    Reconciled {
        achieved: bool,
    },
    /// A fresh GET still shows the original version. Only the exact frozen
    /// request may be retried, by calling retry_pending.
    RetryPending,
}

struct Pending {
    change: Change,
    revision: i64,
}

pub struct Controller {
    session: Session,
    current: Option<Snapshot>,
    pending: Option<Pending>,
}

impl Controller {
    pub fn new(session: Session) -> Result<Self> {
        session.validate()?;
        Ok(Self {
            session,
            current: None,
            pending: None,
        })
    }

    pub fn current(&self) -> Option<&Snapshot> {
        self.current.as_ref()
    }

    /// The caller must report any unresolved previous mutation to the player.
    pub fn rebind(&mut self, session: Session) -> Result<bool> {
        session.validate()?;
        if self.session == session {
            return Ok(false);
        }
        let unresolved = self.pending.is_some();
        *self = Self::new(session)?;
        Ok(unresolved)
    }

    fn check(&self, session: Session) -> Result<(), Failure> {
        if self.session != session {
            return Err(Failure::rejected(
                "SessionUnavailable",
                "stale DM gateway session",
            ));
        }
        Ok(())
    }

    pub fn load(
        &mut self,
        transport: &mut impl Transport,
        session: Session,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<&Snapshot, Failure> {
        self.check(session)?;
        let request = Request::session(session, Method::Get, "sync-chunks");
        let response: Response = remote::parse(remote::send(transport, request, check)?)?;
        let snapshot = response.snapshot().map_err(Failure::Unknown)?;
        if let Some(previous) = &self.current {
            if snapshot.revision < previous.revision
                || (snapshot.revision == previous.revision && snapshot.chunks != previous.chunks)
            {
                return Err(Failure::Unknown(anyhow::anyhow!(
                    "inconsistent sync-chunk revision"
                )));
            }
        }
        Ok(self.current.insert(snapshot))
    }

    pub fn mutate(
        &mut self,
        transport: &mut impl Transport,
        session: Session,
        change: Change,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<ResultState, Failure> {
        self.check(session)?;
        if self.pending.is_some() {
            return Err(Failure::rejected(
                "Pending",
                "a sync-chunk request is awaiting reconciliation",
            ));
        }
        if change.action == Action::RemoveAsOwner && change.player != session.account {
            return Err(Failure::rejected(
                "OwnedByOther",
                "only the launching account can request creator moderation",
            ));
        }
        let current = self
            .current
            .as_ref()
            .ok_or_else(|| Failure::rejected("NotLoaded", "sync chunks are not loaded"))?;
        change.validate(current)?;
        self.pending = Some(Pending {
            change,
            revision: current.revision,
        });
        self.submit(transport, check, false)
    }

    fn submit(
        &mut self,
        transport: &mut impl Transport,
        check: &dyn Fn() -> Result<()>,
        recovering: bool,
    ) -> Result<ResultState, Failure> {
        let pending = self.pending.as_ref().expect("pending sync-chunk request");
        let mut body = json!({
            "expectedRevision": pending.revision,
            "chunk": pending.change.key,
        });
        let (method, route, auth) = match pending.change.action {
            Action::RemoveAsOwner => (
                Method::Delete,
                "owner/sync-chunks",
                Auth::Api(self.session.account),
            ),
            action => {
                body["sessionId"] = json!(self.session.session);
                body["playerId"] = json!(pending.change.player);
                let method = if action == Action::Add {
                    Method::Put
                } else {
                    Method::Delete
                };
                (method, "sync-chunks", Auth::Mutation)
            }
        };
        let request = Request {
            auth,
            body: Body::Json(&body),
            ..Request::session(self.session, method, route)
        };
        let result = remote::send(transport, request, check).and_then(remote::parse::<Response>);
        match result {
            Ok(reply) => {
                let outcome = reply.outcome;
                let snapshot = reply.snapshot();
                if let (Ok(snapshot), Some(outcome)) = (snapshot, outcome)
                    && snapshot.revision == pending.revision + 1
                    && pending.change.achieved(&snapshot)
                    && matches!(
                        (pending.change.action, outcome),
                        (Action::Add, Outcome::Added | Outcome::AlreadyPresent)
                            | (
                                Action::Remove | Action::RemoveAsOwner,
                                Outcome::Removed | Outcome::AlreadyAbsent
                            )
                    )
                {
                    self.current = Some(snapshot);
                    self.pending = None;
                    return Ok(ResultState::Accepted(outcome));
                }
            }
            Err(Failure::Unknown(_)) => {}
            Err(error) if recovering && error.reason() == Some("RevisionConflict") => {
                // The original write may have committed between the GET and the retry.
            }
            Err(error) if recovering => {
                return Err(Failure::Unknown(error.into()));
            }
            Err(error) => {
                if matches!(
                    error.reason(),
                    Some("RevisionConflict" | "SessionUnavailable" | "HostNotFound")
                ) {
                    self.current = None;
                }
                self.pending = None;
                return Err(error);
            }
        }
        self.reconcile(transport, self.session, check)
    }

    pub fn reconcile(
        &mut self,
        transport: &mut impl Transport,
        session: Session,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<ResultState, Failure> {
        self.check(session)?;
        if self.pending.is_none() {
            return Err(Failure::rejected(
                "NotPending",
                "no sync-chunk request to reconcile",
            ));
        }
        self.load(transport, session, check)
            .map_err(|error| Failure::Unknown(error.into()))?;
        let pending = self.pending.as_ref().expect("pending sync-chunk request");
        let current = self.current.as_ref().expect("reloaded sync chunks");
        if current.revision == pending.revision {
            return Ok(ResultState::RetryPending);
        }
        if current.revision < pending.revision {
            return Err(Failure::Unknown(anyhow::anyhow!(
                "sync-chunk revision moved backwards"
            )));
        }
        let achieved = pending.change.achieved(current);
        self.pending = None;
        Ok(ResultState::Reconciled { achieved })
    }

    pub fn retry_pending(
        &mut self,
        transport: &mut impl Transport,
        session: Session,
        check: &dyn Fn() -> Result<()>,
    ) -> Result<ResultState, Failure> {
        // Always recheck, even when a previous recovery read matched.
        match self.reconcile(transport, session, check)? {
            ResultState::RetryPending => self.submit(transport, check, true),
            state => Ok(state),
        }
    }
}
