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

mod memory;

pub(crate) type Cache = Arc<Mutex<Index>>;

const LABEL: &str = "http://www.w3.org/2000/01/rdf-schema#label";
const SHAPE: &str = "urn:aingle:studio:shacl";

#[derive(Clone, Copy, Default)]
struct Summary {
    bytes: usize,
    shapes: usize,
    duplicate_labels: usize,
}

impl Summary {
    // The bridge budgets 128 bytes per live fact plus the displayed ID and
    // JSON whitespace. Include source metadata for a conservative estimate.
    fn update(
        &mut self,
        row: &TripleInsertPayload,
        labels: &mut HashMap<String, usize>,
        add: bool,
    ) -> Result<()> {
        let bytes = serde_json::to_vec(row).map_err(|_| invalid())?.len() + 128 + 80;
        if add {
            self.bytes += bytes;
        } else {
            self.bytes -= bytes;
        }
        match row.predicate.as_str() {
            SHAPE if add => self.shapes += 1,
            SHAPE => self.shapes -= 1,
            LABEL => {
                let count = labels.entry(row.subject.clone()).or_default();
                if add {
                    self.duplicate_labels += usize::from(*count > 0);
                    *count += 1;
                } else {
                    *count -= 1;
                    self.duplicate_labels -= usize::from(*count > 0);
                }
            }
            _ => {}
        }
        Ok(())
    }
}

