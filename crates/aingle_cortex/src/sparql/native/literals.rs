// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Evaluate arithmetic on value frequencies and stream string operations.
//! No query results are cached between requests.
use super::{
    counts::{pred, runs, vars},
    snapshot::Snapshot,
};
use oxrdf::{vocab::xsd, Term, Variable};
use rayon::prelude::*;
use spareval::{QueryEvaluator, QueryResults};
use spargebra::algebra::{
    AggregateExpression as A, AggregateFunction as F, Expression as E, Function as FnOp,
    GraphPattern as G,
};
use std::borrow::Cow;
use std::fmt::Write;

// Exact fast path for bounded integer histograms. Keep AVG, mixed datatypes,
// noncanonical terms, unbound expressions and overflow on the general path.
fn integer_fold<'a>(
    rows: impl Iterator<Item = (&'a str, u64)>,
    object: &Variable,
    expr: &E,
    fun: &F,
    condition: Option<&E>,
) -> Option<String> {
    let local = |e: &E| matches!(e, E::Variable(v) if v == object);
    enum Fold {
        Sum,
        Double,
        Abs,
        Min,
        Max,
        Count(i64, bool),
    }
    let op = match (fun, condition, expr) {
        (F::Count, Some(c), _) => {
            let (E::GreaterOrEqual(a, b) | E::Greater(a, b)) = c else {
                return None;
            };
            let E::Literal(l) = b.as_ref() else {
                return None;
            };
            if !local(a) || l.datatype() != xsd::INTEGER {
                return None;
            }
            Fold::Count(l.value().parse().ok()?, matches!(c, E::GreaterOrEqual(..)))
        }
        (F::Sum, None, v) if local(v) => Fold::Sum,
        (F::Sum, None, E::Add(a, b)) if local(a) && local(b) => Fold::Double,
        (F::Sum, None, E::FunctionCall(f, args)) if matches!(args.as_slice(), [v] if local(v)) => {
            match f {
                FnOp::Abs => Fold::Abs,
                FnOp::Ceil | FnOp::Floor | FnOp::Round => Fold::Sum,
                _ => return None,
            }
        }
        (F::Min, None, v) if local(v) => Fold::Min,
        (F::Max, None, v) if local(v) => Fold::Max,
        _ => return None,
    };
    let mut result = match op {
        Fold::Min => i64::MAX,
        Fold::Max => i64::MIN,
        _ => 0,
    };
    let mut seen = false;
    for (text, weight) in rows {
        let value = text
            .strip_prefix('"')?
            .strip_suffix("\"^^<http://www.w3.org/2001/XMLSchema#integer>")?;
        let n = value.parse::<i64>().ok()?;
        if value != n.to_string() {
            return None;
        }
        seen = true;
        let item = match op {
            Fold::Min => {
                result = result.min(n);
                continue;
            }
            Fold::Max => {
                result = result.max(n);
                continue;
            }
            Fold::Count(k, equal) => i64::from(n > k || (equal && n == k)),
            Fold::Double => n.checked_mul(2)?,
            Fold::Abs => n.checked_abs()?,
            Fold::Sum => n,
        };
        result = result.checked_add(item.checked_mul(i64::try_from(weight).ok()?)?)?;
    }
    seen.then(|| oxrdf::Literal::from(result).to_string())
}

