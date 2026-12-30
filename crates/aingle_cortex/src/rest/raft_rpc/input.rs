// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Bounded wire types for authenticated HTTP peers. Replication uses JSON
//! carried as application/octet-stream, including on 0.10.0 peers.

use aingle_raft::network::{Ballot, SnapshotHeader};
use aingle_raft::state_machine::ClusterSnapshot;
use axum::Json;
use openraft::alias::{EntryOf, LogIdOf, VoteOf};
use openraft::raft::{AppendEntriesRequest, VoteRequest};
use serde::{de::DeserializeOwned, Deserialize};

use super::{Error, C};

pub(super) const MIB: usize = 1024 * 1024;
pub(super) const CHUNK_BYTES: usize = 512 * 1024;
// JSON byte arrays can require four characters per byte, plus the chunk header.
pub(super) const CHUNK_WIRE_BYTES: usize = 4 * CHUNK_BYTES + 1024;
pub(super) const MAX_SNAPSHOT_BYTES: usize = 256 * MIB;

fn invalid() -> Error {
    Error::BadRequest("Invalid Raft message".into())
}

pub(crate) fn object<T: DeserializeOwned>(body: &[u8], limit: usize) -> Result<T, Error> {
    if body.len() > limit || body.trim_ascii_start().first() != Some(&b'{') {
        return Err(invalid());
    }
    // Require one complete typed object. Do not reflect parser details or
    // values supplied by the peer in an error response.
    Json::<T>::from_bytes(body)
        .map(|Json(value)| value)
        .map_err(|_| invalid())
}

pub(crate) fn vote(body: &[u8]) -> Result<VoteRequest<C>, Error> {
    let Ballot {
        vote,
        last_log_id,
        leadership_transfer_from,
    } = object(body, 8192)?;
    if last_log_id.is_some_and(|id| id.leader_id.term > vote.leader_id.term)
        || leadership_transfer_from
            .is_some_and(|from| !from.is_committed() || from.leader_id.term >= vote.leader_id.term)
    {
        return Err(invalid());
    }
    Ok(VoteRequest {
        vote,
        last_log_id,
        leadership_transfer_from,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Append {
    vote: VoteOf<C>,
    prev_log_id: Option<LogIdOf<C>>,
    entries: Vec<EntryOf<C>>,
    leader_commit: Option<LogIdOf<C>>,
}

pub(super) fn append(body: &[u8]) -> Result<AppendEntriesRequest<C>, Error> {
    bounded_append(body, MIB)
}

pub(crate) fn bounded_append(body: &[u8], limit: usize) -> Result<AppendEntriesRequest<C>, Error> {
    let Append {
        vote,
        prev_log_id,
        entries,
        leader_commit,
    } = object(body, limit)?;
    let term = vote.leader_id.term;
    if [prev_log_id, leader_commit]
        .into_iter()
        .flatten()
        .any(|id| id.leader_id.term > term)
    {
        return Err(invalid());
    }
    // Empty heartbeats are valid. A batch starts immediately after prev_log_id,
    // or at log index zero when replicating from the beginning.
    let mut previous = prev_log_id;
    for entry in &entries {
        let id = entry.log_id;
        let next = previous.map_or(Some(0), |prev| prev.index.checked_add(1));
        if next != Some(id.index)
            || id.leader_id.term > term
            || previous.is_some_and(|prev| prev.leader_id.term > id.leader_id.term)
        {
            return Err(invalid());
        }
        previous = Some(id);
    }
    Ok(AppendEntriesRequest {
        vote,
        prev_log_id,
        entries,
        leader_commit,
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SnapshotEnvelope {
    pub vote: VoteOf<C>,
    pub meta: SnapshotHeader,
    pub data: Vec<u8>,
}

pub(super) fn snapshot(body: &[u8], max_bytes: usize) -> Result<SnapshotEnvelope, Error> {
    let envelope: SnapshotEnvelope = object(body, max_bytes)?;
    let id = &envelope.meta.snapshot_id;
    if id.is_empty() || id.len() > 256 || envelope.data.is_empty() {
        return Err(invalid());
    }
    let (index, term) = envelope
        .meta
        .last_log_id
        .map_or((0, 0), |id| (id.index, id.leader_id.term));
    if term > envelope.vote.leader_id.term {
        return Err(invalid());
    }
    // Confirm the inner snapshot matches the outer Raft position before
    // handing its vote or state to OpenRaft.
    let inner = ClusterSnapshot::from_bytes(&envelope.data).map_err(|_| invalid())?;
    if inner.checksum.is_empty()
        || (inner.last_applied_index, inner.last_applied_term) != (index, term)
    {
        return Err(invalid());
    }
    Ok(envelope)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChunkRequest {
    #[serde(rename = "SnapshotChunk")]
    chunk: Chunk,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Chunk {
    pub snapshot_id: String,
    pub offset: usize,
    pub total_size: usize,
    pub is_final: bool,
    pub data: Vec<u8>,
}

pub(super) fn chunk(body: &[u8]) -> Result<Chunk, Error> {
    let ChunkRequest { chunk } = object(body, CHUNK_WIRE_BYTES)?;
    let end = chunk
        .offset
        .checked_add(chunk.data.len())
        .ok_or_else(invalid)?;
    if chunk.snapshot_id.is_empty()
        || chunk.snapshot_id.len() > 256
        || chunk.data.is_empty()
        || chunk.data.len() > CHUNK_BYTES
        || chunk.total_size > MAX_SNAPSHOT_BYTES
        || end > chunk.total_size
        || chunk.is_final != (end == chunk.total_size)
    {
        return Err(invalid());
    }
    Ok(chunk)
}
