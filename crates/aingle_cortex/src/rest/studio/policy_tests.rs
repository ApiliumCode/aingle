// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

use super::*;
use aingle_graph::dag::DagSigningKey;
use serde_json::{json, Value};
use std::fs;

struct Writer {
    state: AppState,
    user: DagSigningKey,
    registry: PathBuf,
    policy: PathBuf,
    _dir: tempfile::TempDir,
}

impl Writer {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let node = DagSigningKey::generate();
        let user = DagSigningKey::generate();
        let mut graph = GraphDB::sled_with_dag(dir.path().join("graph").to_str().unwrap()).unwrap();
        graph.dag_store().unwrap().init_or_migrate(0).unwrap();
        graph.require_user_revisions(&node.verifying_key()).unwrap();
        let mut state = AppState::with_graph(graph);
        state.dag_signing_key = Some(node.into());
        let registry = dir.path().join("accounts.json");
        fs::write(
            &registry,
            json!({"alice":user.public_key_hex()}).to_string(),
        )
        .unwrap();
        Self {
            state,
            user,
            registry,
            policy: dir.path().join("policy.json"),
            _dir: dir,
        }
    }

    fn rules(&self, grant: Value) -> Value {
        json!({
            "version":1,
            "roles":[{"name":"editor","grants":[grant]}],
            "bindings":[{"account":"alice","key":self.user.public_key_hex(),"roles":["editor"]}],
            "schema_prefixes":["urn:reserved:"]
        })
    }

    fn set(&self, policy: &Value) {
        fs::write(&self.policy, policy.to_string()).unwrap();
    }

    async fn signed(&self, insert: &[(&str, &str)], remove: &[&TripleId]) -> Change {
        let graph = self.state.graph.read().await;
        let parent = graph.dag_store().unwrap().tips().unwrap()[0];
        let mut ops = Vec::new();
        if !remove.is_empty() {
            ops.push(DagPayload::TripleDelete {
                triple_ids: remove.iter().map(|id| *id.as_bytes()).collect(),
                subjects: remove
                    .iter()
                    .map(|id| {
                        graph
                            .get(id)
                            .unwrap()
                            .unwrap()
                            .subject
                            .as_name()
                            .unwrap()
                            .to_owned()
                    })
                    .collect(),
            });
        }
        let insert: Vec<_> = insert
            .iter()
            .map(|&(s, p)| TripleInsertPayload {
                subject: s.into(),
                predicate: p.into(),
                object: json!("value"),
                provenance: None,
            })
            .collect();
        if !insert.is_empty() {
            ops.push(DagPayload::TripleInsert {
                triples: insert.clone(),
            });
        }
        let mut actor = UserProof {
            account: "alice".into(),
            key: self.user.public_key_hex(),
            signature: vec![],
        };
        let node = self.state.dag_signing_key.as_ref().unwrap().verifying_key();
        actor.signature = self
            .user
            .sign_hash(&actor.challenge(&node, parent, &ops).unwrap());
        Change {
            actor,
            base: parent.to_hex(),
            insert,
            remove: remove.iter().map(|id| id.to_hex()).collect(),
        }
    }

    async fn write(&self, insert: &[(&str, &str)], remove: &[&TripleId]) -> Result<String> {
        let change = self.signed(insert, remove).await;
        commit_with_files(&self.state, change, &self.registry, Some(&self.policy))
            .await
            .map(|v| v.0)
    }
}

fn denied(result: Result<String>) {
    assert!(matches!(result, Err(Error::Forbidden(_))), "{result:?}");
}

#[tokio::test]
async fn subject_predicate_and_action_must_match_the_same_grant() {
    let w = Writer::new();
    let grant = json!({"actions":["insert"],"subject_prefix":"urn:team:","predicate":"urn:title"});
    let rules = w.rules(grant);
    w.set(&rules);
    let tip = w.write(&[("urn:team:a", "urn:title")], &[]).await.unwrap();
    let id = w
        .state
        .graph
        .read()
        .await
        .find(TriplePattern::any())
        .unwrap()[0]
        .id();
    denied(w.write(&[], &[&id]).await);
    denied(
        w.write(
            &[("urn:team:b", "urn:title"), ("urn:teamX:c", "urn:title")],
            &[],
        )
        .await,
    );
    denied(w.write(&[("urn:team:b", "urn:title:extra")], &[]).await);
    for (prefix, predicate) in [("urn:other:", "urn:title"), ("urn:team:", "urn:author")] {
        w.set(
            &w.rules(json!({"actions":["remove"],"subject_prefix":prefix,"predicate":predicate})),
        );
        denied(w.write(&[], &[&id]).await);
    }
    let mut split = rules.clone();
    split["roles"][0]["grants"][0]["actions"] = json!(["remove"]);
    split["roles"][0]["grants"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "actions":["insert"],"subject_prefix":"urn:other:","predicate":"*"
        }));
    w.set(&split);
    denied(w.write(&[("urn:team:b", "urn:title")], &[&id]).await);
    let graph = w.state.graph.read().await;
    assert_eq!(graph.dag_store().unwrap().tips().unwrap()[0].to_hex(), tip);
    assert_eq!(graph.count(), 1);
    drop(graph);
    w.write(&[], &[&id]).await.unwrap();
    assert_eq!(w.state.graph.read().await.count(), 0);
}

