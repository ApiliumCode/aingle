// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! A disposable directory of matching RDF bindings, scoped to one signed snapshot.
//! No graph writes, query interpolation or client-supplied dictionary identifiers.
use super::{explore::postings, Snapshot};
use rayon::prelude::*;
use serde::Deserialize;
use serde_json::{json, Value};

const DEPTH: usize = 5;
const PAGE: usize = 7;
const MAX_PATHS: usize = 32_000_000;
const MAX_VISITS: usize = 160_000_000;
type Binding = [u32; DEPTH + 1];

#[derive(Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Step {
    predicate: String,
    inverse: bool,
    from: usize,
}

pub(super) struct Projection {
    steps: Vec<Step>,
    rows: Vec<Binding>,
    // Each directory partitions its parent. Leaf groups are single bindings.
    bounds: Vec<Vec<u32>>,
}

struct Join<'a> {
    columns: Vec<(usize, &'a [u64])>,
    remaining: usize,
    rows: Vec<Binding>,
}

impl Join<'_> {
    fn extend(&mut self, mut row: Binding, depth: usize) -> Option<()> {
        self.remaining = self.remaining.checked_sub(1)?;
        if depth == self.columns.len() {
            if self.rows.len() == MAX_PATHS {
                return None;
            }
            self.rows.push(row);
        } else {
            let (source, edges) = self.columns[depth];
            for &edge in postings(edges, row[source]) {
                row[depth] = edge as u32;
                self.extend(row, depth + 1)?;
            }
        }
        Some(())
    }
}

impl Projection {
    fn build(db: &Snapshot, steps: Vec<Step>) -> Option<Self> {
        let columns = steps
            .iter()
            .map(|s| {
                let source = if s.from == 0 { DEPTH } else { s.from - 1 };
                Some((source, db.rows(db.id(&s.predicate)?, s.inverse)))
            })
            .collect::<Option<Vec<_>>>()?;
        // Read destination first so a single step is already in display order.
        let first = db.rows(db.id(&steps[0].predicate)?, !steps[0].inverse);
        if steps.len() == 1 {
            // PSO/POS already sorts (value, root). Keep only group starts.
            if first.len() > MAX_VISITS {
                return None;
            }
            let mut starts = vec![0];
            for (i, pair) in first.windows(2).enumerate() {
                if pair[0] >> 32 != pair[1] >> 32 {
                    starts.push(i as u32 + 1);
                }
            }
            starts.push(first.len() as u32);
            return Some(Self {
                steps,
                rows: Vec::new(),
                bounds: vec![starts],
            });
        }
        if first.len() > MAX_PATHS {
            return None;
        }
        let mut join = Join {
            columns,
            remaining: MAX_VISITS,
            rows: Vec::with_capacity(first.len()),
        };
        for &pair in first {
            let mut row = [0; DEPTH + 1];
            row[0] = (pair >> 32) as u32;
            row[DEPTH] = pair as u32;
            join.extend(row, 1)?;
        }
        let mut rows = join.rows;
        rows.par_sort_unstable();
        rows.dedup();
        let bounds = (0..steps.len())
            .map(|d| {
                let mut starts = vec![0];
                for (i, pair) in rows.windows(2).enumerate() {
                    if pair[0][..=d] != pair[1][..=d] {
                        starts.push(i as u32 + 1);
                    }
                }
                starts.push(rows.len() as u32);
                starts
            })
            .collect();
        Some(Self {
            steps,
            rows,
            bounds,
        })
    }

    fn page(&self, db: &Snapshot, rank: u32, label: Option<u32>) -> Option<Value> {
        let first = &self.steps[0];
        let direct = if self.steps.len() == 1 {
            Some(db.rows(db.id(&first.predicate)?, !first.inverse))
        } else {
            None
        };
        let total = direct.map_or(self.rows.len(), |pairs| pairs.len());
        let value_at = |i: usize, depth: usize| match direct {
            Some(pairs) if depth == DEPTH => pairs[i] as u32,
            Some(pairs) => (pairs[i] >> 32) as u32,
            None => self.rows[i][depth],
        };
        if total == 0 {
            return Some(json!({"total":0}));
        }
        let target = rank.checked_sub(1)?;
        if target as usize >= total {
            return None;
        }
        let name = |term| {
            label
                .and_then(|p| postings(db.rows(p, false), term).first())
                .map(|&v| db.text(v as u32))
                .unwrap_or_else(|| db.text(term))
        };
        let (mut lo, mut hi) = (0, total as u32);
        let mut levels = Vec::new();
        for d in 0..=self.steps.len() {
            let leaf = d == self.steps.len();
            let step = if leaf { &self.steps[0] } else { &self.steps[d] };
            let bounds = self.bounds.get(d);
            let (begin, end, chosen) = if let Some(b) = bounds {
                (
                    b.binary_search(&lo).ok()?,
                    b.binary_search(&hi).ok()?,
                    b.partition_point(|&x| x <= target) - 1,
                )
            } else {
                (lo as usize, hi as usize, target as usize)
            };
            let offset = |i: usize| bounds.map_or(i as u32, |b| b[i]);
            let start = begin + (chosen - begin) / PAGE * PAGE;
            let stop = (start + PAGE).min(end);
            let groups = (start..stop)
                .map(|i| {
                    let pos = offset(i);
                    let value = value_at(pos as usize, if leaf { DEPTH } else { d });
                    json!({"term":db.text(value),"label":name(value),"count":offset(i+1)-pos,
                    "rank": if i==chosen { rank } else {pos+1}})
                })
                .collect::<Vec<_>>();
            levels.push(
                json!({"predicate":step.predicate, "inverse":step.inverse ^ leaf,
                "total":hi-lo, "size":end-begin, "start":start-begin, "groups":groups,
                "active":chosen-start, "prev":(start>begin).then(||offset(start-PAGE)+1),
                "next":(stop<end).then(||offset(stop)+1)}),
            );
            lo = offset(chosen);
            hi = offset(chosen + 1);
        }
        let rows = (target as usize..total)
            .take(8)
            .map(|i| {
                let id = value_at(i, DEPTH);
                json!({"term":db.text(id),"label":name(id),"predicate":self.steps[0].predicate})
            })
            .collect::<Vec<_>>();
        Some(json!({"total":total,"rank":rank,"levels":levels,"rows":rows}))
    }
}

pub(super) fn path(
    db: &Snapshot,
    steps: Vec<Step>,
    rank: u32,
    label: Option<String>,
) -> Option<Value> {
    if rank == 0
        || !(1..=DEPTH).contains(&steps.len())
        || steps.iter().enumerate().any(|(i, s)| {
            s.from > i
                || !db
                    .id(&s.predicate)
                    .is_some_and(|id| db.columns.contains_key(&id) && db.text(id) == s.predicate)
        })
    {
        return None;
    }
    let label = match label {
        Some(p) => Some(
            db.id(&p)
                .filter(|id| db.columns.contains_key(id) && db.text(*id) == p)?,
        ),
        None => db.id("<http://www.w3.org/2000/01/rdf-schema#label>"),
    };
    let mut slot = db.route.lock().ok()?;
    if slot.as_ref().is_none_or(|p| p.steps != steps) {
        // Drop the previous directory before allocating its replacement.
        *slot = None;
        let Some(next) = Projection::build(db, steps) else {
            return Some(json!({"error":"routeLimit"}));
        };
        *slot = Some(next);
    }
    slot.as_ref()?.page(db, rank, label)
}
