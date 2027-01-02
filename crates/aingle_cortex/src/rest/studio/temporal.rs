// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: MPL-2.0

//! Read-only time travel for the private single-writer transport. The cache
//! belongs to one router and never stores or publishes a second DAG head.
use super::*;
use aingle_graph::{NodeId, Predicate, Triple};
use axum::Extension;
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use tokio::sync::Mutex;

mod analytics;
mod memory;
mod pages;
mod reasoning;
mod reserved;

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

// Group postings are in signed order. Comparisons scan one group at a
// time and can count large deltas without sorting a second copy in RAM.
type Groups = BTreeMap<(Arc<str>, Arc<str>), Vec<(usize, usize)>>;

#[derive(Default)]
pub(crate) struct Index {
    page_file: Option<PathBuf>,
    snapshot: Option<pages::Snapshot>,
    hashes: Vec<String>,
    revisions: HashMap<String, usize>,
    seq: u64,
    individual: bool,
    rows: Rows,
    terms: HashSet<Arc<str>>,
    all: Ranks,
    subjects: HashMap<String, Ranks>,
    events: memory::Postings,
    actors: Vec<Option<memory::Actor>>,
    groups: Groups,
    pending: Vec<usize>,
    // The usual case is one insertion. Only retracted facts need an event log.
    first: HashMap<TripleId, usize>,
    history: HashMap<usize, Vec<(usize, Option<usize>)>>,
    summaries: Vec<Summary>,
    labels: HashMap<String, usize>,
}

// Grow in fixed chunks so crossing a power of two does not copy gigabytes.
#[derive(Default)]
struct Rows {
    blocks: Vec<Vec<Fact>>,
    len: usize,
}

impl Rows {
    const BLOCK: usize = 8192;

    fn len(&self) -> usize {
        self.len
    }

    fn push(&mut self, fact: Fact) {
        if self.len.is_multiple_of(Self::BLOCK) {
            self.blocks.push(Vec::with_capacity(Self::BLOCK));
        }
        self.blocks.last_mut().expect("allocated block").push(fact);
        self.len += 1;
    }
}

impl std::ops::Index<usize> for Rows {
    type Output = Fact;
    fn index(&self, pos: usize) -> &Fact {
        &self.blocks[pos / Self::BLOCK][pos % Self::BLOCK]
    }
}

// Store one copy of repeated RDF terms and no JSON map for a node object.
#[derive(Serialize)]
#[serde(untagged)]
enum Object {
    Literal(Box<str>),
    Node { node: Box<str> },
}

struct Wire {
    subject: Arc<str>,
    predicate: Arc<str>,
    object: Object,
    provenance: Option<Box<aingle_graph::dag::Provenance>>,
}

impl Wire {
    fn new(row: &TripleInsertPayload, terms: &mut HashSet<Arc<str>>) -> Result<Self> {
        let mut intern = |s: &str| {
            if let Some(term) = terms.get(s) {
                return Arc::clone(term);
            }
            let term: Arc<str> = s.into();
            terms.insert(Arc::clone(&term));
            term
        };
        Ok(Self {
            subject: intern(&row.subject),
            predicate: intern(&row.predicate),
            object: match row.object.as_str() {
                Some(s) => Object::Literal(s.into()),
                None => Object::Node {
                    node: row.object["node"].as_str().ok_or_else(invalid)?.into(),
                },
            },
            provenance: row.provenance.clone().map(Box::new),
        })
    }

    fn payload(&self) -> TripleInsertPayload {
        TripleInsertPayload {
            subject: self.subject.to_string(),
            predicate: self.predicate.to_string(),
            object: json!(self.object),
            provenance: self.provenance.as_deref().cloned(),
        }
    }
}

struct Fact {
    wire: Wire,
    id: TripleId,
    born: usize,
    local: usize,
}

