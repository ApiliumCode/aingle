// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: MPL-2.0

use super::*;
use tower::ServiceExt;

const ROUTE: &str = "studio/collection/plan";

fn receipt(node: &DagSigningKey, parent: &str, seq: u64, changes: Vec<DagPayload>) -> Value {
    let parent = DagActionHash::from_hex(parent).unwrap();
    let user = DagSigningKey::generate();
    let mut actor = UserProof {
        account: "alice".into(),
        key: user.public_key_hex(),
        signature: vec![],
    };
    actor.signature = user.sign_hash(
        &actor
            .challenge(&node.verifying_key(), parent, &changes)
            .unwrap(),
    );
    let mut action = DagAction {
        parents: vec![parent],
        author: actor.author(),
        seq,
        timestamp: aingle_time::Timestamp::now(),
        payload: actor.attach(changes).unwrap(),
        signature: None,
    };
    node.sign(&mut action);
    json!(dag::action_to_dto_verifiable(
        &action,
        Some(&node.verifying_key())
    ))
}

fn rows(parts: &[Value]) -> Vec<TripleInsertPayload> {
    let hash = blake3::hash(&serde_json::to_vec(parts).unwrap()).to_hex();
    parts
        .iter()
        .enumerate()
        .map(|(slot, part)| TripleInsertPayload {
            subject: format!("urn:aingle:collection:v1:{hash}:slot:{slot}"),
            predicate: "urn:aingle:collection:v1:partition".into(),
            object: json!(part.to_string()),
            provenance: None,
        })
        .collect()
}

fn catalog(triples: Vec<TripleInsertPayload>) -> Value {
    let key = DagSigningKey::generate();
    let signed = receipt(
        &key,
        &"a".repeat(64),
        1,
        vec![DagPayload::TripleInsert { triples }],
    );
    json!({"catalog":signed,"signer":key.public_key_hex(),"pin":signed["hash"]})
}

fn part(count: usize, node: &DagSigningKey, tip: &str) -> Value {
    json!({"count":count,"signer":node.public_key_hex(),"tip":tip})
}

async fn plan(app: &Router, base: &Value, op: Value) -> (StatusCode, Value) {
    let mut request = base.clone();
    request
        .as_object_mut()
        .unwrap()
        .extend(op.as_object().unwrap().clone());
    studio_api(app, ROUTE, Some(&request)).await
}

