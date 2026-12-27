// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Read-only time travel for the private single-writer transport. The cache
//! belongs to one router and never stores or publishes a second DAG head.
use super::*;
use aingle_graph::{NodeId, Predicate, Triple};
use axum::Extension;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use tokio::sync::Mutex;

pub(crate) type Cache = Arc<Mutex<Index>>;

#[derive(Default)]
pub(crate) struct Index {
    hashes: Vec<String>,
    revisions: HashMap<String, usize>,
    seq: u64,
    individual: bool,
    rows: Vec<Fact>,
    all: Ranks,
    subjects: HashMap<String, Ranks>,
    changes: Vec<Vec<TripleId>>,
    history: HashMap<TripleId, Vec<(usize, Option<usize>)>>,
}

struct Fact {
    wire: TripleInsertPayload,
    id: TripleId,
    born: usize,
    local: usize,
}

// An append-only Fenwick tree. Each counter retains its values at the
// revisions where it changed. Retiring a fact never shifts an older page.
#[derive(Default)]
struct Ranks {
    slots: Vec<usize>,
    counts: Vec<Vec<(usize, usize)>>,
}
impl Ranks {
    fn count(&self, n: usize, rev: usize) -> usize {
        let changes = &self.counts[n - 1];
        let end = changes.partition_point(|(at, _)| *at <= rev);
        if end == 0 {
            0
        } else {
            changes[end - 1].1
        }
    }
    fn prefix(&self, mut n: usize, rev: usize) -> usize {
        // A later power-of-two bucket did not yet cover its older children.
        n = n.min(self.counts.partition_point(|log| log[0].0 <= rev));
        let mut total = 0;
        while n > 0 {
            total += self.count(n, rev);
            n &= n - 1;
        }
        total
    }
    fn push(&mut self, slot: usize, rev: usize) {
        let n = self.slots.len() + 1;
        let size = self.prefix(n - 1, rev) - self.prefix(n & (n - 1), rev) + 1;
        self.slots.push(slot);
        self.counts.push(vec![(rev, size)]);
    }
    fn retire(&mut self, slot: usize, rev: usize) {
        let mut i = slot + 1;
        while i <= self.slots.len() {
            let count = self.count(i, rev);
            let log = &mut self.counts[i - 1];
            if log.last().is_some_and(|(r, _)| *r == rev) {
                log.pop();
            }
            log.push((rev, count - 1));
            i += i & i.wrapping_neg();
        }
    }
    fn select(&self, mut rank: usize, rev: usize) -> usize {
        let mut pos = 0;
        let limit = self.counts.partition_point(|log| log[0].0 <= rev);
        let mut step = limit.next_power_of_two();
        while step > 0 {
            let next = pos + step;
            if next <= limit {
                let count = self.count(next, rev);
                if count <= rank {
                    rank -= count;
                    pos = next;
                }
            }
            step >>= 1;
        }
        self.slots[pos]
    }
}

fn identity(t: &TripleInsertPayload) -> Result<TripleId> {
    let value = match &t.object {
        Value::String(s) => aingle_graph::Value::String(s.clone()),
        Value::Object(o) if o.len() == 1 => aingle_graph::Value::node(NodeId::named(
            o.get("node").and_then(Value::as_str).ok_or_else(invalid)?,
        )),
        _ => return Err(invalid()),
    };
    Ok(Triple::new(
        NodeId::named(&t.subject),
        Predicate::named(&t.predicate),
        value,
    )
    .id())
}

