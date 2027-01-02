// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: MPL-2.0

use super::*;
use crate::sparql::native::{client::bounded_json, IndexClient, IndexProof};
use aingle_graph::dag::DagVerifyingKey;
use axum::{
    extract::{DefaultBodyLimit, Path, State},
    http::{header, HeaderMap, StatusCode},
    response::IntoResponse,
    routing::post,
    Json, Router,
};
use futures::future::try_join_all;
use std::{ffi::OsString, fs::File, io::Read, net::SocketAddr, sync::Arc, time::Duration};
use tokio::{sync::Semaphore, time::timeout};

mod reads;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Member {
    slot: usize,
    origin: String,
    digest: String,
    public_key: String,
    action_hash: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Group {
    listen: SocketAddr,
    width: usize,
    total_triples: u64,
    members: Vec<Member>,
}

impl Group {
    fn revision(&self) -> Result<String, Failure> {
        if !self.listen.ip().is_loopback()
            || self.listen.port() == 0
            || self.total_triples == 0
            || !(1..=MAX_WIDTH).contains(&self.width)
            || self.width != self.members.len()
        {
            return Err("invalid or incomplete shard configuration".into());
        }
        let (mut origins, mut digests, mut keys) = (HashSet::new(), HashSet::new(), HashSet::new());
        for (i, m) in self.members.iter().enumerate() {
            let url = reqwest::Url::parse(&m.origin)?;
            let local = url.host_str().is_some_and(|host| {
                host.trim_matches(['[', ']'])
                    .parse::<std::net::IpAddr>()
                    .is_ok_and(|ip| ip.is_loopback())
            });
            if m.slot != i
                || !valid_hash(&m.digest)
                || !valid_hash(&m.action_hash)
                || !valid_hash(&m.public_key)
                || DagVerifyingKey::from_hex(&m.public_key).is_err()
                || !(url.scheme() == "https" || (url.scheme() == "http" && local))
                || url.path() != "/"
                || url.query().is_some()
                || url.fragment().is_some()
                || !url.username().is_empty()
                || url.password().is_some()
                || url.port() == Some(0)
                || !origins.insert(url)
                || !digests.insert(&m.digest)
                || !keys.insert(&m.public_key)
            {
                return Err("invalid, duplicate or untrusted shard member".into());
            }
        }
        let bytes = serde_json::to_vec(&(
            "aingle.rdf.subject-shard.v1",
            self.width,
            self.total_triples,
            &self.members,
        ))?;
        Ok(blake3::hash(&bytes).to_hex().to_string())
    }

    fn check(&self, proof: &IndexProof, slot: usize) -> Result<(), String> {
        let pin = &self.members[slot];
        if proof.action_hash != pin.action_hash || proof.triples == 0 {
            return Err("unexpected shard registration".into());
        }
        proof.verify(
            blake3::Hash::from_hex(&pin.digest).map_err(|_| "invalid digest")?,
            &pin.public_key,
        )?;
        DagVerifyingKey::from_hex(&pin.public_key)
            .map_err(|_| "invalid key")?
            .verify_digest(
                &proof.action.compute_hash(),
                proof
                    .action
                    .signature
                    .as_deref()
                    .ok_or("unsigned registration")?,
            )
            .map_err(|_| "invalid registration signature".into())
    }

