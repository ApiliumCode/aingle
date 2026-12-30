// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Reserved, write-once records. Authenticate the original bytes independently
//! from the workspace user proof and compare every projected RDF statement.
use super::{invalid, temporal::Index, Change, Error, Result, TripleInsertPayload};
use base64::{engine::general_purpose::STANDARD, Engine};
use ed25519_dalek::{Signature, VerifyingKey};
use serde::Deserialize;
use std::collections::{BTreeMap, HashMap, HashSet};

mod approval;
pub(super) const APPROVAL: &str = approval::PREFIX;

pub(super) const PREFIX: &str = "urn:aingle:decision:v1:";
pub(super) const EVENT: &str = "urn:aingle:event:v1:";
const SHARED: &str = "urn:aingle:shared:v1:";
const RELATION: &str = "urn:aingle:relation:v1:";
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
    #[serde(default, deserialize_with = "present_relations")]
    relations: Vec<Relation>,
    #[serde(default, deserialize_with = "present_string")]
    supersedes: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Relation {
    predicate: String,
    object: String,
}

fn present_relations<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Vec<Relation>, D::Error> {
    let links = Vec::<Relation>::deserialize(d)?;
    if !(1..=4).contains(&links.len()) {
        return Err(serde::de::Error::custom("expected one to four links"));
    }
    Ok(links)
}

