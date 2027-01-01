// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: MPL-2.0

use super::*;
use tower::ServiceExt;

fn edge(s: &str, p: &str, o: &str) -> TripleInsertPayload {
    TripleInsertPayload {
        subject: s.into(),
        predicate: p.into(),
        object: json!({"node":o}),
        provenance: None,
    }
}

async fn write(w: &Writer, rows: Vec<TripleInsertPayload>, remove: &[&TripleId]) -> String {
    let change = w.signed_rows("alice", &w.user, rows, remove).await;
    commit_with_files(&w.state, change, &w.registry, None)
        .await
        .unwrap()
        .0
}

fn request(base: &str, target: &str, analysis: Value) -> Value {
    json!({"op":"analytics","base":base,"target":target,"predicates":["urn:p","urn:q"],"analysis":analysis})
}

#[tokio::test]
async fn analytics_is_authenticated_revision_pinned_and_evidence_preserving() {
    let w = Writer::new();
    let app = router(w.state.clone(), "test".into(), false);
    let path = "studio/temporal";
    let first_edge = edge("urn:a", "urn:q", "urn:b");
    let id = temporal::identity(&first_edge).unwrap();
    let other = edge("urn:a", "urn:p", "urn:b");
    let other_id = temporal::identity(&other).unwrap();
    let mut literal = edge("urn:a", "urn:p", "urn:c");
    literal.object = json!("urn:c");
    let first = write(
        &w,
        vec![
            first_edge.clone(),
            other,
            edge("urn:b", "urn:p", "urn:c"),
            edge("urn:x", "urn:p", "urn:y"),
            edge("urn:c", "urn:hidden", "urn:x"),
            literal,
        ],
        &[],
    )
    .await;
    let route = json!({"algorithm":"shortest_path","source":"urn:a","destination":"urn:c"});
    let query = request(&first, &first, route.clone());
    let unauthorized = axum::http::Request::builder()
        .method("POST")
        .uri("/api/v1/studio/temporal")
        .header("content-type", "application/json")
        .body(axum::body::Body::from(query.to_string()))
        .unwrap();
    assert_eq!(
        app.clone().oneshot(unauthorized).await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    let (status, found) = studio_api(&app, path, Some(&query)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        found["signer"],
        w.state.dag_verifying_key().unwrap().to_hex()
    );
    assert_eq!(found["target"], first);
    assert_eq!(found["base"], first);
    assert_eq!(found["native"], true);
    assert_eq!(found["vertices"], 5);
    assert_eq!(found["edges"], 3);
    assert_eq!(found["assertions"], 4);
    assert_eq!(found["distance"], 2);
    assert_eq!(found["steps"][0]["id"], id.to_hex());
    assert_eq!(found["steps"][0]["origin"], first);
    let components = request(&first, &first, json!({"algorithm":"components","limit":1}));
    let (_, groups) = studio_api(&app, path, Some(&components)).await;
    assert_eq!(groups["total"], 2);
    assert_eq!(groups["truncated"], true);
    assert_eq!(
        groups["components"],
        json!([{"representative":"urn:a","vertices":3,"edges":2}])
    );
    let communities = request(
        &first,
        &first,
        json!({"algorithm":"communities","iterations":20,"limit":1}),
    );
    let (_, groups) = studio_api(&app, path, Some(&communities)).await;
    assert_eq!(groups["total"], 2);
    assert_eq!(groups["converged"], true);
    assert_eq!(groups["communities"][0]["representative"], "urn:a");
    assert_eq!(
        groups["communities"][0]["members"],
        json!(["urn:a", "urn:b", "urn:c"])
    );
    assert_eq!(groups["communities"][0]["membersTruncated"], false);
    let rank = request(
        &first,
        &first,
        json!({"algorithm":"pagerank","iterations":25,"limit":5}),
    );
    let (_, ranked) = studio_api(&app, path, Some(&rank)).await;
    assert_eq!(ranked["ranks"][0]["node"], "urn:c");
    assert_eq!(ranked, studio_api(&app, path, Some(&rank)).await.1);
    let second = write(&w, vec![], &[&id, &other_id]).await;
    assert_eq!(
        studio_api(&app, path, Some(&query)).await.0,
        StatusCode::BAD_REQUEST
    );
    let old = request(&second, &first, route.clone());
    let (_, historical) = studio_api(&app, path, Some(&old)).await;
    assert_eq!(historical["steps"], found["steps"]);
    let now = request(&second, &second, route.clone());
    assert_eq!(
        studio_api(&app, path, Some(&now)).await.1["status"],
        "unknown_vertex"
    );
    let third = write(&w, vec![first_edge], &[]).await;
    let current = request(&third, &third, route);
    let (_, reasserted) = studio_api(&app, path, Some(&current)).await;
    assert_eq!(reasserted["steps"][0]["origin"], third);
    assert_eq!(reasserted["steps"][1]["origin"], first);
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

#[tokio::test]
async fn directed_analytics_respect_revision_filters_parallel_arcs_and_loops() {
    let w = Writer::new();
    let app = router(w.state.clone(), "test".into(), false);
    let path = "studio/temporal";
    let back = edge("urn:b", "urn:p", "urn:a");
    let id = temporal::identity(&back).unwrap();
    let mut literal = edge("urn:c", "urn:p", "urn:d");
    literal.object = json!("urn:d");
    let first = write(
        &w,
        vec![
            back,
            edge("urn:a", "urn:p", "urn:b"),
            edge("urn:a", "urn:q", "urn:b"),
            edge("urn:b", "urn:p", "urn:c"),
            edge("urn:c", "urn:p", "urn:c"),
            edge("urn:d", "urn:p", "urn:c"),
            edge("urn:c", "urn:hidden", "urn:d"),
            literal,
        ],
        &[],
    )
    .await;
    let head = write(&w, vec![], &[&id]).await;
    let components = json!({"algorithm":"strong_components","limit":2});
    let query = request(&head, &first, components.clone());
    let (status, groups) = studio_api(&app, path, Some(&query)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(groups["target"], first);
    assert_eq!(groups["mode"], "strong");
    assert_eq!(groups["total"], 3);
    assert_eq!(groups["truncated"], true);
    assert_eq!(groups["assertions"], 6);
    assert_eq!(groups["edges"], 5);
    assert_eq!(
        groups["components"],
        json!([
            {"representative":"urn:a","vertices":2,"edges":2,"members":["urn:a","urn:b"],"membersTruncated":false},
            {"representative":"urn:c","vertices":1,"edges":1,"members":["urn:c"],"membersTruncated":false}
        ])
    );
    let now = request(&head, &head, components);
    assert_eq!(studio_api(&app, path, Some(&now)).await.1["total"], 4);
    let degree = request(&head, &first, json!({"algorithm":"degree","limit":1}));
    let (status, ranked) = studio_api(&app, path, Some(&degree)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ranked["direction"], "total");
    assert_eq!(ranked["truncated"], true);
    assert_eq!(
        ranked["ranks"],
        json!([
            {"node":"urn:c","inDegree":3,"outDegree":1,"totalDegree":4,"score":4}
        ])
    );
    for (direction, expected) in [
        (
            "in",
            json!([["urn:c", 3], ["urn:a", 1], ["urn:b", 1], ["urn:d", 0]]),
        ),
        (
            "out",
            json!([["urn:b", 2], ["urn:a", 1], ["urn:c", 1], ["urn:d", 1]]),
        ),
    ] {
        let query = request(
            &head,
            &first,
            json!({"algorithm":"degree","direction":direction}),
        );
        let (_, report) = studio_api(&app, path, Some(&query)).await;
        assert_eq!(report["truncated"], false);
        assert_eq!(report["direction"], direction);
        let rows: Vec<_> = report["ranks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| json!([r["node"], r["score"]]))
            .collect();
        assert_eq!(json!(rows), expected);
    }
    let query = request(
        &head,
        &head,
        json!({"algorithm":"degree","direction":"out","limit":1}),
    );
    let ranked = studio_api(&app, path, Some(&query)).await.1;
    assert_eq!(ranked["ranks"][0]["node"], "urn:a");
    assert_eq!(
        w.state
            .graph
            .read()
            .await
            .dag_store()
            .unwrap()
            .action_count(),
        3
    );
}

#[tokio::test]
async fn analytics_rejects_bad_limits_and_unverified_ancestry() {
    let w = Writer::new();
    let app = router(w.state.clone(), "test".into(), false);
    let head = write(&w, vec![edge("urn:a", "urn:p", "urn:b")], &[]).await;
    let path = "studio/temporal";
    for bad in [
        json!({"algorithm":"pagerank","iterations":0}),
        json!({"algorithm":"pagerank","iterations":101}),
        json!({"algorithm":"components","limit":129}),
        json!({"algorithm":"strong_components","limit":0}),
        json!({"algorithm":"degree","limit":129}),
        json!({"algorithm":"shortest_path","source":"urn:a","destination":"urn:b","max_hops":65}),
    ] {
        let q = request(&head, &head, bad);
        assert_eq!(
            studio_api(&app, path, Some(&q)).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    for malformed in [
        json!({"algorithm":"degree","direction":"both"}),
        json!({"algorithm":"strong_components","iterations":5}),
    ] {
        let q = request(&head, &head, malformed);
        assert_eq!(
            studio_api(&app, path, Some(&q)).await.0,
            StatusCode::UNPROCESSABLE_ENTITY
        );
    }
    let mut q = request(&head, &"0".repeat(64), json!({"algorithm":"components"}));
    assert_eq!(
        studio_api(&app, path, Some(&q)).await.0,
        StatusCode::BAD_REQUEST
    );
    q["target"] = json!(head);
    for predicates in [json!([]), json!(["urn:p", "urn:p"]), json!([""])] {
        q["predicates"] = predicates;
        assert_eq!(
            studio_api(&app, path, Some(&q)).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    let mut restore = w.state.clone();
    restore.dag_restore_key = w.state.dag_verifying_key();
    let staging = router(restore, "test".into(), true);
    q["predicates"] = json!(["urn:p"]);
    assert_eq!(
        studio_api(&staging, path, Some(&q)).await.0,
        StatusCode::FORBIDDEN
    );
}
