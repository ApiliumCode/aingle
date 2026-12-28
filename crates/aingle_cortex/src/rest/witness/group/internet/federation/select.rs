// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! SPARQL is evaluated against the selected slices only. No SERVICE,
// unbounded expressions, paths, dataset clauses or implicit network I/O.
use super::*;
use oxrdf::{Dataset, GraphName, NamedNode, Quad, Term};
use spareval::{QueryEvaluator, QueryResults};
use spargebra::algebra::GraphPattern as G;

mod route;

fn plan(query: &spargebra::Query) -> Result<Option<route::Plan<'_>>, StatusCode> {
    let spargebra::Query::Select {
        dataset: None,
        pattern:
            G::Slice {
                inner,
                start: 0,
                length: Some(n @ 1..=100),
            },
        ..
    } = query
    else {
        return Err(BAD);
    };
    match patterns(inner) {
        Some(1..=2) => Ok(None),
        Some(3..=6) => route::Plan::new(inner, *n).map(Some),
        _ => Err(BAD),
    }
}

pub(super) fn explain(text: &str) -> Result<Value, StatusCode> {
    if text.len() > 4096 {
        return Err(BAD);
    }
    let query = crate::sparql::parse_sparql(text).map_err(|_| BAD)?.query;
    let route = plan(&query)?;
    Ok(json!({"predicates":route.map(|p|p.predicates())}))
}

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
    let route = plan(&query)?;
    let mut edges = Vec::new();
    let mut ds = Dataset::new();
    for (i, (graph, triples)) in graphs.into_iter().enumerate() {
        let name = NamedNode::new(graph).map_err(|_| BAD)?;
        for (rank, [s, p, o]) in triples.into_iter().enumerate() {
            let subject = s.parse::<NamedNode>().map_err(|_| BAD)?;
            let predicate = p.parse::<NamedNode>().map_err(|_| BAD)?;
            let mut object = o.parse::<Term>().map_err(|_| BAD)?;
            if let Term::BlankNode(b) = &object {
                object = oxrdf::BlankNode::new(format!("g{i}_{}", b.as_str()))
                    .map_err(|_| BAD)?
                    .into();
            }
            if route.is_some() {
                edges.push(route::Edge {
                    from: subject.into(),
                    predicate,
                    to: object,
                    source: (name.as_str().into(), rank),
                });
                continue;
            }
            let mut q = Quad::new(subject, predicate, object, name.clone());
            ds.insert(&q);
            q.graph_name = GraphName::DefaultGraph;
            ds.insert(&q);
        }
    }
    if let Some(route) = route {
        return route.execute(edges);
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
    fn bounded_route_returns_signed_input_positions() {
        let row = |s: &str, p: &str, o: &str| {
            [
                format!("<urn:{s}>"),
                format!("<urn:{p}>"),
                format!("<urn:{o}>"),
            ]
        };
        let graphs = BTreeMap::from([
            (
                "urn:index".into(),
                vec![row("doc", "by", "a"), row("doc", "by", "other")],
            ),
            (
                "urn:peer".into(),
                vec![row("a", "at", "lab"), row("lab", "in", "city")],
            ),
            ("urn:local".into(), vec![row("city", "country", "es")]),
        ]);
        let q="SELECT ?end WHERE { <urn:doc> <urn:by> ?a . ?a <urn:at> ?b . ?b <urn:in> ?c . ?c <urn:country> ?end } LIMIT 10";
        let result = run(q, graphs.clone()).unwrap();
        assert_eq!(result["rows"], json!([["<urn:es>"]]));
        assert_eq!(
            result["routes"][0],
            json!([
                ["urn:index", 0],
                ["urn:peer", 0],
                ["urn:peer", 1],
                ["urn:local", 0]
            ])
        );
        assert_eq!(
            run(&q.replace("urn:country", "urn:unknown"), graphs).unwrap()["rows"],
            json!([])
        );
    }
    #[test]
    fn joins_are_bounded_and_keep_sparql_bag_semantics() {
        let q = "SELECT ?x WHERE { ?x <urn:a> ?y . ?y <urn:b> ?y . ?y <urn:c> ?last } LIMIT 10";
        let row = |s: &str, p: &str, o: &str| {
            [
                format!("<urn:{s}>"),
                format!("<urn:{p}>"),
                format!("<urn:{o}>"),
            ]
        };
        let g = BTreeMap::from([
            (
                "urn:one".into(),
                vec![
                    row("0", "a", "1"),
                    row("1", "b", "1"),
                    row("1", "b", "2"),
                    row("1", "c", "3"),
                    row("1", "c", "4"),
                ],
            ),
            ("urn:two".into(), vec![row("1", "c", "3")]),
        ]);
        assert_eq!(
            run(q, g.clone()).unwrap()["rows"],
            json!([["<urn:0>"], ["<urn:0>"]])
        );
        assert_eq!(
            run(&q.replace("SELECT", "SELECT DISTINCT"), g).unwrap()["rows"],
            json!([["<urn:0>"]])
        );
        assert!(
            explain("SELECT * WHERE {?a <urn:p> ?b . ?b <urn:q> ?c . ?z <urn:r> ?t} LIMIT 2")
                .is_err()
        );
        assert_eq!(
            explain(q).unwrap()["predicates"],
            json!(["<urn:a>", "<urn:b>", "<urn:c>"])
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
