// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Factorize count queries over sorted adjacency lists. The multiplicity of
//! a join key is sufficient when neither branch projects its other bindings.
use super::snapshot::Snapshot;
use rayon::prelude::*;
use rustc_hash::FxHashMap;
use spargebra::algebra::{
    Expression as E, Function, GraphPattern as G, PropertyPathExpression as Path,
};
use spargebra::term::{NamedNodePattern, TermPattern, TriplePattern as T, Variable};

pub fn pred(db: &Snapshot, t: &T) -> Option<u32> {
    let NamedNodePattern::NamedNode(p) = &t.predicate else {
        return None;
    };
    Some(db.id(&p.to_string()).unwrap_or(u32::MAX))
}
pub fn vars(t: &T) -> Option<(&Variable, &Variable)> {
    match (&t.subject, &t.object) {
        (TermPattern::Variable(s), TermPattern::Variable(o)) if s != o => Some((s, o)),
        _ => None,
    }
}
pub fn runs(rows: &[u64]) -> impl Iterator<Item = (u32, u64)> + '_ {
    let mut left = rows;
    std::iter::from_fn(move || {
        let key = (left.first()? >> 32) as u32;
        let mut n = 1;
        while n < left.len() && (left[n] >> 32) as u32 == key {
            n += 1;
        }
        left = &left[n..];
        Some((key, n as u64))
    })
}
#[derive(Clone, Copy)]
enum Op {
    Inner,
    Semi,
    Anti,
    Left,
}
type Degrees<'a> = Box<dyn Iterator<Item = (u32, u64)> + 'a>;
fn merge<'a>(a: Degrees<'a>, b: Degrees<'a>, op: Op) -> Degrees<'a> {
    let mut b = b.peekable();
    Box::new(a.filter_map(move |(k, n)| {
        while b.peek().is_some_and(|r| r.0 < k) {
            b.next();
        }
        let m = b.peek().filter(|r| r.0 == k).map_or(0, |r| r.1);
        let factor = match op {
            Op::Inner => m,
            Op::Semi => u64::from(m != 0),
            Op::Anti => u64::from(m == 0),
            Op::Left => m.max(1),
        };
        (factor > 0).then_some((k, n.saturating_mul(factor)))
    }))
}

