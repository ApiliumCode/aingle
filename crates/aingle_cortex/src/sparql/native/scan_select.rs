// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Stream a single predicate's projection in the same PSO order as Dataset.
//! No solution materialization, result cache or changes to the signed index.
use super::{counts::vars, Snapshot};
use spargebra::{
    algebra::GraphPattern as G,
    term::{NamedNode, NamedNodePattern, Variable},
    Query,
};
use std::io::{self, Write};

pub(super) struct Scan<'a> {
    predicate: &'a NamedNode,
    columns: &'a [Variable],
    subject: &'a Variable,
    start: usize,
    limit: usize,
}

pub(super) fn projection(query: &Query) -> Option<Scan<'_>> {
    let Query::Select {
        pattern,
        dataset: None,
        ..
    } = query
    else {
        return None;
    };
    let (inner, start, limit) = match pattern {
        G::Slice {
            inner,
            start,
            length,
        } => (inner.as_ref(), *start, length.unwrap_or(usize::MAX)),
        _ => (pattern, 0, usize::MAX),
    };
    let G::Project { inner, variables } = inner else {
        return None;
    };
    let G::Bgp { patterns } = inner.as_ref() else {
        return None;
    };
    let [t] = patterns.as_slice() else {
        return None;
    };
    let NamedNodePattern::NamedNode(predicate) = &t.predicate else {
        return None;
    };
    let (subject, object) = vars(t)?;
    if variables.is_empty() || variables.iter().any(|v| v != subject && v != object) {
        return None;
    }
    Some(Scan {
        predicate,
        columns: variables,
        subject,
        start,
        limit,
    })
}

fn term(out: &mut impl Write, value: &str) -> io::Result<()> {
    // Snapshot::open has already parsed each dictionary entry. Escaped IRIs,
    // blank nodes and literals still go through the evaluator's RDF formatter.
    if value.starts_with('<') && value.ends_with('>') && !value.contains('\\') {
        out.write_all(value.as_bytes())
    } else {
        write!(
            out,
            "{}",
            value.parse::<oxrdf::Term>().map_err(io::Error::other)?
        )
    }
}

impl Scan<'_> {
    pub(super) fn write(&self, db: &Snapshot, out: impl Write) -> io::Result<()> {
        let rows = db
            .id(&self.predicate.to_string())
            .map_or(&[][..], |p| db.rows(p, false));
        self.stream(rows, |id| db.text(id), out)
    }

    fn stream<'a>(
        &self,
        rows: &[u64],
        text: impl Fn(u32) -> &'a str,
        mut out: impl Write,
    ) -> io::Result<()> {
        let mut shifts = Vec::with_capacity(self.columns.len());
        for (i, v) in self.columns.iter().enumerate() {
            if i != 0 {
                out.write_all(b"\t")?;
            }
            write!(out, "{v}")?;
            shifts.push(if v == self.subject { 32 } else { 0 });
        }
        out.write_all(b"\n")?;
        for &pair in rows
            .get(self.start..)
            .unwrap_or_default()
            .iter()
            .take(self.limit)
        {
            for (i, shift) in shifts.iter().enumerate() {
                if i != 0 {
                    out.write_all(b"\t")?;
                }
                term(&mut out, text((pair >> shift) as u32))?;
            }
            out.write_all(b"\n")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sparql::parse_sparql;

    #[test]
    fn refuses_algebra_that_changes_rows_or_bindings() {
        for q in [
            "SELECT DISTINCT ?s WHERE { ?s <urn:p> ?o }",
            "SELECT ?s WHERE { ?s <urn:p> ?o } ORDER BY ?s",
            "SELECT ?s FROM <urn:g> WHERE { ?s <urn:p> ?o }",
            "SELECT ?s WHERE { ?s <urn:p> ?s }",
            "SELECT ?s WHERE { ?s ?p ?o }",
            "SELECT ?x WHERE { ?s <urn:p> ?o }",
            "SELECT ?s WHERE { ?s <urn:p> ?o FILTER(isIRI(?o)) }",
            "SELECT ?s WHERE { ?s <urn:p> ?o . ?o <urn:q> ?x }",
        ] {
            assert!(projection(&parse_sparql(q).unwrap().query).is_none(), "{q}");
        }
    }

    #[test]
    fn projects_canonical_terms_with_multiplicity_and_bounds() {
        let terms = ["<urn:ñ>", r"<urn:\u0041>", r#""a\tb"@EN"#, "_:node"];
        let rows = [1u64, 2, (3 << 32) | 2];
        let run = |cols: &str, slice: &str| {
            let q =
                parse_sparql(&format!("SELECT {cols} WHERE {{ ?s <urn:p> ?o }} {slice}")).unwrap();
            let scan = projection(&q.query).unwrap();
            let mut out = Vec::new();
            scan.stream(&rows, |i| terms[i as usize], &mut out).unwrap();
            String::from_utf8(out).unwrap()
        };
        assert_eq!(run("?o ?s", "LIMIT 1"), "?o\t?s\n<urn:A>\t<urn:ñ>\n");
        assert_eq!(run("?o", "OFFSET 1"), "?o\n\"a\\tb\"@en\n\"a\\tb\"@en\n");
        assert_eq!(run("?s", "LIMIT 1 OFFSET 2"), "?s\n_:node\n");
        assert_eq!(run("?s", "OFFSET 100"), "?s\n");
        assert_eq!(run("?s", "LIMIT 0"), "?s\n");
        let q = parse_sparql("SELECT ?s WHERE { ?s <urn:p> ?o }").unwrap();
        let scan = projection(&q.query).unwrap();
        assert!(scan.stream(&rows, |_| terms[0], &mut [0u8; 3][..]).is_err());
    }
}
