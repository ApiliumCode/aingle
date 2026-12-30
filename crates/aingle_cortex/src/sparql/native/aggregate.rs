// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Aggregate pushdown for immutable RDF indexes. Only recognized algebra
//! shapes can use these operators. Others are sent to the SPARQL evaluator.
use super::{
    counts::{count, oriented, pred, runs, shared, vars},
    snapshot::Snapshot,
};
use rustc_hash::FxHashMap;
use spargebra::{
    algebra::{
        AggregateExpression as A, AggregateFunction as F, Expression as E, GraphPattern as G,
        OrderExpression,
    },
    term::{NamedNodePattern, TriplePattern as T, Variable},
    Query,
};
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::fmt::Write;

fn distinct_values(db: &Snapshot, ts: &[T], v: &Variable) -> Option<u64> {
    if let [t] = ts {
        let (s, o) = vars(t)?;
        if let NamedNodePattern::Variable(p) = &t.predicate {
            if s == p || o == p {
                return None;
            }
            if v == p {
                return Some(db.columns.len() as u64);
            }
            if v != s && v != o {
                return None;
            }
            return Some(db.distinct[usize::from(v == o)] as u64);
        }
        if v != s && v != o {
            return None;
        }
        return Some(
            db.columns
                .get(&pred(db, t)?)
                .map_or(0, |c| c.distinct[usize::from(v == o)] as u64),
        );
    }
    let mut groups = FxHashMap::default();
    grouped_join(db, ts, v, |k, _, _| {
        groups.insert(k, ());
    })?;
    Some(groups.len() as u64)
}

// The join emits keys in PSO/POS order. Within a dictionary shard their
// ranks are sorted by N-Triples spelling. Only the two endpoints of a
// group's run in each shard can improve its lexical bounds.
struct Bounds {
    low: u32,
    high: u32,
    last: u32,
}

impl Bounds {
    fn new(id: u32) -> Self {
        Self {
            low: id,
            high: id,
            last: id,
        }
    }

    fn push<'a>(&mut self, id: u32, text: impl Fn(u32) -> &'a str) {
        debug_assert!(id >= self.last);
        if id >> 24 != self.last >> 24 {
            if text(self.last) > text(self.high) {
                self.high = self.last;
            }
            if text(id) < text(self.low) {
                self.low = id;
            }
        }
        self.last = id;
    }

    fn finish<'a>(self, text: impl Fn(u32) -> &'a str) -> (u32, u32) {
        let max = if text(self.last) > text(self.high) {
            self.last
        } else {
            self.high
        };
        (self.low, max)
    }
}

fn grouped_join(
    db: &Snapshot,
    ts: &[T],
    v: &Variable,
    mut push: impl FnMut(u32, u32, u64),
) -> Option<()> {
    let [a, b] = ts else { return None };
    let key = shared(&ts[..1], &ts[1..])?;
    if key == v {
        return None;
    }
    let (a, b) = if oriented(db, a, v).is_some() {
        (a, b)
    } else {
        (b, a)
    };
    oriented(db, a, v)?;
    let lhs = oriented(db, a, key)?;
    let mut rhs = runs(oriented(db, b, key)?).peekable();
    for &pair in lhs {
        let s = (pair >> 32) as u32;
        while rhs.peek().is_some_and(|r| r.0 < s) {
            rhs.next();
        }
        if let Some(&(_, n)) = rhs.peek().filter(|r| r.0 == s) {
            push(pair as u32, s, n);
        }
    }
    Some(())
}
fn top(db: &Snapshot, pattern: &G, limit: usize) -> Option<String> {
    let G::Project { inner, variables } = pattern else {
        return None;
    };
    let G::OrderBy { inner, expression } = inner.as_ref() else {
        return None;
    };
    let [OrderExpression::Desc(E::Variable(sort))] = &expression[..] else {
        return None;
    };
    let mut aliases = Vec::new();
    let mut node = inner.as_ref();
    while let G::Extend {
        inner,
        variable,
        expression: E::Variable(from),
    } = node
    {
        aliases.push((variable, from));
        node = inner;
    }
    aliases.reverse();
    let G::Group {
        inner,
        variables: keys,
        aggregates,
    } = node
    else {
        return None;
    };
    let [v] = &keys[..] else { return None };
    let G::Bgp { patterns: ts } = inner.as_ref() else {
        return None;
    };
    if variables.first() != Some(v)
        || variables.get(1) != Some(sort)
        || variables.len() != aggregates.len() + 1
        || aliases.len() != aggregates.len()
    {
        return None;
    }
    for ((a, b), c) in aliases.iter().zip(aggregates).zip(variables.iter().skip(1)) {
        if a.0 != c || a.1 != &b.0 {
            return None;
        }
    }
    let mut heap = BinaryHeap::new();
    let mut add = |k: u32, n: u64, min: u32, max: u32| {
        if limit == 0 {
            return;
        }
        if heap.len() == limit {
            if heap
                .peek()
                .is_some_and(|&Reverse((value, _, _, _))| value >= n)
            {
                return;
            }
            heap.pop();
        }
        heap.push(Reverse((n, k, min, max)));
    };
    let (
        _,
        A::FunctionCall {
            name: F::Count,
            expr: E::Variable(x),
            distinct: false,
        },
    ) = aggregates.first()?
    else {
        return None;
    };
    match &ts[..] {
        [one] if aggregates.len() == 1 => {
            let (s, o) = vars(one)?;
            if x != s && x != o {
                return None;
            }
            // The object histogram has the same order and multiplicity as POS.
            // Retain the scan for subjects and high-cardinality objects.
            if let Some(histogram) = db
                .columns
                .get(&pred(db, one)?)
                .filter(|_| v == o)
                .and_then(|col| col.histogram.as_ref())
            {
                for &(k, n) in histogram {
                    add(k, n, 0, 0);
                }
            } else {
                for (k, n) in runs(oriented(db, one, v)?) {
                    add(k, n, 0, 0);
                }
            }
        }
        [_, _] if aggregates.len() == 1 || aggregates.len() == 4 => {
            if x != shared(&ts[..1], &ts[1..])? {
                return None;
            }
            for ((_, a), expected) in aggregates[1..].iter().zip([F::Min, F::Max, F::Sample]) {
                if !matches!(a,A::FunctionCall{name,expr:E::Variable(y),distinct:false} if *name==expected && y==x)
                {
                    return None;
                }
            }
            if aggregates.len() > 1 {
                // Lexical comparison is sound only for IRI join keys.
                let keys = oriented(db, &ts[0], x)?;
                if keys.last().is_some_and(|k| k >> 62 != 0) {
                    return None;
                }
            }
            if aggregates.len() == 1 {
                let mut groups = FxHashMap::default();
                grouped_join(db, ts, v, |k, _, n| {
                    *groups.entry(k).or_insert(0u64) += n;
                })?;
                for (k, n) in groups {
                    add(k, n, 0, 0);
                }
            } else {
                let mut groups = FxHashMap::default();
                let text = |id| db.text(id);
                grouped_join(db, ts, v, |k, id, n| {
                    let (count, bounds) =
                        groups.entry(k).or_insert_with(|| (0u64, Bounds::new(id)));
                    *count += n;
                    bounds.push(id, text);
                })?;
                for (k, (n, bounds)) in groups {
                    let (min, max) = bounds.finish(text);
                    add(k, n, min, max);
                }
            }
        }
        _ => return None,
    }
    let mut out = variables
        .iter()
        .map(|s| s.to_string())
        .collect::<Vec<_>>()
        .join("\t");
    out.push('\n');
    for Reverse((n, k, min, max)) in heap.into_sorted_vec() {
        write!(&mut out, "{}\t{n}", db.text(k)).ok()?;
        if aggregates.len() == 4 {
            write!(
                &mut out,
                "\t{}\t{}\t{}",
                db.text(min),
                db.text(max),
                db.text(min)
            )
            .ok()?;
        }
        out.push('\n');
    }
    Some(out)
}

