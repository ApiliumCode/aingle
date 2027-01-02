// Copyright 2019-2027 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: MPL-2.0

use super::*;

fn target_policy(w: &Writer) -> Value {
    let mut rules = w.rules(json!({
        "effect":"allow", "actions":["insert","remove"],
        "subject_prefix":"urn:team:", "predicate":"urn:owns",
        "object":{"node_prefix":"urn:asset:"}
    }));
    rules["version"] = json!(2);
    rules["roles"].as_array_mut().unwrap().push(json!({
        "name":"restricted", "grants":[{
            "effect":"deny","actions":["insert","remove"],
            "subject_prefix":"*","predicate":"*",
            "object":{"node_prefix":"urn:asset:private:"}
        }]
    }));
    rules["bindings"][0]["roles"] = json!(["editor", "restricted"]);
    rules
}

fn fact(object: Value) -> TripleInsertPayload {
    TripleInsertPayload {
        subject: "urn:team:ops".into(),
        predicate: "urn:owns".into(),
        object,
        provenance: None,
    }
}

async fn apply(w: &Writer, rows: Vec<TripleInsertPayload>, remove: &[&TripleId]) -> Result<String> {
    let change = w.signed_rows("alice", &w.user, rows, remove).await;
    commit_with_files(&w.state, change, &w.registry, Some(&w.policy))
        .await
        .map(|v| v.0)
}

#[tokio::test]
async fn destination_grants_distinguish_named_nodes_from_literal_lookalikes() {
    let w = Writer::new();
    let mut rules = target_policy(&w);
    w.set(&rules);
    let insert = |v| apply(&w, vec![fact(v)], &[]);
    denied(insert(json!("urn:asset:42")).await);
    denied(insert(json!({"node":"urn:assetX:42"})).await);
    insert(json!({"node":"urn:asset:42"})).await.unwrap();
    rules["roles"][0]["grants"][0]["object"] = json!("literal");
    w.set(&rules);
    denied(insert(json!({"node":"urn:asset:43"})).await);
    insert(json!("urn:asset:43")).await.unwrap();
    assert_eq!(w.state.graph.read().await.count(), 2);
}

#[tokio::test]
async fn deny_wins_across_roles_and_aborts_mixed_replacements_at_the_old_tip() {
    let w = Writer::new();
    let mut rules = target_policy(&w);
    rules["roles"][0]["grants"][0]["object"] = json!("any");
    rules["roles"][1]["grants"][0]["actions"] = json!(["remove"]);
    w.set(&rules);
    let restricted = || fact(json!({"node":"urn:asset:private:1"}));
    let ordinary = || fact(json!({"node":"urn:asset:1"}));
    let tip = apply(&w, vec![restricted()], &[]).await.unwrap();
    let id = w
        .state
        .graph
        .read()
        .await
        .find(TriplePattern::any())
        .unwrap()[0]
        .id();
    denied(apply(&w, vec![ordinary()], &[&id]).await);
    rules["roles"][1]["grants"][0]["actions"] = json!(["insert"]);
    for _ in 0..2 {
        rules["roles"].as_array_mut().unwrap().reverse();
        w.set(&rules);
        let mut other = restricted();
        other.subject = "urn:team:other".into();
        denied(apply(&w, vec![ordinary(), other], &[&id]).await);
        let graph = w.state.graph.read().await;
        assert_eq!(graph.count(), 1);
        assert!(graph.get(&id).unwrap().is_some());
        assert_eq!(graph.dag_store().unwrap().tips().unwrap()[0].to_hex(), tip);
    }
    apply(&w, vec![ordinary()], &[&id]).await.unwrap();
}

#[tokio::test]
async fn v2_requires_explicit_complete_rules_and_preserves_schema_protection() {
    let w = Writer::new();
    let mut rules = target_policy(&w);
    let allow = &mut rules["roles"][0]["grants"][0];
    allow["object"] = json!("any");
    allow["predicate"] = json!("*");
    let plain = [("urn:team:t", "urn:name")];
    let schema = [("urn:team:t", "urn:aingle:studio:shacl")];
    for (field, invalid) in [
        ("object", json!(null)),
        ("object", json!("*")),
        ("effect", json!("grant")),
        ("object", json!({"node_prefix":""})),
        ("object", json!({"node_prefix":"*"})),
        ("object", json!({"node_prefix":"urn:*"})),
        ("effect", json!(null)),
    ] {
        let mut bad = rules.clone();
        bad["roles"][1]["grants"][0][field] = invalid;
        w.set(&bad);
        denied(w.write(&plain, &[]).await);
    }
    for field in ["object", "effect"] {
        let mut bad = rules.clone();
        bad["roles"][1]["grants"][0]
            .as_object_mut()
            .unwrap()
            .remove(field);
        w.set(&bad);
        denied(w.write(&plain, &[]).await);
    }
    let mut old = rules.clone();
    old["version"] = json!(1);
    w.set(&old);
    denied(w.write(&plain, &[]).await);
    w.set(&rules);
    denied(w.write(&schema, &[]).await);
    rules["roles"][0]["grants"][0]["schema"] = json!(true);
    rules["roles"][1]["grants"][0]["object"] = json!("any");
    w.set(&rules);
    denied(w.write(&schema, &[]).await);
    rules["roles"][1]["grants"][0]["actions"] = json!(["remove"]);
    w.set(&rules);
    w.write(&schema, &[]).await.unwrap();
}

#[tokio::test]
async fn audit_fingerprint_follows_the_policy_snapshot_for_one_revision() {
    let w = Writer::new();
    let rules = target_policy(&w);
    w.set(&rules);
    let change = w.signed(&[("urn:team:ops", "urn:name")], &[]).await;
    let first = policy::Permissions::load(&w.policy, &change.actor).unwrap();
    let expected = blake3::hash(&fs::read(&w.policy).unwrap());
    w.set(&w.rules(json!({"actions":["insert"],"subject_prefix":"*","predicate":"*"})));
    let second = policy::Permissions::load(&w.policy, &change.actor).unwrap();
    assert_eq!(first.fingerprint, expected);
    assert_ne!(second.fingerprint, first.fingerprint);
}
