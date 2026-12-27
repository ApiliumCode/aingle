// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! SPARQL is evaluated against the selected slices only. No SERVICE,
// unbounded expressions, paths, dataset clauses or implicit network I/O.
use super::*;
use oxrdf::{Dataset, GraphName, NamedNode, Quad, Term};
use spareval::{QueryEvaluator, QueryResults};
use spargebra::algebra::GraphPattern as G;

fn patterns(g: &G) -> Option<usize> {
    match g {
        G::Bgp { patterns } if !patterns.is_empty() => Some(patterns.len()),
        G::Join { left, right } => Some(patterns(left)? + patterns(right)?),
        G::Graph { inner, .. } | G::Project { inner, .. } | G::Distinct { inner } => {
            patterns(inner)
        }
        _ => None,
    }
}
pub(super) fn run(
    text: &str,
    graphs: BTreeMap<String, Vec<[String; 3]>>,
) -> Result<Value, StatusCode> {
    if text.len() > 4096 || graphs.len() > 6 || graphs.values().map(Vec::len).sum::<usize>() > 512 {
        return Err(BAD);
    }
    let query = crate::sparql::parse_sparql(text).map_err(|_| BAD)?.query;
    let spargebra::Query::Select {
        dataset: None,
        pattern:
            G::Slice {
                inner,
                start: 0,
                length: Some(1..=100),
            },
        ..
    } = &query
    else {
        return Err(BAD);
    };
    if !matches!(patterns(inner), Some(1..=2)) {
        return Err(BAD);
    }
    let mut ds = Dataset::new();
    for (i, (graph, triples)) in graphs.into_iter().enumerate() {
        let name = NamedNode::new(graph).map_err(|_| BAD)?;
        for [s, p, o] in triples {
            let subject = s.parse::<NamedNode>().map_err(|_| BAD)?;
            let predicate = p.parse::<NamedNode>().map_err(|_| BAD)?;
            let mut object = o.parse::<Term>().map_err(|_| BAD)?;
            if let Term::BlankNode(b) = &object {
                object = oxrdf::BlankNode::new(format!("g{i}_{}", b.as_str()))
                    .map_err(|_| BAD)?
                    .into();
            }
            let mut q = Quad::new(subject, predicate, object, name.clone());
            ds.insert(&q);
            q.graph_name = GraphName::DefaultGraph;
            ds.insert(&q);
        }
    }
    let QueryResults::Solutions(answers) = QueryEvaluator::new()
        .prepare(&query)
        .execute(&ds)
        .map_err(|_| BAD)?
    else {
        return Err(BAD);
    };
    let columns: Vec<_> = answers
        .variables()
        .iter()
        .map(|v| v.as_str().to_string())
        .collect();
    let mut rows = Vec::new();
    for row in answers {
        let row = row.map_err(|_| BAD)?;
        rows.push(
            row.values()
                .iter()
                .map(|t| t.as_ref().map(ToString::to_string))
                .collect::<Vec<_>>(),
        );
    }
    Ok(json!({"columns":columns,"rows":rows}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn union_and_named_sources() {
        let row = [
            "<urn:paper>".into(),
            "<urn:title>".into(),
            "\"Title\"".into(),
        ];
        let graphs = BTreeMap::from([
            ("urn:a".to_string(), vec![row.clone()]),
            ("urn:b".to_string(), vec![row]),
        ]);
        assert_eq!(
            run("SELECT ?o WHERE { ?s ?p ?o } LIMIT 5", graphs.clone()).unwrap()["rows"],
            json!([["\"Title\""]])
        );
        assert_eq!(
            run("SELECT ?g WHERE { GRAPH ?g { ?s ?p ?o } } LIMIT 5", graphs).unwrap()["rows"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }
    #[test]
    fn disallowed_algebra_is_rejected() {
        for q in [
            "SELECT * WHERE { ?s ?p ?o }",
            "SELECT * WHERE { ?s ?p ?o } LIMIT 101",
            "SELECT * WHERE { ?s ?p ?o . ?x ?y ?z . ?a ?b ?c } LIMIT 1",
            "SELECT * FROM <urn:a> WHERE { ?s ?p ?o } LIMIT 1",
            "SELECT * WHERE { SERVICE <urn:a> { ?s ?p ?o } } LIMIT 1",
            "SELECT * WHERE { FILTER EXISTS { SERVICE <urn:a> { ?s ?p ?o } } } LIMIT 1",
            "DELETE WHERE { ?s ?p ?o }",
        ] {
            assert!(run(q, BTreeMap::new()).is_err(), "{q}");
        }
    }
}
