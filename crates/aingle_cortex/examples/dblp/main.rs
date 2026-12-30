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
    async fn index_explorer_returns_ordered_search_hits_labels_and_complete_pages() {
        use aingle_cortex::{cluster_init::ensure_dag_ready, state::AppState};
        use serde_json::{json, Value};

        let tmp = tempfile::tempdir().unwrap();
        let input = tmp.path().join("input.nt.gz");
        let index = tmp.path().join("snapshot");
        let mut gz = GzEncoder::new(File::create(&input).unwrap(), Compression::fast());
        gz.write_all(
            b"<urn:a> <urn:title> \"Graph\" .\n\
              <urn:b> <urn:title> \"Graph data\" .\n\
              <urn:c> <urn:title> \"Graph data\" .\n\
              <urn:d> <urn:title> \"Graphs\" .\n\
              <urn:e> <urn:title> \"graph\" .\n\
              <urn:a> <urn:by> <urn:writer> .\n\
              <urn:b> <urn:by> <urn:writer> .\n\
              <urn:c> <urn:by> <urn:writer> .\n",
        )
        .unwrap();
        gz.finish().unwrap();
        build::run(&index, &input, usize::MAX);
        let db = snapshot::Snapshot::open(&index).unwrap();
        let digest = db.digest;
        let token = "private-explorer-test-token-32-characters";
        let mut state = AppState::with_db_path(":memory:", None).unwrap();
        ensure_dag_ready(&mut state, Some(":memory:")).await;
        snapshot::mount(&mut state, db, digest, token)
            .await
            .unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "http://{}/api/v1/indexes/{digest}/explore",
            listener.local_addr().unwrap()
        );
        let app = aingle_cortex::sparql::router().with_state(state);
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let request = || client.post(&url).header("x-aingle-index-token", token);
        let fetch = |body: Value| {
            let req = request().json(&body);
            async move {
                let res = req.send().await.unwrap().error_for_status().unwrap();
                assert_eq!(res.headers()["cache-control"], "no-store");
                res.json::<Value>().await.unwrap()["data"].take()
            }
        };
        let hits =
            fetch(json!({"op":"search","predicate":"<urn:title>","prefix":"Graph","limit":2}))
                .await;
        assert_eq!(hits["total"], 4);
        assert_eq!(hits["rows"].as_array().unwrap().len(), 2);
        assert_eq!(hits["rows"][0]["label"], "\"Graph\"");
        assert_eq!(hits["rows"][1]["label"], "\"Graph data\"");
        let hist = fetch(json!({"op":"histogram","predicate":"<urn:by>"})).await;
        assert_eq!(hist, json!([{"term":"<urn:writer>","count":3}]));
        let mut query = json!({"op":"neighbors","term":"<urn:writer>","incoming":true,
            "predicate":"<urn:by>","labels":["<urn:title>"],"limit":2});
        let first = fetch(query.clone()).await;
        assert_eq!(first["total"], 3);
        assert_eq!(first["next"], 2);
        query["offset"] = first["next"].clone();
        let last = fetch(query).await;
        assert!(last["next"].is_null());
        let mut terms = Vec::new();
        for page in [first, last] {
            for row in page["rows"].as_array().unwrap() {
                let term = row["term"].as_str().unwrap();
                assert_eq!(
                    row["fields"]["<urn:title>"],
                    if term == "<urn:a>" {
                        "\"Graph\""
                    } else {
                        "\"Graph data\""
                    }
                );
                terms.push(term.to_string());
            }
        }
        terms.sort();
        assert_eq!(terms, ["<urn:a>", "<urn:b>", "<urn:c>"]);
        assert_eq!(request().body("{}").send().await.unwrap().status(), 415);
        assert_eq!(
            request()
                .header("Content-Type", "application/json")
                .body(" ".repeat(16385))
                .send()
                .await
                .unwrap()
                .status(),
            413
        );
        task.abort();
    }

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
        let api = format!("{origin}/api/v1/indexes/{id}/explore");
        let body = serde_json::json!({"op":"neighbors","term":"<urn:a>","limit":1});
        assert_eq!(
            client.post(&api).json(&body).send().await.unwrap().status(),
            401
        );
        let explore = |json: serde_json::Value| {
            client
                .post(&api)
                .header("x-aingle-index-token", token)
                .json(&json)
        };
        let result = explore(body).send().await.unwrap();
        assert_eq!(result.status(), 200);
        let page: serde_json::Value = result.json().await.unwrap();
        assert_eq!(page["action_hash"], proof.action_hash);
        assert_eq!(page["digest"], id);
        assert_eq!(page["data"]["total"], 1);
        assert_eq!(page["data"]["rows"][0]["term"], "<urn:b>");
        let reverse_request = serde_json::json!({
            "op":"neighbors","term":"<urn:b>","incoming":true,"predicate":"<urn:p>","limit":1
        });
        let reverse: serde_json::Value = explore(reverse_request)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(reverse["data"]["rows"][0]["term"], "<urn:a>");
        let route = serde_json::json!({"op":"rdf_route","rank":1,"steps":[
            {"predicate":"<urn:p>","from":0,"inverse":false},
            {"predicate":"<urn:p>","from":1,"inverse":true}
        ]});
        let answer = explore(route.clone()).send().await.unwrap();
        assert_eq!(answer.status(), 200);
        let tree: serde_json::Value = answer.json().await.unwrap();
        assert_eq!(tree["action_hash"], proof.action_hash);
        assert_eq!(tree["digest"], id);
        assert_eq!(tree["data"]["total"], 1);
        assert_eq!(tree["data"]["levels"][0]["groups"][0]["term"], "<urn:b>");
        assert_eq!(tree["data"]["levels"][1]["groups"][0]["term"], "<urn:a>");
        assert_eq!(tree["data"]["rows"][0]["term"], "<urn:a>");
        let mut forward_ref = route.clone();
        forward_ref["steps"][1]["from"] = serde_json::json!(2);
        let mut bad_rank = route;
        bad_rank["rank"] = serde_json::json!(2);
        for invalid in [
            forward_ref,
            bad_rank,
            serde_json::json!({"op":"rdf_route","rank":1,"steps":[]}),
            serde_json::json!({"op":"neighbors","term":"<urn:a>","limit":0}),
            serde_json::json!({"op":"neighbors","term":"<urn:a>","limit":101}),
            serde_json::json!({"op":"search","predicate":"<urn:p>","prefix":"","limit":5}),
        ] {
            assert_eq!(explore(invalid).send().await.unwrap().status(), 400);
        }
        let overview: serde_json::Value = explore(serde_json::json!({"op":"overview"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        // A requested revision must never silently fall back to the signed base.
        assert_eq!(
            explore(serde_json::json!({"op":"overview"}))
                .header("x-aingle-revision", "aa".repeat(32))
                .send()
                .await
                .unwrap()
                .status(),
            409
        );
        assert_eq!(overview["data"]["triples"], 1);
        assert_eq!(overview["data"]["columns"][0]["predicate"], "<urn:p>");
        let end: serde_json::Value =
            explore(serde_json::json!({"op":"neighbors","term":"<urn:a>","offset":1,"limit":1}))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
        assert_eq!(end["data"]["total"], 1);
        assert_eq!(end["data"]["rows"], serde_json::json!([]));
        assert!(end["data"]["next"].is_null());
        let search =
            serde_json::json!({"op":"search","prefix":"test","predicate":"<urn:p>","limit":10});
        let empty: serde_json::Value = explore(search).send().await.unwrap().json().await.unwrap();
        assert_eq!(empty["data"]["total"], 0);
        assert_eq!(
            client
                .post(format!("{origin}/api/v1/indexes/wrong/explore"))
                .header("x-aingle-index-token", token)
                .json(&serde_json::json!({"op":"overview"}))
                .send()
                .await
                .unwrap()
                .status(),
            404
        );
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
    fn mixed_language_statistics_preserve_frequency_and_unicode() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("input.nt.gz");
        let target = tmp.path().join("index");
        let mut gz = GzEncoder::new(File::create(&source).unwrap(), Compression::fast());
        gz.write_all(
            br#"<urn:a> <urn:p> "a\u00F1o"@ES .
<urn:b> <urn:p> "a\u00F1o"@ES .
<urn:c> <urn:p> "year" .
<urn:d> <urn:p> "x"@en .
"#,
        )
        .unwrap();
        gz.finish().unwrap();
        build::run(&target, &source, usize::MAX);
        let db = snapshot::Snapshot::open(&target).unwrap();
        for (expr, filter, expected) in [
            ("SUM(STRLEN(?v))", "", "11"),
            ("COUNT(*)", "FILTER(LANG(?v) = \"es\")", "2"),
            ("COUNT(*)", "FILTER(LANG(?v) = \"\")", "1"),
            ("COUNT(*)", "FILTER(LANG(?v) = \"fr\")", "0"),
        ] {
            let query =
                parse_sparql(&format!("SELECT ({expr} AS ?n) {{?s <urn:p> ?v {filter}}}")).unwrap();
            assert_eq!(
                aggregate::evaluate(&db, &query.query).unwrap(),
                format!("?n\n{expected}\n")
            );
        }
        let query = parse_sparql("SELECT (MIN(?v) AS ?n) { ?s <urn:p> ?v }").unwrap();
        assert!(aggregate::evaluate(&db, &query.query).is_none());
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