#[derive(Default)]
pub(crate) struct Index {
    hashes: Vec<String>,
    revisions: HashMap<String, usize>,
    seq: u64,
    individual: bool,
    rows: Vec<Fact>,
    all: Ranks,
    subjects: HashMap<String, Ranks>,
    events: memory::Postings,
    actors: Vec<Option<memory::Actor>>,
    changes: Vec<Vec<TripleId>>,
    history: HashMap<TripleId, Vec<(usize, Option<usize>)>>,
    summaries: Vec<Summary>,
    labels: HashMap<String, usize>,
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

pub(super) fn identity(t: &TripleInsertPayload) -> Result<TripleId> {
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
                    self.summaries[rev].update(row, &mut self.labels, true)?;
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
                    self.events.update(row, pos, rev, true)?;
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
                    self.summaries[rev].update(&fact.wire, &mut self.labels, false)?;
                    self.all.retire(pos, rev);
                    self.events.update(&fact.wire, pos, rev, false)?;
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

    fn extend(
        &mut self,
        graph: &GraphDB,
        key: &DagVerifyingKey,
        mut cursor: DagActionHash,
    ) -> Result<()> {
        let dag = graph.dag_store().ok_or_else(invalid)?;
        let start = self.hashes.len();
        let mut suffix = Vec::new();
        while self.hashes.last() != Some(&cursor.to_hex()) {
            if suffix.len() >= dag.action_count() {
                return Err(invalid());
            }
            let action = dag.get(&cursor)?.ok_or_else(invalid)?;
            let parent = action.parents.first().copied();
            suffix.push(cursor);
            let Some(parent) = parent else { break };
            cursor = parent;
        }
        if self.hashes.len() + suffix.len() != dag.action_count() {
            return Err(invalid());
        }
        // Keep only hashes on the reverse walk, even on a cold million-row
        // workspace. Decode and verify one action at a time in forward order.
        for id in suffix.into_iter().rev() {
            let a = dag.get(&id)?.ok_or_else(invalid)?;
            if a.compute_hash() != id {
                return Err(invalid());
            }
            let hash = id.to_hex();
            let rev = self.hashes.len();
            let actor = if rev == 0 {
                if hash != DagStore::new().init_or_migrate(0)?.to_hex() || a.signature.is_some() {
                    return Err(invalid());
                }
                None
            } else {
                if a.parents.len() != 1
                    || a.parents[0].to_hex() != self.hashes[rev - 1]
                    || a.seq <= self.seq
                    || !key.verify(&a)?
                {
                    return Err(invalid());
                }
                let proof = UserProof::verify_action(&a, key)?;
                if self.individual && proof.is_none() {
                    return Err(invalid());
                }
                self.individual = proof.is_some();
                proof.map(memory::Actor::from)
            };
            self.actors.push(actor);
            self.seq = a.seq;
            self.changes.push(Vec::new());
            self.summaries
                .push(self.summaries.last().copied().unwrap_or_default());
            self.change(rev, &a.payload)?;
            self.revisions.insert(hash.clone(), rev);
            self.hashes.push(hash);
        }
        // Sled's len() walks the entire tree. Check it once at bootstrap,
        // then reconcile only IDs touched by the newly verified suffix.
        if start == 0 {
            if self.all.prefix(self.rows.len(), self.hashes.len()) != graph.count() {
                return Err(invalid());
            }
        } else {
            for id in self.changes[start..].iter().flatten() {
                if self.at(id, self.hashes.len()).is_some() != graph.get(id)?.is_some() {
                    return Err(invalid());
                }
            }
        }
        Ok(())
    }

    fn revision(&self, hash: &str) -> Result<usize> {
        self.revisions.get(hash).copied().ok_or_else(invalid)
    }
    fn frame(
        &self,
        rev: usize,
        subject: Option<&str>,
        offset: usize,
        limit: Option<usize>,
    ) -> Result<Value> {
        if limit.is_none() && !offset.is_multiple_of(8) {
            return Err(invalid());
        }
        let limit = limit.unwrap_or(8);
        if !(1..=512).contains(&limit) {
            return Err(invalid());
        }
        let empty = Ranks::default();
        let ranks = subject.map_or(&self.all, |s| self.subjects.get(s).unwrap_or(&empty));
        let total = ranks.prefix(ranks.slots.len(), rev);
        let end = offset.saturating_add(limit).min(total);
        let rows = (offset..end)
            .map(|rank| {
                let f = &self.rows[ranks.select(rank, rev)];
                json!({"subject":f.wire.subject,"predicate":f.wire.predicate,"object":f.wire.object,
                  "id":f.id.to_hex(),"origin":self.hashes[f.born]})
            })
            .collect::<Vec<_>>();
        let summary = self.summaries[rev];
        Ok(json!({
            "target":self.hashes[rev],"ordinal":rev,"total":total,"offset":offset,
            "next":(end<total).then_some(end),"rows":rows,"paged":true,
            "maxEditableFacts":1_000_000, "archiveByAction":true,
            "estimatedBytes":summary.bytes, "hasShapes":summary.shapes > 0
        }))
    }

    // Resolve only the requested IDs and labels. Keep input order for the
    // user's signed challenge. The submitted revision still goes through
    // the full authorization, signature and atomic commit path.
    fn preview(&self, insert: &[TripleInsertPayload], remove: &[String]) -> Result<Value> {
        if insert.len() > MAX_CHANGE || remove.len() > MAX_CHANGE {
            return Err(invalid());
        }
        let rev = self.hashes.len() - 1;
        let mut summary = self.summaries[rev];
        let mut labels = HashMap::new();
        let mut account = |row: &TripleInsertPayload, add| {
            if row.predicate == LABEL {
                labels
                    .entry(row.subject.clone())
                    .or_insert_with(|| self.labels.get(&row.subject).copied().unwrap_or_default());
            }
            summary.update(row, &mut labels, add)
        };
        let mut requested = HashSet::new();
        let mut indices = Vec::new();
        let mut add = Vec::new();
        for (i, row) in insert.iter().enumerate() {
            validate_insert(row)?;
            let id = identity(row)?;
            if requested.insert(id.clone()) && self.at(&id, rev).is_none() {
                account(row, true)?;
                indices.push(i);
                add.push(row);
            }
        }
        let mut removed = Vec::new();
        let mut seen = HashSet::new();
        for raw in remove {
            if !raw.is_ascii() || !seen.insert(raw) {
                return Err(invalid());
            }
            let id = TripleId::from_hex(raw).ok_or_else(invalid)?;
            if id.to_hex() != *raw {
                return Err(invalid());
            }
            let pos = self.at(&id, rev).ok_or_else(invalid)?;
            if requested.contains(&id) {
                continue;
            }
            // Count the effective operations after deduplication, exactly
            // as they would be submitted to the signed revision handler.
            if add.len() + removed.len() >= MAX_CHANGE {
                return Err(invalid());
            }
            let row = &self.rows[pos].wire;
            account(row, false)?;
            removed.push(json!({"id":raw,"subject":row.subject,"predicate":row.predicate,"object":row.object}));
        }
        Ok(json!({
            "total":self.all.prefix(self.rows.len(),rev),
            "add":add, "addIndices":indices, "remove":removed,
            "duplicates":insert.len()-add.len(), "estimatedBytes":summary.bytes,
            "hasShapes":self.summaries[rev].shapes > 0 || summary.shapes > 0,
            "labelConflict":summary.duplicate_labels > 0
        }))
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
    Memory {
        base: String,
        target: String,
        subject: String,
        limit: Option<usize>,
    },
    Impact {
        base: String,
        target: String,
        subject: String,
        depth: Option<usize>,
        limit: Option<usize>,
    },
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
        limit: Option<usize>,
    },
    Preview {
        base: String,
        insert: Vec<TripleInsertPayload>,
        remove: Vec<String>,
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
    if state.dag_restore_key.is_some() && !matches!(&input, Query::Impact { .. }) {
        return Err(Error::Forbidden(
            "Only impact replay is available during restore".into(),
        ));
    }
    let base = match &input {
        Query::Resolve { base, .. }
        | Query::Memory { base, .. }
        | Query::Impact { base, .. }
        | Query::Slice { base, .. }
        | Query::Frame { base, .. }
        | Query::Preview { base, .. }
        | Query::Compare { base, .. }
        | Query::Lineage { base, .. } => base.clone(),
    };
    let key = state.dag_verifying_key().ok_or_else(invalid)?;
    let mut index = cache.lock().await;
    let graph = state.graph.read().await;
    let tips = graph.dag_store().ok_or_else(invalid)?.tips()?;
    if tips.len() != 1 || tips[0].to_hex() != base {
        return Err(invalid());
    }
    if let Err(err) = index.extend(&graph, &key, tips[0]) {
        *index = Index::default();
        return Err(err);
    }
    let mut reply = match input {
        Query::Memory {
            target,
            subject,
            limit,
            ..
        } => index.memory(index.revision(&target)?, &subject, limit)?,
        Query::Impact {
            target,
            subject,
            depth,
            limit,
            ..
        } => index.impact(index.revision(&target)?, &subject, depth, limit)?,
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
                    let page = index.frame(rev, Some(&subject), offset, None)?;
                    if page["total"].as_u64().ok_or_else(invalid)? > 64 || rows.len() >= 512 {
                        return Ok(Json(
                            json!({"overflow":true,"base":base,"target":target,"signer":key.to_hex(),"native":true}),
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
            limit,
            ..
        } => index.frame(index.revision(&target)?, subject.as_deref(), offset, limit)?,
        Query::Preview { insert, remove, .. } => index.preview(&insert, &remove)?,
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
    reply["signer"] = json!(key.to_hex());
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