fn values(
    db: &Snapshot,
    histogram: &[(u32, u64)],
    o: &Variable,
    expr: &E,
    fun: &F,
    condition: Option<&E>,
) -> Option<String> {
    // Bound the rewrite: high-cardinality columns use the streaming operators.
    // Only deterministic, object-local operations preserve multiplicities.
    // Avoid leaking temporary bindings into user expressions.
    if matches!(o.as_str(), "_weight" | "_answer") {
        return None;
    }
    let obj = |v: &E| matches!(v, E::Variable(x) if x==o);
    let comparison = |a: &E, b: &E| {
        obj(a)
            && matches!(b, E::Literal(l) if l.datatype()==xsd::INTEGER && l.value().parse::<i64>().is_ok())
    };
    if let Some(c) = condition {
        if *fun != F::Count
            || !matches!(c, E::GreaterOrEqual(a,b) | E::Greater(a,b) if comparison(a,b))
        {
            return None;
        }
    } else {
        match expr {
            E::Variable(x) if x == o => (),
            E::Add(a, b) if obj(a) && obj(b) => (),
            E::Greater(a, b) if comparison(a, b) => (),
            E::FunctionCall(
                FnOp::Abs
                | FnOp::Ceil
                | FnOp::Floor
                | FnOp::Round
                | FnOp::Year
                | FnOp::Month
                | FnOp::Day,
                args,
            ) if matches!(args.as_slice(), [v] if obj(v)) => (),
            _ => return None,
        }
    }
    if let Some(result) = integer_fold(
        histogram.iter().map(|&(id, n)| (db.text(id), n)),
        o,
        expr,
        fun,
        condition,
    ) {
        return Some(result);
    }
    let mut table = String::new();
    for &(id, n) in histogram {
        let value = db.text(id);
        let Term::Literal(literal) = value.parse().ok()? else {
            return None;
        };
        if literal.datatype() == xsd::INTEGER {
            literal.value().parse::<i64>().ok()?;
        } else if literal.datatype() != xsd::G_YEAR
            || !matches!(
                expr,
                E::FunctionCall(FnOp::Year | FnOp::Month | FnOp::Day, _)
            )
        {
            return None;
        }
        write!(&mut table, "({literal} {n}) ").ok()?;
    }
    let body = match fun {
        F::Sum => format!("SUM(({expr}) * ?_weight)"),
        F::Avg if matches!(expr,E::Variable(v) if v==o) => {
            format!("(SUM({o} * ?_weight) / SUM(?_weight))")
        }
        F::Min | F::Max => format!("{fun}({expr})"),
        F::Count if condition.is_some() => "SUM(?_weight)".into(),
        _ => return None,
    };
    let filter = condition.map_or_else(String::new, |c| format!("FILTER({c})"));
    let q = format!(
        "SELECT ({body} AS ?_answer) WHERE {{ VALUES ({o} ?_weight) {{ {table} }} {filter} }}"
    );
    let parsed = crate::sparql::parse_sparql(&q).ok()?;
    let QueryResults::Solutions(mut answers) = QueryEvaluator::new()
        .prepare(&parsed.query)
        .execute(db.dataset())
        .ok()?
    else {
        return None;
    };
    let row = answers.next()?.ok()?;
    Some(
        row.get("_answer")
            .map(ToString::to_string)
            .unwrap_or_default(),
    )
}