#[tokio::test]
async fn collection_reads_split_global_ranges_and_authenticate_every_slot() {
    let w = Writer::new();
    let app = router(w.state.clone(), "test".into(), false);
    let parts = [
        part(3, &DagSigningKey::generate(), &"1".repeat(64)),
        part(1, &DagSigningKey::generate(), &"2".repeat(64)),
        part(2, &DagSigningKey::generate(), &"3".repeat(64)),
    ];
    let base = catalog(rows(&parts));
    let op = json!({"op":"read","position":3,"limit":64});
    let (status, result) = plan(&app, &base, op.clone()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(result["total"], 6);
    assert_eq!(result["slots"], 3);
    assert_eq!(result["pin"], base["pin"]);
    assert_eq!(result["signer"], base["signer"]);
    for (i, (start, count, offset, limit)) in [(0, 3, 2, 1), (3, 1, 0, 1), (4, 2, 0, 2)]
        .into_iter()
        .enumerate()
    {
        assert_eq!(
            result["parts"][i],
            json!({"slot":i,"start":start,"count":count,"offset":offset,"limit":limit,
          "tip":parts[i]["tip"],"signer":parts[i]["signer"]})
        );
    }
    let one = plan(&app, &base, json!({"op":"read","position":4,"limit":1}))
        .await
        .1;
    assert_eq!(one["revision"], result["revision"]);
    assert_eq!(one["parts"], json!([result["parts"][1]]));
    for (name, slot) in [("urn:site:a", 0), ("urn:site:c", 1), ("urn:site:f", 2)] {
        let (_, route) = plan(&app, &base, json!({"op":"insert","subject":name})).await;
        assert_eq!(route["parts"].as_array().unwrap().len(), 1);
        assert_eq!(route["parts"][0]["slot"], slot);
        assert_eq!(route["parts"][0]["tip"], parts[slot]["tip"]);
        assert_eq!(route["parts"][0]["limit"], 0);
    }
    for bad in [
        json!({"op":"read","position":0,"limit":64}),
        json!({"op":"read","position":7,"limit":1}),
        json!({"op":"read","position":1,"limit":513}),
        json!({"op":"read","position":1,"limit":0}),
        json!({"op":"read","position":1,"limit":1,"slot":1}),
        json!({"op":"insert","subject":"bad iri"}),
    ] {
        assert!(plan(&app, &base, bad).await.0.is_client_error());
    }
    for path in [
        "/pin",
        "/signer",
        "/catalog/hash",
        "/catalog/verification/signature",
        "/catalog/verification/canonical/author_json",
        "/catalog/verification/canonical/payload_json",
        "/catalog/verification/public_key",
        "/catalog/parents/0",
    ] {
        let mut bad = base.clone();
        *bad.pointer_mut(path).unwrap() = json!("b".repeat(64));
        assert!(
            plan(&app, &bad, op.clone()).await.0.is_client_error(),
            "{path}"
        );
    }
    let mut malformed = rows(&parts);
    malformed[2].subject = "urn:other".into();
    let mut duplicate = parts.clone();
    duplicate[2]["signer"] = parts[0]["signer"].clone();
    for triples in [malformed, rows(&duplicate)] {
        let bad = catalog(triples);
        assert!(
            plan(&app, &bad, json!({"op":"read","position":1,"limit":1}))
                .await
                .0
                .is_client_error()
        );
    }
    let denied = axum::http::Request::builder()
        .method("POST")
        .uri("/api/v1/studio/collection/plan")
        .body(axum::body::Body::empty())
        .unwrap();
    assert_eq!(
        app.oneshot(denied).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    let staging = router(w.state.clone(), "test".into(), true);
    assert_eq!(plan(&staging, &base, op).await.0, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn collection_declines_inconsistent_signed_suffixes_even_outside_the_requested_page() {
    let w = Writer::new();
    let app = router(w.state.clone(), "test".into(), false);
    let key = DagSigningKey::generate();
    let tip = "1".repeat(64);
    let base = |count| {
        catalog(rows(&[
            part(1, &DagSigningKey::generate(), &"2".repeat(64)),
            part(count, &key, &tip),
        ]))
    };
    let row = TripleInsertPayload {
        subject: "urn:t".into(),
        predicate: "urn:p".into(),
        object: json!("x"),
        provenance: None,
    };
    let add = DagPayload::TripleInsert {
        triples: vec![row.clone()],
    };
    let first = receipt(&key, &tip, 2, vec![add.clone()]);
    let second = receipt(&key, first["hash"].as_str().unwrap(), 3, vec![add.clone()]);
    let skipped = receipt(
        &key,
        first["hash"].as_str().unwrap(),
        4,
        vec![DagPayload::TripleDelete {
            triple_ids: vec![*temporal::identity(&row).unwrap().as_bytes()],
            subjects: vec![row.subject.clone()],
        }],
    );
    let underflow = receipt(
        &key,
        &tip,
        2,
        vec![DagPayload::TripleDelete {
            triple_ids: vec![[1; 32], [2; 32]],
            subjects: vec!["urn:a".into(), "urn:b".into()],
        }],
    );
    let repeated = receipt(
        &key,
        &tip,
        2,
        vec![DagPayload::TripleInsert {
            triples: vec![row.clone(), row],
        }],
    );
    let impostor = receipt(&DagSigningKey::generate(), &tip, 2, vec![add.clone()]);
    // A valid outer node signature must not mask a forged user countersignature.
    let actor = UserProof {
        account: "alice".into(),
        key: DagSigningKey::generate().public_key_hex(),
        signature: vec![0; 64],
    };
    let mut forged = DagAction {
        parents: vec![DagActionHash::from_hex(&tip).unwrap()],
        author: actor.author(),
        seq: 2,
        timestamp: aingle_time::Timestamp::now(),
        payload: actor.attach(vec![add]).unwrap(),
        signature: None,
    };
    key.sign(&mut forged);
    let forged = dag::action_to_dto_verifiable(&forged, Some(&key.verifying_key()));
    let read = json!({"op":"read","position":1,"limit":1});
    for (count, actions) in [
        (1, json!([underflow])),
        (1, json!([repeated])),
        (1, json!([impostor])),
        (1, json!([forged])),
        (MAX_EDITABLE_FACTS, json!([first])),
        (1, json!([first, second])),
        (1, json!([first, skipped])),
    ] {
        let mut bad = base(count);
        bad["advances"] = json!([{"slot":1,"actions":actions}]);
        assert!(plan(&app, &bad, read.clone()).await.0.is_client_error());
    }
    let full = catalog(rows(&[part(MAX_EDITABLE_FACTS, &key, &tip)]));
    assert!(plan(&app, &full, json!({"op":"insert","subject":"urn:t"}))
        .await
        .0
        .is_client_error());
    let mut over = base(1);
    over["advances"] = json!([{"slot":1,"actions":vec![first;1025]}]);
    assert!(plan(&app, &over, read).await.0.is_client_error());
}

#[tokio::test]
async fn collection_advances_and_liveness_distinguish_reinsertions_without_writing() {
    let w = Writer::new();
    let app = router(w.state.clone(), "test".into(), false);
    let key = w.state.dag_signing_key.as_ref().unwrap();
    let row = TripleInsertPayload {
        subject: "urn:t".into(),
        predicate: "urn:p".into(),
        object: json!("x"),
        provenance: None,
    };
    let id = temporal::identity(&row).unwrap();
    let commit = |c| commit_with_files(&w.state, c, &w.registry, None);
    let first = commit(
        w.signed_rows("alice", &w.user, vec![row.clone()], &[])
            .await,
    )
    .await
    .unwrap()
    .0;
    let base = catalog(rows(&[part(1, key, &first)]));
    let mut op = json!({"op":"delete","slot":0,"id":id.to_hex(),"origin":first});
    let (status, initial) = plan(&app, &base, op.clone()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(initial["parts"][0]["tip"], first);
    let other = Writer::new();
    let wrong = router(other.state.clone(), "test".into(), false);
    assert!(plan(&wrong, &base, op.clone()).await.0.is_client_error());
    let second = commit(w.signed(&[], &[&id]).await).await.unwrap().0;
    assert!(plan(&app, &base, op.clone()).await.0.is_client_error());
    let deletion = studio_api(&app, &format!("dag/action/{second}"), None)
        .await
        .1;
    let mut empty = base.clone();
    empty["advances"] = json!([{"slot":0,"actions":[deletion]}]);
    let read = json!({"op":"read","position":1,"limit":64});
    let (status, page) = plan(&app, &empty, read.clone()).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(page["total"], 0);
    assert_eq!(page["parts"], json!([]));
    assert_ne!(page["revision"], initial["revision"]);
    assert!(plan(&app, &empty, op.clone()).await.0.is_client_error());
    let inserted = plan(&app, &empty, json!({"op":"insert","subject":"urn:t"}))
        .await
        .1;
    assert_eq!(inserted["parts"][0]["tip"], second);
    assert_eq!(inserted["parts"][0]["count"], 0);
    let third = commit(w.signed_rows("alice", &w.user, vec![row], &[]).await)
        .await
        .unwrap()
        .0;
    let addition = studio_api(&app, &format!("dag/action/{third}"), None)
        .await
        .1;
    let mut current = base.clone();
    current["advances"] = json!([{"slot":0,"actions":[deletion,addition]}]);
    op["op"] = json!("replace");
    assert!(plan(&app, &current, op.clone()).await.0.is_client_error());
    op["origin"] = json!(third);
    let (status, result) = plan(&app, &current, op).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(result["total"], 1);
    assert_eq!(result["parts"][0]["tip"], third);
    let expected = blake3::hash(
        json!(["aingle.collection.view.v1", base["pin"], [[third, 1]]])
            .to_string()
            .as_bytes(),
    );
    assert_eq!(result["revision"], expected.to_hex().as_str());
    for bad in [
        json!([{"slot":0,"actions":[addition]}]),
        json!([{"slot":1,"actions":[deletion]}]),
        json!([{"slot":0,"actions":[]}]),
        json!([{"slot":0,"actions":[deletion,deletion]}]),
        json!([{"slot":0,"actions":[deletion]},{"slot":0,"actions":[addition]}]),
    ] {
        let mut tampered = base.clone();
        tampered["advances"] = bad;
        assert!(plan(&app, &tampered, read.clone())
            .await
            .0
            .is_client_error());
    }
    let mut tampered = current.clone();
    tampered["advances"][0]["actions"][1]["verification"]["signature"] = json!("0".repeat(128));
    assert!(plan(&app, &tampered, read.clone())
        .await
        .0
        .is_client_error());
    assert_eq!(
        plan(&app, &current, read).await.1["revision"],
        result["revision"]
    );
    assert_eq!(
        w.state
            .graph
            .read()
            .await
            .dag_store()
            .unwrap()
            .action_count(),
        4
    );
}
