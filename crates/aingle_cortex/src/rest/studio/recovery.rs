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

// Walk newest first. Only the most recent signed operation for each ID
// determines its live state. Check content IDs as well as cardinality, without
// holding the full action log or a second GraphDB during verification.
#[derive(Default)]
struct Live {
    seen: HashSet<TripleId>,
    count: usize,
}

impl Live {
    fn visit(&mut self, graph: &GraphDB, payload: &DagPayload) -> Result<()> {
        match payload {
            DagPayload::Batch { ops } => {
                for op in ops.iter().rev() {
                    self.visit(graph, op)?;
                }
            }
            DagPayload::TripleInsert { triples } => {
                for row in triples {
                    let id = temporal::identity(row)?;
                    if self.seen.insert(id.clone()) {
                        if graph.get(&id)?.ok_or_else(invalid)?.id() != id {
                            return Err(invalid());
                        }
                        self.count += 1;
                    }
                }
            }
            DagPayload::TripleDelete { triple_ids, .. } => {
                for raw in triple_ids {
                    let id = TripleId::new(*raw);
                    if self.seen.insert(id.clone()) && graph.get(&id)?.is_some() {
                        return Err(invalid());
                    }
                }
            }
            DagPayload::Custom { .. } | DagPayload::Noop => {}
            _ => return Err(invalid()),
        }
        Ok(())
    }
}

pub(super) async fn report(State(state): State<AppState>) -> Result<Json<Report>> {
    let key = state.dag_verifying_key().ok_or_else(invalid)?;
    let graph = state.graph.read().await;
    verify_graph(&graph, &key).map(Json)
}

pub(super) fn verify_graph(graph: &GraphDB, key: &DagVerifyingKey) -> Result<Report> {
    let dag = graph.dag_store().ok_or_else(invalid)?;
    let tips = dag.tips()?;
    if tips.len() != 1 {
        return Err(invalid());
    }
    let mut live = Live::default();
    let mut cursor = tips[0];
    let mut child_seq = None;
    let mut legacy = false;
    let actions = dag.action_count();
    for index in 0..actions {
        let action = dag.get(&cursor)?.ok_or_else(invalid)?;
        let individual = verify(&action, cursor, key)?;
        if action.is_genesis() {
            if index + 1 != actions || live.count != graph.count() {
                return Err(invalid());
            }
            return Ok(Report {
                tip: tips[0].to_hex(),
                signer: key.to_hex(),
                actions,
                count: live.count,
            });
        }
        if child_seq.is_some_and(|seq| action.seq >= seq) || (legacy && individual) {
            return Err(invalid());
        }
        live.visit(graph, &action.payload)?;
        cursor = action.parents[0];
        child_seq = Some(action.seq);
        legacy = !individual;
    }
    Err(invalid())
}
