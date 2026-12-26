// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! A read-only native view over a signed mount and a verified workspace head.
//! Share immutable files. Only predicates with additional facts need new postings.
use super::{invalid, Column, Snapshot, EXTENSION, EXTRA};
use crate::sparql::native::{counts::runs, explore::postings};
use aingle_graph::{NodeId, Value};
use memmap2::{Mmap, MmapMut};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::Arc;

fn merge(base: &[u64], additions: &mut [u64]) -> io::Result<Arc<Mmap>> {
    additions.sort_unstable();
    let mut bytes = MmapMut::map_anon((base.len() + additions.len()) * 8)?;
    let dest: &mut [u64] = bytemuck::cast_slice_mut(&mut bytes);
    let mut prev = 0;
    for (i, &value) in additions.iter().enumerate() {
        let until = prev + base[prev..].partition_point(|x| *x < value);
        dest[prev + i..until + i].copy_from_slice(&base[prev..until]);
        dest[until + i] = value;
        prev = until;
    }
    dest[prev + additions.len()..].copy_from_slice(&base[prev..]);
    Ok(Arc::new(bytes.make_read_only()?))
}

// Both projections start from the same immutable base. Deltas are unique
// and disjoint from it, so inclusion plus equal cardinality proves equality
// of the encoded postings even when extension dictionary IDs move.
fn unchanged(previous: &[u64], base_len: usize, delta: &BTreeSet<u64>) -> bool {
    previous.len() == base_len + delta.len()
        && delta
            .iter()
            .all(|pair| previous.binary_search(pair).is_ok())
}

impl Snapshot {
    fn intern(&mut self, text: String) -> io::Result<u32> {
        if let Some(id) = self.id(&text) {
            return Ok(id);
        }
        let id = EXTENSION + self.extension.len() as u32;
        if id >= EXTRA {
            return Err(invalid("workspace dictionary full"));
        }
        self.aliases.insert(text.clone(), id);
        self.extension.push(text);
        Ok(id)
    }

    pub(in crate::sparql::native) fn overlay(
        &self,
        triples: Vec<aingle_graph::Triple>,
        previous: Option<&Self>,
    ) -> io::Result<Self> {
        let mut next = Self {
            dict: self.dict.clone(),
            columns: self.columns.clone(),
            count: self.count,
            digest: self.digest,
            aliases: self.aliases.clone(),
            distinct: self.distinct,
            // Derived SELECTs use the RDF evaluator. Aggregate profiles apply to the base only.
            profiles: Default::default(),
            route: Default::default(),
            signature_tree: Default::default(),
            extension: Vec::new(),
        };
        let iri = |s: String| {
            oxrdf::NamedNode::new(s)
                .map(|v| v.to_string())
                .map_err(|_| invalid("invalid workspace IRI"))
        };
        let mut terms = Vec::with_capacity(triples.len());
        for triple in triples {
            let NodeId::Named(subject) = triple.subject else {
                return Err(invalid("invalid workspace subject"));
            };
            let object = match triple.object {
                Value::String(v) => oxrdf::Literal::new_simple_literal(v).to_string(),
                Value::Node(NodeId::Named(node)) => iri(node)?,
                _ => return Err(invalid("unsupported workspace value")),
            };
            terms.push((
                iri(triple.predicate.as_str().to_owned())?,
                iri(subject)?,
                object,
            ));
        }
        // Reopening the same head must give the same one-based path ranks.
        terms.sort_unstable();
        let mut changes: BTreeMap<u32, BTreeSet<u64>> = BTreeMap::new();
        let mut candidates = [BTreeSet::new(), BTreeSet::new()];
        for (predicate, subject, object) in terms {
            let p = next.intern(predicate)?;
            let s = next.intern(subject)?;
            let o = next.intern(object)?;
            let pair = (u64::from(s) << 32) | u64::from(o);
            if self.rows(p, false).binary_search(&pair).is_err()
                && changes.entry(p).or_default().insert(pair)
            {
                candidates[0].insert(s);
                candidates[1].insert(o);
            }
        }
        for (i, ids) in candidates.iter().enumerate() {
            next.distinct[i] += ids
                .iter()
                .filter(|&&id| {
                    id >= EXTENSION
                        || !self
                            .columns
                            .values()
                            .any(|c| !postings(c.rows(i == 1), id).is_empty())
                })
                .count();
        }
        let bytes: usize = changes
            .iter()
            .map(|(p, v)| (self.rows(*p, false).len() + v.len()) * 16)
            .sum();
        if bytes > 3 * 1024 * 1024 * 1024usize {
            return Err(invalid("native projection exceeds memory budget"));
        }
        for (p, values) in changes {
            next.count += values.len();
            if let Some(column) = previous
                .filter(|db| Arc::ptr_eq(&db.dict, &self.dict))
                .and_then(|db| db.columns.get(&p))
                .filter(|old| unchanged(old.rows(false), self.rows(p, false).len(), &values))
            {
                next.columns.insert(p, column.clone());
                continue;
            }
            let mut delta: Vec<_> = values.into_iter().collect();
            let pso = merge(self.rows(p, false), &mut delta)?;
            for v in &mut delta {
                *v = v.rotate_left(32);
            }
            let pos = merge(self.rows(p, true), &mut delta)?;
            let mut column = Column {
                pso,
                pos,
                distinct: [0; 2],
                histogram: None,
                strings: None,
            };
            column.distinct[0] = runs(column.rows(false)).count();
            let mut freq = Vec::new();
            let mut objects = 0;
            for entry in runs(column.rows(true)) {
                if freq.len() < 4096 {
                    freq.push(entry);
                }
                objects += 1;
            }
            column.distinct[1] = objects;
            if column.distinct[1] <= 4096 {
                column.histogram = Some(freq);
            }
            next.columns.insert(p, column);
        }
        Ok(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reuse_requires_exact_additions_over_the_same_base() {
        let old = [1, 3, 5, 6];
        assert!(unchanged(&old, 2, &BTreeSet::from([3, 6])));
        assert!(!unchanged(&old, 2, &BTreeSet::from([3, 7])));
        assert!(!unchanged(&old, 2, &BTreeSet::from([3])));
        assert!(!unchanged(&old, 2, &BTreeSet::from([3, 6, 8])));
    }
}