impl Index {
    fn at(&self, id: &TripleId, rev: usize) -> Option<usize> {
        let log = self.history.get(id)?;
        let end = log.partition_point(|(r, _)| *r <= rev);
        log.get(end.checked_sub(1)?)?.1
    }
    fn change(&mut self, rev: usize, payload: &DagPayload) -> Result<()> {
        match payload {
            DagPayload::Batch { ops } => {
                for op in ops {
                    self.change(rev, op)?;
                }
            }
            DagPayload::TripleInsert { triples } => {
                for row in triples {
                    let id = identity(row)?;
                    if self.at(&id, rev).is_some() {
                        continue;
                    }
                    let pos = self.rows.len();
                    let subject = self.subjects.entry(row.subject.clone()).or_default();
                    self.rows.push(Fact {
                        wire: row.clone(),
                        id: id.clone(),
                        born: rev,
                        local: subject.slots.len(),
                    });
                    subject.push(pos, rev);
                    self.all.push(pos, rev);
                    self.history
                        .entry(id.clone())
                        .or_default()
                        .push((rev, Some(pos)));
                    self.changes[rev].push(id);
                }
            }
            DagPayload::TripleDelete { triple_ids, .. } => {
                for raw in triple_ids {
                    let id = TripleId::new(*raw);
                    let Some(pos) = self.at(&id, rev) else {
                        continue;
                    };
                    let fact = &self.rows[pos];
                    self.all.retire(pos, rev);
                    self.subjects
                        .get_mut(&fact.wire.subject)
                        .ok_or_else(invalid)?
                        .retire(fact.local, rev);
                    self.history
                        .entry(id.clone())
                        .or_default()
                        .push((rev, None));
                    self.changes[rev].push(id);
                }
            }
            DagPayload::Genesis {
                triple_count: 0, ..
            } if rev == 0 => {}
            DagPayload::Custom { .. } | DagPayload::Noop => {}
            _ => return Err(invalid()),
        }
        Ok(())
    }

    fn extend(&mut self, graph: &GraphDB, key: &DagVerifyingKey, base: &str) -> Result<()> {
        let dag = graph.dag_store().ok_or_else(invalid)?;
        let tips = dag.tips()?;
        if tips.len() != 1 || tips[0].to_hex() != base {
            return Err(invalid());
        }
        let mut cursor = tips[0];
        let mut suffix = Vec::new();
        while self.hashes.last() != Some(&cursor.to_hex()) {
            if suffix.len() >= dag.action_count() {
                return Err(invalid());
            }
            let action = dag.get(&cursor)?.ok_or_else(invalid)?;
            if action.compute_hash() != cursor {
                return Err(invalid());
            }
            let parent = action.parents.first().copied();
            suffix.push((cursor.to_hex(), action));
            let Some(parent) = parent else { break };
            cursor = parent;
        }
        if self.hashes.len() + suffix.len() != dag.action_count() {
            return Err(invalid());
        }
        for (hash, a) in suffix.into_iter().rev() {
            let rev = self.hashes.len();
            if rev == 0 {
                if hash != DagStore::new().init_or_migrate(0)?.to_hex() || a.signature.is_some() {
                    return Err(invalid());
                }
            } else {
                if a.parents.len() != 1
                    || a.parents[0].to_hex() != self.hashes[rev - 1]
                    || a.seq <= self.seq
                    || !key.verify(&a)?
                {
                    return Err(invalid());
                }
                let individual = UserProof::verify_action(&a, key)?.is_some();
                if self.individual && !individual {
                    return Err(invalid());
                }
                self.individual = individual;
            }
            self.seq = a.seq;
            self.changes.push(Vec::new());
            self.change(rev, &a.payload)?;
            self.revisions.insert(hash.clone(), rev);
            self.hashes.push(hash);
        }
        if self.all.prefix(self.rows.len(), self.hashes.len()) != graph.count() {
            return Err(invalid());
        }
        Ok(())
    }

