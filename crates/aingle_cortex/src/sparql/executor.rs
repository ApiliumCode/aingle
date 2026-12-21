// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Evaluate the parsed SPARQL algebra against AIngle's default graph.

use super::{dataset::GraphDataset, ParsedQuery, SparqlResult};
use crate::error::{Error, Result};
use aingle_graph::{GraphDB, Triple};
use oxrdf::{vocab::xsd, Term};
use serde_json::{json, Value};
use spareval::{QueryEvaluationError, QueryEvaluator, QueryResults};
use std::collections::HashSet;

/// Execute a parsed SPARQL query against the graph.
pub fn execute_query(graph: &GraphDB, query: &ParsedQuery) -> Result<SparqlResult> {
    if let Some((name, n)) = live_count(graph, &query.query) {
        return Ok(SparqlResult {
            result_type: "bindings".into(),
            variables: Some(vec![name.clone()]),
            bindings: Some(vec![json!({(name):n.to_string()})]),
            boolean: None,
            triple_count: None,
        });
    }
    evaluate_graph(graph, query, &|_| true, predicate_limit(&query.query))
}

// Only an unordered, single-pattern projection can stop reading at the
// slice boundary. ORDER BY, DISTINCT, joins and filters need all candidates.
fn predicate_limit(query: &spargebra::Query) -> Option<usize> {
    use spargebra::algebra::GraphPattern as G;
    use spargebra::term::{NamedNodePattern as P, TermPattern as T};
    let spargebra::Query::Select {
        dataset: None,
        pattern:
            G::Slice {
                inner,
                start,
                length: Some(len),
            },
        ..
    } = query
    else {
        return None;
    };
    let G::Project { inner, .. } = inner.as_ref() else {
        return None;
    };
    let G::Bgp { patterns } = inner.as_ref() else {
        return None;
    };
    let [t] = patterns.as_slice() else {
        return None;
    };
    match (&t.subject, &t.predicate, &t.object) {
        (T::Variable(s), P::NamedNode(_), T::Variable(o)) if s != o => start.checked_add(*len),
        _ => None,
    }
}

// Only unrestricted reads can use the global histogram. A filtered graph
// must evaluate its input triples before any aggregate, even COUNT(*).
fn live_count(graph: &GraphDB, q: &spargebra::Query) -> Option<(String, u64)> {
    use spargebra::algebra::{
        AggregateExpression as A, AggregateFunction as F, Expression as E, GraphPattern as G,
    };
    use spargebra::term::{NamedNodePattern as P, TermPattern as T};
    let spargebra::Query::Select {
        dataset: None,
        pattern: G::Project { inner, variables },
        ..
    } = q
    else {
        return None;
    };
    let [output] = variables.as_slice() else {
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
        variables,
        aggregates,
    } = inner.as_ref()
    else {
        return None;
    };
    let [(alias, aggregate)] = aggregates.as_slice() else {
        return None;
    };
    if alias != from || variable != output || !variables.is_empty() {
        return None;
    }
    let G::Bgp { patterns } = inner.as_ref() else {
        return None;
    };
    let T::Variable(subject) = &patterns.first()?.subject else {
        return None;
    };
    let mut vars = HashSet::from([subject]);
    let mut predicates = Vec::new();
    for t in patterns {
        let (T::Variable(s), T::Variable(o)) = (&t.subject, &t.object) else {
            return None;
        };
        if s != subject || !vars.insert(o) {
            return None;
        }
        match &t.predicate {
            P::NamedNode(iri) => {
                let mut options = vec![aingle_graph::Predicate::named(iri.as_str())];
                if let Some((_, local)) = iri.as_str().rsplit_once('/') {
                    if !local.is_empty() && !local.contains(':') {
                        options.push(aingle_graph::Predicate::named(local));
                    }
                }
                predicates.push(options);
            }
            P::Variable(p) if patterns.len() == 1 && vars.insert(p) => (),
            _ => return None,
        }
    }
    match aggregate {
        A::CountSolutions { distinct: false } => (),
        A::FunctionCall {
            name: F::Count,
            expr: E::Variable(v),
            distinct: false,
        } if vars.contains(v) => (),
        _ => return None,
    }
    let count = if predicates.is_empty() {
        graph.count() as u64
    } else {
        graph.count_star(&predicates).ok()??
    };
    Some((output.as_str().to_owned(), count))
}

pub(crate) fn execute_query_filtered(
    graph: &GraphDB,
    query: &ParsedQuery,
    visible: &(dyn Fn(&Triple) -> bool + Sync),
) -> Result<SparqlResult> {
    evaluate_graph(graph, query, visible, None)
}