pub fn evaluate(db: &Snapshot, query: &Query) -> Option<String> {
    let Query::Select {
        pattern,
        dataset: None,
        ..
    } = query
    else {
        return None;
    };
    if let G::Slice {
        inner,
        start: 0,
        length: Some(n),
    } = pattern
    {
        return (*n <= 100_000).then(|| top(db, inner, *n))?;
    }
    let G::Project { inner, variables } = pattern else {
        return None;
    };
    let [output] = &variables[..] else {
        return None;
    };
    let G::Extend {
        inner,
        variable,
        expression: E::Variable(from),
    } = inner.as_ref()
    else {
        return None;
    };
    let G::Group {
        inner,
        variables: keys,
        aggregates,
    } = inner.as_ref()
    else {
        return None;
    };
    let [(agg, a)] = &aggregates[..] else {
        return None;
    };
    if !keys.is_empty() || variable != output || agg != from {
        return None;
    }
    let n = match a {
        A::CountSolutions { distinct: false } => count(db, inner),
        A::FunctionCall {
            name: F::Count,
            expr: E::Variable(v),
            distinct,
        } => {
            let base = if let G::Filter { inner, .. } = inner.as_ref() {
                inner.as_ref()
            } else {
                inner.as_ref()
            };
            let G::Bgp { patterns } = base else {
                return None;
            };
            if !patterns.iter().any(|t| {
                vars(t).is_some_and(|(s, o)| s == v || o == v)
                    || matches!(&t.predicate,NamedNodePattern::Variable(p) if p==v)
            }) {
                return None;
            }
            if *distinct {
                if !matches!(inner.as_ref(), G::Bgp { .. }) {
                    return None;
                }
                distinct_values(db, patterns, v)
            } else {
                count(db, inner)
            }
        }
        _ => None,
    };
    if let Some(n) = n {
        return Some(format!("{output}\n{n}\n"));
    }
    let value = super::literals::evaluate(db, inner, a)?;
    Some(format!("{output}\n{value}\n"))
}

#[cfg(test)]
mod bounds_tests {
    use super::Bounds;

    #[test]
    fn shard_endpoints_match_full_scan_even_when_ranks_restart() {
        let dict = [["m", "x", "z"], ["a", "b", "d"], ["c", "t", "y"]];
        let text = |id: u32| dict[(id >> 24) as usize][(id & 0xffffff) as usize];
        let ids = [0, 1, 1, 2, 1 << 24, (1 << 24) + 2, 2 << 24, (2 << 24) + 2];
        for i in 0..ids.len() {
            let mut bounds = Bounds::new(ids[i]);
            for &id in &ids[i..] {
                bounds.push(id, text);
            }
            let (low, high) = bounds.finish(text);
            assert_eq!(text(low), ids[i..].iter().copied().map(text).min().unwrap());
            assert_eq!(
                text(high),
                ids[i..].iter().copied().map(text).max().unwrap()
            );
        }
    }
}
