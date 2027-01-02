// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: MPL-2.0

//! Plan one bounded read or route one edit across independently signed Studio
//! projects. The bridge supplies its trusted pins, opens the selected projects
//! and checks their actual heads. Planning never opens a path or commits a DAG.
use super::*;
use aingle_graph::dag::{CANONICAL_SPEC, HASH_ALG, SIGNATURE_ALG, SIGNED_MESSAGE};
use axum::{
    body::Bytes,
    http::{header, HeaderMap},
    Extension,
};
use dag::DagActionDto;
use std::{collections::HashMap, sync::Arc};
use tokio::sync::Mutex;

const MAX_PARTS: usize = 128;
const MAX_ACTIONS: usize = 1024;
const MAX_CATALOG: usize = 2 * 1024 * 1024;
const PREFIX: &str = "urn:aingle:collection:v1:";

#[derive(Deserialize)]
struct Input {
    catalog: DagActionDto,
    signer: String,
    pin: String,
    #[serde(default, deserialize_with = "bounded::<_, _, MAX_PARTS>")]
    advances: Vec<Advance>,
    #[serde(flatten)]
    op: Operation,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Advance {
    slot: usize,
    #[serde(deserialize_with = "bounded::<_, _, MAX_ACTIONS>")]
    actions: Vec<DagActionDto>,
}

// Bound both levels while decoding. A byte limit alone allows many small
// objects to expand into a large in-memory vector before signature checks.
fn bounded<'de, D, T, const LIMIT: usize>(decoder: D) -> std::result::Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    struct Items<T, const N: usize>(std::marker::PhantomData<T>);

    impl<'de, T: Deserialize<'de>, const N: usize> serde::de::Visitor<'de> for Items<T, N> {
        type Value = Vec<T>;

        fn expecting(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            write!(fmt, "at most {N} collection entries")
        }

        fn visit_seq<A: serde::de::SeqAccess<'de>>(
            self,
            mut seq: A,
        ) -> std::result::Result<Vec<T>, A::Error> {
            let mut items = Vec::new();
            while items.len() < N {
                let Some(item) = seq.next_element()? else {
                    return Ok(items);
                };
                items.push(item);
            }
            if seq.next_element::<serde::de::IgnoredAny>()?.is_some() {
                return Err(serde::de::Error::invalid_length(N + 1, &self));
            }
            Ok(items)
        }
    }

    decoder.deserialize_seq(Items::<T, LIMIT>(std::marker::PhantomData))
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Operation {
    Read {
        position: usize,
        limit: usize,
    },
    Insert {
        subject: String,
    },
    Replace {
        slot: usize,
        id: String,
        origin: String,
    },
    Delete {
        slot: usize,
        id: String,
        origin: String,
    },
}

// Field order is part of partitioned.py's compact, sorted JSON encoding.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Part {
    count: usize,
    signer: String,
    tip: String,
}

struct View {
    revision: String,
    parts: Vec<Part>,
    total: usize,
}

#[derive(Serialize)]
struct Span {
    slot: usize,
    start: usize,
    #[serde(flatten)]
    part: Part,
    offset: usize,
    limit: usize,
}

#[derive(Serialize)]
pub(super) struct Plan {
    signer: String,
    pin: String,
    revision: String,
    total: usize,
    slots: usize,
    parts: Vec<Span>,
}

// Only the last verified view, scoped to this loopback router. A cache hit
// never bypasses the live origin checks for a replacement or deletion.
#[derive(Clone, Default)]
pub(super) struct Cache(Arc<Mutex<Option<(blake3::Hash, View)>>>);

fn digest(value: &impl Serialize) -> Result<blake3::Hash> {
    let mut hasher = blake3::Hasher::new();
    serde_json::to_writer(&mut hasher, value).map_err(|_| invalid())?;
    Ok(hasher.finalize())
}

fn hash(s: &str) -> Result<DagActionHash> {
    if !s.is_ascii() {
        return Err(invalid());
    }
    DagActionHash::from_hex(s)
        .filter(|h| h.to_hex() == s)
        .ok_or_else(invalid)
}