fn identifier(value: &str) -> bool {
    (1..=48).contains(&value.len())
        && value.as_bytes()[0].is_ascii_alphabetic()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

fn valid_link(link: &Relation, source: &str) -> bool {
    let Some(name) = link.predicate.strip_prefix(RELATION) else {
        return false;
    };
    let Some((kind, key)) = link
        .object
        .strip_prefix(&format!("urn:aingle:entity:v1:{source}:"))
        .and_then(|v| v.split_once(':'))
    else {
        return false;
    };
    identifier(name) && identifier(kind) && approval::hex64(key)
}

fn present_string<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<String>, D::Error> {
    String::deserialize(d).map(Some)
}

fn denied() -> Error {
    Error::Forbidden("Connect record is reserved, invalid or already recorded".into())
}

pub(super) fn reserved_subject(row: &TripleInsertPayload) -> bool {
    row.subject.starts_with(approval::PREFIX) || row.subject.starts_with(EVENT)
}

pub(super) fn check_insert(
    index: Option<&Index>,
    change: &Change,
    project: &str,
    accounts: &BTreeMap<String, String>,
) -> Result<()> {
    let rows = &change.insert;
    let account = std::env::var("AINGLE_CONNECT_ACCOUNT").ok();
    let connector = account.as_ref() == Some(&change.actor.account);
    // Only signed, grant-checked relation objects can refer to a shared node.
    // In particular a dependency or agent must not create a second way in.
    if rows.iter().any(|row| {
        row.subject.starts_with(SHARED)
            || (row
                .object
                .get("node")
                .and_then(|v| v.as_str())
                .is_some_and(|id| id.starts_with(SHARED))
                && !(connector && row.predicate.starts_with(RELATION)))
    }) {
        return Err(denied());
    }
    let approving = rows.iter().any(|r| r.subject.starts_with(approval::PREFIX));
    if !approving && !rows.iter().any(|r| r.subject.starts_with(EVENT)) {
        return if connector { Err(denied()) } else { Ok(()) };
    }
    let index = index.ok_or_else(denied)?;
    let sources = std::env::var("AINGLE_CONNECT_SOURCES").map_err(|_| denied())?;
    let pins = serde_json::from_str(&sources).map_err(|_| denied())?;
    if approving {
        // The registry and countersignature are checked by the Studio writer.
        // An alias of the Connect signing key cannot approve its own links.
        let account = account.ok_or_else(denied)?;
        if connector
            || accounts.get(&account) == Some(&change.actor.key)
            || rows.len() != 1
            || !change.remove.is_empty()
        {
            return Err(denied());
        }
        approval::check(&rows[0], project, &pins)?;
    } else {
        if !connector {
            return Err(denied());
        }
        verify_event(rows, &pins, index, project).map_err(|_| denied())?;
    }
    // The writer holds the graph write lock across this lookup and commit.
    if index.has_subject(&rows[0].subject)? {
        return Err(denied());
    }
    Ok(())
}

pub(super) fn check_remove(actor: &str, subject: &str) -> Result<()> {
    if subject.starts_with(EVENT)
        || subject.starts_with(approval::PREFIX)
        || std::env::var("AINGLE_CONNECT_ACCOUNT").as_deref() == Ok(actor)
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

fn verify_event(
    rows: &[TripleInsertPayload],
    pins: &HashMap<String, String>,
    index: &Index,
    project: &str,
) -> Result<()> {
    if !(8..=55).contains(&rows.len()) {
        return Err(invalid());
    }
    let mut literals = HashMap::new();
    let mut dependencies = HashSet::new();
    let mut links = HashMap::new();
    let subject = &rows[0].subject;
    let mut agent = None;
    let mut supersedes = None;
    for row in rows {
        if row.subject != *subject || row.provenance.is_some() {
            return Err(invalid());
        }
        if row.predicate.starts_with(RELATION) {
            let target = row
                .object
                .as_object()
                .filter(|o| o.len() == 1)
                .and_then(|o| o.get("node"))
                .and_then(|v| v.as_str())
                .ok_or_else(invalid)?;
            if links.insert(row.predicate.as_str(), target).is_some() || links.len() > 4 {
                return Err(invalid());
            }
            continue;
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
        || event.relations.len() != links.len()
        || !event
            .relations
            .iter()
            .all(|link| links.remove(link.predicate.as_str()) == Some(link.object.as_str()))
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
        .map_err(|_| invalid())?;
    approval::authorize(index, &event, project, pins)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    use serde_json::json;

    fn verify(rows: &[TripleInsertPayload], pins: &HashMap<String, String>) -> Result<()> {
        verify_event(rows, pins, &Index::default(), &"a".repeat(64))
    }

    fn sample() -> (String, Vec<TripleInsertPayload>) {
        fixture(None)
    }

    fn fixture(relation: Option<(&str, &str)>) -> (String, Vec<TripleInsertPayload>) {
        let local = SigningKey::from_bytes(&rand::random());
        let pin = hex::encode(local.verifying_key().to_bytes());
        let raw = br#"{"source":"bank","id":"r1","agent":"urn:bot","kind":"decision","summary":"review","occurredAt":"2026-12-29T11:00:00Z","dependsOn":["urn:policy"]}"#;
        let mut event: serde_json::Value = serde_json::from_slice(raw).unwrap();
        if let Some((predicate, object)) = relation {
            event["relations"] = json!([{"predicate":predicate,"object":object}]);
        }
        let bytes = serde_json::to_vec(&event).unwrap();
        let raw = bytes.as_slice();
        let message = [DOMAIN, raw].concat();
        let sig = hex::encode(local.sign(&message).to_bytes());
        let mut rows: Vec<TripleInsertPayload> = [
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
        if let Some((predicate, object)) = relation {
            rows.push(TripleInsertPayload {
                subject: format!("{EVENT}bank:r1"),
                predicate: predicate.into(),
                object: json!({"node":object}),
                provenance: None,
            });
        }
        (pin, rows)
    }

    #[test]
    fn typed_links_are_exactly_the_signed_edges() {
        let target = format!("urn:aingle:entity:v1:bank:Account:{}", "a".repeat(64));
        let relation = "urn:aingle:relation:v1:paidBy";
        let (key, mut rows) = fixture(Some((relation, &target)));
        let pins = HashMap::from([("bank".into(), key)]);
        assert!(verify(&rows, &pins).is_ok());
        let edge = rows.pop().unwrap();
        assert!(verify(&rows, &pins).is_err());
        rows.push(edge.clone());
        rows.push(edge);
        assert!(verify(&rows, &pins).is_err());
        rows.pop();
        rows.last_mut().unwrap().predicate.push('X');
        assert!(verify(&rows, &pins).is_err());
        for (predicate, node) in [
            (relation, target.replace(":bank:", ":other:")),
            ("urn:other:paidBy", target.clone()),
            (relation, target.to_uppercase()),
            (relation, "urn:aingle:entity:v1:bank:Account:1234".into()),
        ] {
            let (key, rows) = fixture(Some((predicate, &node)));
            assert!(verify(&rows, &HashMap::from([("bank".into(), key)])).is_err());
        }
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