pub(super) fn lexical(s: &str) -> Option<(Cow<'_, str>, Option<String>)> {
    if s.starts_with('"') && s.ends_with('"') && !s.contains('\\') {
        return Some((Cow::Borrowed(&s[1..s.len() - 1]), None));
    }
    let Term::Literal(l) = s.parse().ok()? else {
        return None;
    };
    if l.datatype() != xsd::STRING && l.language().is_none() {
        return None;
    }
    Some((
        Cow::Owned(l.value().to_owned()),
        l.language().map(str::to_owned),
    ))
}
enum Op<'a> {
    Contains(&'a str),
    Starts(&'a str),
    Ends(&'a str),
    Regex(regex::Regex),
    Length,
    Before(&'a str),
    After(&'a str),
    Lang(&'a str),
}
fn op<'a>(e: &'a E, o: &Variable) -> Option<Op<'a>> {
    if let E::Equal(l, r) = e {
        if let (E::FunctionCall(FnOp::Lang, args), E::Literal(value)) = (&**l, &**r) {
            if value.datatype() == xsd::STRING && matches!(&args[..],[E::Variable(v)] if v==o) {
                return Some(Op::Lang(value.value()));
            }
        }
    }
    let E::FunctionCall(f, args) = e else {
        return None;
    };
    let [E::Variable(v), E::Literal(l)] = &args[..] else {
        return None;
    };
    if v != o || l.datatype() != xsd::STRING {
        return None;
    }
    let s = l.value();
    Some(match f {
        FnOp::Contains => Op::Contains(s),
        FnOp::StrStarts => Op::Starts(s),
        FnOp::StrEnds => Op::Ends(s),
        FnOp::Regex
            if s.starts_with('^')
                && s.len() > 1
                && s[1..].bytes().all(|b| b.is_ascii_alphanumeric()) =>
        {
            Op::Starts(&s[1..])
        }
        FnOp::Regex => Op::Regex(regex::Regex::new(s).ok()?),
        FnOp::StrBefore => Op::Before(s),
        FnOp::StrAfter => Op::After(s),
        _ => return None,
    })
}
// Each literal shard is ordered lexically. A simple anchored ASCII prefix
// selects one interval per shard, plus any equivalent Unicode escapes.
fn prefix_count(db: &Snapshot, rows: &[u64], prefix: &str, simple: bool) -> Option<u64> {
    let mut total = 0;
    for sh in 128..192u64 {
        let lo = rows.partition_point(|x| *x >> 56 < sh);
        let hi = rows.partition_point(|x| *x >> 56 <= sh);
        let part = &rows[lo..hi];
        if part.is_empty() {
            continue;
        }
        let interval = |needle: &str| {
            let a = part.partition_point(|x| db.text((*x >> 32) as u32) < needle);
            let b = part[a..].partition_point(|x| db.text((*x >> 32) as u32).starts_with(needle));
            &part[a..a + b]
        };
        let matches = interval(&format!("\"{prefix}"));
        // Typed literals that are not strings have no STRSTARTS value.
        if simple {
            total += matches.len() as u64;
        } else {
            for (id, m) in runs(matches) {
                if lexical(db.text(id))?.0.starts_with(prefix) {
                    total += m;
                }
            }
        }
        for i in 0..prefix.len() {
            let escaped = format!("\"{}\\", &prefix[..i]);
            for (id, m) in runs(interval(&escaped)) {
                if lexical(db.text(id))?.0.starts_with(prefix) {
                    total += m;
                }
            }
        }
    }
    Some(total)
}

fn scan(db: &Snapshot, rows: &[u64], operation: &Op<'_>, simple: bool) -> Option<u64> {
    if let Op::Starts(prefix) = operation {
        if !prefix.is_empty() && prefix.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return prefix_count(db, rows, prefix, simple);
        }
    }
    rows.par_chunks(65536)
        .map(|part| {
            let mut sum = 0;
            for (id, n) in runs(part) {
                let (s, lang) = lexical(db.text(id))?;
                let score = match operation {
                    Op::Length => s.chars().count(),
                    Op::Contains(k) => usize::from(s.contains(k)),
                    Op::Starts(k) => usize::from(s.starts_with(k)),
                    Op::Ends(k) => usize::from(s.ends_with(k)),
                    Op::Before(k) => s.split_once(k).map_or(0, |(a, _)| a.chars().count()),
                    Op::After(k) => s.split_once(k).map_or(0, |(_, b)| b.chars().count()),
                    Op::Regex(re) => usize::from(re.is_match(&s)),
                    Op::Lang(k) => usize::from(lang.as_deref().unwrap_or("") == *k),
                };
                sum += n * score as u64;
            }
            Some(sum)
        })
        .sum()
}
fn extreme(db: &Snapshot, rows: &[u64], max: bool) -> Option<String> {
    let s = rows
        .par_chunks(65536)
        .map(|part| {
            let mut best: Option<Cow<'_, str>> = None;
            for (id, _) in runs(part) {
                let (s, lang) = lexical(db.text(id))?;
                if lang.is_some() {
                    return None;
                }
                if best
                    .as_ref()
                    .is_none_or(|b| if max { s > *b } else { s < *b })
                {
                    best = Some(s);
                }
            }
            best
        })
        .reduce_with(|a, b| Some(if max { a?.max(b?) } else { a?.min(b?) }))??;
    Some(oxrdf::Literal::new_simple_literal(s.as_ref()).to_string())
}

fn concat_length(db: &Snapshot, inner: &G, a: &A) -> Option<String> {
    let A::FunctionCall {
        name: F::Sum,
        expr: E::FunctionCall(FnOp::StrLen, args),
        distinct: false,
    } = a
    else {
        return None;
    };
    let [E::Variable(cat)] = &args[..] else {
        return None;
    };
    let G::Project {
        inner,
        variables: projected,
    } = inner
    else {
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
    if variable != cat || !projected.contains(cat) {
        return None;
    }
    let G::Group {
        inner,
        variables,
        aggregates,
    } = inner.as_ref()
    else {
        return None;
    };
    let [(
        key,
        A::FunctionCall {
            name: F::GroupConcat { separator },
            expr: E::Variable(value),
            distinct: false,
        },
    )] = &aggregates[..]
    else {
        return None;
    };
    let G::Bgp { patterns } = inner.as_ref() else {
        return None;
    };
    let [t] = &patterns[..] else { return None };
    let (s, o) = vars(t)?;
    if variables != std::slice::from_ref(s) || value != o || key != from {
        return None;
    }
    let p = pred(db, t)?;
    let rows = db.rows(p, true);
    let col = db.columns.get(&p)?;
    let chars = match &col.strings {
        Some(stats) => stats.chars,
        None => scan(db, rows, &Op::Length, false)?,
    };
    let groups = col.distinct[0];
    let separators = rows.len() - groups;
    Some(
        (chars + (separators * separator.as_deref().unwrap_or(" ").chars().count()) as u64)
            .to_string(),
    )
}
pub fn evaluate(db: &Snapshot, inner: &G, a: &A) -> Option<String> {
    if let Some(value) = concat_length(db, inner, a) {
        return Some(value);
    }
    let (base, condition) = if let G::Filter { inner, expr } = inner {
        (inner.as_ref(), Some(expr))
    } else {
        (inner, None)
    };
    let G::Bgp { patterns } = base else {
        return None;
    };
    let [t] = &patterns[..] else { return None };
    let (_, o) = vars(t)?;
    let column = db.columns.get(&pred(db, t)?)?;
    let rows = column.rows(true);
    if rows.is_empty() {
        return None;
    }
    let (f, expr) = match a {
        A::FunctionCall {
            name,
            expr,
            distinct: false,
        } => (name, expr),
        A::CountSolutions { distinct: false } => (&F::Count, condition?),
        _ => return None,
    };
    if *f == F::Count && !matches!(a, A::CountSolutions { .. }) {
        let (s, _) = vars(t)?;
        if !matches!(expr,E::Variable(v) if v==s || v==o) {
            return None;
        }
    }
    if let Some(histogram) = &column.histogram {
        if let Some(s) = values(db, histogram, o, expr, f, condition) {
            return Some(s);
        }
    }
    match (f, condition) {
        (F::Max | F::Min, None) if matches!(expr,E::Variable(v) if v==o) => {
            if let Some(stats) = column.strings.as_ref().filter(|s| s.plain) {
                let id = if *f == F::Max { stats.max } else { stats.min };
                return Some(db.text(id).parse::<Term>().ok()?.to_string());
            }
            extreme(db, rows, *f == F::Max)
        }
        (F::Count, Some(c)) => {
            let oper = op(c, o)?;
            if let (Some(counts), Op::Lang(language)) = (
                column.strings.as_ref().and_then(|s| s.languages.as_ref()),
                &oper,
            ) {
                let hits = if language.is_empty() {
                    rows.len() as u64 - counts.values().sum::<u64>()
                } else {
                    counts.get(*language).copied().unwrap_or_default()
                };
                return Some(hits.to_string());
            }
            if matches!(oper, Op::Before(_) | Op::After(_) | Op::Length) {
                return None;
            }
            Some(scan(db, rows, &oper, column.strings.is_some())?.to_string())
        }
        (F::Sum, None) => {
            let E::FunctionCall(f, args) = expr else {
                return None;
            };
            let [arg] = args.as_slice() else { return None };
            let oper = match f {
                FnOp::StrLen if matches!(arg,E::Variable(v) if v==o) => Op::Length,
                FnOp::StrLen => match op(arg, o)? {
                    v @ (Op::Before(_) | Op::After(_)) => v,
                    _ => return None,
                },
                FnOp::Custom(iri) if iri.as_ref() == xsd::INTEGER => match op(arg, o)? {
                    v @ (Op::Starts(_) | Op::Ends(_) | Op::Contains(_)) => v,
                    _ => return None,
                },
                _ => return None,
            };
            if let (Some(stats), Op::Length) = (&column.strings, &oper) {
                return Some(stats.chars.to_string());
            }
            Some(scan(db, rows, &oper, column.strings.is_some())?.to_string())
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oxrdf::Literal;

    #[test]
    fn folds_integer_frequencies_with_checked_arithmetic() {
        let v = Variable::new("x").unwrap();
        let x = E::Variable(v.clone());
        let a = Literal::from(-2_i64).to_string();
        let b = Literal::from(4_i64).to_string();
        let rows = [(a.as_str(), 2), (b.as_str(), 3)];
        let check = |op, expr: &E, condition, expected: i64| {
            assert_eq!(
                integer_fold(rows.into_iter(), &v, expr, &op, condition),
                Some(Literal::from(expected).to_string())
            );
        };
        check(F::Sum, &x, None, 8);
        check(
            F::Sum,
            &E::Add(Box::new(x.clone()), Box::new(x.clone())),
            None,
            16,
        );
        check(
            F::Sum,
            &E::FunctionCall(FnOp::Abs, vec![x.clone()]),
            None,
            16,
        );
        check(F::Max, &x, None, 4);
        check(F::Min, &x, None, -2);
        let four = E::Literal(Literal::from(4_i64));
        let ge = E::GreaterOrEqual(Box::new(x.clone()), Box::new(four.clone()));
        let gt = E::Greater(Box::new(x.clone()), Box::new(four));
        check(F::Count, &x, Some(&ge), 3);
        check(F::Count, &x, Some(&gt), 0);
        let sum = |term, weight| integer_fold([(term, weight)].into_iter(), &v, &x, &F::Sum, None);
        assert!(sum(b.as_str(), i64::MAX as u64).is_none());
        assert!(sum("\"4\"", 1).is_none());
        assert!(sum("\"04\"^^<http://www.w3.org/2001/XMLSchema#integer>", 2).is_none());
        assert!(integer_fold(rows.into_iter(), &v, &x, &F::Avg, None).is_none());
    }
}
