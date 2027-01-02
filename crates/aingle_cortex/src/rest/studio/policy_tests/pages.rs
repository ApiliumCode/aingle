// Copyright 2019-2027 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: MPL-2.0

use super::*;

fn cache(w: &Writer) -> temporal::Cache {
    temporal::Index::persistent(&w._dir.path().join("graph"))
}

fn file(w: &Writer) -> PathBuf {
    w._dir.path().join("graph/studio-pages-v1")
}

fn frame(base: &str, subject: Option<&str>, offset: usize, limit: usize) -> Value {
    json!({"op":"frame", "base":base, "target":base, "subject":subject, "offset":offset, "limit":limit})
}

async fn fixture() -> (Writer, String) {
    let w = Writer::new();
    let rows = (0..19)
        .map(|i| TripleInsertPayload {
            subject: format!("urn:subject:{}", i % 3),
            predicate: "urn:link".into(),
            object: if i % 2 == 0 {
                json!({"node":format!("urn:obj:{i}")})
            } else {
                json!(format!("text-{i}"))
            },
            provenance: None,
        })
        .collect();
    let change = w.signed_rows("alice", &w.user, rows, &[]).await;
    let tip = commit_with_files(&w.state, change, &w.registry, None)
        .await
        .unwrap()
        .0;
    (w, tip)
}

#[tokio::test]
async fn empty_head_has_a_signed_index_and_no_synthetic_row() {
    let w = Writer::new();
    let tip = w
        .state
        .graph
        .read()
        .await
        .dag_store()
        .unwrap()
        .tips()
        .unwrap()[0]
        .to_hex();
    let query = frame(&tip, None, 0, 64);
    let empty = temporal_query(&w, &cache(&w), query.clone()).await.unwrap();
    let reopened = cache(&w);
    assert_eq!(temporal_query(&w, &reopened, query).await.unwrap(), empty);
    assert_eq!(empty["total"], 0);
    assert_eq!(empty["rows"], json!([]));
    assert_eq!(empty["next"], Value::Null);
    assert!(reopened.lock().await.serving_pages());
}

#[tokio::test]
async fn reopened_frames_match_temporal_order_without_history_replay() {
    let (w, tip) = fixture().await;
    let cold = cache(&w);
    let warm = cache(&w);
    let oracle = temporal::Cache::default();
    for q in [
        frame(&tip, None, 0, 8),
        frame(&tip, None, 16, 8),
        frame(&tip, Some("urn:subject:0"), 1, 4),
        frame(&tip, Some("urn:subject:2"), 0, 512),
        frame(&tip, Some("urn:missing"), 0, 8),
        frame(&tip, None, usize::MAX, 8),
    ] {
        let expected = temporal_query(&w, &oracle, q.clone()).await.unwrap();
        for c in [&cold, &warm] {
            assert_eq!(temporal_query(&w, c, q.clone()).await.unwrap(), expected);
        }
    }
    assert!(file(&w).is_file());
    assert!(warm.lock().await.serving_pages());
    for bad in [
        frame(&tip, None, 0, 0),
        frame(&tip, None, 0, 513),
        json!({"op":"frame","base":tip,"target":tip,"offset":1}),
    ] {
        assert!(temporal_query(&w, &warm, bad).await.is_err());
    }
}

#[tokio::test]
async fn stale_head_rebuilds_after_retraction_and_reassertion() {
    let (w, first) = fixture().await;
    let old = temporal_query(&w, &cache(&w), frame(&first, None, 0, 1))
        .await
        .unwrap();
    let warm = cache(&w);
    temporal_query(&w, &warm, frame(&first, None, 0, 1))
        .await
        .unwrap();
    let id = TripleId::from_hex(old["rows"][0]["id"].as_str().unwrap()).unwrap();
    let remove = w.signed(&[], &[&id]).await;
    let second = commit_with_files(&w.state, remove, &w.registry, None)
        .await
        .unwrap()
        .0;
    assert!(temporal_query(&w, &warm, frame(&first, None, 0, 1))
        .await
        .is_err());
    let insert = w
        .signed_rows(
            "alice",
            &w.user,
            vec![TripleInsertPayload {
                subject: "urn:subject:0".into(),
                predicate: "urn:link".into(),
                object: json!({"node":"urn:obj:0"}),
                provenance: None,
            }],
            &[],
        )
        .await;
    let third = commit_with_files(&w.state, insert, &w.registry, None)
        .await
        .unwrap()
        .0;
    let page = temporal_query(&w, &warm, frame(&third, None, 18, 1))
        .await
        .unwrap();
    assert_eq!(page["rows"][0]["id"], id.to_hex());
    assert_eq!(page["rows"][0]["origin"], third);
    let reopened = cache(&w);
    assert_eq!(
        temporal_query(&w, &reopened, frame(&third, None, 18, 1))
            .await
            .unwrap(),
        page
    );
    assert!(reopened.lock().await.serving_pages());
    let historical = json!({"op":"frame","base":third,"target":second});
    assert_eq!(
        temporal_query(&w, &reopened, historical).await.unwrap()["total"],
        18
    );
    assert!(!reopened.lock().await.serving_pages());
}

#[tokio::test]
async fn corrupt_unsigned_truncated_or_foreign_cache_is_never_served() {
    let (w, tip) = fixture().await;
    let q = frame(&tip, None, 0, 8);
    let expected = temporal_query(&w, &cache(&w), q.clone()).await.unwrap();
    let path = file(&w);
    let original = fs::read(&path).unwrap();
    let (other, head) = fixture().await;
    temporal_query(&other, &cache(&other), frame(&head, None, 0, 8))
        .await
        .unwrap();
    let mut cases = vec![
        vec![],
        original[..original.len() - 1].to_vec(),
        fs::read(file(&other)).unwrap(),
    ];
    for offset in [0, 32, 64, 96, 128, original.len() / 2, original.len() - 1] {
        let mut bad = original.clone();
        bad[offset] ^= 1;
        cases.push(bad);
    }
    for bad in cases {
        fs::write(&path, &bad).unwrap();
        let cold = cache(&w);
        for _ in 0..2 {
            assert!(temporal_query(&w, &cold, q.clone()).await.is_err());
        }
        assert_eq!(fs::read(&path).unwrap(), bad);
    }
    fs::remove_file(path).unwrap();
    assert_eq!(temporal_query(&w, &cache(&w), q).await.unwrap(), expected);
}
