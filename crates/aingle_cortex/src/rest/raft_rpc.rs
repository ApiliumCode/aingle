// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Internal Raft RPC endpoints for inter-node communication.
//!
//! These endpoints handle Raft protocol messages (AppendEntries, Vote,
//! InstallSnapshot) over HTTP. They are used by `HttpRaftRpcSender`
//! on other nodes to drive the Raft consensus protocol.
//!
//! ## Endpoints
//!
//! - `POST /internal/raft/append-entries` — AppendEntries RPC
//! - `POST /internal/raft/vote` — Vote RPC
//! - `POST /internal/raft/snapshot` — Install full snapshot
//! - `POST /internal/raft/snapshot-chunk` — Accept a sequential fragment

pub(crate) mod input;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    http::StatusCode,
    response::IntoResponse,
    Extension,
};

use crate::error::Error;
use crate::rest::cluster_utils::ClusterAuth;
use crate::state::AppState;

type C = aingle_raft::CortexTypeConfig;

/// POST /internal/raft/append-entries
///
/// Receives a serialized `AppendEntriesRequest`, forwards to the local
/// Raft instance, and returns the serialized response.
pub async fn raft_append_entries(
    State(state): State<AppState>,
    _auth: ClusterAuth,
    body: Bytes,
) -> Result<impl IntoResponse, Error> {
    let raft = state
        .raft
        .as_ref()
        .ok_or_else(|| Error::Internal("Raft not initialized".into()))?;

    let req = input::append(&body)?;
    let last_log_id = req.last_log_id();

    let resp = tokio::time::timeout(std::time::Duration::from_secs(10), raft.append_entries(req))
        .await
        .map_err(|_| Error::Timeout("AppendEntries RPC timed out (10s)".into()))?
        .map_err(|e| Error::Internal(format!("AppendEntries failed: {e}")))?;

    let reply = aingle_raft::network::AppendReply::from_result(resp, last_log_id);
    let payload = serde_json::to_vec(&reply)
        .map_err(|e| Error::Internal(format!("Serialize response: {e}")))?;

    Ok((StatusCode::OK, payload))
}

/// POST /internal/raft/vote
///
/// Receives a serialized `VoteRequest`, forwards to the local
/// Raft instance, and returns the serialized response.
pub async fn raft_vote(
    State(state): State<AppState>,
    _auth: ClusterAuth,
    body: Bytes,
) -> Result<impl IntoResponse, Error> {
    let raft = state
        .raft
        .as_ref()
        .ok_or_else(|| Error::Internal("Raft not initialized".into()))?;

    let req = input::vote(&body)?;

    let resp = tokio::time::timeout(std::time::Duration::from_secs(10), raft.vote(req))
        .await
        .map_err(|_| Error::Timeout("Vote RPC timed out (10s)".into()))?
        .map_err(|e| Error::Internal(format!("Vote failed: {e}")))?;

    let payload = serde_json::to_vec(&resp)
        .map_err(|e| Error::Internal(format!("Serialize response: {e}")))?;

    Ok((StatusCode::OK, payload))
}

/// POST /internal/raft/snapshot
pub async fn raft_snapshot(
    State(state): State<AppState>,
    _auth: ClusterAuth,
    body: Bytes,
) -> Result<impl IntoResponse, Error> {
    let envelope = input::snapshot(&body, input::MIB)?;
    install(&state, envelope).await
}

async fn install(state: &AppState, envelope: input::SnapshotEnvelope) -> Result<Vec<u8>, Error> {
    let raft = state
        .raft
        .as_ref()
        .ok_or_else(|| Error::Internal("Raft not initialized".into()))?;
    let snapshot = openraft::Snapshot {
        meta: envelope.meta.into(),
        snapshot: std::io::Cursor::new(envelope.data),
    };
    let resp = tokio::time::timeout(
        Duration::from_secs(60),
        raft.install_full_snapshot(envelope.vote, snapshot),
    )
    .await
    .map_err(|_| Error::Timeout("InstallSnapshot RPC timed out (60s)".into()))?
    .map_err(|e| Error::Internal(format!("InstallSnapshot failed: {e}")))?;
    serde_json::to_vec(&resp).map_err(|e| Error::Internal(format!("Serialize response: {e}")))
}

struct PartialSnapshot {
    data: Vec<u8>,
    expected: usize,
    created: Instant,
}

