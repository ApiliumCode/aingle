// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: MPL-2.0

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

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Report {
    pub(super) tip: String,
    signer: String,
    actions: usize,
    count: usize,
}

// Only the authenticated private partition child opts in. While passive,
// exclude signing routes (including checkpoint signatures). Promotion and
// suffix application serialize on the graph lock and the switch is one-way.
type Active = Arc<std::sync::atomic::AtomicBool>;

pub(super) fn warm_routes(routes: Router<AppState>) -> Router<AppState> {
    let active = Active::default();
    routes
        .route("/api/v1/studio/standby/action", post(append))
        .route("/api/v1/studio/standby/promote", post(promote))
        .layer(Extension(active.clone()))
        .layer(middleware::from_fn(move |request: Request, next: Next| {
            let path = request.uri().path();
            let allowed = active.load(std::sync::atomic::Ordering::Acquire)
                || path.starts_with("/api/v1/dag/")
                || matches!(
                    path,
                    "/api/v1/studio/recovery"
                        | "/api/v1/studio/verified-tip"
                        | "/api/v1/studio/temporal"
                        | "/api/v1/studio/standby/action"
                        | "/api/v1/studio/standby/promote"
                );
            async move {
                if allowed {
                    next.run(request).await
                } else {
                    StatusCode::FORBIDDEN.into_response()
                }
            }
        }))
}

async fn append(
    State(state): State<AppState>,
    Extension(active): Extension<Active>,
    Json(record): Json<Record>,
) -> Result<Json<String>> {
    let key = state.dag_verifying_key().ok_or_else(invalid)?;
    let hash = record.verify(&key)?;
    let mut graph = state.graph.write().await;
    if active.load(std::sync::atomic::Ordering::Acquire)
        || state.studio_standby.is_some()
        || state.witness_group.is_some()
        || state.dag_signing_key.is_none()
        || record.action.is_genesis()
        || graph
            .commit_revision(&record.action, &key)
            .map_err(|_| invalid())?
            != hash
    {
        return Err(invalid());
    }
    Ok(Json(record.hash))
}

async fn promote(
    State(state): State<AppState>,
    Extension(active): Extension<Active>,
    Json(expected): Json<Report>,
) -> Result<Json<Report>> {
    let key = state.dag_signing_key.as_ref().ok_or_else(invalid)?;
    let graph = state.graph.read().await;
    let dag = graph.dag_store().ok_or_else(invalid)?;
    let tips = dag.tips()?;
    // The sealed graph was fully verified on open. The only possible
    // additions since then are atomic, signed commit_revision transactions.
    if state.studio_standby.is_some()
        || state.witness_group.is_some()
        || tips.len() != 1
        || tips[0].to_hex() != expected.tip
        || key.public_key_hex() != expected.signer
        || dag.action_count() != expected.actions
        || graph.count() != expected.count
        || active.swap(true, std::sync::atomic::Ordering::AcqRel)
    {
        return Err(invalid());
    }
    Ok(Json(expected))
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