// Rebuild the native action and require the literal canonical inputs to
// round-trip. Parsing and re-encoding a modified JSON string alone would
// accept alternate spellings that the node never signed.
fn verify(dto: &DagActionDto, signer: &str) -> Result<DagAction> {
    let proof = dto.verification.as_ref().ok_or_else(invalid)?;
    let c = &proof.canonical;
    let [parent] = c.parents.as_slice() else {
        return Err(invalid());
    };
    if !dto.signed
        || dto.signature_status != "signed"
        || dto.seq == 0
        || dto.parents != c.parents
        || dto.seq != c.seq
        || dto.timestamp != c.timestamp_rfc3339
        || proof.spec != CANONICAL_SPEC
        || proof.hash_alg != HASH_ALG
        || proof.signature_alg != SIGNATURE_ALG
        || proof.signed_message != SIGNED_MESSAGE
        || proof.public_key.as_deref() != Some(signer)
        || proof.key_id.as_deref() != Some(signer)
        || proof.signature.len() != 128
    {
        return Err(invalid());
    }
    let key = DagVerifyingKey::from_hex(signer).map_err(|_| invalid())?;
    if key.to_hex() != signer {
        return Err(invalid());
    }
    let signature = hex::decode(&proof.signature).map_err(|_| invalid())?;
    let expected = hash(&dto.hash)?;
    key.verify_digest(&expected, &signature)
        .map_err(|_| invalid())?;
    let action = DagAction {
        parents: vec![hash(parent)?],
        author: serde_json::from_str(&c.author_json).map_err(|_| invalid())?,
        seq: c.seq,
        timestamp: aingle_time::Timestamp::parse_from_rfc3339(&c.timestamp_rfc3339)
            .map_err(|_| invalid())?,
        payload: serde_json::from_str(&c.payload_json).map_err(|_| invalid())?,
        signature: Some(signature),
    };
    let canonical = action.canonical();
    if canonical.author_json != c.author_json
        || canonical.payload_json != c.payload_json
        || canonical.timestamp_rfc3339 != c.timestamp_rfc3339
        || canonical.hash() != expected
        || action.author.to_string() != dto.author
        || UserProof::verify_action(&action, &key)
            .map_err(|_| invalid())?
            .is_none()
    {
        return Err(invalid());
    }
    Ok(action)
}

fn catalog(input: &Input) -> Result<Vec<Part>> {
    if input.catalog.hash != input.pin
        || serde_json::to_vec(&input.catalog)
            .map_err(|_| invalid())?
            .len()
            > MAX_CATALOG
    {
        return Err(invalid());
    }
    let action = verify(&input.catalog, &input.signer)?;
    let DagPayload::Batch { ops } = action.payload else {
        return Err(invalid());
    };
    let [DagPayload::TripleInsert { triples }, DagPayload::Custom { .. }] = ops.as_slice() else {
        return Err(invalid());
    };
    if !(1..=MAX_PARTS).contains(&triples.len()) {
        return Err(invalid());
    }
    let mut parts = Vec::with_capacity(triples.len());
    let mut signers = HashSet::new();
    for row in triples {
        let literal = row.object.as_str().ok_or_else(invalid)?;
        let part: Part = serde_json::from_str(literal).map_err(|_| invalid())?;
        hash(&part.signer)?;
        hash(&part.tip)?;
        if !(1..=MAX_EDITABLE_FACTS).contains(&part.count)
            || !signers.insert(part.signer.clone())
            || serde_json::to_string(&part).map_err(|_| invalid())? != literal
            || row.provenance.is_some()
            || row.predicate != "urn:aingle:collection:v1:partition"
        {
            return Err(invalid());
        }
        parts.push(part);
    }
    let snapshot = digest(&parts)?.to_hex();
    for (slot, row) in triples.iter().enumerate() {
        if row.subject != format!("{PREFIX}{snapshot}:slot:{slot}") {
            return Err(invalid());
        }
    }
    Ok(parts)
}