// One pool per router, shared only by clones of that server. Admission and
// accounting are atomic, and no lock is held during parsing or installation.
#[derive(Clone, Default)]
pub struct SnapshotBuffers(Arc<Mutex<HashMap<String, PartialSnapshot>>>);

const BUFFER_TTL: Duration = Duration::from_secs(300);
const MAX_TRANSFERS: usize = 64;

impl SnapshotBuffers {
    fn accept(&self, chunk: &input::Chunk) -> Result<Option<Vec<u8>>, Error> {
        let mut buffers = self
            .0
            .lock()
            .map_err(|_| Error::Internal("Snapshot buffer unavailable".into()))?;
        buffers.retain(|_, buf| buf.created.elapsed() < BUFFER_TTL);
        let id = &chunk.snapshot_id;
        if !buffers.contains_key(id) {
            if chunk.offset != 0 {
                return Err(Error::BadRequest("Missing initial snapshot chunk".into()));
            }
            // Reserve against the declared size without preallocating it.
            let reserved: usize = buffers.values().map(|b| b.expected).sum();
            if buffers.len() >= MAX_TRANSFERS
                || chunk.total_size > input::MAX_SNAPSHOT_BYTES - reserved
            {
                return Err(Error::RateLimitExceeded("Snapshot capacity reached".into()));
            }
            buffers.insert(
                id.clone(),
                PartialSnapshot {
                    data: Vec::new(),
                    expected: chunk.total_size,
                    created: Instant::now(),
                },
            );
        }
        let buf = buffers.get_mut(id).expect("buffer inserted under lock");
        if buf.expected != chunk.total_size {
            return Err(Error::BadRequest("Inconsistent snapshot size".into()));
        }
        if chunk.offset != buf.data.len() {
            // HTTP can retry an acknowledged write after losing the response.
            // A retry never overwrites previously accepted bytes.
            if buf
                .data
                .get(chunk.offset..)
                .is_some_and(|tail| tail == chunk.data)
            {
                return Ok(None);
            }
            return Err(Error::BadRequest("Unexpected snapshot offset".into()));
        }
        buf.data
            .try_reserve_exact(chunk.data.len())
            .map_err(|_| Error::RateLimitExceeded("Snapshot capacity reached".into()))?;
        buf.data.extend_from_slice(&chunk.data);
        if chunk.is_final {
            Ok(buffers.remove(id).map(|buf| buf.data))
        } else {
            Ok(None)
        }
    }
}

/// POST /internal/raft/snapshot-chunk
pub async fn raft_snapshot_chunk(
    State(state): State<AppState>,
    _auth: ClusterAuth,
    Extension(buffers): Extension<SnapshotBuffers>,
    body: Bytes,
) -> Result<impl IntoResponse, Error> {
    if state.raft.is_none() {
        return Err(Error::Internal("Raft not initialized".into()));
    }
    let chunk = input::chunk(&body)?;
    if let Some(full) = buffers.accept(&chunk)? {
        let envelope = input::snapshot(&full, input::MAX_SNAPSHOT_BYTES)?;
        drop(full);
        let payload = install(&state, envelope).await?;
        return serde_json::to_vec(
            &aingle_raft::network::RaftMessage::InstallSnapshotResponse { payload },
        )
        .map_err(|e| Error::Internal(format!("Serialize install response: {e}")));
    }
    let ack = aingle_raft::network::RaftMessage::SnapshotChunkAck {
        snapshot_id: chunk.snapshot_id,
        next_offset: (chunk.offset + chunk.data.len()) as u64,
    };
    serde_json::to_vec(&ack).map_err(|e| Error::Internal(format!("Serialize chunk ack: {e}")))
}

/// Create the internal Raft RPC sub-router.
pub fn raft_rpc_router() -> axum::Router<AppState> {
    use axum::routing::post;

    axum::Router::new()
        .route("/internal/raft/append-entries", post(raft_append_entries))
        .route("/internal/raft/vote", post(raft_vote))
        .route("/internal/raft/snapshot", post(raft_snapshot))
        .route(
            "/internal/raft/snapshot-chunk",
            post(raft_snapshot_chunk).layer((
                DefaultBodyLimit::max(input::CHUNK_WIRE_BYTES),
                Extension(SnapshotBuffers::default()),
            )),
        )
}
