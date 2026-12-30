// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Public evidence projections over the private, verified temporal index.
//! Every posting points into the same signed row store as frame and lineage.
use super::super::events::PREFIX;
use super::*;
use std::collections::{BTreeSet, VecDeque};

const MAX_RECORD_ROWS: usize = 64;
const MAX_ROWS: usize = 1024;
const MAX_EDGES: usize = 4096;
const MAX_PAYLOAD_BYTES: usize = 2 * 1024 * 1024;

#[derive(Serialize)]
pub(super) struct Actor {
    account: String,
    key: String,
}

impl From<UserProof> for Actor {
    fn from(proof: UserProof) -> Self {
        Self {
            account: proof.account,
            key: proof.key,
        }
    }
}

type ByNode = HashMap<String, Ranks>;

#[derive(Default)]
pub(super) struct Postings {
    public: ByNode,
    agents: ByNode,
    dependents: ByNode,
}

impl Postings {
    pub(super) fn update(
        &mut self,
        row: &TripleInsertPayload,
        pos: usize,
        rev: usize,
        insert: bool,
    ) -> Result<()> {
        let Some(field) = row.predicate.strip_prefix(PREFIX) else {
            return Ok(());
        };
        let update = |map: &mut ByNode, key: &str| -> Result<()> {
            if insert {
                map.entry(key.to_owned()).or_default().push(pos, rev);
            } else {
                let ranks = map.get_mut(key).ok_or_else(invalid)?;
                // Global row positions increase monotonically, also on reassertion.
                let local = ranks.slots.binary_search(&pos).map_err(|_| invalid())?;
                ranks.retire(local, rev);
            }
            Ok(())
        };
        // Never project the raw body, producer, proof or arbitrary RDF fields.
        match field {
            "agent" | "dependsOn" | "supersedes" => {
                let Some(node) = row.object.get("node").and_then(Value::as_str) else {
                    return Ok(());
                };
                match field {
                    "agent" => update(&mut self.agents, node)?,
                    "dependsOn" => update(&mut self.dependents, node)?,
                    _ => {}
                }
            }
            "kind" | "occurredAt" | "summary" | "digest" if row.object.is_string() => {}
            _ => return Ok(()),
        }
        update(&mut self.public, &row.subject)
    }
}

fn live<'a>(
    map: &'a ByNode,
    subject: &str,
    rev: usize,
) -> impl DoubleEndedIterator<Item = usize> + ExactSizeIterator + 'a {
    let ranks = map.get(subject);
    let count = ranks.map_or(0, |r| r.prefix(r.slots.len(), rev));
    (0..count).map(move |i| ranks.expect("positive count has postings").select(i, rev))
}

struct Evidence<'a> {
    index: &'a Index,
    rev: usize,
    rows: Vec<Value>,
    missing: BTreeSet<&'a str>,
    truncated: bool,
    bytes: usize,
}

impl<'a> Evidence<'a> {
    fn new(index: &'a Index, rev: usize) -> Self {
        Self {
            index,
            rev,
            rows: vec![],
            missing: BTreeSet::new(),
            truncated: false,
            bytes: 0,
        }
    }

