// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! SPARQL execution business logic shared by REST and MCP.

use crate::error::{Error, Result};
use crate::sparql::{execute_query_filtered, parse_sparql, SparqlRequest, SparqlResponse};
use crate::state::AppState;

/// Parse and execute a SPARQL query against the shared graph.
///
/// This is the core of the REST `execute_sparql` handler, lifted into the
/// service layer so the MCP `aingle_sparql` tool can reuse it.
pub async fn execute(state: &AppState, req: SparqlRequest) -> Result<SparqlResponse> {
    execute_inner(state, req, None).await
}

/// Restrict the input graph before evaluating joins, projections and aggregates.
#[cfg(any(feature = "mcp", test))]
pub(crate) async fn execute_filtered(
    state: &AppState,
    req: SparqlRequest,
    visible: &(dyn Fn(&aingle_graph::Triple) -> bool + Sync),
) -> Result<SparqlResponse> {
    execute_inner(state, req, Some(visible)).await
}

type Visibility<'a> = &'a (dyn Fn(&aingle_graph::Triple) -> bool + Sync);

async fn execute_inner(
    state: &AppState,
    req: SparqlRequest,
    visible: Option<Visibility<'_>>,
) -> Result<SparqlResponse> {
    let start = std::time::Instant::now();

    if req.default_graph.is_some()
        || req
            .named_graphs
            .as_ref()
            .is_some_and(|graphs| !graphs.is_empty())
    {
        return Err(Error::InvalidInput(
            "Only the native default graph is available".into(),
        ));
    }

    // Parse the query.
    let parsed = parse_sparql(&req.query)?;

    // Execute against the graph.
    let graph = state.graph.read().await;
    let result = match visible {
        Some(visible) => execute_query_filtered(&graph, &parsed, visible)?,
        None => crate::sparql::execute_query(&graph, &parsed)?,
    };

    let execution_time_ms = start.elapsed().as_millis() as u64;

    Ok(SparqlResponse {
        result_type: result.result_type,
        variables: result.variables,
        bindings: result.bindings,
        boolean: result.boolean,
        triple_count: result.triple_count,
        execution_time_ms,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use aingle_graph::{NodeId, Predicate, Triple, Value};

    fn request(query: &str) -> SparqlRequest {
        SparqlRequest {
            query: query.into(),
            default_graph: None,
            named_graphs: None,
        }
    }

    #[tokio::test]
    async fn predicate_limit_preserves_aliases_offset_and_visibility() {
        let state = AppState::with_db_path(":memory:", None).unwrap();
        for (person, name, predicate) in [
            ("urn:a", "Alice", "https://ex/name"),
            ("urn:b", "Bob", "name"),
            ("urn:c", "Carol", "name"),
        ] {
            state
                .graph
                .write()
                .await
                .insert(Triple::new(
                    NodeId::named(person),
                    Predicate::named(predicate),
                    Value::literal(name),
                ))
                .unwrap();
        }
        let q = "SELECT ?s WHERE { ?s <https://ex/name> ?o } LIMIT 1 OFFSET 1";
        assert_eq!(
            execute(&state, request(q)).await.unwrap().bindings.unwrap()[0]["s"],
            "<urn:b>"
        );
        let visible = |t: &Triple| t.subject != NodeId::named("urn:a");
        assert_eq!(
            execute_filtered(&state, request(q), &visible)
                .await
                .unwrap()
                .bindings
                .unwrap()[0]["s"],
            "<urn:c>"
        );
        let q = "SELECT ?s WHERE { ?s <https://ex/name> ?o } ORDER BY DESC(?o) LIMIT 1";
        assert_eq!(
            execute(&state, request(q)).await.unwrap().bindings.unwrap()[0]["s"],
            "<urn:c>"
        );
    }

    #[tokio::test]
    async fn live_star_counts_follow_batches_retractions_and_visibility() {
        let state = AppState::with_db_path(":memory:", None).unwrap();
        let query = "SELECT (COUNT(*) AS ?n) WHERE { ?s <urn:p> ?x . ?s <urn:q> ?y }";
        let t = |p: &str, v: &str| {
            Triple::new(
                NodeId::named("urn:a"),
                Predicate::named(p),
                Value::literal(v),
            )
        };
        let first = t("urn:p", "1");
        {
            let g = state.graph.write().await;
            g.insert_batch(vec![
                first.clone(),
                first.clone(),
                t("urn:p", "2"),
                t("urn:q", "3"),
            ])
            .unwrap();
            assert_eq!(
                g.count_star(&[
                    vec![Predicate::named("urn:p")],
                    vec![Predicate::named("urn:q")]
                ])
                .unwrap(),
                Some(2)
            );
        }
        let count = |r: SparqlResponse| r.bindings.unwrap()[0]["n"].clone();
        assert_eq!(count(execute(&state, request(query)).await.unwrap()), "2");
        assert_eq!(
            count(
                execute_filtered(&state, request(query), &|_| false)
                    .await
                    .unwrap()
            ),
            "0"
        );
        {
            let g = state.graph.write().await;
            g.insert(t("urn:q", "4")).unwrap();
            assert!(g.insert(first.clone()).is_err());
        }
        assert_eq!(count(execute(&state, request(query)).await.unwrap()), "4");
        state.graph.write().await.delete(&first.id()).unwrap();
        assert_eq!(count(execute(&state, request(query)).await.unwrap()), "2");
        let equal = "SELECT (COUNT(*) AS ?n) WHERE { ?s <urn:p> ?x . ?s <urn:q> ?x }";
        assert_eq!(count(execute(&state, request(equal)).await.unwrap()), "0");
    }

    #[tokio::test]
    async fn dataset_overrides_do_not_silently_query_the_native_graph() {
        let state = AppState::with_db_path(":memory:", None).unwrap();
        let mut default = request("ASK { ?s ?p ?o }");
        default.default_graph = Some("urn:other".into());
        let mut named = request("ASK { ?s ?p ?o }");
        named.named_graphs = Some(vec!["urn:other".into()]);
        for req in [default, named, request("ASK FROM <urn:other> { ?s ?p ?o }")] {
            assert!(matches!(
                execute(&state, req).await,
                Err(Error::InvalidInput(_))
            ));
        }
    }

    #[tokio::test]
    async fn count_joins_on_the_shared_author_and_projects_only_the_alias() {
        let state = AppState::with_db_path(":memory:", None).unwrap();
        {
            let graph = state.graph.read().await;
            for (paper, author) in [
                ("urn:one", "urn:a"),
                ("urn:two", "urn:a"),
                ("urn:three", "urn:b"),
            ] {
                graph
                    .insert(Triple::new(
                        NodeId::named(paper),
                        Predicate::named("urn:author"),
                        Value::Node(NodeId::named(author)),
                    ))
                    .unwrap();
            }
            graph
                .insert(Triple::new(
                    NodeId::named("urn:a"),
                    Predicate::named("urn:name"),
                    Value::literal("Alice"),
                ))
                .unwrap();
        }
        let resp = execute(
            &state,
            request(
                r#"SELECT (COUNT(DISTINCT ?paper) AS ?papers) WHERE {
                ?paper <urn:author> ?author . ?author <urn:name> "Alice"
            }"#,
            ),
        )
        .await
        .unwrap();
        assert_eq!(resp.bindings.unwrap(), [serde_json::json!({"papers": "2"})]);
        assert_eq!(resp.variables.unwrap(), ["papers"]);
    }

    #[cfg(feature = "dag")]
    #[tokio::test]
    async fn reading_signed_triples_preserves_the_dag_and_source_lines() {
        use aingle_graph::dag::{DagPayload, DagSigningKey, Provenance};

        let mut state = AppState::with_db_path(":memory:", None).unwrap();
        let key = DagSigningKey::generate();
        let verifier = key.verifying_key();
        state.dag_signing_key = Some(std::sync::Arc::new(key));
        state.graph.write().await.enable_dag();
        let source = Provenance {
            source_path: "docs/paper.md".into(),
            line_start: 4,
            line_end: 5,
            content_hash: "abc123".into(),
        };
        for author in ["urn:b", "urn:a"] {
            crate::service::triples::insert_triple_inner(
                &state,
                crate::rest::ValueDto::Node {
                    node: author.into(),
                },
                "docs/paper.md",
                "urn:author",
                Some(source.clone()),
                None,
                None,
            )
            .await
            .unwrap();
        }
        let tips = state.graph.read().await.dag_tips().unwrap();
        assert_eq!(tips.len(), 1);
        let resp = execute(
            &state,
            request(
                "SELECT ?author WHERE { ?paper <urn:author> ?author } ORDER BY ?author LIMIT 1",
            ),
        )
        .await
        .unwrap();
        assert_eq!(
            resp.bindings.unwrap(),
            [serde_json::json!({"author": "<urn:a>"})]
        );

        let graph = state.graph.read().await;
        let dag = graph.dag_store().unwrap();
        assert_eq!(dag.action_count(), 2);
        assert_eq!(dag.tips().unwrap(), tips);
        let tip = dag.get(&tips[0]).unwrap().unwrap();
        assert_eq!(tip.parents.len(), 1);
        let parent = dag.get(&tip.parents[0]).unwrap().unwrap();
        for action in [parent, tip] {
            assert!(verifier.verify(&action).unwrap());
            let DagPayload::TripleInsert { triples } = action.payload else {
                panic!("expected an insert");
            };
            assert_eq!(triples[0].provenance.as_ref(), Some(&source));
        }
    }

    #[tokio::test]
    async fn select_returns_inserted_data() {
        let state = AppState::with_db_path(":memory:", None).unwrap();

        {
            let graph = state.graph.read().await;
            graph
                .insert(Triple::new(
                    NodeId::named("alice"),
                    Predicate::named("knows"),
                    Value::Node(NodeId::named("bob")),
                ))
                .unwrap();
            graph
                .insert(Triple::new(
                    NodeId::named("alice"),
                    Predicate::named("name"),
                    Value::String("Alice".into()),
                ))
                .unwrap();
        }

        let req = SparqlRequest {
            query: "SELECT ?s ?p ?o WHERE { ?s ?p ?o }".to_string(),
            default_graph: None,
            named_graphs: None,
        };
        let resp = execute(&state, req).await.unwrap();

        assert_eq!(resp.result_type, "bindings");
        let bindings = resp.bindings.expect("SELECT should yield bindings");
        // Two triples were inserted; the wildcard SELECT must reflect both.
        assert_eq!(bindings.len(), 2);
    }

    #[tokio::test]
    async fn select_on_empty_graph_succeeds() {
        let state = AppState::with_db_path(":memory:", None).unwrap();
        let req = SparqlRequest {
            query: "SELECT ?s ?p ?o WHERE { ?s ?p ?o }".to_string(),
            default_graph: None,
            named_graphs: None,
        };
        let resp = execute(&state, req).await.unwrap();
        assert_eq!(resp.result_type, "bindings");
        assert!(resp.bindings.unwrap().is_empty());
    }
}