    // At startup pin the immutable registrations once. Saved reports are
    // untrusted input and must repeat this verification before reduction.
    fn registrations<'a>(
        &self,
        proofs: impl ExactSizeIterator<Item = &'a IndexProof>,
    ) -> Result<(), String> {
        if proofs.len() != self.width {
            return Err("missing shard registration".into());
        }
        let mut total = 0u64;
        for (i, proof) in proofs.enumerate() {
            self.check(proof, i)?;
            total = total
                .checked_add(proof.triples as u64)
                .ok_or("index size overflow")?;
        }
        if total != self.total_triples {
            return Err("unexpected total graph size".into());
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Query {
    predicates: Vec<String>,
}

const MAX_QUERY_BYTES: usize = 16 * 1024;

impl Query {
    fn parse(headers: &HeaderMap, body: &[u8]) -> Result<Self, StatusCode> {
        let query: Self = super::super::http::json_object(headers, body, MAX_QUERY_BYTES)?;
        if !valid_predicates(&query.predicates) {
            return Err(StatusCode::BAD_REQUEST);
        }
        Ok(query)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Part {
    proof: IndexProof,
    summary: Summary,
    signature: Vec<u8>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Report {
    revision: String,
    nonce: String,
    predicates: Vec<String>,
    parts: Vec<Part>,
    summary: Summary,
}

impl Report {
    fn request(&self, slot: usize, width: usize) -> Request {
        Request {
            partition: Partition { slot, width },
            revision: self.revision.clone(),
            nonce: self.nonce.clone(),
            predicates: self.predicates.clone(),
        }
    }

    // Recompute the aggregate from signed contributions; never trust a total
    // supplied by the coordinator, the request or an individual worker.
    fn reduce(&self, group: &Group, revision: &str) -> Result<Summary, String> {
        if self.revision != revision
            || !valid_hash(&self.nonce)
            || !valid_predicates(&self.predicates)
            || self.parts.len() != group.width
        {
            return Err("incomplete or stale shard report".into());
        }
        let mut result = Summary::zero(self.predicates.len());
        for (slot, part) in self.parts.iter().enumerate() {
            let pin = &group.members[slot];
            let hash = challenge(
                &self.request(slot, group.width),
                &pin.digest,
                &pin.action_hash,
                &part.summary,
            )?;
            DagVerifyingKey::from_hex(&pin.public_key)
                .map_err(|_| "invalid key")?
                .verify_digest(&hash, &part.signature)
                .map_err(|_| "invalid shard response signature")?;
            result.add(&part.summary, part.proof.triples as u64)?;
        }
        Ok(result)
    }
}

struct Coordinator {
    group: Group,
    revision: String,
    clients: Vec<IndexClient>,
    token: blake3::Hash,
    lookup_token: Option<blake3::Hash>,
    slots: Semaphore,
}

impl Coordinator {
    fn authorize(
        &self,
        headers: &HeaderMap,
        revision: &str,
        token: blake3::Hash,
    ) -> Result<(), StatusCode> {
        let mut tokens = headers.get_all("x-aingle-shard-token").iter();
        if tokens
            .next()
            .is_none_or(|v| blake3::hash(v.as_bytes()) != token)
            || tokens.next().is_some()
        {
            return Err(StatusCode::UNAUTHORIZED);
        }
        if revision != self.revision || headers.contains_key("x-aingle-revision") {
            return Err(StatusCode::CONFLICT);
        }
        Ok(())
    }

    async fn execute(&self, query: Query) -> Result<Report, String> {
        let mut report = Report {
            revision: self.revision.clone(),
            nonce: blake3::Hash::from(rand::random::<[u8; 32]>())
                .to_hex()
                .to_string(),
            summary: Summary::zero(query.predicates.len()),
            predicates: query.predicates,
            parts: Vec::new(),
        };
        let calls = self.clients.iter().enumerate().map(|(slot, client)| {
            let request = report.request(slot, self.group.width);
            async move {
                let response = client
                    .shard_counts()
                    .json(&request)
                    .send()
                    .await
                    .map_err(|_| "shard unavailable")?;
                let signed: Contribution = bounded_json(response, 8192).await?;
                Ok::<_, String>(Part {
                    proof: client.proof().clone(),
                    summary: signed.summary,
                    signature: signed.signature,
                })
            }
        });
        report.parts = try_join_all(calls).await?;
        report.summary = report.reduce(&self.group, &self.revision)?;
        Ok(report)
    }
}

async fn aggregate(
    State(state): State<Arc<Coordinator>>,
    Path(revision): Path<String>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<impl IntoResponse, StatusCode> {
    state.authorize(&headers, &revision, state.token)?;
    let query = Query::parse(&headers, &body)?;
    let _permit = state
        .slots
        .try_acquire()
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    let report = timeout(Duration::from_secs(10), state.execute(query))
        .await
        .map_err(|_| StatusCode::GATEWAY_TIMEOUT)?
        .map_err(|_| StatusCode::BAD_GATEWAY)?;
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(report)))
}

fn token(name: &str) -> Result<String, String> {
    std::env::var(name)
        .ok()
        .filter(|s| (32..=512).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_graphic()))
        .ok_or_else(|| format!("missing or invalid {name}"))
}

async fn serve(group: Group, revision: String) -> Result<(), Failure> {
    let secret = token("AINGLE_SHARD_TOKEN")?;
    let lookup = std::env::var_os("AINGLE_SHARD_LOOKUP_TOKEN")
        .map(|_| token("AINGLE_SHARD_LOOKUP_TOKEN"))
        .transpose()?;
    if lookup.as_ref() == Some(&secret) {
        return Err("lookup and aggregate tokens must differ".into());
    }
    let calls = group.members.iter().map(|m| {
        let secret = &secret;
        let lookup = lookup.as_ref();
        async move {
            let bearer = token(&format!("AINGLE_SHARD_TOKEN_{}", m.slot))?;
            if bearer == *secret || lookup == Some(&bearer) {
                return Err("coordinator and worker tokens must differ".to_string());
            }
            let digest = blake3::Hash::from_hex(&m.digest).map_err(|_| "invalid digest")?;
            IndexClient::connect(&m.origin, digest, &bearer, &m.public_key).await
        }
    });
    let clients = timeout(Duration::from_secs(15), try_join_all(calls)).await??;
    group.registrations(clients.iter().map(IndexClient::proof))?;
    let listener = tokio::net::TcpListener::bind(group.listen).await?;
    let state = Arc::new(Coordinator {
        group,
        revision,
        clients,
        token: blake3::hash(secret.as_bytes()),
        lookup_token: lookup.map(|t| blake3::hash(t.as_bytes())),
        slots: Semaphore::new(2),
    });
    let router = Router::new()
        .route("/api/v1/shards/{revision}/aggregate", post(aggregate))
        .route("/api/v1/shards/{revision}/lookup", post(reads::lookup))
        .layer(DefaultBodyLimit::max(MAX_QUERY_BYTES))
        .with_state(state);
    axum::serve(listener, router).await?;
    Ok(())
}

fn read<T: serde::de::DeserializeOwned>(path: &OsString, limit: u64) -> Result<T, Failure> {
    let mut bytes = Vec::new();
    File::open(path)?.take(limit + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit || bytes.trim_ascii_start().first() != Some(&b'{') {
        return Err("invalid shard file".into());
    }
    Ok(serde_json::from_slice(&bytes)?)
}

/// Start only the authenticated read coordinator, calculate a deployment pin
/// or verify a saved response offline. No general graph or write routes exist.
pub async fn command(args: &[OsString]) -> Result<(), Failure> {
    let group: Group = read(args.get(2).ok_or("missing shard configuration")?, 64 * 1024)?;
    let revision = group.revision()?;
    match (args[1].to_str(), args.len()) {
        (Some("--shard-revision"), 3) => println!("{revision}"),
        (Some("--verify-shard-lookup"), 6) if args[3].to_str() == Some(&revision) => {
            reads::verify(&group, &revision, &args[4], &args[5])?
        }
        (Some("--shard-coordinator"), 4) if args[3].to_str() == Some(&revision) => {
            serve(group, revision).await?
        }
        (Some("--verify-shard-report"), 5) if args[3].to_str() == Some(&revision) => {
            let report: Report = read(&args[4], 2 * 1024 * 1024)?;
            group.registrations(report.parts.iter().map(|p| &p.proof))?;
            if report.reduce(&group, &revision)? != report.summary {
                return Err("incorrect shard total".into());
            }
            println!("{}", serde_json::to_string(&report.summary)?);
        }
        _ => return Err("invalid shard command or pinned revision mismatch".into()),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aggregate_requires_one_bounded_json_object_with_valid_predicates() {
        let mut headers = HeaderMap::new();
        let body = br#"{"predicates":["urn:p"]}"#;
        assert_eq!(
            Query::parse(&headers, body).err(),
            Some(StatusCode::UNSUPPORTED_MEDIA_TYPE)
        );
        headers.insert(header::CONTENT_TYPE, "application/json".parse().unwrap());
        for invalid in [
            &br#"[["urn:p"]]"#[..],
            br#"{"predicates":["urn:p"],"extra":1}"#,
            br#"{"predicates":["urn:p"],"predicates":["urn:q"]}"#,
            br#"{"predicates":["urn:p","urn:p"]}"#,
            br#"{"predicates":[]}"#,
            br#"{"predicates":["not an IRI"]}"#,
            br#"{"predicates":["urn:p"]} {}"#,
        ] {
            assert_eq!(
                Query::parse(&headers, invalid).err(),
                Some(StatusCode::BAD_REQUEST)
            );
        }
        assert_eq!(
            Query::parse(&headers, &[b' '; 16385]).err(),
            Some(StatusCode::PAYLOAD_TOO_LARGE)
        );
        assert_eq!(Query::parse(&headers, body).unwrap().predicates, ["urn:p"]);
        headers.append(header::CONTENT_TYPE, "application/json".parse().unwrap());
        assert_eq!(
            Query::parse(&headers, body).err(),
            Some(StatusCode::UNSUPPORTED_MEDIA_TYPE)
        );
    }
}