// The base catalog attests the initial count. Detect contradictions within
// the supplied suffix without pretending to have the remote materialized set.
fn advance(part: &mut Part, actions: &[DagActionDto]) -> Result<()> {
    let mut last_seq = None;
    let mut touched = HashMap::new();
    for dto in actions {
        let action = verify(dto, &part.signer)?;
        if action.parents[0].to_hex() != part.tip
            || last_seq.is_some_and(|seq: u64| seq.checked_add(1) != Some(action.seq))
        {
            return Err(invalid());
        }
        let DagPayload::Batch { ops } = action.payload else {
            return Err(invalid());
        };
        let mut removed = 0;
        let mut added = 0;
        let mut seen = HashSet::new();
        for change in &ops[..ops.len() - 1] {
            match change {
                DagPayload::TripleDelete {
                    triple_ids,
                    subjects,
                } if !triple_ids.is_empty()
                    && triple_ids.len() == subjects.len()
                    && removed == 0
                    && added == 0 =>
                {
                    removed = triple_ids.len();
                    if removed > MAX_CHANGE || subjects.iter().any(String::is_empty) {
                        return Err(invalid());
                    }
                    for raw in triple_ids {
                        let id = TripleId::new(*raw);
                        if !seen.insert(id.clone()) || touched.insert(id, false) == Some(false) {
                            return Err(invalid());
                        }
                    }
                }
                DagPayload::TripleInsert { triples } if !triples.is_empty() && added == 0 => {
                    added = triples.len();
                    if added + removed > MAX_CHANGE {
                        return Err(invalid());
                    }
                    for row in triples {
                        validate_insert(row)?;
                        let id = temporal::identity(row)?;
                        if !seen.insert(id.clone()) || touched.insert(id, true) == Some(true) {
                            return Err(invalid());
                        }
                    }
                }
                _ => return Err(invalid()),
            }
        }
        part.count = part
            .count
            .checked_sub(removed)
            .and_then(|n| n.checked_add(added))
            .filter(|n| *n <= MAX_EDITABLE_FACTS)
            .ok_or_else(invalid)?;
        part.tip.clone_from(&dto.hash);
        last_seq = Some(action.seq);
    }
    Ok(())
}

impl View {
    fn verified(input: &Input) -> Result<Self> {
        let mut parts = catalog(input)?;
        let mut remaining = MAX_ACTIONS;
        let mut seen = HashSet::new();
        for suffix in &input.advances {
            if suffix.actions.is_empty() || !seen.insert(suffix.slot) {
                return Err(invalid());
            }
            remaining = remaining
                .checked_sub(suffix.actions.len())
                .ok_or_else(invalid)?;
            advance(
                parts.get_mut(suffix.slot).ok_or_else(invalid)?,
                &suffix.actions,
            )?;
        }
        let heads = parts.iter().map(|p| (&p.tip, p.count)).collect::<Vec<_>>();
        let revision = digest(&("aingle.collection.view.v1", &input.pin, heads))?
            .to_hex()
            .to_string();
        let total = parts.iter().map(|p| p.count).sum();
        Ok(Self {
            revision,
            parts,
            total,
        })
    }