    fn revision(&self, hash: &str) -> Result<usize> {
        self.revisions.get(hash).copied().ok_or_else(invalid)
    }
    fn frame(&self, rev: usize, subject: Option<&str>, offset: usize) -> Result<Value> {
        if !offset.is_multiple_of(8) {
            return Err(invalid());
        }
        let empty = Ranks::default();
        let ranks = subject.map_or(&self.all, |s| self.subjects.get(s).unwrap_or(&empty));
        let total = ranks.prefix(ranks.slots.len(), rev);
        let end = offset.saturating_add(8).min(total);
        let rows = (offset..end)
            .map(|rank| {
                let f = &self.rows[ranks.select(rank, rev)];
                json!({"subject":f.wire.subject,"predicate":f.wire.predicate,"object":f.wire.object,
                  "id":f.id.to_hex(),"origin":self.hashes[f.born]})
            })
            .collect::<Vec<_>>();
        Ok(
            json!({"target":self.hashes[rev],"ordinal":rev,"total":total,"offset":offset,"next":(end<total).then_some(end),"rows":rows}),
        )
    }

    fn lineage(&self, rev: usize, id: &TripleId) -> Result<Value> {
        let log = self.history.get(id).ok_or_else(invalid)?;
        let end = log.partition_point(|(r, _)| *r <= rev);
        if end == 0 {
            return Err(invalid());
        }
        let events = log[..end]
            .iter()
            .rev()
            .take(32)
            .map(|(r, pos)| {
                json!({
                    "hash":self.hashes[*r],"kind":if pos.is_some(){"insert"}else{"remove"},
                    "source":pos.and_then(|i| self.rows[i].wire.provenance.as_ref())
                })
            })
            .collect::<Vec<_>>();
        Ok(
            json!({"target":self.hashes[rev],"id":id.to_hex(),"present":self.at(id,rev).is_some(),"events":events,"total":end}),
        )
    }

