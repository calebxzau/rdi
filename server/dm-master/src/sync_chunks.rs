use crate::model::{SyncChunk, SyncChunkCoordinates};
use anyhow::{Result, bail};
use uuid::Uuid;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct MembershipRevision {
    pub dimension_id: String,
    pub chunk_x: i32,
    pub chunk_z: i32,
    pub revision: i64,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub struct SyncChunkSnapshot {
    pub revision: i64,
    pub chunks: Vec<SyncChunk>,
    pub membership_revisions: Vec<MembershipRevision>,
}

impl SyncChunkSnapshot {
    pub fn empty() -> Self {
        Self {
            revision: 0,
            chunks: Vec::new(),
            membership_revisions: Vec::new(),
        }
    }
    pub fn sorted(mut self) -> Self {
        self.chunks.sort_by(|a, b| {
            chunk_key(a)
                .cmp(&chunk_key(b))
                .then(a.owner_id.cmp(&b.owner_id))
        });
        self.membership_revisions.sort_by_key(revision_key);
        self
    }
    pub fn membership_revision(&self, chunk: &SyncChunk) -> Option<i64> {
        self.membership_revisions
            .iter()
            .find(|r| revision_key(r) == chunk_key(chunk))
            .map(|r| r.revision)
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Mutation {
    Add(Uuid),
    RemoveOwn(Uuid),
    RemoveAny,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum MutationOutcome {
    Added,
    AlreadyPresent,
    Removed,
    AlreadyAbsent,
}

#[derive(Debug)]
pub enum MutationError {
    RevisionConflict,
    OwnedByOther,
    TotalLimitReached,
    InvalidRequest(anyhow::Error),
    Storage(anyhow::Error),
}

pub fn mutate(
    mut snapshot: SyncChunkSnapshot,
    expected_revision: i64,
    chunk: &SyncChunkCoordinates,
    mutation: Mutation,
    max_total: usize,
) -> Result<(SyncChunkSnapshot, MutationOutcome), MutationError> {
    if expected_revision != snapshot.revision {
        return Err(MutationError::RevisionConflict);
    }
    validate_coordinates(chunk).map_err(MutationError::InvalidRequest)?;
    let key = (&chunk.dimension_id, chunk.chunk_x, chunk.chunk_z);
    let existing = snapshot
        .chunks
        .iter()
        .position(|c| (&c.dimension_id, c.chunk_x, c.chunk_z) == key);
    let outcome = match (mutation, existing) {
        (Mutation::Add(player), Some(i)) if snapshot.chunks[i].owner_id == player => {
            MutationOutcome::AlreadyPresent
        }
        (Mutation::Add(_), Some(_)) => return Err(MutationError::OwnedByOther),
        (Mutation::Add(player), None) => {
            if snapshot.chunks.len() >= max_total {
                return Err(MutationError::TotalLimitReached);
            }
            snapshot.chunks.push(SyncChunk {
                dimension_id: chunk.dimension_id.clone(),
                chunk_x: chunk.chunk_x,
                chunk_z: chunk.chunk_z,
                owner_id: player,
            });
            MutationOutcome::Added
        }
        (Mutation::RemoveOwn(player), Some(i)) if snapshot.chunks[i].owner_id != player => {
            return Err(MutationError::OwnedByOther);
        }
        (_, Some(i)) => {
            snapshot.chunks.remove(i);
            snapshot
                .membership_revisions
                .retain(|r| (&r.dimension_id, r.chunk_x, r.chunk_z) != key);
            MutationOutcome::Removed
        }
        (_, None) => MutationOutcome::AlreadyAbsent,
    };
    snapshot.revision = snapshot
        .revision
        .checked_add(1)
        .ok_or_else(|| MutationError::Storage(anyhow::anyhow!("revision overflow")))?;
    if outcome == MutationOutcome::Added {
        snapshot.membership_revisions.push(MembershipRevision {
            dimension_id: chunk.dimension_id.clone(),
            chunk_x: chunk.chunk_x,
            chunk_z: chunk.chunk_z,
            revision: snapshot.revision,
        });
    }
    Ok((snapshot.sorted(), outcome))
}

pub fn validate_coordinates(c: &crate::model::SyncChunkCoordinates) -> Result<()> {
    validate_dimension_id(&c.dimension_id)
}
pub fn validate_dimension_id(value: &str) -> Result<()> {
    let Some((namespace, path)) = value.split_once(':') else {
        bail!("dimensionId must be a resource location")
    };
    if namespace.is_empty()
        || namespace == "."
        || namespace == ".."
        || path.is_empty()
        || value.matches(':').count() != 1
        || !namespace
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "_-.".contains(c))
        || !path
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "_./-".contains(c))
        || path
            .split('/')
            .any(|s| s.is_empty() || s == "." || s == "..")
    {
        bail!("dimensionId must be a resource location")
    }
    Ok(())
}
fn chunk_key(c: &SyncChunk) -> (String, i32, i32) {
    (c.dimension_id.clone(), c.chunk_x, c.chunk_z)
}
fn revision_key(c: &MembershipRevision) -> (String, i32, i32) {
    (c.dimension_id.clone(), c.chunk_x, c.chunk_z)
}
