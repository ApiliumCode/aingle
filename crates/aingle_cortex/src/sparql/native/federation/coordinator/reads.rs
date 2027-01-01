// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: MPL-2.0

//! Owner-routed point reads. Batch results are all-or-nothing for the
//! requested owners, with no transaction or shared clock between indexes.
use super::*;
use crate::sparql::native::federation::lookup::{Job, Query as Lookup, Row, Signed, MAX_REPLY};
use futures::{stream, StreamExt, TryStreamExt};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Part {
    slot: usize,
    proof: IndexProof,
    rows: Vec<Row>,
    signature: Vec<u8>,
}

impl Part {
    fn verify(&self, group: &Group, job: &Job) -> Result<(), String> {
        if self.slot != job.partition.slot {
            return Err("wrong lookup partition".into());
        }
        let pin = &group.members[self.slot];
        group.check(&self.proof, self.slot)?;
        job.check_rows(&self.rows, self.proof.triples)?;
        let hash = job.challenge(&pin.digest, &pin.action_hash, &self.rows)?;
        DagVerifyingKey::from_hex(&pin.public_key)
            .map_err(|_| "invalid key")?
            .verify_digest(&hash, &self.signature)
            .map_err(|_| "invalid lookup signature".into())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Report {
    revision: String,
    nonce: String,
    query: Lookup,
    parts: Vec<Part>,
}

pub(super) fn verify(
    group: &Group,
    revision: &str,
    query: &OsString,
    path: &OsString,
) -> Result<(), Failure> {
    let expected: Lookup = read(query, MAX_QUERY_BYTES as u64)?;
    let report: Report = read(path, 3 * 1024 * 1024)?;
    if report.revision != revision || report.query != expected {
        return Err("lookup query or revision mismatch".into());
    }
    let jobs = expected.jobs(group.width, revision, &report.nonce)?;
    if report.parts.len() != jobs.len() {
        return Err("incomplete lookup report".into());
    }
    for (job, part) in jobs.iter().zip(&report.parts) {
        part.verify(group, job)?;
    }
    println!("{}", serde_json::to_string(&report)?);
    Ok(())
}

impl Coordinator {
    async fn lookup(&self, query: Lookup) -> Result<Report, String> {
        let nonce = blake3::Hash::from(rand::random::<[u8; 32]>())
            .to_hex()
            .to_string();
        let jobs = query.jobs(self.group.width, &self.revision, &nonce)?;
        let mut parts: Vec<Part> = stream::iter(jobs)
            .map(|job| async move {
                let slot = job.partition.slot;
                let client = &self.clients[slot];
                let response = client
                    .shard_lookup()
                    .json(&job)
                    .send()
                    .await
                    .map_err(|_| "lookup unavailable")?;
                let signed: Signed = bounded_json(response, MAX_REPLY).await?;
                let part = Part {
                    slot,
                    proof: client.proof().clone(),
                    rows: signed.rows,
                    signature: signed.signature,
                };
                part.verify(&self.group, &job)?;
                Ok::<_, String>(part)
            })
            .buffer_unordered(4)
            .try_collect()
            .await?;
        parts.sort_unstable_by_key(|part| part.slot);
        Ok(Report {
            revision: self.revision.clone(),
            nonce,
            query,
            parts,
        })
    }
}

pub(super) async fn lookup(
    State(state): State<Arc<Coordinator>>,
    Path(revision): Path<String>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<impl IntoResponse, StatusCode> {
    let token = state.lookup_token.ok_or(StatusCode::NOT_FOUND)?;
    state.authorize(&headers, &revision, token)?;
    let query: Lookup = crate::sparql::native::http::json_object(&headers, &body, MAX_QUERY_BYTES)?;
    if !query.valid() {
        return Err(StatusCode::BAD_REQUEST);
    }
    let _permit = state
        .slots
        .try_acquire()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let report = timeout(Duration::from_secs(10), state.lookup(query))
        .await
        .map_err(|_| StatusCode::GATEWAY_TIMEOUT)?
        .map_err(|_| StatusCode::BAD_GATEWAY)?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(report)))
}
