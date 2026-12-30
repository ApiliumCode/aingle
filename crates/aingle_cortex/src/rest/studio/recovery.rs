// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! One native DAG action per request. A staging process has only the original
//! public key. Publication remains the client's responsibility after restart.
use super::*;
use axum::{extract::Query, Extension};
use std::sync::Arc;
use tokio::sync::Mutex;

const FORMAT: &str = "aingle-studio-action-v1";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Record {
    format: String,
    signer: String,
    hash: String,
    action: DagAction,
}

fn verify(action: &DagAction, hash: DagActionHash, key: &DagVerifyingKey) -> Result<bool> {
    if action.compute_hash() != hash {
        return Err(invalid());
    }
    if action.is_genesis() {
        if action.signature.is_some() || hash != DagStore::new().init_or_migrate(0)? {
            return Err(invalid());
        }
        return Ok(false);
    }
    if action.parents.len() != 1 || action.seq == 0 || !key.verify(action).map_err(|_| invalid())? {
        return Err(invalid());
    }
    Ok(UserProof::verify_action(action, key)
        .map_err(|_| invalid())?
        .is_some())
}

fn parse_hash(raw: &str) -> Result<DagActionHash> {
    if !raw.is_ascii() {
        return Err(invalid());
    }
    DagActionHash::from_hex(raw)
        .filter(|h| h.to_hex() == raw)
        .ok_or_else(invalid)
}

impl Record {
    fn verify(&self, key: &DagVerifyingKey) -> Result<DagActionHash> {
        if self.format != FORMAT || self.signer != key.to_hex() {
            return Err(invalid());
        }
        let hash = parse_hash(&self.hash)?;
        verify(&self.action, hash, key)?;
        Ok(hash)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Base {
    base: String,
}

pub(super) async fn export(
    State(state): State<AppState>,
    axum::extract::Path(hash): axum::extract::Path<String>,
    Query(query): Query<Base>,
) -> Result<Json<Record>> {
    let key = state.dag_verifying_key().ok_or_else(invalid)?;
    let graph = state.graph.read().await;
    let dag = graph.dag_store().ok_or_else(invalid)?;
    if dag.tips()? != [parse_hash(&query.base)?] {
        return Err(invalid());
    }
    let id = parse_hash(&hash)?;
    let action = dag.get(&id)?.ok_or_else(invalid)?;
    verify(&action, id, &key)?;
    Ok(Json(Record {
        format: FORMAT.into(),
        signer: key.to_hex(),
        hash,
        action,
    }))
}

pub(super) async fn check(
    State(state): State<AppState>,
    Json(record): Json<Record>,
) -> Result<Json<String>> {
    record.verify(&state.dag_verifying_key().ok_or_else(invalid)?)?;
    Ok(Json(record.hash))
}

// Require genesis first, then the exact parent acknowledged in this process.
// A freshly reopened nonempty copy can be checked but never extended here.
pub(super) type Session = Arc<Mutex<Option<DagActionHash>>>;

pub(super) async fn restore(
    State(state): State<AppState>,
    Extension(session): Extension<Session>,
    Json(record): Json<Record>,
) -> Result<Json<String>> {
    let key = state.dag_restore_key.as_ref().ok_or_else(invalid)?;
    let hash = record.verify(key)?;
    let mut previous = session.lock().await;
    let mut graph = state.graph.write().await;
    if let Some(parent) = *previous {
        if record.action.parents != [parent] {
            return Err(invalid());
        }
        graph
            .commit_revision(&record.action, key)
            .map_err(|_| invalid())?;
    } else {
        let dag = graph.dag_store().ok_or_else(invalid)?;
        if !record.action.is_genesis()
            || dag.action_count() != 1
            || dag.tips()? != [hash]
            || graph.count() != 0
        {
            return Err(invalid());
        }
    }
    *previous = Some(hash);
    Ok(Json(record.hash))
}

#[derive(Serialize)]
pub(super) struct Report {
    pub(super) tip: String,
    signer: String,
    actions: usize,
    count: usize,
}

pub(super) async fn report(State(state): State<AppState>) -> Result<Json<Report>> {
    let key = state.dag_verifying_key().ok_or_else(invalid)?;
    let graph = state.graph.read().await;
    verify_graph(&graph, &key).map(Json)
}

pub(super) fn verify_graph(graph: &GraphDB, key: &DagVerifyingKey) -> Result<Report> {
    let tip = graph.verify_studio_history(key).map_err(|_| invalid())?;
    Ok(Report {
        tip: tip.to_hex(),
        signer: key.to_hex(),
        actions: graph.dag_store().ok_or_else(invalid)?.action_count(),
        count: graph.count(),
    })
}