fn evaluate_graph(
    graph: &GraphDB,
    query: &ParsedQuery,
    visible: &(dyn Fn(&Triple) -> bool + Sync),
    predicate_limit: Option<usize>,
) -> Result<SparqlResult> {
    if query.query.dataset().is_some() {
        return Err(Error::InvalidInput(
            "Only the native default graph is available".into(),
        ));
    }
    let results = QueryEvaluator::new()
        .prepare(&query.query)
        .execute(GraphDataset {
            graph,
            visible,
            predicate_limit,
        })
        .map_err(query_error)?;

    match results {
        QueryResults::Solutions(solutions) => {
            let variables = solutions
                .variables()
                .iter()
                .map(|v| v.as_str().to_owned())
                .collect();
            let mut rows = Vec::new();
            for solution in solutions {
                let solution = solution.map_err(query_error)?;
                let row = solution
                    .iter()
                    .map(|(variable, term)| {
                        (variable.as_str().to_owned(), Value::String(binding(term)))
                    })
                    .collect();
                rows.push(Value::Object(row));
            }
            Ok(SparqlResult {
                result_type: "bindings".into(),
                variables: Some(variables),
                bindings: Some(rows),
                boolean: None,
                triple_count: None,
            })
        }
        QueryResults::Boolean(value) => Ok(SparqlResult {
            result_type: "boolean".into(),
            variables: None,
            bindings: None,
            boolean: Some(value),
            triple_count: None,
        }),
        QueryResults::Graph(triples) => {
            // Different solutions can instantiate the same template triple.
            let mut seen = HashSet::new();
            let mut rows = Vec::new();
            for triple in triples {
                let triple = triple.map_err(query_error)?;
                if seen.insert(triple.clone()) {
                    rows.push(json!({
                        "subject": triple.subject.to_string(),
                        "predicate": triple.predicate.to_string(),
                        "object": binding(&triple.object),
                    }));
                }
            }
            Ok(SparqlResult {
                result_type: "graph".into(),
                variables: None,
                triple_count: Some(rows.len()),
                bindings: Some(rows),
                boolean: None,
            })
        }
    }
}

fn query_error(error: QueryEvaluationError) -> Error {
    match error {
        QueryEvaluationError::Dataset(error) => match error.downcast::<aingle_graph::Error>() {
            Ok(error) => Error::GraphError(*error),
            Err(error) => Error::Internal(error.to_string()),
        },
        other => Error::QueryError(other.to_string()),
    }
}