    fn compare(&self, from: usize, to: usize, offset: usize, export: bool) -> Value {
        // Only IDs touched between the endpoints can differ. Reassertions
        // change provenance but not the RDF set when present at both ends.
        let mut seen = HashSet::new();
        let mut groups = BTreeMap::new();
        for id in self.changes[from.min(to) + 1..to.max(from) + 1]
            .iter()
            .flatten()
        {
            if !seen.insert(id) {
                continue;
            }
            let (idx, side) = match (self.at(id, from), self.at(id, to)) {
                (Some(i), None) => (i, 0),
                (None, Some(i)) => (i, 1),
                _ => continue,
            };
            let t = &self.rows[idx].wire;
            groups
                .entry((&t.subject, &t.predicate))
                .or_insert_with(|| [Vec::new(), Vec::new()])[side]
                .push(&t.object);
        }
        let (mut added, mut removed, mut changed) = (0, 0, 0);
        let mut items = Vec::new();
        let mut cursor = 0;
        for ((s, p), [left, right]) in groups {
            let mut emit = |kind: &str, before: Option<&Value>, after: Option<&Value>| {
                if export || (cursor >= offset && items.len() < 50) {
                    let mut row = json!({"kind":kind,"subject":s,"predicate":p});
                    if let Some(v) = before {
                        row["before"] = v.clone();
                    }
                    if let Some(v) = after {
                        row["after"] = v.clone();
                    }
                    items.push(row);
                }
                cursor += 1;
            };
            if left.len() == 1 && right.len() == 1 {
                changed += 1;
                emit("changed", Some(left[0]), Some(right[0]));
            } else {
                removed += left.len();
                added += right.len();
                for obj in left {
                    emit("removed", Some(obj), None);
                }
                for obj in right {
                    emit("added", None, Some(obj));
                }
            }
        }
        json!({"from":self.hashes[from],"to":self.hashes[to],"counts":{"added":added,"removed":removed,"changed":changed},"items":items,"offset":offset})
    }
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Query {
    Slice {
        base: String,
        target: String,
        subjects: Vec<String>,
    },
    Frame {
        base: String,
        target: String,
        subject: Option<String>,
        #[serde(default)]
        offset: usize,
    },
    Compare {
        base: String,
        from: String,
        to: String,
        #[serde(default)]
        offset: usize,
        #[serde(default)]
        export: bool,
    },
    Resolve {
        base: String,
        target: String,
        fact: TripleInsertPayload,
    },
    Lineage {
        base: String,
        target: String,
        id: String,
    },
}

pub(crate) async fn query(
    State(state): State<AppState>,
    Extension(cache): Extension<Cache>,
    Json(input): Json<Query>,
) -> Result<Json<Value>> {
    let base = match &input {
        Query::Resolve { base, .. }
        | Query::Slice { base, .. }
        | Query::Frame { base, .. }
        | Query::Compare { base, .. }
        | Query::Lineage { base, .. } => base.clone(),
    };
    let key = state.dag_signing_key.as_ref().ok_or_else(invalid)?;
    let mut index = cache.lock().await;
    let graph = state.graph.read().await;
    if let Err(err) = index.extend(&graph, &key.verifying_key(), &base) {
        *index = Index::default();
        return Err(err);
    }
    let mut reply = match input {
        Query::Slice {
            target, subjects, ..
        } => {
            if subjects.is_empty()
                || subjects.len() > 8
                || subjects.iter().any(|s| s.is_empty() || s.len() > 1024)
                || subjects.iter().collect::<HashSet<_>>().len() != subjects.len()
            {
                return Err(invalid());
            }
            let rev = index.revision(&target)?;
            let mut rows = Vec::new();
            for subject in subjects {
                let mut offset = 0;
                loop {
                    let page = index.frame(rev, Some(&subject), offset)?;
                    if page["total"].as_u64().ok_or_else(invalid)? > 64 || rows.len() >= 512 {
                        return Ok(Json(
                            json!({"overflow":true,"base":base,"target":target,"signer":key.public_key_hex(),"native":true}),
                        ));
                    }
                    rows.extend_from_slice(page["rows"].as_array().ok_or_else(invalid)?);
                    if page["next"].is_null() {
                        break;
                    }
                    offset += 8;
                }
            }
            json!({"target":target,"rows":rows,"overflow":false})
        }
        Query::Frame {
            target,
            subject,
            offset,
            ..
        } => index.frame(index.revision(&target)?, subject.as_deref(), offset)?,
        Query::Compare {
            from,
            to,
            offset,
            export,
            ..
        } => {
            if export && offset > 0 {
                return Err(invalid());
            }
            index.compare(index.revision(&from)?, index.revision(&to)?, offset, export)
        }
        Query::Resolve { target, fact, .. } => {
            let rev = index.revision(&target)?;
            let id = identity(&fact)?;
            if index
                .history
                .get(&id)
                .and_then(|v| v.first())
                .is_some_and(|(r, _)| *r <= rev)
            {
                index.lineage(rev, &id)?
            } else {
                json!({"target":target,"id":id.to_hex(),"present":false,"events":[],"total":0})
            }
        }
        Query::Lineage { target, id, .. } => {
            if !id.is_ascii() {
                return Err(invalid());
            }
            index.lineage(
                index.revision(&target)?,
                &TripleId::from_hex(&id).ok_or_else(invalid)?,
            )?
        }
    };
    reply["base"] = json!(base);
    reply["signer"] = json!(key.public_key_hex());
    reply["native"] = json!(true);
    Ok(Json(reply))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retired_slots_keep_their_historical_ranks() {
        let mut tree = Ranks::default();
        let mut oracle = Vec::new();
        let mut versions = Vec::new();
        for rev in 0..96 {
            for _ in 0..(rev % 5 + 1) {
                let pos = tree.slots.len();
                tree.push(pos, rev);
                oracle.push(pos);
            }
            if rev % 3 != 0 {
                tree.retire(oracle.remove(rev * 13 % oracle.len()), rev);
            }
            versions.push(oracle.clone());
        }
        for (rev, expected) in versions.iter().enumerate() {
            assert_eq!(tree.prefix(tree.slots.len(), rev), expected.len());
            for (i, &slot) in expected.iter().enumerate() {
                assert_eq!(tree.select(i, rev), slot);
            }
        }
    }
}
