// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Reserved, write-once records. Authenticate the original bytes independently
//! from the workspace user proof and compare every projected RDF statement.
use super::{invalid, Error, GraphDB, Result, TripleInsertPayload, TriplePattern};
use aingle_graph::NodeId;
use base64::{engine::general_purpose::STANDARD, Engine};
use ed25519_dalek::{Signature, VerifyingKey};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};

pub(super) const PREFIX: &str = "urn:aingle:decision:v1:";
pub(super) const EVENT: &str = "urn:aingle:event:v1:";
const DOMAIN: &[u8] = b"aingle-connect-v1\n";

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Event {
    source: String,
    id: String,
    kind: String,
    agent: String,
    occurred_at: String,
    summary: String,
    #[serde(default)]
    depends_on: Vec<String>,
    #[serde(default, deserialize_with = "present_string")]
    supersedes: Option<String>,
}

fn present_string<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

fn denied() -> Error {
    Error::Forbidden("Connect event is reserved, invalid or already recorded".into())
}

pub(super) fn check_insert(
    graph: &GraphDB,
    actor: &str,
    rows: &[TripleInsertPayload],
) -> Result<()> {
    let account = std::env::var("AINGLE_CONNECT_ACCOUNT").ok();
    let connector = account.as_deref() == Some(actor);
    if !rows.iter().any(|r| r.subject.starts_with(EVENT)) {
        return if connector { Err(denied()) } else { Ok(()) };
    }
    if !connector {
        return Err(denied());
    }
    let sources = std::env::var("AINGLE_CONNECT_SOURCES").map_err(|_| denied())?;
    let pins = serde_json::from_str(&sources).map_err(|_| denied())?;
    verify(rows, &pins).map_err(|_| denied())?;
    // The writer holds the graph write lock across this lookup and commit.
    if !graph
        .find(TriplePattern::subject(NodeId::named(&rows[0].subject)))?
        .is_empty()
    {
        return Err(denied());
    }
    Ok(())
}

pub(super) fn check_remove(actor: &str, subject: &str) -> Result<()> {
    if subject.starts_with(EVENT) || std::env::var("AINGLE_CONNECT_ACCOUNT").as_deref() == Ok(actor)
    {
        return Err(denied());
    }
    Ok(())
}

fn name(s: &str) -> bool {
    (1..=96).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
}