// Keep the flat Córtex JSON contract. Numeric and boolean bindings are lexical
// strings, while IRIs, quoted strings and language tags retain RDF syntax.
fn binding(term: &Term) -> String {
    if let Term::Literal(literal) = term {
        match literal.datatype() {
            xsd::INTEGER | xsd::DOUBLE | xsd::DECIMAL | xsd::BOOLEAN => {
                return literal.value().into()
            }
            xsd::DATE_TIME => {
                return format!(
                    "{}^^xsd:dateTime",
                    oxrdf::Literal::new_simple_literal(literal.value())
                )
            }
            _ => {}
        }
    }
    term.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sparql::parse_sparql;
    use aingle_graph::{NodeId, Predicate, Value as GraphValue};

    fn add(graph: &GraphDB, s: &str, p: &str, o: GraphValue) {
        graph
            .insert(Triple::new(NodeId::named(s), Predicate::named(p), o))
            .unwrap();
    }

    fn query(graph: &GraphDB, text: &str) -> SparqlResult {
        execute_query(graph, &parse_sparql(text).unwrap()).unwrap()
    }

    #[test]
    fn short_predicates_still_match_and_filters_use_rdf_terms() {
        let graph = GraphDB::memory().unwrap();
        add(&graph, "alice", "name", GraphValue::literal("Alice"));
        add(&graph, "bob", "name", GraphValue::literal("Bob"));
        add(
            &graph,
            "other",
            "http://other.org/name",
            GraphValue::literal("Alice"),
        );
        let result = query(
            &graph,
            r#"SELECT ?s WHERE {
            ?s <http://example.org/name> ?o .
            FILTER(?o = "Alice" && ?o != "Bob" && REGEX(?o, "^al", "i"))
        }"#,
        );
        assert_eq!(result.variables.unwrap(), ["s"]);
        assert_eq!(result.bindings.unwrap(), [json!({"s":"<alice>"})]);
    }

    #[test]
    fn optional_and_numeric_comparison_preserve_unbound_columns() {
        let graph = GraphDB::memory().unwrap();
        add(&graph, "urn:a", "urn:age", GraphValue::Integer(100));
        add(&graph, "urn:b", "urn:age", GraphValue::Integer(9));
        add(&graph, "urn:b", "urn:name", GraphValue::literal("Bob"));
        let result = query(
            &graph,
            "SELECT ?age ?name WHERE {
            ?s <urn:age> ?age . OPTIONAL { ?s <urn:name> ?name }
            FILTER(?age > 10 && !BOUND(?name))
        }",
        );
        assert_eq!(result.variables.unwrap(), ["age", "name"]);
        assert_eq!(result.bindings.unwrap(), [json!({"age":"100"})]);
    }

    #[test]
    fn grouped_aggregates_rank_groups_and_keep_distinct_values() {
        let graph = GraphDB::memory().unwrap();
        for (paper, author, citations) in [
            ("urn:p1", "urn:a", 5),
            ("urn:p2", "urn:a", 5),
            ("urn:p3", "urn:b", 12),
        ] {
            add(
                &graph,
                paper,
                "urn:author",
                GraphValue::Node(NodeId::named(author)),
            );
            add(
                &graph,
                paper,
                "urn:citations",
                GraphValue::Integer(citations),
            );
        }
        let result = query(
            &graph,
            "SELECT ?author (COUNT(DISTINCT ?paper) AS ?papers) (SUM(?n) AS ?total)
             WHERE { ?paper <urn:author> ?author ; <urn:citations> ?n }
             GROUP BY ?author ORDER BY DESC(?total) OFFSET 1 LIMIT 1",
        );
        assert_eq!(
            result.bindings.unwrap(),
            [json!({"author":"<urn:a>","papers":"2","total":"10"})]
        );
    }

    #[test]
    fn unsupported_service_returns_an_error_instead_of_local_triples() {
        let graph = GraphDB::memory().unwrap();
        add(&graph, "urn:a", "urn:age", GraphValue::Integer(100));
        let query = parse_sparql("SELECT * WHERE { SERVICE <urn:remote> { ?s ?p ?o } }").unwrap();
        assert!(matches!(
            execute_query(&graph, &query),
            Err(Error::QueryError(_))
        ));
    }

    #[test]
    fn year_reads_the_g_year_datatype_used_by_bibliographies() {
        let graph = GraphDB::memory().unwrap();
        add(
            &graph,
            "urn:paper",
            "urn:published",
            GraphValue::typed("2026", xsd::G_YEAR.as_str()),
        );
        let result = query(
            &graph,
            "SELECT (YEAR(?date) AS ?year) WHERE { ?s <urn:published> ?date }",
        );
        assert_eq!(result.bindings.unwrap(), [json!({"year":"2026"})]);
    }

    #[test]
    fn empty_projection_and_zero_count_are_distinct() {
        let graph = GraphDB::memory().unwrap();
        let result = query(&graph, "SELECT ?work WHERE { ?work ?p ?o }");
        assert_eq!(result.variables.unwrap(), ["work"]);
        assert!(result.bindings.unwrap().is_empty());
        let count = query(&graph, "SELECT (COUNT(*) AS ?n) WHERE { ?work ?p ?o }");
        assert_eq!(count.bindings.unwrap(), [json!({"n":"0"})]);
    }

    #[test]
    fn ask_matches_language_and_repeated_variables() {
        let graph = GraphDB::memory().unwrap();
        add(
            &graph,
            "urn:a",
            "urn:title",
            GraphValue::LangString {
                value: "Hola".into(),
                lang: "ES".into(),
            },
        );
        for (text, expected) in [
            (r#"ASK { <urn:a> <urn:title> "Hola"@es }"#, true),
            (r#"ASK { <urn:a> <urn:title> "Hola" }"#, false),
            ("ASK { ?s ?p ?s }", false),
            ("ASK { GRAPH ?g { ?s ?p ?o } }", false),
        ] {
            assert_eq!(query(&graph, text).boolean, Some(expected), "{text}");
        }
    }

    #[test]
    fn construct_instantiates_the_template_once_and_describe_is_scoped() {
        let graph = GraphDB::memory().unwrap();
        add(&graph, "urn:a", "urn:age", GraphValue::Integer(100));
        add(&graph, "urn:b", "urn:age", GraphValue::Integer(9));
        let result = query(
            &graph,
            "CONSTRUCT { <urn:all> <urn:found> true } WHERE { ?s <urn:age> ?o }",
        );
        assert_eq!(result.triple_count, Some(1));
        assert_eq!(
            result.bindings.unwrap(),
            [json!({
                "subject": "<urn:all>", "predicate": "<urn:found>", "object": "true"
            })]
        );
        let result = query(&graph, "DESCRIBE <urn:a>");
        assert_eq!(
            result.bindings.unwrap(),
            [json!({
                "subject": "<urn:a>", "predicate": "<urn:age>", "object": "100"
            })]
        );
    }

    #[test]
    fn hash_nodes_and_blank_nodes_join_without_truncating_their_identity() {
        let graph = GraphDB::memory().unwrap();
        let mut hash = [0; 32];
        hash[31] = 1;
        graph
            .insert(Triple::new(
                NodeId::Hash(hash),
                Predicate::named("urn:link"),
                GraphValue::Node(NodeId::Blank(42)),
            ))
            .unwrap();
        graph
            .insert(Triple::new(
                NodeId::Blank(42),
                Predicate::named("urn:back"),
                GraphValue::Node(NodeId::Hash(hash)),
            ))
            .unwrap();
        let iri = format!("<urn:hash:{:064x}>", 1);
        let result = query(
            &graph,
            &format!("SELECT ?s ?b WHERE {{ ?s <urn:link> ?b . ?b <urn:back> {iri} }}"),
        );
        assert_eq!(result.bindings.unwrap(), [json!({"s":iri,"b":"_:b42"})]);
    }
}
