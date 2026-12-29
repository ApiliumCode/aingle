// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

use super::*;
use aingle_graph::dag::{DagSigningKey, Provenance};

fn row(subject: &str, field: &str, object: Value) -> TripleInsertPayload {
    TripleInsertPayload {
        subject: subject.into(),
        predicate: format!("{PREFIX}{field}"),
        object,
        provenance: None,
    }
}

fn link(subject: &str, object: &str) -> TripleInsertPayload {
    row(subject, "dependsOn", json!({"node":object}))
}

fn kind(subject: &str, kind: &str) -> TripleInsertPayload {
    row(subject, "kind", json!(kind))
}

fn id(row: &TripleInsertPayload) -> String {
    identity(row).unwrap().to_hex()
}

// Exercise the real chain verification and incremental cache, including a
// legacy node-only revision before the first individual countersignature.
struct Chain {
    state: AppState,
    cache: Cache,
    base: String,
    _dir: tempfile::TempDir,
}

impl Chain {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let graph = GraphDB::sled_with_dag(dir.path().to_str().unwrap()).unwrap();
        let base = graph
            .dag_store()
            .unwrap()
            .init_or_migrate(0)
            .unwrap()
            .to_hex();
        let mut state = AppState::with_graph(graph);
        state.dag_signing_key = Some(DagSigningKey::from_seed(&[1; 32]).into());
        Self {
            state,
            cache: Cache::default(),
            base,
            _dir: dir,
        }
    }

    async fn append(&mut self, ops: Vec<DagPayload>, account: Option<&str>) -> String {
        let mut graph = self.state.graph.write().await;
        let signer = self.state.dag_signing_key.as_ref().unwrap();
        let key = signer.verifying_key();
        let parent = DagActionHash::from_hex(&self.base).unwrap();
        let seq = graph.dag_store().unwrap().action_count() as u64;
        let (author, payload) = if let Some(name) = account {
            let user = DagSigningKey::from_seed(&[seq as u8 + 1; 32]);
            let mut proof = UserProof {
                account: name.into(),
                key: user.public_key_hex(),
                signature: vec![],
            };
            proof.signature = user.sign_hash(&proof.challenge(&key, parent, &ops).unwrap());
            (proof.author(), proof.attach(ops).unwrap())
        } else {
            (NodeId::named("node:writer"), DagPayload::Batch { ops })
        };
        let mut action = DagAction {
            parents: vec![parent],
            author,
            seq,
            timestamp: aingle_time::Timestamp::from_timestamp(seq as i64, 0).unwrap(),
            payload,
            signature: None,
        };
        signer.sign(&mut action);
        self.base = graph.commit_revision(&action, &key).unwrap().to_hex();
        self.base.clone()
    }

    async fn read(&self, mut body: Value) -> Result<Value> {
        if body.get("base").is_none() {
            body["base"] = json!(self.base);
        }
        if body.get("target").is_none() {
            body["target"] = json!(self.base);
        }
        query(
            State(self.state.clone()),
            Extension(self.cache.clone()),
            Json(serde_json::from_value(body).unwrap()),
        )
        .await
        .map(|response| response.0)
    }
}

#[tokio::test]
async fn signed_memory_is_pinned_redacted_and_tracks_live_assertions() {
    let mut chain = Chain::new();
    let agent = row("urn:m", "agent", json!({"node":"urn:bot"}));
    let edge = link("urn:m", "urn:source");
    let first = chain
        .append(
            vec![DagPayload::TripleInsert {
                triples: vec![kind("urn:m", "decision"), agent.clone(), edge.clone()],
            }],
            None,
        )
        .await;
    let memory = json!({"op":"memory","subject":"urn:bot"});
    let legacy = chain.read(memory.clone()).await.unwrap();
    assert_eq!(
        legacy["records"],
        json!([{"subject":"urn:m","kind":"decision","depth":1}])
    );
    assert!(legacy["rows"][0]["actor"].is_null());

    let mut summary = row("urn:m", "summary", json!("reviewed"));
    summary.provenance = Some(Provenance {
        source_path: "ticket.json".into(),
        line_start: 2,
        line_end: 3,
        content_hash: "a".repeat(64),
    });
    let second = chain
        .append(
            vec![DagPayload::TripleInsert {
                triples: vec![
                    summary.clone(),
                    row("urn:m", "producer", json!("private")),
                    row("urn:m", "proof", json!("private")),
                    row("urn:m", "body00", json!("private")),
                    row("urn:m", "body10", json!("private")),
                    row("urn:m", "extra", json!("private")),
                ],
            }],
            Some("alice"),
        )
        .await;
    let response = chain.read(memory.clone()).await.unwrap();
    assert_eq!(response["rows"].as_array().unwrap().len(), 4);
    assert_eq!(response["truncated"], false);
    assert!(!response.to_string().contains("private"));
    let evidence = &response["rows"][3];
    assert_eq!(evidence["id"], id(&summary));
    assert_eq!(evidence["source"]["source_path"], "ticket.json");
    assert_eq!(evidence["origin"], second);
    assert_eq!(evidence["actor"]["account"], "alice");
    assert_eq!(
        evidence["actor"]["key"],
        DagSigningKey::from_seed(&[3; 32]).public_key_hex()
    );
    assert_eq!(response["base"], second);
    assert_eq!(response["native"], true);
    assert_eq!(
        response["signer"],
        chain
            .state
            .dag_signing_key
            .as_ref()
            .unwrap()
            .public_key_hex()
    );

    let third = chain
        .append(
            vec![DagPayload::TripleDelete {
                subjects: vec!["urn:m".into(), "urn:m".into()],
                triple_ids: [&agent, &edge]
                    .map(|r| *identity(r).unwrap().as_bytes())
                    .to_vec(),
            }],
            Some("bob"),
        )
        .await;
    let fourth = chain
        .append(
            vec![DagPayload::TripleInsert {
                triples: vec![agent, edge],
            }],
            Some("casey"),
        )
        .await;
    let current = chain.read(memory.clone()).await.unwrap();
    assert_eq!(current["rows"][2]["origin"], fourth);
    assert_eq!(current["rows"][2]["actor"]["account"], "casey");
    let old = chain
        .read(json!({"op":"memory","subject":"urn:bot","target":first}))
        .await
        .unwrap();
    assert_eq!(old["rows"], legacy["rows"]);
    assert_eq!(old["base"], fourth);
    let removed = chain
        .read(json!({"op":"memory","subject":"urn:bot","target":third}))
        .await
        .unwrap();
    assert_eq!(removed["records"], json!([]));
    assert_eq!(removed["missing"], json!(["urn:bot"]));
    for (target, total) in [(&first, 1), (&third, 0), (&fourth, 1)] {
        let result = chain
            .read(json!({"op":"impact","subject":"urn:source","target":target}))
            .await
            .unwrap();
        assert_eq!(result["decisions"].as_array().unwrap().len(), total);
    }
    assert!(chain
        .read(json!({"op":"impact","base":second,"subject":"urn:source"}))
        .await
        .is_err());
    assert!(chain
        .read(json!({"op":"memory","target":"unknown","subject":"urn:m"}))
        .await
        .is_err());
    assert_eq!(
        chain
            .state
            .graph
            .read()
            .await
            .dag_store()
            .unwrap()
            .action_count(),
        5
    );
}