pub fn shared<'a>(left: &'a [T], right: &[T]) -> Option<&'a Variable> {
    let mut found = None;
    for t in left {
        let (s, o) = vars(t)?;
        for v in [s, o] {
            for other in right {
                let (a, b) = vars(other)?;
                if v == a || v == b {
                    if found.is_some_and(|old| old != v) {
                        return None;
                    }
                    found = Some(v);
                }
            }
        }
    }
    found
}
pub fn oriented<'a>(db: &'a Snapshot, t: &T, key: &Variable) -> Option<&'a [u64]> {
    let (s, o) = vars(t)?;
    if s != key && o != key {
        return None;
    }
    Some(db.rows(pred(db, t)?, o == key))
}
fn degrees<'a>(db: &'a Snapshot, ts: &[T], key: &Variable) -> Option<Degrees<'a>> {
    match ts {
        [one] => Some(Box::new(runs(oriented(db, one, key)?))),
        [a, b] => {
            let common = shared(&ts[..1], &ts[1..])?;
            if common == key {
                return Some(merge(
                    degrees(db, &ts[..1], key)?,
                    degrees(db, &ts[1..], key)?,
                    Op::Inner,
                ));
            }
            let (mut bridge, mut outer) = (a, b);
            if oriented(db, bridge, key).is_none() {
                std::mem::swap(&mut bridge, &mut outer);
            }
            oriented(db, bridge, key)?;
            let pairs = oriented(db, bridge, common)?;
            let others = oriented(db, outer, common)?;
            // For a small dimension, probe ranges and avoid scanning a large fact table.
            if others.len() < 100_000 {
                let lookups: Vec<_> = runs(others)
                    .map(|(id, m)| {
                        let start = pairs.partition_point(|x| *x >> 32 < id as u64);
                        let end = pairs.partition_point(|x| *x >> 32 <= id as u64);
                        (start, end, m)
                    })
                    .collect();
                if lookups
                    .iter()
                    .map(|(start, end, _)| end - start)
                    .sum::<usize>()
                    > 1_000_000
                {
                    // The dimension is small but the join fans out. Stream by
                    // the output key, avoiding a large unsorted intermediate.
                    let lookup: FxHashMap<_, _> = runs(others).collect();
                    let mut stream = oriented(db, bridge, key)?;
                    return Some(Box::new(std::iter::from_fn(move || {
                        while let Some(&head) = stream.first() {
                            let id = (head >> 32) as u32;
                            let mut n = 0;
                            while let Some(&x) = stream.first() {
                                if (x >> 32) as u32 != id {
                                    break;
                                }
                                n += lookup.get(&(x as u32)).copied().unwrap_or_default();
                                stream = &stream[1..];
                            }
                            if n > 0 {
                                return Some((id, n));
                            }
                        }
                        None
                    })));
                }
                let mut hits = Vec::new();
                for (start, end, m) in lookups {
                    for &x in &pairs[start..end] {
                        hits.push((x as u32, m));
                    }
                }
                hits.sort_unstable();
                let mut i = 0;
                return Some(Box::new(std::iter::from_fn(move || {
                    let &(k, mut value) = hits.get(i)?;
                    i += 1;
                    while i < hits.len() && hits[i].0 == k {
                        value += hits[i].1;
                        i += 1;
                    }
                    Some((k, value))
                })));
            }
            let mut sums = FxHashMap::<u32, u64>::default();
            let mut b = runs(others).peekable();
            for &x in pairs {
                let k = (x >> 32) as u32;
                while b.peek().is_some_and(|r| r.0 < k) {
                    b.next();
                }
                if let Some((_, n)) = b.peek().filter(|r| r.0 == k) {
                    *sums.entry(x as u32).or_default() += n;
                }
            }
            let mut sorted: Vec<_> = sums.into_iter().collect();
            sorted.sort_unstable();
            Some(Box::new(sorted.into_iter()))
        }
        _ => None,
    }
}
fn star(db: &Snapshot, left: &[T], right: &[T], key: &Variable, op: Op) -> Option<u64> {
    let mut objects = std::collections::HashSet::new();
    let mut predicates = Vec::new();
    for t in left.iter().chain(right) {
        let (s, o) = vars(t)?;
        if s != key || !objects.insert(o) {
            return None;
        }
        predicates.push(pred(db, t)?);
    }
    let (a, b) = predicates.split_at(left.len());
    let mut count = 0u64;
    for (profile, subjects) in &db.profiles {
        let multiplicity = |ps: &[u32]| -> Option<u64> {
            let mut product = 1u64;
            for p in ps {
                let Ok(i) = profile.binary_search_by_key(p, |pair| pair.0) else {
                    return Some(0);
                };
                product = product.checked_mul(profile[i].1 as u64)?;
            }
            Some(product)
        };
        let l = multiplicity(a)?;
        if l == 0 {
            continue;
        }
        let r = multiplicity(b)?;
        let factor = match op {
            Op::Inner => r,
            Op::Semi => u64::from(r > 0),
            Op::Anti => u64::from(r == 0),
            Op::Left => r.max(1),
        };
        count = count.checked_add(subjects.checked_mul(l)?.checked_mul(factor)?)?;
    }
    Some(count)
}