    fn spans(&self, op: &Operation) -> Result<Vec<Span>> {
        let (range, owner) = match op {
            Operation::Read { position, limit } => {
                if !(1..=512).contains(limit) || *position == 0 || *position > self.total.max(1) {
                    return Err(invalid());
                }
                let first = position - 1;
                (first..(first + limit).min(self.total), None)
            }
            Operation::Insert { subject } => {
                if subject.len() > 4096
                    || subject.chars().count() > 1024
                    || !["urn:", "http://", "https://"]
                        .iter()
                        .any(|prefix| subject.starts_with(prefix) && subject.len() > prefix.len())
                    || subject
                        .chars()
                        .any(|c| c <= ' ' || r#"<>"{}|\^"#.contains(c))
                {
                    return Err(invalid());
                }
                let hash = blake3::hash(subject.as_bytes());
                let prefix = u64::from_le_bytes(
                    hash.as_bytes()[..8]
                        .try_into()
                        .expect("fixed digest prefix"),
                );
                let slot = (prefix % self.parts.len() as u64) as usize;
                if self.parts[slot].count == MAX_EDITABLE_FACTS {
                    return Err(invalid());
                }
                (0..0, Some(slot))
            }
            Operation::Replace { slot, id, origin } | Operation::Delete { slot, id, origin } => {
                hash(id)?;
                hash(origin)?;
                if *slot >= self.parts.len() {
                    return Err(invalid());
                }
                (0..0, Some(*slot))
            }
        };
        let mut start = 0;
        let mut spans = Vec::new();
        for (slot, part) in self.parts.iter().enumerate() {
            let end = start + part.count;
            let left = start.max(range.start);
            let right = end.min(range.end);
            if owner == Some(slot) || left < right {
                spans.push(Span {
                    slot,
                    start,
                    part: part.clone(),
                    offset: left - start,
                    limit: right.saturating_sub(left),
                });
            }
            start = end;
        }
        Ok(spans)
    }
}

fn prepare(cache: &mut Option<(blake3::Hash, View)>, body: &[u8]) -> Result<(Plan, Operation)> {
    if body.len() > MAX_STUDIO_BODY || body.trim_ascii_start().first() != Some(&b'{') {
        return Err(invalid());
    }
    let Json(input) = Json::<Input>::from_bytes(body).map_err(|_| invalid())?;
    // Reject oversized aggregate histories before hashing or touching the cache.
    if input
        .advances
        .iter()
        .map(|a| a.actions.len())
        .sum::<usize>()
        > MAX_ACTIONS
    {
        return Err(invalid());
    }
    let key = digest(&(&input.signer, &input.pin, &input.catalog, &input.advances))?;
    if cache.as_ref().is_none_or(|(last, _)| *last != key) {
        *cache = Some((key, View::verified(&input)?));
    }
    let view = &cache.as_ref().ok_or_else(invalid)?.1;
    let plan = Plan {
        signer: input.signer,
        pin: input.pin,
        revision: view.revision.clone(),
        slots: view.parts.len(),
        total: view.total,
        parts: view.spans(&input.op)?,
    };
    Ok((plan, input.op))
}

async fn check_origin(state: AppState, part: &Part, id: String, origin: String) -> Result<()> {
    let cache = state.studio_temporal.clone();
    let frame = temporal::Query::Frame {
        base: part.tip.clone(),
        target: part.tip.clone(),
        subject: None,
        offset: 0,
        limit: Some(1),
    };
    let Json(page) =
        temporal::query(State(state.clone()), Extension(cache.clone()), Json(frame)).await?;
    if page["signer"] != part.signer || page["total"] != part.count {
        return Err(invalid());
    }
    let lineage = temporal::Query::Lineage {
        base: part.tip.clone(),
        target: part.tip.clone(),
        id,
    };
    let Json(row) = temporal::query(State(state), Extension(cache), Json(lineage)).await?;
    if row["present"] != true
        || row["events"][0]["kind"] != "insert"
        || row["events"][0]["hash"] != origin
    {
        return Err(invalid());
    }
    Ok(())
}

pub(super) async fn plan(
    State(state): State<AppState>,
    Extension(cache): Extension<Cache>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<impl IntoResponse> {
    let mut content = headers.get_all(header::CONTENT_TYPE).iter();
    if !content
        .next()
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("application/json"))
        || content.next().is_some()
    {
        return Err(invalid());
    }
    let mut cached = cache.0.lock_owned().await;
    let (plan, op) = tokio::task::spawn_blocking(move || prepare(&mut cached, &body))
        .await
        .map_err(|_| Error::Internal("Studio collection worker failed".into()))??;
    if let Operation::Replace { id, origin, .. } | Operation::Delete { id, origin, .. } = op {
        check_origin(state, &plan.parts[0].part, id, origin).await?;
    }
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(plan)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn request() -> Value {
        json!({
            "catalog": {
                "hash": "", "parents": [], "author": "", "seq": 0, "timestamp": "",
                "payload_type": "", "payload_summary": "", "signed": false,
                "signature_status": "unsigned"
            },
            "signer": "", "pin": "", "op": "read", "position": 1, "limit": 1
        })
    }

    #[test]
    fn bound_suffixes_and_actions_during_decode() {
        let mut body = request();
        let suffix = json!({"slot": 0, "actions": [body["catalog"].clone()]});
        body["advances"] = json!(vec![suffix.clone(); MAX_PARTS]);
        assert!(Json::<Input>::from_bytes(&serde_json::to_vec(&body).unwrap()).is_ok());
        body["advances"].as_array_mut().unwrap().push(suffix);
        assert!(Json::<Input>::from_bytes(&serde_json::to_vec(&body).unwrap()).is_err());
        body["advances"] =
            json!([{"slot": 0, "actions": vec![body["catalog"].clone(); MAX_ACTIONS]}]);
        assert!(Json::<Input>::from_bytes(&serde_json::to_vec(&body).unwrap()).is_ok());
        let action = body["catalog"].clone();
        body["advances"][0]["actions"]
            .as_array_mut()
            .unwrap()
            .push(action);
        assert!(Json::<Input>::from_bytes(&serde_json::to_vec(&body).unwrap()).is_err());
    }

    #[test]
    fn invalid_envelopes_never_populate_the_verified_cache() {
        let valid_shape = request().to_string();
        let mut cache = None;
        for body in [
            "[]".to_string(),
            format!("{valid_shape}{{}}"),
            valid_shape.replace("\"read\"", "\"unknown\""),
            valid_shape.replace("\"position\":1", "\"position\":1,\"position\":2"),
            valid_shape,
        ] {
            assert!(prepare(&mut cache, body.as_bytes()).is_err());
            assert!(cache.is_none());
        }
    }
}
