// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: MPL-2.0

//! Authenticated access to an explicitly mounted, immutable graph.
use super::{aggregate, Snapshot};
use super::{provenance::registration, IndexProof};
use crate::state::AppState;
use aingle_graph::dag::{DagAction, DagActionHash};
use axum::{
    body::Body,
    extract::{Path, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use spareval::{QueryEvaluator, QueryResults};
use std::{
    io::{self, BufWriter, Write},
    sync::Arc,
};
use tokio::sync::{mpsc, Semaphore};
use tokio_stream::wrappers::ReceiverStream;

pub(crate) struct Mount {
    partition: Option<super::federation::Partition>,
    shard_lookup: bool,
    db: Arc<Snapshot>,
    projection: std::sync::Mutex<Option<(String, Arc<Snapshot>)>>,
    signer: Option<String>,
    action: DagActionHash,
    public_key: String,
    token: blake3::Hash,
    slots: Arc<Semaphore>,
}

/// Register one signed, content-addressed projection. The underlying RDF
/// remains external. An index is never treated as a series of live edits.
pub async fn mount(
    state: &mut AppState,
    db: Snapshot,
    expected: blake3::Hash,
    token: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    if db.digest != expected {
        return Err("native index digest mismatch".into());
    }
    let partition = super::federation::Partition::configured(&db)?;
    if token.len() < 32 || !token.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("AINGLE_INDEX_TOKEN needs at least 32 visible ASCII bytes".into());
    }
    let graph = state.graph.read().await;
    let dag = graph
        .dag_store()
        .ok_or("native index requires the semantic DAG")?;
    let key = state
        .dag_signing_key
        .as_ref()
        .ok_or("native index requires a signing key")?;
    let author = state
        .dag_author
        .clone()
        .unwrap_or_else(|| aingle_graph::NodeId::named("node:local"));
    let subject = format!("urn:aingle:index:{expected}");
    let payload = registration(expected, db.count, db.columns.len());
    let previous = dag
        .history_by_subject(&subject, usize::MAX)?
        .into_iter()
        .find(|a| a.author == author && a.payload == payload);
    let action = if let Some(action) = previous {
        if !key.verifying_key().verify(&action)? {
            return Err("unverified native index registration".into());
        }
        action
    } else {
        let mut action = DagAction {
            parents: dag.tips()?,
            seq: state.next_dag_seq(&author, Some(dag)),
            author,
            timestamp: aingle_time::Timestamp::now(),
            payload,
            signature: None,
        };
        key.sign(&mut action);
        dag.put(&action)?;
        graph.flush()?;
        action
    };
    tracing::info!(%expected, triples=db.count, "Registered native RDF index");
    state.native_index = Some(Arc::new(Mount {
        partition,
        shard_lookup: std::env::var("AINGLE_INDEX_SHARD_LOOKUP").as_deref() == Ok("1"),
        db: Arc::new(db),
        projection: Default::default(),
        signer: std::env::var("AINGLE_STUDIO_PROJECTION_KEY")
            .ok()
            .filter(|v| !v.is_empty()),
        action: action.compute_hash(),
        public_key: key.verifying_key().to_hex(),
        token: blake3::hash(token.as_bytes()),
        slots: Arc::new(Semaphore::new(2)),
    }));
    Ok(())
}

type Chunk = io::Result<Vec<u8>>;
struct Stream(mpsc::Sender<Chunk>);
impl Write for Stream {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0
            .blocking_send(Ok(data.to_vec()))
            .map_err(|_| io::ErrorKind::BrokenPipe)?;
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn write_select(
    db: &Snapshot,
    query: &spargebra::Query,
    derived: bool,
    mut out: impl Write,
) -> io::Result<()> {
    if let Some(scan) = (!derived)
        .then(|| super::scan_select::projection(query))
        .flatten()
    {
        scan.write(db, &mut out)?;
    } else if let Some(path) = super::path_select::two_hop(query) {
        path.write(db, &mut out)?;
    } else if let Some(tsv) = (!derived).then(|| aggregate::evaluate(db, query)).flatten() {
        out.write_all(tsv.as_bytes())?;
    } else {
        let result = QueryEvaluator::new()
            .prepare(query)
            .execute(db.dataset())
            .map_err(io::Error::other)?;
        let QueryResults::Solutions(rows) = result else {
            return Err(io::Error::other("expected SELECT"));
        };
        let vars = rows.variables().to_vec();
        writeln!(
            out,
            "{}",
            vars.iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\t")
        )?;
        for row in rows {
            let row = row.map_err(io::Error::other)?;
            for (i, v) in vars.iter().enumerate() {
                if i != 0 {
                    out.write_all(b"\t")?;
                }
                if let Some(t) = row.get(v) {
                    write!(out, "{t}")?;
                }
            }
            out.write_all(b"\n")?;
        }
    }
    out.flush()
}

fn authorize(
    state: &AppState,
    digest: &str,
    headers: &HeaderMap,
) -> Result<Arc<Mount>, StatusCode> {
    let Some(mount) = state.native_index.as_ref() else {
        return Err(StatusCode::NOT_FOUND);
    };
    if !headers
        .get("x-aingle-index-token")
        .is_some_and(|v| blake3::hash(v.as_bytes()) == mount.token)
    {
        return Err(StatusCode::UNAUTHORIZED);
    }
    if digest != mount.db.digest.to_hex().as_str() {
        return Err(StatusCode::NOT_FOUND);
    }
    Ok(mount.clone())
}

/// Read the signed action back from the DAG. Never sign a replacement on GET.
pub(crate) async fn provenance(
    State(state): State<AppState>,
    Path(digest): Path<String>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, StatusCode> {
    let mount = authorize(&state, &digest, &headers)?;
    let graph = state.graph.read().await;
    let action = graph
        .dag_store()
        .ok_or(StatusCode::CONFLICT)?
        .get(&mount.action)
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
        .ok_or(StatusCode::CONFLICT)?;
    let proof = IndexProof::new(&mount.db, mount.public_key.clone(), action);
    if proof.action_hash != mount.action.to_hex()
        || proof.verify_snapshot(&mount.db, &mount.public_key).is_err()
    {
        return Err(StatusCode::CONFLICT);
    }
    Ok(([(header::CACHE_CONTROL, "no-store")], axum::Json(proof)))
}

impl Mount {
    fn view(&self, headers: &HeaderMap) -> Result<(Arc<Snapshot>, Option<String>), StatusCode> {
        let Some(header) = headers.get("x-aingle-revision") else {
            return Ok((self.db.clone(), None));
        };
        let revision = header.to_str().map_err(|_| StatusCode::BAD_REQUEST)?;
        let slot = self
            .projection
            .try_lock()
            .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
        let (head, view) = slot
            .as_ref()
            .filter(|(head, _)| head == revision)
            .ok_or(StatusCode::CONFLICT)?;
        Ok((view.clone(), Some(head.clone())))
    }
}

// Check the envelope before parsing. Both wire types reject unknown fields.
// Keep authenticated archive parsing on the blocking pool and return no input
// or parser diagnostics to the caller.
pub(super) fn json_object<T: serde::de::DeserializeOwned>(
    headers: &HeaderMap,
    body: &[u8],
    limit: usize,
) -> Result<T, StatusCode> {
    if body.len() > limit {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let mut types = headers.get_all(header::CONTENT_TYPE).iter();
    let media = types
        .next()
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.split(';').next());
    if types.next().is_some()
        || !media.is_some_and(|s| s.trim().eq_ignore_ascii_case("application/json"))
    {
        return Err(StatusCode::UNSUPPORTED_MEDIA_TYPE);
    }
    if body.trim_ascii_start().first() != Some(&b'{') {
        return Err(StatusCode::BAD_REQUEST);
    }
    axum::Json::<T>::from_bytes(body)
        .map(|axum::Json(value)| value)
        .map_err(|_| StatusCode::BAD_REQUEST)
}

/// Accept signed history only from the operator-pinned workspace. Never ingest
/// client-provided rows. Replaying into memory cannot advance either DAG.
pub(crate) async fn project(
    State(state): State<AppState>,
    Path(digest): Path<String>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<impl IntoResponse, StatusCode> {
    let mount = authorize(&state, &digest, &headers)?;
    if mount.signer.is_none() {
        return Err(StatusCode::FORBIDDEN);
    }
    let permit = mount
        .slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let archive: crate::rest::studio::Archive =
            json_object(&headers, &body, super::PROJECTION_LIMIT)?;
        let signer = mount.signer.as_ref().ok_or(StatusCode::FORBIDDEN)?;
        archive.verify(signer).map_err(|_| StatusCode::FORBIDDEN)?;
        let mut slot = mount
            .projection
            .lock()
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
        if let Some((head, _)) = slot.as_ref() {
            if !archive
                .actions
                .iter()
                .any(|a| a.compute_hash().to_hex() == *head)
            {
                return Err(StatusCode::CONFLICT);
            }
        }
        let graph = aingle_graph::GraphDB::replay_in_memory(&archive.actions)
            .map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?;
        let rows = graph
            .find(aingle_graph::TriplePattern::any())
            .map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?;
        let view = mount
            .db
            .overlay(rows, slot.as_ref().map(|(_, view)| view.as_ref()))
            .map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?;
        let count = view.count;
        *slot = Some((archive.tip.clone(), Arc::new(view)));
        Ok(serde_json::json!({
            "digest":digest, "action_hash":mount.action.to_hex(),
            "revision":archive.tip, "signer":signer, "count":count
        }))
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)??;
    Ok(([(header::CACHE_CONTROL, "no-store")], axum::Json(result)))
}

/// Only an explicitly partitioned base snapshot may sign a shard contribution.
pub(crate) async fn shard_counts(
    State(state): State<AppState>,
    Path(digest): Path<String>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<impl IntoResponse, StatusCode> {
    let mount = authorize(&state, &digest, &headers)?;
    let partition = mount.partition.ok_or(StatusCode::NOT_FOUND)?;
    if headers.contains_key("x-aingle-revision") {
        return Err(StatusCode::CONFLICT);
    }
    let request = json_object::<super::federation::Request>(&headers, &body, 16 * 1024)?;
    let key = state.dag_signing_key.clone().ok_or(StatusCode::CONFLICT)?;
    let permit = mount
        .slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        partition.contribute(&mount.db, &mount.action, &key, request)
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    .map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?;
    Ok(([(header::CACHE_CONTROL, "no-store")], axum::Json(result)))
}

/// Row disclosure requires an explicit opt-in in addition to partitioning.
/// The immutable base registration never attests to an editable projection.
pub(crate) async fn shard_lookup(
    State(state): State<AppState>,
    Path(digest): Path<String>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<impl IntoResponse, StatusCode> {
    let mount = authorize(&state, &digest, &headers)?;
    let partition = mount
        .partition
        .filter(|_| mount.shard_lookup)
        .ok_or(StatusCode::NOT_FOUND)?;
    if headers.contains_key("x-aingle-revision") {
        return Err(StatusCode::CONFLICT);
    }
    if headers.get_all("x-aingle-index-token").iter().count() != 1 {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let job = json_object::<super::federation::lookup::Job>(&headers, &body, 16 * 1024)?;
    let key = state.dag_signing_key.clone().ok_or(StatusCode::CONFLICT)?;
    let permit = mount
        .slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let result = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        job.sign(partition, &mount.db, &mount.action, &key)
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    .map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?;
    Ok(([(header::CACHE_CONTROL, "no-store")], axum::Json(result)))
}

/// Explore one page of the mounted index. Never query the live default graph.
pub(crate) async fn explore(
    State(state): State<AppState>,
    Path(digest): Path<String>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<impl IntoResponse, StatusCode> {
    let mount = authorize(&state, &digest, &headers)?;
    let req = json_object::<super::explore::Request>(&headers, &body, super::EXPLORE_LIMIT)?;
    let permit = mount
        .slots
        .clone()
        .try_acquire_owned()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let action_hash = mount.action.to_hex();
    let (db, revision) = mount.view(&headers)?;
    let data = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        // A combined view may contain extra facts. Never attribute those to
        // the signed base registration, even when both terms exist there.
        match req {
            super::explore::Request::IndexSlice { .. }
            | super::explore::Request::IndexFrame { .. }
            | super::explore::Request::IndexFact { .. } => mount.db.explore(req),
            _ => db.explore(req),
        }
    })
    .await
    .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?
    .ok_or(StatusCode::BAD_REQUEST)?;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        axum::Json(
            serde_json::json!({"digest":digest,"action_hash":action_hash.as_str(),"revision":revision,"data":data}),
        ),
    ))
}

/// Return TSV in bounded chunks. Fail before sending a success status if
/// evaluation fails up front, and terminate the stream on a late row error.
pub(crate) async fn select(
    State(state): State<AppState>,
    Path(digest): Path<String>,
    headers: HeaderMap,
    body: String,
) -> Response {
    let mount = match authorize(&state, &digest, &headers) {
        Ok(mount) => mount,
        Err(status) => return status.into_response(),
    };
    let action_hash = mount.action.to_hex();
    if !headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.split(';')
                .next()
                .is_some_and(|s| s.trim().eq_ignore_ascii_case("application/sparql-query"))
        })
    {
        return StatusCode::UNSUPPORTED_MEDIA_TYPE.into_response();
    }
    if body.len() > 65536 {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let Ok(permit) = mount.slots.clone().try_acquire_owned() else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    let Ok(parsed) = super::super::parse_sparql(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if !matches!(
        &parsed.query,
        spargebra::Query::Select { dataset: None, .. }
    ) {
        return (
            StatusCode::BAD_REQUEST,
            "Expected SELECT over the mounted graph",
        )
            .into_response();
    }
    let (db, revision) = match mount.view(&headers) {
        Ok(v) => v,
        Err(e) => return e.into_response(),
    };
    let derived = revision.is_some();
    let (sender, mut receiver) = mpsc::channel::<Chunk>(4);
    let worker = sender.clone();
    tokio::spawn(async move {
        let result = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            write_select(
                &db,
                &parsed.query,
                derived,
                BufWriter::with_capacity(256 * 1024, Stream(worker)),
            )
        })
        .await;
        if !matches!(result, Ok(Ok(()))) {
            let _ = sender
                .send(Err(io::Error::other("index evaluation failed")))
                .await;
        }
    });
    let Some(Ok(first)) = receiver.recv().await else {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    };
    use tokio_stream::StreamExt;
    let chunks = tokio_stream::once(Ok(first)).chain(ReceiverStream::new(receiver));
    (
        [
            (
                header::CONTENT_TYPE,
                "text/tab-separated-values; charset=utf-8",
            ),
            (header::CACHE_CONTROL, "no-store"),
            (
                header::HeaderName::from_static("x-aingle-index-digest"),
                digest.as_str(),
            ),
            (
                header::HeaderName::from_static("x-aingle-dag-action"),
                action_hash.as_str(),
            ),
            (
                header::HeaderName::from_static("x-aingle-revision"),
                revision.as_deref().unwrap_or("base"),
            ),
            (
                header::LINK,
                format!("</api/v1/indexes/{digest}/provenance>; rel=\"describedby\"").as_str(),
            ),
        ],
        Body::from_stream(chunks),
    )
        .into_response()
}

#[cfg(test)]
mod input_tests {
    use super::*;
    use crate::rest::studio::Archive;
    use crate::sparql::native::explore::Request;

    #[test]
    fn native_routes_require_one_bounded_typed_json_object() {
        let mut headers = HeaderMap::new();
        let body = br#" {"op":"overview"} "#;
        let parse = |headers: &HeaderMap, payload: &[u8]| {
            json_object::<Request>(headers, payload, body.len()).err()
        };
        assert_eq!(
            parse(&headers, body),
            Some(StatusCode::UNSUPPORTED_MEDIA_TYPE)
        );
        headers.insert(
            header::CONTENT_TYPE,
            "application/json; charset=utf-8".parse().unwrap(),
        );
        assert_eq!(parse(&headers, body), None);
        assert_eq!(
            parse(&headers, &[b' '; 64]),
            Some(StatusCode::PAYLOAD_TOO_LARGE)
        );
        for malformed in [
            b"".as_slice(),
            b"[]",
            b"null",
            b"{}{}",
            b"{",
            br#"{"op":"other"}"#,
        ] {
            assert_eq!(parse(&headers, malformed), Some(StatusCode::BAD_REQUEST));
            assert_eq!(
                json_object::<Archive>(&headers, malformed, 64).err(),
                Some(StatusCode::BAD_REQUEST)
            );
        }
        let extra = br#"{"op":"overview","extra":0}"#;
        assert_eq!(
            json_object::<Request>(&headers, extra, 128).err(),
            Some(StatusCode::BAD_REQUEST)
        );
        let archive = br#"{"format":"","signer":"","tip":"","actions":[]}"#;
        assert_eq!(
            json_object::<Archive>(&headers, archive, 8).err(),
            Some(StatusCode::PAYLOAD_TOO_LARGE)
        );
        assert_eq!(
            json_object::<Archive>(&headers, &[archive.as_slice(), b"{}"].concat(), 128).err(),
            Some(StatusCode::BAD_REQUEST)
        );
        headers.append(header::CONTENT_TYPE, "text/plain".parse().unwrap());
        assert_eq!(
            json_object::<Archive>(&headers, archive, 128).err(),
            Some(StatusCode::UNSUPPORTED_MEDIA_TYPE)
        );
    }
}