fn iri(s: &str) -> bool {
    ["urn:", "http://", "https://"]
        .iter()
        .any(|p| s.starts_with(p) && s.len() > p.len())
        && s.chars().count() <= 1024
        && !s.chars().any(|c| c <= ' ' || r#"<>"{}|\^"#.contains(c))
}

fn verify(rows: &[TripleInsertPayload], pins: &HashMap<String, String>) -> Result<()> {
    if !(8..=51).contains(&rows.len()) {
        return Err(invalid());
    }
    let mut literals = HashMap::new();
    let mut dependencies = HashSet::new();
    let subject = &rows[0].subject;
    let mut agent = None;
    let mut supersedes = None;
    for row in rows {
        if row.subject != *subject || row.provenance.is_some() {
            return Err(invalid());
        }
        let field = row.predicate.strip_prefix(PREFIX).ok_or_else(invalid)?;
        if let Some(value) = row.object.as_str() {
            if value.len() > 16384 || literals.insert(field, value).is_some() {
                return Err(invalid());
            }
        } else {
            let obj = row
                .object
                .as_object()
                .filter(|o| o.len() == 1)
                .ok_or_else(invalid)?;
            let node = obj
                .get("node")
                .and_then(|v| v.as_str())
                .filter(|v| iri(v))
                .ok_or_else(invalid)?;
            match field {
                "agent" if agent.is_none() => agent = Some(node),
                "supersedes" if supersedes.is_none() && node != subject => supersedes = Some(node),
                "dependsOn" if node != subject && dependencies.insert(node) => (),
                _ => return Err(invalid()),
            }
        }
    }
    let mut encoded = String::new();
    for i in 0..11 {
        let Some(part) = literals.remove(format!("body{i:02}").as_str()) else {
            break;
        };
        if part.is_empty() || part.len() > 2048 || !encoded.len().is_multiple_of(2048) {
            return Err(invalid());
        }
        encoded.push_str(part);
    }
    let raw = STANDARD.decode(encoded).map_err(|_| invalid())?;
    if raw.len() > 16384 || literals.len() != 6 {
        return Err(invalid());
    }
    let event: Event = serde_json::from_slice(&raw).map_err(|_| invalid())?;
    let pin = pins.get(&event.source).ok_or_else(invalid)?;
    let field = |key: &str| literals.get(key).copied().ok_or_else(invalid);
    if !name(&event.source)
        || !name(&event.id)
        || *subject != format!("{EVENT}{}:{}", event.source, event.id)
        || !matches!(
            event.kind.as_str(),
            "fact" | "decision" | "action" | "outcome" | "memory" | "correction"
        )
        || field("kind")? != event.kind
        || agent != Some(event.agent.as_str())
        || supersedes != event.supersedes.as_deref()
        || supersedes.is_some() != (event.kind == "correction")
        || field("summary")? != event.summary
        || event.summary.trim().is_empty()
        || event.summary.contains('\0')
        || event.summary.chars().count() > 2048
        || field("occurredAt")? != event.occurred_at
        || aingle_time::Timestamp::parse_from_rfc3339(&event.occurred_at).is_err()
        || field("producer")? != pin
        || field("digest")? != blake3::hash(&raw).to_hex().as_str()
        || event.depends_on.len() > 32
        || dependencies.len() != event.depends_on.len()
        || !event
            .depends_on
            .iter()
            .all(|v| dependencies.remove(v.as_str()))
    {
        return Err(invalid());
    }
    let mut key = [0; 32];
    let mut proof = [0; 64];
    hex::decode_to_slice(pin, &mut key).map_err(|_| invalid())?;
    hex::decode_to_slice(field("proof")?, &mut proof).map_err(|_| invalid())?;
    VerifyingKey::from_bytes(&key)
        .map_err(|_| invalid())?
        .verify_strict(&[DOMAIN, &raw].concat(), &Signature::from_bytes(&proof))
        .map_err(|_| invalid())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    use serde_json::json;

    fn sample() -> (String, Vec<TripleInsertPayload>) {
        let local = SigningKey::from_bytes(&rand::random());
        let pin = hex::encode(local.verifying_key().to_bytes());
        let raw = br#"{"source":"bank","id":"r1","agent":"urn:bot","kind":"decision","summary":"review","occurredAt":"2026-12-29T11:00:00Z","dependsOn":["urn:policy"]}"#;
        let message = [DOMAIN, raw.as_slice()].concat();
        let sig = hex::encode(local.sign(&message).to_bytes());
        let rows = [
            ("agent", json!({"node":"urn:bot"})),
            ("kind", json!("decision")),
            ("summary", json!("review")),
            ("occurredAt", json!("2026-12-29T11:00:00Z")),
            ("dependsOn", json!({"node":"urn:policy"})),
            ("producer", json!(pin)),
            ("proof", json!(sig)),
            ("digest", json!(blake3::hash(raw).to_hex().as_str())),
            ("body00", json!(STANDARD.encode(raw))),
        ]
        .into_iter()
        .map(|(key, object)| TripleInsertPayload {
            subject: format!("{EVENT}bank:r1"),
            predicate: format!("{PREFIX}{key}"),
            object,
            provenance: None,
        })
        .collect();
        (pin, rows)
    }

    #[test]
    fn only_accept_complete_exact_records_from_the_pinned_source() {
        let (key, mut rows) = sample();
        let pins = HashMap::from([("bank".into(), key)]);
        rows.reverse();
        assert!(verify(&rows, &pins).is_ok());
        assert!(verify(&rows, &HashMap::new()).is_err());
        for i in 0..rows.len() {
            let mut changed = rows.clone();
            changed[i].object = json!("changed");
            assert!(verify(&changed, &pins).is_err());
            assert!(verify(&rows[..i], &pins).is_err());
        }
        let mut changed = rows.clone();
        changed[0].subject.push('x');
        assert!(verify(&changed, &pins).is_err());
        rows.push(rows[1].clone());
        assert!(verify(&rows, &pins).is_err());
    }
}
