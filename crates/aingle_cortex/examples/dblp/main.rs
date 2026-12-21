// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Offline DBLP benchmark. The index is a disposable read-only projection.
use aingle_cortex::sparql::native as snapshot;
#[cfg(test)]
use snapshot::aggregate;
mod baseline;
mod build;

use std::path::Path;
fn main() {
    let a: Vec<_> = std::env::args().collect();
    if a.len() < 3 || (matches!(a[1].as_str(), "build" | "baseline") && a.len() < 4) {
        eprintln!("Usage: dblp build DIR ARCHIVE [LINES] | baseline ARCHIVE LINES | stats DIR | explain QUERY_DIR");
        std::process::exit(2);
    }
    let dir = Path::new(&a[2]);
    match a[1].as_str() {
        "explain" => {
            let mut files: Vec<_> = std::fs::read_dir(dir)
                .unwrap()
                .map(|r| r.unwrap().path())
                .collect();
            files.sort();
            for (i, f) in files.iter().enumerate() {
                println!(
                    "{i} {}",
                    aingle_cortex::sparql::parse_sparql(&std::fs::read_to_string(f).unwrap())
                        .unwrap()
                        .query
                        .to_sse()
                );
            }
        }
        "stats" => {
            let db = snapshot::Snapshot::open(dir).unwrap();
            eprintln!("digest {}", db.digest);
            eprintln!("{} triples", db.count);
            for &p in db.columns.keys() {
                assert_eq!(db.id(db.text(p)), Some(p));
                let rows = db.rows(p, true);
                println!(
                    "{}\t{}\t{}\t{}",
                    db.text(p),
                    rows.len(),
                    db.text((rows[0] >> 32) as u32),
                    db.text((rows[rows.len() - 1] >> 32) as u32)
                );
            }
        }
        "baseline" => baseline::run(dir, a[3].parse().unwrap()),
        "build" => build::run(
            dir,
            Path::new(&a[3]),
            a.get(4).map(|s| s.parse().unwrap()).unwrap_or(usize::MAX),
        ),
        _ => panic!("unknown command"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aingle_cortex::sparql::parse_sparql;
    use flate2::{write::GzEncoder, Compression};
    use spareval::{QueryEvaluator, QueryResults};
    use std::{fs::File, io::Write};

    #[cfg(feature = "dag")]
    #[tokio::test]
    async fn index_route_requires_its_own_token_and_never_falls_back_to_live_data() {
        use aingle_cortex::{cluster_init::ensure_dag_ready, state::AppState};
        let tmp = tempfile::tempdir().unwrap();
        let input = tmp.path().join("input.nt.gz");
        let index = tmp.path().join("snapshot");
        let mut gz = GzEncoder::new(File::create(&input).unwrap(), Compression::fast());
        gz.write_all(b"<urn:a> <urn:p> <urn:b> .\n").unwrap();
        gz.finish().unwrap();
        build::run(&index, &input, usize::MAX);
        let db = snapshot::Snapshot::open(&index).unwrap();
        let digest = db.digest;
        let token = "private-index-test-token-32-characters";
        let mut state = AppState::with_db_path(":memory:", None).unwrap();
        ensure_dag_ready(&mut state, Some(":memory:")).await;
        snapshot::mount(&mut state, db, digest, token)
            .await
            .unwrap();
        let tips = state
            .graph
            .read()
            .await
            .dag_store()
            .unwrap()
            .tips()
            .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let app = aingle_cortex::sparql::router().with_state(state.clone());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let q = "SELECT (COUNT(*) AS ?n) WHERE { ?s ?p ?o }";
        let post = |id: &str| {
            client
                .post(format!("{origin}/api/v1/indexes/{id}/sparql"))
                .header("Content-Type", "application/sparql-query")
        };
        let id = digest.to_string();
        let proof_url = format!("{origin}/api/v1/indexes/{id}/provenance");
        assert_eq!(client.get(&proof_url).send().await.unwrap().status(), 401);
        assert_eq!(
            client
                .get(&proof_url)
                .header("x-aingle-index-token", "wrong")
                .send()
                .await
                .unwrap()
                .status(),
            401
        );
        let trusted = state
            .dag_signing_key
            .as_ref()
            .unwrap()
            .verifying_key()
            .to_hex();
        let proof: snapshot::IndexProof = client
            .get(&proof_url)
            .header("x-aingle-index-token", token)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        proof.verify(digest, &trusted).unwrap();
        assert_eq!(proof.action_hash, tips[0].to_hex());
        assert!(proof.verify(blake3::hash(b"other"), &trusted).is_err());
        assert!(proof.verify(digest, &"00".repeat(32)).is_err());
        let mut bad = proof.clone();
        bad.triples += 1;
        assert!(bad.verify(digest, &trusted).is_err());
        let mut bad = proof.clone();
        bad.action.signature.as_mut().unwrap()[0] ^= 1;
        assert!(bad.verify(digest, &trusted).is_err());
        let mut bad = proof.clone();
        bad.action.parents.push(proof.action.compute_hash());
        bad.action_hash = bad.action.compute_hash().to_hex();
        assert!(bad.verify(digest, &trusted).is_err());
        let session = snapshot::IndexClient::connect(&origin, digest, token, &trusted)
            .await
            .unwrap();
        for _ in 0..2 {
            assert_eq!(
                session.select(q).await.unwrap().text().await.unwrap(),
                "?n\n1\n"
            );
        }
        assert_eq!(post(&id).body(q).send().await.unwrap().status(), 401);
        assert_eq!(
            post(&id)
                .header("x-aingle-index-token", "wrong")
                .body(q)
                .send()
                .await
                .unwrap()
                .status(),
            401
        );
        assert_eq!(
            post("unknown")
                .header("x-aingle-index-token", token)
                .body(q)
                .send()
                .await
                .unwrap()
                .status(),
            404
        );
        assert_eq!(
            post(&id)
                .header("x-aingle-index-token", token)
                .body("SELECT * FROM <urn:x> { ?s ?p ?o }")
                .send()
                .await
                .unwrap()
                .status(),
            400
        );
        let result = post(&id)
            .header("x-aingle-index-token", token)
            .body(q)
            .send()
            .await
            .unwrap();
        assert_eq!(result.headers()["x-aingle-dag-action"], proof.action_hash);
        assert_eq!(result.headers()["x-aingle-index-digest"], id);
        assert!(result.headers()["link"]
            .to_str()
            .unwrap()
            .contains("/provenance>"));
        assert_eq!(result.text().await.unwrap(), "?n\n1\n");
        let live: serde_json::Value = client
            .post(format!("{origin}/api/v1/sparql"))
            .json(&serde_json::json!({"query":q}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(live["bindings"][0]["n"], "0");
        assert_eq!(
            state
                .graph
                .read()
                .await
                .dag_store()
                .unwrap()
                .tips()
                .unwrap(),
            tips
        );
        task.abort();
    }

    #[cfg(feature = "dag")]
    #[tokio::test]
    async fn mounting_pins_one_signed_action_across_restarts() {
        use aingle_cortex::{cluster_init::ensure_dag_ready, state::AppState};
        let tmp = tempfile::tempdir().unwrap();
        let input = tmp.path().join("input.nt.gz");
        let index = tmp.path().join("snapshot");
        let graph = tmp.path().join("node/graph.sled");
        let path = graph.to_str().unwrap();
        let token = "a-test-token-with-at-least-32-bytes";
        let mut gz = GzEncoder::new(File::create(&input).unwrap(), Compression::fast());
        gz.write_all(b"<urn:a> <urn:p> <urn:b> .\n").unwrap();
        gz.finish().unwrap();
        build::run(&index, &input, usize::MAX);
        let open = || snapshot::Snapshot::open(&index).unwrap();
        let digest = open().digest;
        let mut previous = None;
        for _ in 0..2 {
            let mut state = AppState::with_db_path(path, None).unwrap();
            ensure_dag_ready(&mut state, Some(path)).await;
            let before = state
                .graph
                .read()
                .await
                .dag_store()
                .unwrap()
                .tips()
                .unwrap();
            assert!(
                snapshot::mount(&mut state, open(), blake3::hash(b"other"), token)
                    .await
                    .is_err()
            );
            assert!(snapshot::mount(&mut state, open(), digest, "")
                .await
                .is_err());
            assert_eq!(
                before,
                state
                    .graph
                    .read()
                    .await
                    .dag_store()
                    .unwrap()
                    .tips()
                    .unwrap()
            );
            snapshot::mount(&mut state, open(), digest, token)
                .await
                .unwrap();
            let live = state.graph.read().await;
            assert_eq!(live.count(), 0);
            let dag = live.dag_store().unwrap();
            let history = dag
                .history_by_subject(&format!("urn:aingle:index:{digest}"), 10)
                .unwrap();
            assert_eq!(history.len(), 1);
            let action = &history[0];
            assert!(state
                .dag_signing_key
                .as_ref()
                .unwrap()
                .verifying_key()
                .verify(action)
                .unwrap());
            if let Some(tips) = previous {
                assert_eq!(dag.tips().unwrap(), tips);
            } else {
                assert_eq!(action.parents, before);
            }
            previous = Some(dag.tips().unwrap());
        }
        std::fs::write(index.join("count"), "2").unwrap();
        assert!(snapshot::Snapshot::open(&index).is_err());
    }

    #[test]
    fn prefix_ranges_include_escaped_literals_and_skip_non_matches() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("input.nt.gz");
        let target = tmp.path().join("index");
        let mut gz = GzEncoder::new(File::create(&source).unwrap(), Compression::fast());
        gz.write_all(
            br#"<urn:a> <urn:label> "Computer" .
<urn:b> <urn:label> "C\u006Fmpiler" .
<urn:c> <urn:label> "compiler" .
<urn:d> <urn:label> "Compare" .
<urn:e> <urn:label> "In Common" .
"#,
        )
        .unwrap();
        gz.finish().unwrap();
        build::run(&target, &source, usize::MAX);
        let db = snapshot::Snapshot::open(&target).unwrap();
        let q = parse_sparql(
            r#"SELECT (COUNT(*) AS ?n) WHERE {
            ?s <urn:label> ?v FILTER REGEX(?v, "^Com")
        }"#,
        )
        .unwrap();
        assert_eq!(aggregate::evaluate(&db, &q.query).unwrap(), "?n\n3\n");
        for (expr, expected) in [
            ("MIN(?v)", r#""Compare""#),
            ("MAX(?v)", r#""compiler""#),
            ("SUM(STRLEN(?v))", "40"),
        ] {
            let query =
                parse_sparql(&format!("SELECT ({expr} AS ?n) {{?s <urn:label> ?v}}")).unwrap();
            assert_eq!(
                aggregate::evaluate(&db, &query.query).unwrap(),
                format!("?n\n{expected}\n")
            );
        }
        assert_eq!(db.id(r#""Compiler""#), db.id(r#""C\u006Fmpiler""#));
        for expr in [
            "COUNT(?unbound)",
            "SUM(STRLEN(?s))",
            "SUM(STRSTARTS(?v, \"C\"))",
        ] {
            let q = parse_sparql(&format!("SELECT ({expr} AS ?n) {{?s <urn:label> ?v}}")).unwrap();
            assert!(aggregate::evaluate(&db, &q.query).is_none());
        }
    }

    #[test]
    fn indexed_and_generic_counts_agree_on_duplicates_and_join_multiplicity() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("input.nt.gz");
        let target = tmp.path().join("index");
        let mut gz = GzEncoder::new(File::create(&source).unwrap(), Compression::fast());
        gz.write_all(
            br#"<urn:a> <urn:p> <urn:b> .
<urn:a> <urn:p> <urn:b> .
<urn:a> <urn:p> <urn:c> .
<urn:b> <urn:p> <urn:c> .
<urn:a> <urn:q> "a" .
<urn:a> <urn:q> "b" .
_:b <urn:q> "b" .
"#,
        )
        .unwrap();
        gz.finish().unwrap();
        build::run(&target, &source, usize::MAX);
        let db = snapshot::Snapshot::open(&target).unwrap();
        assert_eq!(db.count, 6);
        for (expr, body, expected) in [
            ("*", "?s ?p ?o", 6),
            ("DISTINCT ?o", "?s ?p ?o", 4),
            ("DISTINCT ?s", "?s ?p ?o", 3),
            ("*", "?s <urn:p> ?a . ?s <urn:q> ?b", 4),
            ("*", "?s <urn:p> ?a OPTIONAL { ?s <urn:q> ?b }", 5),
            ("*", "?s <urn:p> ?a MINUS { ?s <urn:q> ?b }", 1),
            ("*", "?s <urn:p> ?a FILTER EXISTS { ?s <urn:q> ?b }", 2),
        ] {
            let query = parse_sparql(&format!("SELECT (COUNT({expr}) AS ?n) WHERE {{ {body} }}"))
                .unwrap()
                .query;
            let indexed = aggregate::evaluate(&db, &query).unwrap();
            assert_eq!(indexed, format!("?n\n{expected}\n"));
            let QueryResults::Solutions(mut rows) = QueryEvaluator::new()
                .prepare(&query)
                .execute(db.dataset())
                .unwrap()
            else {
                panic!()
            };
            let row = rows.next().unwrap().unwrap();
            let oxrdf::Term::Literal(value) = row.get("n").unwrap() else {
                panic!()
            };
            assert_eq!(value.value(), expected.to_string());
        }
    }
}
