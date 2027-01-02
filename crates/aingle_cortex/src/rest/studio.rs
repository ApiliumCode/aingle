// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: MPL-2.0

//! Private single-writer transport. This replaces the regular router only on
//! the dedicated loopback child. There are no prune, arbitrary action or
//! direct mutable triple endpoints on this transport.
use super::{dag, triples};
use crate::{
    error::{Error, Result},
    state::AppState,
};
use aingle_graph::{
    dag::{
        DagAction, DagActionHash, DagPayload, DagStore, DagVerifyingKey, TripleInsertPayload,
        UserProof,
    },
    GraphDB, TripleId, TriplePattern,
};
use axum::{
    extract::{DefaultBodyLimit, Request, State},
    http::StatusCode,
    middleware::{self, Next},
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

mod collection;
mod events;
pub(crate) mod ha;
mod policy;
mod recovery;
mod registry;
pub(crate) mod temporal;

const MAX_CHANGE: usize = 50_000;
const MAX_STUDIO_BODY: usize = 32 * 1024 * 1024;
const MAX_EDITABLE_FACTS: usize = GraphDB::MAX_STUDIO_FACTS;

fn invalid() -> Error {
    Error::InvalidInput("Invalid Studio revision or archive".into())
}

pub(crate) fn router(state: AppState, token: String, restore: bool) -> Router {
    let cache = state.studio_temporal.clone();
    let mut routes = Router::new()
        .route("/api/v1/studio/recovery", get(recovery::report))
        .route("/api/v1/triples", get(triples::list_triples))
        .route("/api/v1/dag/stats", get(dag::get_dag_stats))
        .route("/api/v1/dag/tips", get(dag::get_dag_tips))
        .route("/api/v1/dag/action/{hash}", get(dag::get_dag_action))
        .route("/api/v1/dag/at/{hash}", get(dag::get_dag_at));
    if restore {
        routes = routes.route(
            "/api/v1/studio/temporal",
            post(temporal::query).layer(axum::Extension(cache)),
        );
        routes = routes.route("/api/v1/studio/restore", post(load)).route(
            "/api/v1/studio/restore/action",
            post(recovery::restore).layer(axum::Extension(recovery::Session::default())),
        );
    } else {
        #[cfg(feature = "witness-internet")]
        {
            use super::witness::group::internet;
            routes = routes.route(
                "/api/v1/studio/federation",
                post(internet::federation::handle)
                    .layer::<_, std::convert::Infallible>(axum::Extension(cache.clone()))
                    .layer(DefaultBodyLimit::max(2 * 1024 * 1024)),
            );
            routes = routes.route(
                "/api/v1/studio/network",
                get(internet::show)
                    .post(internet::connect)
                    .layer(DefaultBodyLimit::max(1024)),
            );
        }
        routes = routes
            .route("/api/v1/studio/ha", get(ha::status))
            .route(
                "/api/v1/studio/collection/plan",
                post(collection::plan).layer(axum::Extension(collection::Cache::default())),
            )
            .route(
                "/api/v1/studio/temporal",
                post(temporal::query).layer(axum::Extension(cache)),
            )
            .route("/api/v1/studio/revision", post(commit))
            .route(
                "/api/v1/studio/witnesses",
                get(super::witness::group::report),
            )
            .route("/api/v1/studio/checkpoint/{hash}", get(checkpoint))
            .route("/api/v1/studio/archive", get(export))
            .route("/api/v1/studio/archive/{hash}", get(recovery::export))
            .route("/api/v1/studio/check/action", post(recovery::check))
            .route("/api/v1/studio/verified-tip", get(verified_tip))
            .route("/api/v1/studio/check", post(check));
        if std::env::var_os("AINGLE_STUDIO_WARM_PARTITION").is_some() {
            routes = recovery::warm_routes(routes);
        }
    }
    routes
        .layer(DefaultBodyLimit::max(MAX_STUDIO_BODY))
        .layer(middleware::from_fn(move |request: Request, next: Next| {
            let allowed = request
                .headers()
                .get("x-aingle-studio-token")
                .is_some_and(|value| value.as_bytes() == token.as_bytes());
            async move {
                if allowed {
                    next.run(request).await
                } else {
                    StatusCode::FORBIDDEN.into_response()
                }
            }
        }))
        .with_state(state)
}

#[derive(Deserialize)]
struct Change {
    actor: UserProof,
    base: String,
    insert: Vec<TripleInsertPayload>,
    remove: Vec<String>,
}

async fn commit(State(state): State<AppState>, Json(change): Json<Change>) -> Result<Json<String>> {
    let registry = PathBuf::from(std::env::var_os("AINGLE_STUDIO_ACCOUNTS").ok_or_else(invalid)?);
    let policy = std::env::var_os("AINGLE_STUDIO_POLICY").map(PathBuf::from);
    commit_with_files(&state, change, &registry, policy.as_deref()).await
}

async fn commit_with_files(
    state: &AppState,
    change: Change,
    registry: &Path,
    policy: Option<&Path>,
) -> Result<Json<String>> {
    // Take locks in the same order as temporal::query. Ordinary imports
    // have no reserved subjects and need no temporal lookup here.
    let mut reserved = if change.insert.iter().any(events::reserved_subject) {
        Some(state.studio_temporal.lock().await)
    } else {
        None
    };
    let mut graph = state.graph.write().await;
    if state
        .witness_group
        .as_ref()
        .is_some_and(|group| group.conflict())
    {
        return Err(Error::Forbidden("Witness history conflict".into()));
    }
    let key = state.dag_signing_key.as_ref().ok_or_else(invalid)?;
    let directory = std::fs::read(registry).map_err(|_| invalid())?;
    let accounts = registry::authorize(&directory, &change)?;
    let store = graph.dag_store().ok_or_else(invalid)?;
    let tips = store.tips()?;
    if tips.len() != 1
        || tips[0].to_hex() != change.base
        || change.insert.len() + change.remove.len() > MAX_CHANGE
        || graph
            .count()
            .saturating_sub(change.remove.len())
            .saturating_add(change.insert.len())
            > MAX_EDITABLE_FACTS
    {
        return Err(invalid());
    }
    let permissions = policy
        .map(|path| policy::Permissions::load(path, &change.actor))
        .transpose()?;
    if !change.insert.is_empty() {
        if let Some(index) = &mut reserved {
            index.sync_reserved(&graph, &key.verifying_key(), tips[0])?;
        }
        events::check_insert(
            reserved.as_deref(),
            &change,
            &key.public_key_hex(),
            &accounts,
        )?;
    }
    let mut ops = Vec::new();
    if !change.remove.is_empty() {
        let mut subjects = Vec::new();
        let mut triple_ids = Vec::new();
        for hex in change.remove {
            if !hex.is_ascii() {
                return Err(invalid());
            }
            let id = TripleId::from_hex(&hex).ok_or_else(invalid)?;
            let triple = graph.get(&id)?.ok_or_else(invalid)?;
            let subject = triple.subject.as_name().ok_or_else(invalid)?;
            events::check_remove(&change.actor.account, subject)?;
            if let Some(permissions) = &permissions {
                permissions.check(
                    policy::Action::Remove,
                    subject,
                    triple.predicate.as_str(),
                    triple.object.as_node().and_then(|node| node.as_name()),
                )?;
            }
            subjects.push(subject.to_owned());
            triple_ids.push(*id.as_bytes());
        }
        ops.push(DagPayload::TripleDelete {
            triple_ids,
            subjects,
        });
    }
    if !change.insert.is_empty() {
        for t in &change.insert {
            validate_insert(t)?;
            if let Some(permissions) = &permissions {
                permissions.check(
                    policy::Action::Insert,
                    &t.subject,
                    &t.predicate,
                    t.object.get("node").and_then(serde_json::Value::as_str),
                )?;
            }
        }
        ops.push(DagPayload::TripleInsert {
            triples: change.insert,
        });
    }
    let author = change.actor.author();
    let payload = change.actor.attach(ops)?;
    let seq = store
        .get(&tips[0])?
        .ok_or_else(invalid)?
        .seq
        .checked_add(1)
        .ok_or_else(invalid)?;
    let mut action = DagAction {
        parents: tips,
        author,
        seq,
        timestamp: aingle_time::Timestamp::now(),
        payload,
        signature: None,
    };
    UserProof::verify_action(&action, &key.verifying_key())
        .map_err(|_| invalid())?
        .ok_or_else(invalid)?;
    let hash = if let Some(standby) = &state.studio_standby {
        standby
            .lock()
            .map_err(|_| ha::unavailable())?
            .commit(&mut graph, action, key)?
    } else {
        key.sign(&mut action);
        graph.commit_revision(&action, &key.verifying_key())?
    }
    .to_hex();
    if let Some(policy) = &permissions {
        // Only identify an authorized revision after signature verification
        // and commit. Operators can match its signer through the signed DAG.
        tracing::info!(
            target: "aingle_cortex::studio_policy",
            revision = %hash,
            policy_blake3 = %policy.fingerprint,
            "Studio revision committed"
        );
    }
    if let Some(group) = &state.witness_group {
        group.wake.notify_one();
    }
    Ok(Json(hash))
}

fn validate_insert(t: &TripleInsertPayload) -> Result<()> {
    if t.subject.is_empty()
        || t.predicate.is_empty()
        || !(t.object.is_string()
            || t.object
                .as_object()
                .is_some_and(|o| o.len() == 1 && o.get("node").is_some_and(|v| v.is_string())))
    {
        return Err(invalid());
    }
    if let Some(p) = &t.provenance {
        if p.source_path.is_empty()
            || p.source_path.contains(['/', '\\'])
            || p.line_start == 0
            || p.line_end < p.line_start
            || p.content_hash.len() != 64
            || !p.content_hash.bytes().all(|c| c.is_ascii_hexdigit())
        {
            return Err(invalid());
        }
    }
    Ok(())
}

/// Export only a signed link between two local revisions. The receiving
/// witness has no access to the records, actor names or source paths.
async fn checkpoint(
    State(state): State<AppState>,
    axum::extract::Path(hash): axum::extract::Path<String>,
) -> Result<Json<serde_json::Value>> {
    let signer = state.dag_signing_key.as_ref().ok_or_else(invalid)?;
    if !hash.is_ascii() {
        return Err(invalid());
    }
    let id = DagActionHash::from_hex(&hash).ok_or_else(invalid)?;
    let graph = state.graph.read().await;
    let action = graph.dag_action(&id)?.ok_or_else(invalid)?;
    let link = super::witness::Checkpoint::signed(signer, id, &action).ok_or_else(invalid)?;
    Ok(Json(serde_json::to_value(link).map_err(|_| invalid())?))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Archive {
    format: String,
    signer: String,
    pub(crate) tip: String,
    pub(crate) actions: Vec<DagAction>,
}

impl Archive {
    pub(crate) fn verify(&self, pinned: &str) -> Result<DagVerifyingKey> {
        if self.format != "aingle-studio-v1" || self.signer != pinned || !pinned.is_ascii() {
            return Err(invalid());
        }
        let key = DagVerifyingKey::from_hex(pinned)?;
        let mut parent = DagStore::new().init_or_migrate(0)?;
        let genesis = self.actions.first().ok_or_else(invalid)?;
        if genesis.compute_hash() != parent || genesis.signature.is_some() {
            return Err(invalid());
        }
        let mut seq = 0;
        let mut individual = false;
        for action in self.actions.iter().skip(1) {
            let proof = UserProof::verify_action(action, &key)?;
            if individual && proof.is_none() {
                return Err(invalid());
            }
            individual = proof.is_some();
            if action.parents != [parent] || action.seq <= seq || !key.verify(action)? {
                return Err(invalid());
            }
            parent = action.compute_hash();
            seq = action.seq;
        }
        if self.tip != parent.to_hex() {
            return Err(invalid());
        }
        Ok(key)
    }
}

fn ids(graph: &GraphDB) -> Result<HashSet<TripleId>> {
    let all = graph.find(TriplePattern::any())?;
    if graph.count() != all.len() {
        return Err(invalid());
    }
    Ok(all.into_iter().map(|t| t.id()).collect())
}

async fn export(State(state): State<AppState>) -> Result<Json<Archive>> {
    let graph = state.graph.read().await;
    let dag = graph.dag_store().ok_or_else(invalid)?;
    let tips = dag.tips()?;
    if tips.len() != 1 {
        return Err(invalid());
    }
    let actions = dag.ancestors(&tips[0])?;
    if actions.len() != dag.action_count() {
        return Err(invalid());
    }
    let signer = state
        .dag_signing_key
        .as_ref()
        .ok_or_else(invalid)?
        .public_key_hex();
    let pack = Archive {
        format: "aingle-studio-v1".into(),
        signer,
        tip: tips[0].to_hex(),
        actions,
    };
    pack.verify(&pack.signer)?;
    if ids(&graph.dag_at(&tips[0])?.0)? != ids(&graph)? {
        return Err(invalid());
    }
    Ok(Json(pack))
}

async fn verified_tip(state: State<AppState>) -> Result<Json<String>> {
    Ok(Json(recovery::report(state).await?.0.tip))
}

async fn check(State(state): State<AppState>, Json(pack): Json<Archive>) -> Result<Json<String>> {
    pack.verify(
        &state
            .dag_signing_key
            .as_ref()
            .ok_or_else(invalid)?
            .public_key_hex(),
    )?;
    Ok(Json(pack.tip))
}

// Only an empty, temporary restore process can receive this route. The host
// publishes the directory after successful replay and a durable restart check.
async fn load(State(state): State<AppState>, Json(pack): Json<Archive>) -> Result<Json<String>> {
    let expected = state.dag_restore_key.as_ref().ok_or_else(invalid)?.to_hex();
    let key = pack.verify(&expected)?;
    let mut graph = state.graph.write().await;
    let store = graph.dag_store().ok_or_else(invalid)?;
    if store.action_count() != 1
        || graph.count() != 0
        || store.tips()? != [pack.actions[0].compute_hash()]
    {
        return Err(invalid());
    }
    for action in pack.actions.iter().skip(1) {
        graph.commit_revision(action, &key)?;
    }
    let tip = DagActionHash::from_hex(&pack.tip).ok_or_else(invalid)?;
    if ids(&graph.dag_at(&tip)?.0)? != ids(&graph)? {
        return Err(invalid());
    }
    Ok(Json(pack.tip))
}

#[cfg(test)]
mod tests {
    use super::*;
    use aingle_graph::{dag::DagSigningKey, NodeId};

    #[test]
    fn archive_binds_history_to_the_pinned_key_and_head() {
        let key = DagSigningKey::generate();
        let db = DagStore::new();
        let root = db.init_or_migrate(0).unwrap();
        let mut action = DagAction {
            parents: vec![root],
            author: NodeId::named("node:local"),
            seq: 1,
            timestamp: aingle_time::Timestamp::now(),
            payload: DagPayload::TripleInsert {
                triples: vec![TripleInsertPayload {
                    subject: "urn:a".into(),
                    predicate: "urn:b".into(),
                    object: serde_json::json!({"node":"urn:c"}),
                    provenance: None,
                }],
            },
            signature: None,
        };
        key.sign(&mut action);
        let mut pack = Archive {
            format: "aingle-studio-v1".into(),
            signer: key.public_key_hex(),
            tip: action.compute_hash().to_hex(),
            actions: vec![db.get(&root).unwrap().unwrap(), action],
        };
        assert!(pack.verify(&key.public_key_hex()).is_ok());
        assert!(pack
            .verify(&DagSigningKey::generate().public_key_hex())
            .is_err());
        let signed = pack.actions.pop().unwrap();
        assert!(pack.verify(&key.public_key_hex()).is_err());
        pack.actions.push(signed);
        pack.actions[1].payload = DagPayload::Noop;
        pack.tip = pack.actions[1].compute_hash().to_hex();
        assert!(pack.verify(&key.public_key_hex()).is_err());
    }
}

#[cfg(test)]
mod policy_tests;