    // Include a record as a unit. In particular every path ID in a result
    // must resolve to a row in this response even if a later record overflows.
    fn record(&mut self, subject: &'a str, depth: usize) -> Option<&'a str> {
        let index = self.index;
        let positions = live(&index.events.public, subject, self.rev);
        if positions.len() > MAX_RECORD_ROWS || self.rows.len() + positions.len() > MAX_ROWS {
            self.truncated = true;
            return None;
        }
        let mut kind = None;
        let mut rows = Vec::with_capacity(positions.len());
        let mut bytes = self.bytes;
        for pos in positions {
            let fact = &index.rows[pos];
            let wire = &fact.wire;
            // Bound copied data even for a legacy subject containing large literals.
            bytes += wire.subject.len()
                + wire.predicate.len()
                + match &wire.object {
                    Object::Literal(value) | Object::Node { node: value } => value.len(),
                }
                + wire
                    .provenance
                    .as_ref()
                    .map_or(0, |p| p.source_path.len() + p.content_hash.len());
            if bytes > MAX_PAYLOAD_BYTES {
                self.truncated = true;
                return None;
            }
            if wire.predicate.strip_prefix(PREFIX) == Some("kind") {
                let Object::Literal(value) = &wire.object else {
                    return None;
                };
                let value = value.as_ref();
                let known = matches!(
                    value,
                    "memory" | "decision" | "action" | "outcome" | "correction" | "fact"
                );
                kind = Some(if kind.is_none() && known {
                    value
                } else {
                    "unknown"
                });
            }
            rows.push(json!({
                "subject":subject, "predicate":wire.predicate.as_ref(), "object":wire.object,
                "id":fact.id.to_hex(), "origin":index.hashes[fact.born],
                "actor":index.actors[fact.born], "source":wire.provenance, "depth":depth
            }));
        }
        self.bytes = bytes;
        self.rows.extend(rows);
        let kind = kind.unwrap_or("unknown");
        if kind == "unknown" {
            self.missing.insert(subject);
        }
        Some(kind)
    }

    fn finish(self, subject: &str) -> Value {
        json!({
            "target":self.index.hashes[self.rev], "subject":subject, "rows":self.rows,
            "missing":self.missing, "truncated":self.truncated
        })
    }
}

fn record_limit(subject: &str, limit: Option<usize>) -> Result<usize> {
    let limit = limit.unwrap_or(32);
    if subject.is_empty() || subject.chars().nth(1024).is_some() || !(1..=128).contains(&limit) {
        return Err(invalid());
    }
    Ok(limit)
}

impl Index {
    pub(super) fn memory(&self, rev: usize, subject: &str, limit: Option<usize>) -> Result<Value> {
        let limit = record_limit(subject, limit)?;
        let mut evidence = Evidence::new(self, rev);
        let mut records = vec![];
        let by_agent = live(&self.events.agents, subject, rev);
        let direct = live(&self.events.public, subject, rev).len() > 0
            || (by_agent.len() == 0 && live(&self.subjects, subject, rev).len() > 0);
        // Newest live agent assertion first. A self-referential agent must
        // not cause a second copy of the direct record.
        let related = by_agent
            .rev()
            .map(|pos| self.rows[pos].wire.subject.as_ref())
            .filter(|s| *s != subject);
        for node in direct.then_some(subject).into_iter().chain(related) {
            if records.len() == limit {
                evidence.truncated = true;
                break;
            }
            let depth = usize::from(node != subject);
            let Some(kind) = evidence.record(node, depth) else {
                break;
            };
            records.push(json!({"subject":node, "kind":kind, "depth":depth}));
        }
        if records.is_empty() && !evidence.truncated {
            evidence.missing.insert(subject);
        }
        let mut reply = evidence.finish(subject);
        reply["records"] = Value::Array(records);
        Ok(reply)
    }

    pub(super) fn impact(
        &self,
        rev: usize,
        subject: &str,
        depth: Option<usize>,
        limit: Option<usize>,
    ) -> Result<Value> {
        let limit = record_limit(subject, limit)?;
        let depth = depth.unwrap_or(4);
        if !(1..=8).contains(&depth) {
            return Err(invalid());
        }
        let mut evidence = Evidence::new(self, rev);
        let mut decisions = vec![];
        // Evidence can be an external document. Missing root metadata must
        // not hide signed references to its IRI.
        evidence.record(subject, 0);
        let mut queue = VecDeque::from([(subject, Vec::<String>::new())]);
        let mut seen = HashSet::from([subject]);
        let mut edges = 0;
        'walk: while let Some((node, path)) = queue.pop_front() {
            for pos in live(&self.events.dependents, node, rev) {
                edges += 1;
                if edges > MAX_EDGES {
                    evidence.truncated = true;
                    break 'walk;
                }
                let fact = &self.rows[pos];
                let child = fact.wire.subject.as_ref();
                if seen.contains(child) {
                    continue;
                }
                if path.len() == depth || seen.len() > limit {
                    evidence.truncated = true;
                    break 'walk;
                }
                seen.insert(child);
                let mut next = path.clone();
                next.push(fact.id.to_hex());
                let Some(kind) = evidence.record(child, next.len()) else {
                    break 'walk;
                };
                if matches!(kind, "decision" | "action" | "outcome") {
                    decisions.push(json!({
                        "subject":child, "kind":kind, "depth":next.len(), "path":next
                    }));
                }
                queue.push_back((child, next));
            }
        }
        let mut reply = evidence.finish(subject);
        reply["decisions"] = Value::Array(decisions);
        Ok(reply)
    }
}

#[cfg(test)]
mod tests;
