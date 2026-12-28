// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Connected basic graph patterns over the approved, read-only default union.
//! Keep source positions in query order even when execution starts at the most selective edge.
use super::*;
use oxrdf::Variable;
use spargebra::term::{NamedNodePattern, TermPattern as T, TriplePattern};
use std::collections::HashSet;

pub(super) struct Plan<'a> {
    patterns: &'a [TriplePattern],
    columns: &'a [Variable],
    distinct: bool,
    limit: usize,
}

impl<'a> Plan<'a> {
    pub fn new(inner: &'a G, limit: usize) -> Result<Self, StatusCode> {
        let distinct = matches!(inner, G::Distinct { .. });
        let inner = if let G::Distinct { inner } = inner {
            inner.as_ref()
        } else {
            inner
        };
        let G::Project { inner, variables } = inner else {
            return Err(BAD);
        };
        let G::Bgp { patterns } = inner.as_ref() else {
            return Err(BAD);
        };
        if !(3..=6).contains(&patterns.len())
            || patterns
                .iter()
                .any(|t| !matches!(t.predicate, NamedNodePattern::NamedNode(_)))
        {
            return Err(BAD);
        }
        let mut linked = vec![false; patterns.len()];
        linked[0] = true;
        for _ in 1..patterns.len() {
            let Some(i) = (0..patterns.len()).find(|&i| {
                !linked[i]
                    && patterns.iter().enumerate().any(|(j, b)| {
                        let a = &patterns[i];
                        linked[j]
                            && [&a.subject, &a.object].iter().any(|v| {
                                matches!(v, T::Variable(_) | T::BlankNode(_))
                                    && (**v == b.subject || **v == b.object)
                            })
                    })
            }) else {
                return Err(BAD);
            };
            linked[i] = true;
        }
        Ok(Self {
            patterns,
            columns: variables,
            distinct,
            limit,
        })
    }
    pub fn predicates(&self) -> Vec<String> {
        self.patterns
            .iter()
            .map(|p| p.predicate.to_string())
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect()
    }
    pub fn execute(self, input: Vec<Edge>) -> Result<Value, StatusCode> {
        let mut seen = HashSet::new();
        let mut tables = Vec::new();
        for pattern in self.patterns {
            let mut candidates = Table::default();
            let NamedNodePattern::NamedNode(p) = &pattern.predicate else {
                return Err(BAD);
            };
            for (i, e) in input.iter().enumerate() {
                if e.predicate != *p || !seen.insert((e.from.clone(), e.to.clone())) {
                    continue;
                }
                candidates.all.push(i);
                candidates
                    .forward
                    .entry(e.from.clone())
                    .or_default()
                    .push(i);
                candidates.reverse.entry(e.to.clone()).or_default().push(i);
            }
            seen.clear();
            tables.push(candidates);
        }
        let mut search = Search {
            plan: self,
            edges: input,
            tables: &tables,
            rows: Vec::new(),
            routes: Vec::new(),
            unique: HashSet::new(),
            remaining: 250_000,
        };
        let mut picks = vec![None; search.tables.len()];
        search.join(&HashMap::new(), &mut picks)?;
        Ok(
            json!({"columns": search.plan.columns.iter().map(|v|v.as_str()).collect::<Vec<_>>(),
            "rows":search.rows,"routes":search.routes,"candidates":250_000-search.remaining}),
        )
    }
}

pub(super) struct Edge {
    pub from: Term,
    pub predicate: NamedNode,
    pub to: Term,
    pub source: (String, usize),
}
type Bindings = HashMap<T, Term>;
#[derive(Default)]
struct Table {
    all: Vec<usize>,
    forward: HashMap<Term, Vec<usize>>,
    reverse: HashMap<Term, Vec<usize>>,
}
fn value(t: &T, b: &Bindings) -> Option<Term> {
    match t {
        T::NamedNode(n) => Some(n.clone().into()),
        T::Literal(l) => Some(l.clone().into()),
        _ => b.get(t).cloned(),
    }
}
fn bind(t: &T, v: &Term, b: &mut Bindings) -> bool {
    if let Some(old) = value(t, b) {
        return old == *v;
    }
    b.insert(t.clone(), v.clone());
    true
}
impl Table {
    fn lookup(&self, p: &TriplePattern, b: &Bindings) -> &[usize] {
        let mut best = self.all.as_slice();
        for (t, index) in [(&p.subject, &self.forward), (&p.object, &self.reverse)] {
            if let Some(key) = value(t, b) {
                let Some(ids) = index.get(&key) else {
                    return &[];
                };
                if ids.len() < best.len() {
                    best = ids;
                }
            }
        }
        best
    }
}
struct Search<'a> {
    plan: Plan<'a>,
    edges: Vec<Edge>,
    tables: &'a [Table],
    remaining: usize,
    rows: Vec<Vec<Option<String>>>,
    routes: Vec<Vec<(String, usize)>>,
    unique: HashSet<Vec<Option<String>>>,
}
impl Search<'_> {
    fn join(&mut self, bindings: &Bindings, picks: &mut [Option<usize>]) -> Result<(), StatusCode> {
        let tables = self.tables;
        let best = self
            .plan
            .patterns
            .iter()
            .enumerate()
            .filter(|(i, _)| picks[*i].is_none())
            .filter(|(_, p)| {
                bindings.is_empty()
                    || bindings.contains_key(&p.subject)
                    || bindings.contains_key(&p.object)
            })
            .map(|(i, p)| (i, tables[i].lookup(p, bindings)))
            .min_by_key(|(_, ids)| ids.len());
        let Some((i, ids)) = best else {
            let row = self
                .plan
                .columns
                .iter()
                .map(|v| {
                    bindings
                        .get(&T::Variable(v.clone()))
                        .map(ToString::to_string)
                })
                .collect::<Vec<_>>();
            if !self.plan.distinct || self.unique.insert(row.clone()) {
                self.rows.push(row);
                self.routes.push(
                    picks
                        .iter()
                        .flatten()
                        .map(|id| self.edges[*id].source.clone())
                        .collect(),
                );
            }
            return Ok(());
        };
        let pattern = &self.plan.patterns[i];
        for &id in ids {
            self.remaining = self
                .remaining
                .checked_sub(1)
                .ok_or(StatusCode::PAYLOAD_TOO_LARGE)?;
            let mut next = bindings.clone();
            let edge = &self.edges[id];
            if bind(&pattern.subject, &edge.from, &mut next)
                && bind(&pattern.object, &edge.to, &mut next)
            {
                picks[i] = Some(id);
                self.join(&next, picks)?;
                picks[i] = None;
                if self.rows.len() >= self.plan.limit {
                    break;
                }
            }
        }
        Ok(())
    }
}