// A full Fenwick bucket has its implicit width. Record only revision
// boundaries and exceptions caused by retractions, including retractions
// inherited when a new bucket spans older slots.
#[derive(Default)]
struct Ranks {
    slots: Vec<usize>,
    ends: Vec<(usize, usize)>,
    counts: HashMap<usize, Vec<(usize, usize)>>,
}
impl Ranks {
    fn limit(&self, rev: usize) -> usize {
        let end = self.ends.partition_point(|(at, _)| *at <= rev);
        if end == 0 {
            0
        } else {
            self.ends[end - 1].1
        }
    }
    fn count(&self, n: usize, rev: usize) -> usize {
        if let Some(changes) = self.counts.get(&n) {
            let end = changes.partition_point(|(at, _)| *at <= rev);
            if end != 0 {
                return changes[end - 1].1;
            }
        }
        n & n.wrapping_neg()
    }
    fn prefix(&self, mut n: usize, rev: usize) -> usize {
        n = n.min(self.limit(rev));
        if self.counts.is_empty() {
            return n;
        }
        let mut total = 0;
        while n > 0 {
            total += self.count(n, rev);
            n &= n - 1;
        }
        total
    }
    fn push(&mut self, slot: usize, rev: usize) {
        let n = self.slots.len() + 1;
        if !self.counts.is_empty() && n.is_multiple_of(2) {
            let start = n & (n - 1);
            let mut cursor = n - 1;
            let mut count = 1;
            while cursor > start {
                count += self.count(cursor, rev);
                cursor &= cursor - 1;
            }
            if count != n - start {
                self.counts.insert(n, vec![(rev, count)]);
            }
        }
        self.slots.push(slot);
        if let Some((at, end)) = self.ends.last_mut() {
            if *at == rev {
                *end = n;
                return;
            }
        }
        self.ends.push((rev, n));
    }
    fn retire(&mut self, slot: usize, rev: usize) {
        let mut i = slot + 1;
        while i <= self.slots.len() {
            let count = self.count(i, rev);
            let log = self.counts.entry(i).or_default();
            if log.last().is_some_and(|(r, _)| *r == rev) {
                log.pop();
            }
            log.push((rev, count - 1));
            i += i & i.wrapping_neg();
        }
    }
    fn select(&self, mut rank: usize, rev: usize) -> usize {
        if self.counts.is_empty() {
            return self.slots[rank];
        }
        let mut pos = 0;
        let limit = self.limit(rev);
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
        let first = *self.first.get(id)?;
        let Some(log) = self.history.get(&first) else {
            return (self.rows[first].born <= rev).then_some(first);
        };
        let end = log.partition_point(|(r, _)| *r <= rev);
        log.get(end.checked_sub(1)?)?.1
    }
    fn record(&mut self, rev: usize, pos: usize) {
        let wire = &self.rows[pos].wire;
        self.groups
            .entry((wire.subject.clone(), wire.predicate.clone()))
            .or_default()
            .push((rev, pos));
        self.pending.push(pos);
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
                        wire: Wire::new(row, &mut self.terms)?,
                        id: id.clone(),
                        born: rev,
                        local: subject.slots.len(),
                    });
                    subject.push(pos, rev);
                    self.all.push(pos, rev);
                    self.events.update(row, pos, rev, true)?;
                    let first = *self.first.entry(id).or_insert(pos);
                    if first != pos {
                        self.history
                            .get_mut(&first)
                            .ok_or_else(invalid)?
                            .push((rev, Some(pos)));
                    }
                    self.record(rev, pos);
                }
            }
            DagPayload::TripleDelete { triple_ids, .. } => {
                for raw in triple_ids {
                    let id = TripleId::new(*raw);
                    let Some(pos) = self.at(&id, rev) else {
                        continue;
                    };
                    let fact = &self.rows[pos];
                    let row = fact.wire.payload();
                    self.summaries[rev].update(&row, &mut self.labels, false)?;
                    self.all.retire(pos, rev);
                    self.events.update(&row, pos, rev, false)?;
                    self.subjects
                        .get_mut(&row.subject)
                        .ok_or_else(invalid)?
                        .retire(fact.local, rev);
                    let first = self.first[&id];
                    self.history
                        .entry(first)
                        .or_insert_with(|| vec![(fact.born, Some(pos))])
                        .push((rev, None));
                    self.record(rev, pos);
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
        // A historical operation or an edit needs the complete journal.
        // Release the compact head before allocating the full index.
        self.snapshot = None;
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
            if start == 0 {
                self.pending.clear();
            }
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
            for pos in &self.pending {
                let id = &self.rows[*pos].id;
                if self.at(id, self.hashes.len()).is_some() != graph.get(id)?.is_some() {
                    return Err(invalid());
                }
            }
        }
        self.pending.clear();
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
        let limit = pages::limit(offset, limit)?;
        let empty = Ranks::default();
        let ranks = subject.map_or(&self.all, |s| self.subjects.get(s).unwrap_or(&empty));
        let total = ranks.prefix(ranks.slots.len(), rev);
        let end = offset.saturating_add(limit).min(total);
        let rows = (offset..end)
            .map(|rank| {
                let f = &self.rows[ranks.select(rank, rev)];
                json!({"subject":f.wire.subject.as_ref(),"predicate":f.wire.predicate.as_ref(),"object":f.wire.object,
                  "id":f.id.to_hex(),"origin":self.hashes[f.born]})
            })
            .collect::<Vec<_>>();
        Ok(pages::frame(
            &self.hashes[rev],
            rev,
            total,
            offset,
            rows,
            self.summaries[rev],
        ))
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
            let row = self.rows[pos].wire.payload();
            account(&row, false)?;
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
        let first = *self.first.get(id).ok_or_else(invalid)?;
        let initial = [(self.rows[first].born, Some(first))];
        let log = self
            .history
            .get(&first)
            .map_or(initial.as_slice(), Vec::as_slice);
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

    fn compare(&self, from: usize, to: usize, offset: usize, export: bool) -> Result<Value> {
        let (low, high) = (from.min(to), from.max(to));
        let (mut added, mut removed, mut changed) = (0, 0, 0);
        let mut items = Vec::new();
        let mut cursor = 0;
        let mut remaining = 32 * 1024 * 1024usize;
        for ((subject, predicate), log) in &self.groups {
            let start = log.partition_point(|(rev, _)| *rev <= low);
            let end = log.partition_point(|(rev, _)| *rev <= high);
            if start == end {
                continue;
            }
            let delta = log[start..end].iter().filter_map(|&(rev, pos)| {
                let id = &self.rows[pos].id;
                let first = self.first[id];
                if let Some(history) = self.history.get(&first) {
                    // A signed revision can change an ID only once. Count it
                    // at its first change in the interval, ignoring replays.
                    let at = history.partition_point(|(r, _)| *r <= low);
                    if history.get(at)?.0 != rev {
                        return None;
                    }
                    match (self.at(id, from), self.at(id, to)) {
                        (Some(i), None) => Some((i, false)),
                        (None, Some(i)) => Some((i, true)),
                        _ => None,
                    }
                } else {
                    Some((pos, from < to))
                }
            });
            let (left, right) =
                delta.clone().fold(
                    (0usize, 0usize),
                    |(l, r), (_, add)| {
                        if add {
                            (l, r + 1)
                        } else {
                            (l + 1, r)
                        }
                    },
                );
            let pair = left == 1 && right == 1;
            let size = if pair { 1 } else { left + right };
            if export && cursor + size > MAX_CHANGE {
                return Err(invalid());
            }
            if pair {
                changed += 1;
            } else {
                removed += left;
                added += right;
            }
            if !export && (cursor + size <= offset || items.len() == 50) {
                cursor += size;
                continue;
            }
            let (s, p) = (subject.as_ref(), predicate.as_ref());
            let mut emit =
                |kind: &str, before: Option<usize>, after: Option<usize>| -> Result<()> {
                    if export || (cursor >= offset && items.len() < 50) {
                        if items.len() >= MAX_CHANGE {
                            return Err(invalid());
                        }
                        let mut row = json!({"kind":kind,"subject":s,"predicate":p});
                        if let Some(i) = before {
                            row["before"] = json!(self.rows[i].wire.object);
                        }
                        if let Some(i) = after {
                            row["after"] = json!(self.rows[i].wire.object);
                        }
                        remaining = remaining
                            .checked_sub(serde_json::to_vec(&row).map_err(|_| invalid())?.len())
                            .ok_or_else(invalid)?;
                        items.push(row);
                    }
                    cursor += 1;
                    Ok(())
                };
            if pair {
                let mut before = None;
                let mut after = None;
                for (i, add) in delta {
                    if add {
                        after = Some(i);
                    } else {
                        before = Some(i);
                    }
                }
                emit("changed", before, after)?;
            } else {
                for (i, _) in delta.clone().filter(|(_, add)| !add) {
                    emit("removed", Some(i), None)?;
                }
                for (i, _) in delta.filter(|(_, add)| *add) {
                    emit("added", None, Some(i))?;
                }
            }
        }
        Ok(
            json!({"from":self.hashes[from],"to":self.hashes[to],"counts":{"added":added,"removed":removed,"changed":changed},"items":items,"offset":offset}),
        )
    }
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Query {
    Reason {
        base: String,
        target: String,
        subject: String,
        depth: Option<usize>,
        limit: Option<usize>,
    },
    Analytics {
        base: String,
        target: String,
        predicates: Vec<String>,
        analysis: analytics::Analysis,
    },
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
    if let Query::Analytics {
        analysis,
        predicates,
        ..
    } = &input
    {
        analysis.validate(predicates)?;
    }
    let base = match &input {
        Query::Reason { base, .. }
        | Query::Analytics { base, .. }
        | Query::Resolve { base, .. }
        | Query::Memory { base, .. }
        | Query::Impact { base, .. }
        | Query::Slice { base, .. }
        | Query::Frame { base, .. }
        | Query::Preview { base, .. }
        | Query::Compare { base, .. }
        | Query::Lineage { base, .. } => base.clone(),
    };
    let key = state.dag_verifying_key().ok_or_else(invalid)?;
    let mut index = cache.lock_owned().await;
    let graph = state.graph.clone().read_owned().await;
    let tips = graph.dag_store().ok_or_else(invalid)?.tips()?;
    if tips.len() != 1 || tips[0].to_hex() != base {
        return Err(invalid());
    }
    if index.page_file.is_some()
        && index.hashes.is_empty()
        && matches!(&input, Query::Frame { target, .. } if target == &base)
    {
        let signer = state.dag_signing_key.clone().ok_or_else(invalid)?;
        let result =
            tokio::task::spawn_blocking(move || index.head_frame(&graph, &signer, tips[0], input))
                .await
                .map_err(|_| Error::Internal("Studio page worker failed".into()))??;
        return Ok(envelope(result, base, &key));
    }
    if let Err(err) = index.extend(&graph, &key, tips[0]) {
        index.reset();
        return Err(err);
    }
    let reply = match input {
        job @ (Query::Reason { .. } | Query::Analytics { .. }) => {
            // One projection per writer, including abandoned requests. Do
            // not hold the graph read lock over a long computation.
            drop(graph);
            let result = tokio::task::spawn_blocking(move || match job {
                Query::Reason {
                    target,
                    subject,
                    depth,
                    limit,
                    ..
                } => index.reason(index.revision(&target)?, &subject, depth, limit),
                Query::Analytics {
                    target,
                    predicates,
                    analysis,
                    ..
                } => index.analyze(index.revision(&target)?, &predicates, analysis),
                _ => unreachable!("only read-only projections enter this worker"),
            })
            .await
            .map_err(|_| Error::Internal("Studio projection worker failed".into()))??;
            if state
                .graph
                .read()
                .await
                .dag_store()
                .ok_or_else(invalid)?
                .tips()?
                != tips
            {
                return Err(invalid());
            }
            result
        }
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
            index.compare(index.revision(&from)?, index.revision(&to)?, offset, export)?
        }
        Query::Resolve { target, fact, .. } => {
            let rev = index.revision(&target)?;
            let id = identity(&fact)?;
            if index
                .first
                .get(&id)
                .is_some_and(|i| index.rows[*i].born <= rev)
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
    Ok(envelope(reply, base, &key))
}

fn envelope(mut reply: Value, base: String, key: &DagVerifyingKey) -> Json<Value> {
    reply["base"] = json!(base);
    reply["signer"] = json!(key.to_hex());
    reply["native"] = json!(true);
    Json(reply)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn large_pages_and_reassertions_share_one_sparse_history() {
        let mut index = Index::default();
        let append = |index: &mut Index, payload| {
            let rev = index.hashes.len();
            index.hashes.push(rev.to_string());
            index
                .summaries
                .push(index.summaries.last().copied().unwrap_or_default());
            index.change(rev, &payload).unwrap();
        };
        let row = |i| TripleInsertPayload {
            subject: "urn:subject".into(),
            predicate: "urn:p".into(),
            object: json!({"node":format!("urn:{i}")}),
            provenance: None,
        };
        append(&mut index, DagPayload::Noop);
        let n = MAX_CHANGE + 97;
        append(
            &mut index,
            DagPayload::TripleInsert {
                triples: (0..n).map(row).collect(),
            },
        );
        assert!(index.compare(0, 1, 0, true).is_err());
        let tail = index.compare(1, 0, n - 2, false).unwrap();
        assert_eq!(tail["counts"]["removed"], n);
        assert_eq!(tail["items"].as_array().unwrap().len(), 2);
        assert_eq!(tail["items"][0]["before"], row(n - 2).object);
        assert!(index.history.is_empty());
        assert!(index.all.counts.is_empty());
        assert_eq!(index.all.ends, vec![(1, n)]);
        assert_eq!(index.terms.len(), 2);
        let id = identity(&row(n - 1)).unwrap();
        let replace = |old: &TripleId, new| DagPayload::Batch {
            ops: vec![
                DagPayload::TripleDelete {
                    triple_ids: vec![old.0],
                    subjects: vec!["urn:subject".into()],
                },
                DagPayload::TripleInsert { triples: vec![new] },
            ],
        };
        append(&mut index, replace(&id, row(n)));
        let replacement = identity(&row(n)).unwrap();
        append(&mut index, replace(&replacement, row(n - 1)));
        for (rev, origin, last) in [(1, "1", &id), (2, "2", &replacement), (3, "3", &id)] {
            let page = index
                .frame(rev, Some("urn:subject"), n - 1, Some(512))
                .unwrap();
            assert_eq!(page["total"], n);
            assert_eq!(page["rows"][0]["id"], last.to_hex());
            assert_eq!(page["rows"][0]["origin"], origin);
        }
        assert_eq!(index.lineage(3, &id).unwrap()["total"], 3);
        assert_eq!(index.lineage(1, &id).unwrap()["total"], 1);
        assert_eq!(index.compare(1, 3, 0, true).unwrap()["items"], json!([]));
        let diff = index.compare(1, 2, 0, false).unwrap();
        assert_eq!(diff["counts"]["changed"], 1);
        assert_eq!(diff["items"][0]["before"], row(n - 1).object);
        assert_eq!(diff["items"][0]["after"], row(n).object);
        assert_eq!(
            index.compare(0, 3, n - 1, false).unwrap()["items"][0]["after"],
            row(n - 1).object
        );
    }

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
