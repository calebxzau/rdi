use crate::model::{SyncChunk, SyncChunkMutationRequest};
use anyhow::{Result, bail};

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
    request: &SyncChunkMutationRequest,
    delete: bool,
    max_total: usize,
) -> Result<(SyncChunkSnapshot, MutationOutcome), MutationError> {
    if request.expected_revision != snapshot.revision {
        return Err(MutationError::RevisionConflict);
    }
    validate_coordinates(&request.chunk).map_err(MutationError::InvalidRequest)?;
    let key = (
        &request.chunk.dimension_id,
        request.chunk.chunk_x,
        request.chunk.chunk_z,
    );
    let existing = snapshot
        .chunks
        .iter()
        .position(|c| (&c.dimension_id, c.chunk_x, c.chunk_z) == key);
    let outcome = if delete {
        match existing {
            None => MutationOutcome::AlreadyAbsent,
            Some(i) if snapshot.chunks[i].owner_id != request.player_id => {
                return Err(MutationError::OwnedByOther);
            }
            Some(i) => {
                snapshot.chunks.remove(i);
                snapshot
                    .membership_revisions
                    .retain(|r| (&r.dimension_id, r.chunk_x, r.chunk_z) != key);
                MutationOutcome::Removed
            }
        }
    } else {
        match existing {
            Some(i) if snapshot.chunks[i].owner_id == request.player_id => {
                MutationOutcome::AlreadyPresent
            }
            Some(_) => return Err(MutationError::OwnedByOther),
            None => {
                if snapshot.chunks.len() >= max_total {
                    return Err(MutationError::TotalLimitReached);
                }
                snapshot.chunks.push(SyncChunk {
                    dimension_id: request.chunk.dimension_id.clone(),
                    chunk_x: request.chunk.chunk_x,
                    chunk_z: request.chunk.chunk_z,
                    owner_id: request.player_id,
                });
                MutationOutcome::Added
            }
        }
    };
    snapshot.revision = snapshot
        .revision
        .checked_add(1)
        .ok_or_else(|| MutationError::Storage(anyhow::anyhow!("revision overflow")))?;
    if outcome == MutationOutcome::Added {
        snapshot.membership_revisions.push(MembershipRevision {
            dimension_id: request.chunk.dimension_id.clone(),
            chunk_x: request.chunk.chunk_x,
            chunk_z: request.chunk.chunk_z,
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