#[tokio::test]
async fn schema_requires_explicit_access_even_for_wildcards_and_retractions_by_id() {
    let w = Writer::new();
    let rules =
        w.rules(json!({"actions":["insert","remove"],"subject_prefix":"*","predicate":"*"}));
    let mut admin = rules.clone();
    admin["roles"][0]["grants"][0]["schema"] = json!(true);
    let facts = [
        ("urn:a", "urn:title"),
        ("urn:a", "urn:aingle:studio:shacl"),
        ("urn:aingle:studio:shacl", "urn:title"),
        ("urn:a", "http://www.w3.org/2000/01/rdf-schema#domain"),
        ("urn:a", "http://www.w3.org/2000/01/rdf-schema#range"),
        ("urn:a", "http://www.w3.org/2000/01/rdf-schema#subClassOf"),
        (
            "urn:a",
            "http://www.w3.org/2000/01/rdf-schema#subPropertyOf",
        ),
        ("urn:reserved:item", "urn:title"),
        ("urn:a", "urn:reserved:rule"),
    ];
    w.set(&rules);
    for fact in &facts[1..] {
        denied(w.write(&[facts[0], *fact], &[]).await);
    }
    w.set(&admin);
    let tip = w.write(&facts, &[]).await.unwrap();
    w.set(&rules);
    let rows = w
        .state
        .graph
        .read()
        .await
        .find(TriplePattern::any())
        .unwrap();
    let plain = rows
        .iter()
        .find(|r| r.subject.as_name() == Some("urn:a") && r.predicate.as_str() == "urn:title")
        .unwrap()
        .id();
    for row in &rows {
        if row.id() != plain {
            denied(w.write(&[], &[&row.id()]).await);
            denied(w.write(&[], &[&plain, &row.id()]).await);
        }
    }
    let graph = w.state.graph.read().await;
    assert_eq!(graph.count(), facts.len());
    assert_eq!(graph.dag_store().unwrap().tips().unwrap()[0].to_hex(), tip);
    drop(graph);
    w.set(&admin);
    let ids: Vec<_> = rows.iter().map(|r| r.id()).collect();
    w.write(&[], &ids.iter().collect::<Vec<_>>()).await.unwrap();
    assert_eq!(w.state.graph.read().await.count(), 0);
}

#[tokio::test]
async fn only_the_registered_and_bound_signer_can_write() {
    let w = Writer::new();
    let rules = w.rules(json!({"actions":["insert"],"subject_prefix":"*","predicate":"*"}));
    let facts = [("urn:team:a", "urn:title")];
    let mut other = rules.clone();
    other["bindings"][0]["account"] = json!("bob");
    w.set(&other);
    denied(w.write(&facts, &[]).await);
    other["bindings"][0]["account"] = json!("alice");
    other["bindings"][0]["key"] = json!(DagSigningKey::generate().public_key_hex());
    w.set(&other);
    denied(w.write(&facts, &[]).await);
    w.set(&rules);
    let mut forged = w.signed(&facts, &[]).await;
    forged.actor.signature[0] ^= 1;
    assert!(
        commit_with_files(&w.state, forged, &w.registry, Some(&w.policy))
            .await
            .is_err()
    );
    fs::write(&w.registry, "{}").unwrap();
    denied(w.write(&facts, &[]).await);
    assert_eq!(w.state.graph.read().await.count(), 0);
}

#[tokio::test]
async fn missing_or_broken_policy_never_grants_legacy_access() {
    let w = Writer::new();
    let facts = [("urn:team:a", "urn:title")];
    denied(w.write(&facts, &[]).await);
    fs::write(&w.policy, "{").unwrap();
    denied(w.write(&facts, &[]).await);
    let rules = w.rules(json!({"actions":["insert"],"subject_prefix":"*","predicate":"*"}));
    for (field, bad) in [
        ("version", json!(2)),
        ("bindings", json!([])),
        ("extra", json!(true)),
        ("roles", json!([rules["roles"][0], rules["roles"][0]])),
        (
            "bindings",
            json!([rules["bindings"][0], rules["bindings"][0]]),
        ),
        ("schema_prefixes", json!([""])),
    ] {
        let mut broken = rules.clone();
        broken[field] = bad;
        w.set(&broken);
        denied(w.write(&facts, &[]).await);
    }
    for (key, bad) in [
        ("actions", json!(["insert", "drop"])),
        ("actions", json!(["insert", "insert"])),
        ("predicate", json!("")),
        ("subject_prefix", json!("")),
        ("schema", json!("true")),
        ("typo", json!(false)),
    ] {
        let mut broken = rules.clone();
        let mut invalid_grant = rules["roles"][0]["grants"][0].clone();
        invalid_grant[key] = bad;
        broken["roles"][0]["grants"]
            .as_array_mut()
            .unwrap()
            .push(invalid_grant);
        w.set(&broken);
        denied(w.write(&facts, &[]).await);
    }
    let mut broken = rules.clone();
    broken["bindings"][0]["roles"] = json!(["editor", "missing"]);
    w.set(&broken);
    denied(w.write(&facts, &[]).await);
    let mut oversized = rules.to_string();
    oversized.push_str(&" ".repeat(1024 * 1024));
    fs::write(&w.policy, oversized).unwrap();
    denied(w.write(&facts, &[]).await);
    let change = w.signed(&facts, &[]).await;
    assert!(commit_with_files(
        &w.state,
        change,
        &w.registry,
        Some(Path::new("relative.json"))
    )
    .await
    .is_err());
    let change = w.signed(&facts, &[]).await;
    let _ = commit_with_files(&w.state, change, &w.registry, None)
        .await
        .unwrap();
    assert_eq!(w.state.graph.read().await.count(), 1);
}