fn fixture(triples: Vec<TripleInsertPayload>) -> Index {
    let mut index = Index::default();
    index.hashes.push("test".into());
    index.actors.push(None);
    index.summaries.push(Summary::default());
    index.changes.push(vec![]);
    index
        .change(0, &DagPayload::TripleInsert { triples })
        .unwrap();
    index
}

#[test]
fn reverse_walk_uses_only_typed_dependencies_and_one_shortest_path() {
    let a = link("urn:a", "urn:document");
    let b = link("urn:b", "urn:a");
    let c = link("urn:c", "urn:b");
    let mut unrelated = link("urn:wrong", "urn:document");
    unrelated.predicate = "urn:other:dependsOn".into();
    let index = fixture(vec![
        kind("urn:a", "decision"),
        a.clone(),
        kind("urn:b", "action"),
        b.clone(),
        kind("urn:c", "outcome"),
        c.clone(),
        link("urn:a", "urn:c"),
        kind("urn:d", "memory"),
        link("urn:d", "urn:document"),
        link("urn:b", "urn:d"),
        kind("urn:wrong", "decision"),
        unrelated,
        row("urn:wrong", "supersedes", json!({"node":"urn:document"})),
        row("urn:wrong", "dependsOn", json!("urn:document")),
        row("urn:document", "other", json!("raw")),
    ]);
    let result = index.impact(0, "urn:document", None, None).unwrap();
    assert_eq!(result["missing"], json!(["urn:document"]));
    assert_eq!(
        result["decisions"],
        json!([
            {"subject":"urn:a","kind":"decision","depth":1,"path":[id(&a)]},
            {"subject":"urn:b","kind":"action","depth":2,"path":[id(&a),id(&b)]},
            {"subject":"urn:c","kind":"outcome","depth":3,"path":[id(&a),id(&b),id(&c)]}
        ])
    );
    assert_eq!(result["truncated"], false);
    assert!(!result.to_string().contains("urn:wrong"));
    let partial = index.impact(0, "urn:document", Some(2), None).unwrap();
    assert_eq!(partial["truncated"], true);
    assert_eq!(partial["decisions"].as_array().unwrap().len(), 2);
    assert_eq!(
        index.impact(0, "urn:document", None, Some(1)).unwrap()["truncated"],
        true
    );
    assert_eq!(
        index.memory(0, "urn:document", None).unwrap()["records"][0]["kind"],
        "unknown"
    );
}

#[test]
fn limits_apply_to_complete_records_and_self_references_do_not_duplicate() {
    let mut triples = vec![
        row("urn:x", "agent", json!({"node":"urn:x"})),
        kind("urn:x", "memory"),
        row("urn:y", "agent", json!({"node":"urn:x"})),
        kind("urn:y", "fact"),
        kind("urn:large", "decision"),
        link("urn:large", "urn:x"),
    ];
    for i in 0..MAX_RECORD_ROWS {
        triples.push(link("urn:large", &format!("urn:{i}")));
    }
    let index = fixture(triples);
    let memory = index.memory(0, "urn:x", None).unwrap();
    assert_eq!(memory["records"].as_array().unwrap().len(), 2);
    assert_eq!(memory["truncated"], false);
    assert_eq!(
        index.memory(0, "urn:x", Some(1)).unwrap()["truncated"],
        true
    );
    let large = index.impact(0, "urn:x", None, None).unwrap();
    assert_eq!(large["truncated"], true);
    assert_eq!(large["decisions"], json!([]));
    assert_eq!(large["rows"].as_array().unwrap().len(), 2);
    for limit in [0, 129] {
        assert!(index.memory(0, "urn:x", Some(limit)).is_err());
        assert!(index.impact(0, "urn:x", None, Some(limit)).is_err());
    }
    for depth in [0, 9] {
        assert!(index.impact(0, "urn:x", Some(depth), None).is_err());
    }
    assert!(index.memory(0, "", None).is_err());
    assert!(index.memory(0, &"é".repeat(1024), None).is_ok());
    assert!(index.impact(0, &"x".repeat(1025), None, None).is_err());
}
