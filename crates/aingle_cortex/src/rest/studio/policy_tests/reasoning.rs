// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: MPL-2.0

use super::*;
use aingle_logic::engine::entailment::{EQUIVALENT_CLASS, INVERSE, RDF_TYPE, SUBCLASS, TRANSITIVE};

fn edge(subject: &str, predicate: &str, object: &str) -> TripleInsertPayload {
    TripleInsertPayload {
        subject: subject.into(),
        predicate: predicate.into(),
        object: json!({"node":object}),
        provenance: None,
    }
}

#[tokio::test]
async fn reasoning_proofs_use_signed_premises_at_the_requested_revision() {
    let w = Writer::new();
    let app = router(w.state.clone(), "test".into(), false);
    let kind = edge("urn:ada", RDF_TYPE, "urn:engineer");
    let schema = edge("urn:engineer", SUBCLASS, "urn:person");
    let schema_id = temporal::identity(&schema).unwrap();
    let kind_id = temporal::identity(&kind).unwrap();
    let apply = |change| commit_with_files(&w.state, change, &w.registry, None);
    let first = apply(w.signed_rows("alice", &w.user, vec![kind], &[]).await)
        .await
        .unwrap()
        .0;
    let second = apply(
        w.signed_rows("alice", &w.user, vec![schema.clone()], &[])
            .await,
    )
    .await
    .unwrap()
    .0;
    let request = |base: &str, target: &str| json!({"op":"reason","base":base,"target":target,"subject":"urn:ada"});
    let route = "studio/temporal";
    let query = request(&second, &second);
    let (status, report) = studio_api(&app, route, Some(&query)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(report["base"], second);
    assert_eq!(report["target"], second);
    assert_eq!(
        report["signer"],
        w.state.dag_verifying_key().unwrap().to_hex()
    );
    assert_eq!(report["truncated"], false);
    assert_eq!(report["scope"], "revision");
    assert_eq!(report["inferences"].as_array().unwrap().len(), 1);
    let result = &report["inferences"][0];
    assert_eq!(result["predicate"], RDF_TYPE);
    assert_eq!(result["object"], json!({"node":"urn:person"}));
    assert_eq!(result["rule"], "rdfs:subClassOf");
    assert_eq!(
        result["support"],
        json!([kind_id.to_hex(), schema_id.to_hex()])
    );
    assert_eq!(result["steps"][0]["premises"], result["support"]);
    assert_eq!(report["rows"][0]["origin"], first);
    assert_eq!(report["rows"][1]["origin"], second);
    {
        let graph = w.state.graph.read().await;
        assert_eq!(graph.count(), 2);
        assert_eq!(graph.dag_store().unwrap().action_count(), 3);
        assert!(graph
            .get(&TripleId::from_hex(result["id"].as_str().unwrap()).unwrap())
            .unwrap()
            .is_none());
    }
    for (field, value) in [("limit", 0), ("limit", 65), ("depth", 0), ("depth", 9)] {
        let mut bad = query.clone();
        bad[field] = json!(value);
        assert_eq!(
            studio_api(&app, route, Some(&bad)).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    let removed = apply(w.signed(&[], &[&schema_id]).await).await.unwrap().0;
    assert_eq!(
        studio_api(&app, route, Some(&query)).await.0,
        StatusCode::BAD_REQUEST
    );
    let now = studio_api(&app, route, Some(&request(&removed, &removed)))
        .await
        .1;
    assert_eq!(now["inferences"], json!([]));
    let old = studio_api(&app, route, Some(&request(&removed, &second)))
        .await
        .1;
    assert_eq!(old["inferences"], report["inferences"]);
    assert_eq!(old["rows"], report["rows"]);
    let again = apply(w.signed_rows("alice", &w.user, vec![schema], &[]).await)
        .await
        .unwrap()
        .0;
    let reasserted = studio_api(&app, route, Some(&request(&again, &again)))
        .await
        .1;
    assert_eq!(reasserted["rows"][1]["origin"], again);
    assert_eq!(reasserted["inferences"], report["inferences"]);
}

#[tokio::test]
async fn mutual_subclasses_require_both_signed_directions_at_the_pinned_revision() {
    let w = Writer::new();
    let app = router(w.state.clone(), "test".into(), false);
    let forward = edge("urn:a", SUBCLASS, "urn:b");
    let reverse = edge("urn:b", SUBCLASS, "urn:a");
    let support = [
        temporal::identity(&forward).unwrap(),
        temporal::identity(&reverse).unwrap(),
    ];
    let apply = |change| commit_with_files(&w.state, change, &w.registry, None);
    let first = apply(w.signed_rows("alice", &w.user, vec![forward], &[]).await)
        .await
        .unwrap()
        .0;
    let second = apply(w.signed_rows("alice", &w.user, vec![reverse], &[]).await)
        .await
        .unwrap()
        .0;
    let head = apply(w.signed(&[], &[&support[1]]).await).await.unwrap().0;
    let query = |target: &str| json!({"op":"reason","base":head,"target":target,"subject":"urn:a"});
    let path = "studio/temporal";
    for rev in [&first, &head] {
        let (status, report) = studio_api(&app, path, Some(&query(rev))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(report["inferences"], json!([]));
    }
    let (status, report) = studio_api(&app, path, Some(&query(&second))).await;
    assert_eq!(status, StatusCode::OK);
    let equivalence = report["inferences"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["predicate"] == EQUIVALENT_CLASS)
        .unwrap();
    assert_eq!(equivalence["object"], json!({"node":"urn:b"}));
    assert_eq!(equivalence["rule"], "owl:equivalentClass");
    assert_eq!(equivalence["depth"], 1);
    assert_eq!(
        equivalence["support"],
        json!([support[0].to_hex(), support[1].to_hex()])
    );
    assert_eq!(equivalence["steps"][0]["premises"], equivalence["support"]);
    assert_eq!(report["rows"][0]["origin"], first);
    assert_eq!(report["rows"][1]["origin"], second);
    let graph = w.state.graph.read().await;
    assert_eq!(graph.count(), 1);
    assert_eq!(graph.dag_store().unwrap().action_count(), 4);
    assert!(graph
        .get(&TripleId::from_hex(equivalence["id"].as_str().unwrap()).unwrap())
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn owl_declarations_require_schema_grants_but_instance_types_do_not() {
    let w = Writer::new();
    let mut policy =
        w.rules(json!({"actions":["insert","remove"],"subject_prefix":"*","predicate":"*"}));
    w.set(&policy);
    let write = |change| commit_with_files(&w.state, change, &w.registry, Some(&w.policy));
    let ordinary = edge("urn:x", RDF_TYPE, "urn:person");
    let _ = write(w.signed_rows("alice", &w.user, vec![ordinary], &[]).await)
        .await
        .unwrap();
    let declarations = vec![
        edge("urn:p", RDF_TYPE, TRANSITIVE),
        edge("urn:p", INVERSE, "urn:q"),
        edge("urn:a", EQUIVALENT_CLASS, "urn:b"),
    ];
    for declaration in &declarations {
        denied(
            write(
                w.signed_rows("alice", &w.user, vec![declaration.clone()], &[])
                    .await,
            )
            .await
            .map(|response| response.0),
        );
    }
    policy["roles"][0]["grants"][0]["schema"] = json!(true);
    w.set(&policy);
    let _ = write(
        w.signed_rows("alice", &w.user, declarations.clone(), &[])
            .await,
    )
    .await
    .unwrap();
    policy["roles"][0]["grants"][0]["schema"] = json!(false);
    w.set(&policy);
    for declaration in &declarations {
        let id = temporal::identity(declaration).unwrap();
        denied(
            write(w.signed(&[], &[&id]).await)
                .await
                .map(|response| response.0),
        );
    }
}
