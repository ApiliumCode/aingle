// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Follow two forward PSO ranges from a fixed resource without building a
//! hash join over all second-hop edges. Leave other algebra to the evaluator.
use super::{counts::vars, explore::postings, Snapshot};
use spargebra::{
    algebra::GraphPattern as G,
    term::{NamedNode, NamedNodePattern, TermPattern, Variable},
    Query,
};
use std::io::{self, Write};

pub(super) struct Path<'a> {
    root: &'a NamedNode,
    first: &'a NamedNode,
    second: &'a NamedNode,
    middle: &'a Variable,
    outputs: &'a [Variable],
    limit: usize,
}

pub(super) fn two_hop(query: &Query) -> Option<Path<'_>> {
    let Query::Select {
        pattern:
            G::Slice {
                inner,
                start: 0,
                length: Some(limit),
            },
        dataset: None,
        ..
    } = query
    else {
        return None;
    };
    if !(1..=100).contains(limit) {
        return None;
    }
    let G::Project { inner, variables } = inner.as_ref() else {
        return None;
    };
    let G::Bgp { patterns } = inner.as_ref() else {
        return None;
    };
    let [a, b] = patterns.as_slice() else {
        return None;
    };
    let (a, b) = if matches!(a.subject, TermPattern::NamedNode(_)) {
        (a, b)
    } else {
        (b, a)
    };
    let (
        TermPattern::NamedNode(root),
        NamedNodePattern::NamedNode(first),
        TermPattern::Variable(middle),
        NamedNodePattern::NamedNode(second),
    ) = (&a.subject, &a.predicate, &a.object, &b.predicate)
    else {
        return None;
    };
    let (join, end) = vars(b)?;
    if join != middle || variables.is_empty() || !variables.iter().all(|v| v == middle || v == end)
    {
        return None;
    }
    Some(Path {
        root,
        first,
        second,
        middle,
        outputs: variables,
        limit: *limit,
    })
}

impl Path<'_> {
    pub(super) fn write(&self, db: &Snapshot, mut out: impl Write) -> io::Result<()> {
        writeln!(
            out,
            "{}",
            self.outputs
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join("\t")
        )?;
        let [Some(root), Some(first), Some(second)] =
            [self.root, self.first, self.second].map(|n| db.id(&n.to_string()))
        else {
            return Ok(());
        };
        let mut left = self.limit;
        for &pair in postings(db.rows(first, false), root) {
            let middle = pair as u32;
            for &edge in postings(db.rows(second, false), middle) {
                for (i, var) in self.outputs.iter().enumerate() {
                    if i > 0 {
                        out.write_all(b"\t")?;
                    }
                    let id = if var == self.middle {
                        middle
                    } else {
                        edge as u32
                    };
                    let term = db
                        .text(id)
                        .parse::<oxrdf::Term>()
                        .map_err(io::Error::other)?;
                    write!(out, "{term}")?;
                }
                out.write_all(b"\n")?;
                left -= 1;
                if left == 0 {
                    return Ok(());
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sparql::parse_sparql;

    #[test]
    fn push_down_only_bounded_connected_projections() {
        let eligible = |s: &str| two_hop(&parse_sparql(s).unwrap().query).is_some();
        let q = "SELECT ?z ?y WHERE { <urn:x> <urn:p> ?y . ?y <urn:q> ?z } LIMIT 12";
        assert!(eligible(q));
        assert!(eligible(&q.replace("?z ?y WHERE", "?z WHERE")));
        assert!(!eligible(&q.replace("LIMIT 12", "LIMIT 101")));
        assert!(!eligible(&q.replace("LIMIT 12", "OFFSET 1 LIMIT 2")));
        assert!(!eligible(&q.replace("SELECT", "SELECT DISTINCT")));
        assert!(!eligible(&q.replace("?y <urn:q>", "?other <urn:q>")));
        assert!(!eligible(&q.replace("<urn:q>", "?predicate")));
        assert!(!eligible(&q.replace("?z ?y WHERE", "?unbound WHERE")));
        assert!(!eligible(&q.replace("} LIMIT", "FILTER(?y != ?z) } LIMIT")));
    }
}