fn combine(db: &Snapshot, left: &[T], right: &[T], op: Op) -> Option<u64> {
    let key = shared(left, right)?;
    if let Some(n) = star(db, left, right, key, op) {
        return Some(n);
    }
    if let ([a], [b]) = (left, right) {
        let l = oriented(db, a, key)?;
        let r = oriented(db, b, key)?;
        if l.len().min(r.len()).saturating_mul(64) < l.len().max(r.len()) {
            // Probe the longer posting list by key. Unmatched left rows
            // survive MINUS and OPTIONAL, independently of join order.
            let (small, large) = if l.len() <= r.len() { (l, r) } else { (r, l) };
            let mut matched = 0;
            let mut joined = 0;
            for (id, n) in runs(small) {
                let lo = large.partition_point(|x| x >> 32 < id as u64);
                let hi = large.partition_point(|x| x >> 32 <= id as u64);
                if hi > lo {
                    let m = (hi - lo) as u64;
                    joined += n * m;
                    matched += if l.len() <= r.len() { n } else { m };
                }
            }
            let unmatched = l.len() as u64 - matched;
            return Some(match op {
                Op::Inner => joined,
                Op::Semi => matched,
                Op::Anti => unmatched,
                Op::Left => unmatched + joined,
            });
        }
    }
    merge(degrees(db, left, key)?, degrees(db, right, key)?, op).try_fold(0u64, |sum, (_, n)| {
        if n == u64::MAX {
            None
        } else {
            sum.checked_add(n)
        }
    })
}
fn bgp(g: &G) -> Option<&[T]> {
    if let G::Bgp { patterns } = g {
        Some(patterns)
    } else {
        None
    }
}
fn single(db: &Snapshot, t: &T) -> Option<u64> {
    let (s, o) = vars(t)?;
    if let NamedNodePattern::Variable(p) = &t.predicate {
        return (s != p && o != p).then_some(db.count as u64);
    }
    Some(db.rows(pred(db, t)?, false).len() as u64)
}
fn basic(db: &Snapshot, ts: &[T]) -> Option<u64> {
    match ts {
        [t] => single(db, t),
        [a, b] if vars(a)? == vars(b)? => {
            let mut x = db.rows(pred(db, a)?, false);
            let mut y = db.rows(pred(db, b)?, false);
            let mut n = 0;
            while let (Some(u), Some(v)) = (x.first(), y.first()) {
                if u == v {
                    n += 1;
                }
                if u <= v {
                    x = &x[1..];
                }
                if v <= u {
                    y = &y[1..];
                }
            }
            Some(n)
        }
        [_, _] | [_, _, _] => combine(db, &ts[..1], &ts[1..], Op::Inner),
        _ => None,
    }
}
fn filtered(db: &Snapshot, g: &G, expr: &E) -> Option<u64> {
    if let G::Union { left, right } = g {
        return filtered(db, left, expr)?.checked_add(filtered(db, right, expr)?);
    }
    let [t] = bgp(g)? else { return None };
    let (s, o) = vars(t)?;
    if let E::FunctionCall(fun, args) = expr {
        if let [E::Variable(v)] = &args[..] {
            let range = match fun {
                Function::IsBlank => (0x40000000, 0x80000000),
                Function::IsLiteral => (0x80000000, 0xc0000000),
                _ => return None,
            };
            if v != s && v != o {
                return None;
            }
            let n = |rows: &[u64]| -> u64 {
                let end = rows.partition_point(|&x| x >> 32 < range.1);
                let start = rows.partition_point(|&x| x >> 32 < range.0);
                (end - start) as u64
            };
            return match &t.predicate {
                NamedNodePattern::Variable(p) if p != v && p != s && p != o => {
                    Some(db.columns.values().map(|c| n(c.rows(o == v))).sum())
                }
                _ => Some(n(db.rows(pred(db, t)?, o == v))),
            };
        }
    }
    let (eq, not) = if let E::Not(e) = expr {
        (&**e, true)
    } else {
        (expr, false)
    };
    if let E::Equal(l, r) = eq {
        if matches!((&**l,&**r),(E::Variable(a),E::Variable(b)) if (a==s && b==o)||(a==o && b==s)) {
            let rows = db.rows(pred(db, t)?, false);
            let n = rows
                .par_chunks(65536)
                .map(|chunk| {
                    chunk
                        .iter()
                        .filter(|&&x| x as u32 == (x >> 32) as u32)
                        .count() as u64
                })
                .sum::<u64>();
            return Some(if not { rows.len() as u64 - n } else { n });
        }
    }
    None
}
pub fn count(db: &Snapshot, g: &G) -> Option<u64> {
    match g {
        G::Bgp { patterns } => basic(db, patterns),
        G::Filter {
            inner,
            expr: E::Exists(rhs),
        } => combine(db, bgp(inner)?, bgp(rhs)?, Op::Semi),
        G::Filter { inner, expr } => filtered(db, inner, expr),
        G::Minus { left, right } => combine(db, bgp(left)?, bgp(right)?, Op::Anti),
        G::LeftJoin {
            left,
            right,
            expression: None,
        } => combine(db, bgp(left)?, bgp(right)?, Op::Left),
        G::Union { left, right } => count(db, left)?.checked_add(count(db, right)?),
        G::Join { left, right } => {
            if let G::Path {
                path: Path::OneOrMore(path),
                ..
            } = &**right
            {
                if let Path::NamedNode(iri) = &**path {
                    if db
                        .rows(db.id(&iri.to_string()).unwrap_or(u32::MAX), false)
                        .is_empty()
                    {
                        return Some(0);
                    }
                }
            }
            if let G::Union { left: a, right: b } = &**left {
                return combine(db, bgp(a)?, bgp(right)?, Op::Inner)?.checked_add(combine(
                    db,
                    bgp(b)?,
                    bgp(right)?,
                    Op::Inner,
                )?);
            }
            combine(db, bgp(left)?, bgp(right)?, Op::Inner)
        }
        _ => None,
    }
}
