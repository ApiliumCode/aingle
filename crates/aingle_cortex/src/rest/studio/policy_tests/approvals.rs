// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: MPL-2.0

use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use ed25519_dalek::{Signer, SigningKey};

fn pin(byte: u8) -> String {
    hex::encode(
        SigningKey::from_bytes(&[byte; 32])
            .verifying_key()
            .to_bytes(),
    )
}

fn row(subject: &str, predicate: &str, object: Value) -> TripleInsertPayload {
    TripleInsertPayload {
        subject: subject.into(),
        predicate: predicate.into(),
        object,
        provenance: None,
    }
}

fn approval(grant: &Value) -> TripleInsertPayload {
    row(
        &format!(
            "urn:aingle:approval:v1:{}",
            grant["scope"].as_str().unwrap()
        ),
        "urn:aingle:approval:v1:grant",
        json!(grant.to_string()),
    )
}

fn event(
    source: &str,
    feed: &str,
    signer: u8,
    link: &str,
    target: &str,
) -> Vec<TripleInsertPayload> {
    let subject = format!("urn:aingle:event:v1:{source}:r1");
    let agent = format!("urn:aingle:observer:{source}:{feed}");
    let predicate = format!("urn:aingle:relation:v1:{link}");
    let raw = serde_json::to_vec(&json!({
        "source":source, "id":"r1", "agent":agent, "kind":"fact", "summary":"payment",
        "occurredAt":"2026-12-29T11:00:00Z", "relations":[{"predicate":predicate,"object":target}]
    }))
    .unwrap();
    let proof = SigningKey::from_bytes(&[signer; 32])
        .sign(&[b"aingle-connect-v1\n".as_slice(), &raw].concat());
    let mut rows = vec![row(&subject, &predicate, json!({"node":target}))];
    for (field, object) in [
        ("agent", json!({"node":agent})),
        ("kind", json!("fact")),
        ("summary", json!("payment")),
        ("occurredAt", json!("2026-12-29T11:00:00Z")),
        ("producer", json!(pin(signer))),
        ("proof", json!(hex::encode(proof.to_bytes()))),
        ("digest", json!(blake3::hash(&raw).to_hex().as_str())),
        ("body00", json!(STANDARD.encode(raw))),
    ] {
        rows.push(row(
            &subject,
            &format!("urn:aingle:decision:v1:{field}"),
            object,
        ));
    }
    rows
}

impl Writer {
    async fn submit(
        &self,
        account: &str,
        key: &DagSigningKey,
        rows: &[TripleInsertPayload],
        remove: &[&TripleId],
    ) -> Result<String> {
        let change = self.signed_rows(account, key, rows.to_vec(), remove).await;
        commit_with_files(&self.state, change, &self.registry, None)
            .await
            .map(|v| v.0)
    }
}

#[tokio::test]
async fn shared_links_require_one_immutable_operator_approval() {
    // Configure the real Studio writer without changing any parallel test's environment.
    if std::env::var_os("AINGLE_TEST_APPROVAL").is_none() {
        // Test-only re-exec of this Cargo test binary to isolate the Studio writer environment.
        // nosemgrep: rust.lang.security.current-exe.current-exe
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                &format!(
                    "{}::shared_links_require_one_immutable_operator_approval",
                    module_path!().split_once("::").unwrap().1
                ),
            ])
            .env("AINGLE_TEST_APPROVAL", "1")
            .env("AINGLE_CONNECT_ACCOUNT", "connect")
            .env(
                "AINGLE_CONNECT_SOURCES",
                json!({"bank":pin(1),"shop":pin(2),"other":pin(3)}).to_string(),
            )
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
    let w = Writer::new();
    let connector = DagSigningKey::generate();
    fs::write(
        &w.registry,
        json!({"alice":w.user.public_key_hex(),"connect":connector.public_key_hex(),"alias":connector.public_key_hex()}).to_string(),
    )
    .unwrap();
    let scope = "a".repeat(64);
    let grant = json!({
        "version":1,"scope":scope,"project":w.state.dag_signing_key.as_ref().unwrap().public_key_hex(),
        "left":{"source":"bank","feed":"transfers","producer":pin(1),"field":"account_id","predicate":"paidBy","entity":"Account"},
        "right":{"source":"shop","feed":"orders","producer":pin(2),"field":"accountId","predicate":"customer","entity":"Account"}
    });
    let grant_row = approval(&grant);
    let target = format!("urn:aingle:shared:v1:{scope}:Account:{}", "b".repeat(64));
    let bank = event("bank", "transfers", 1, "paidBy", &target);
    denied(w.submit("connect", &connector, &bank, &[]).await);
    denied(
        w.submit("connect", &connector, std::slice::from_ref(&grant_row), &[])
            .await,
    );
    for (account, key) in [("alias", &connector), ("unknown", &w.user)] {
        denied(
            w.submit(account, key, std::slice::from_ref(&grant_row), &[])
                .await,
        );
    }
    let mut unsigned = w
        .signed_rows("alice", &w.user, vec![grant_row.clone()], &[])
        .await;
    unsigned.actor.signature[0] ^= 1;
    assert!(commit_with_files(&w.state, unsigned, &w.registry, None)
        .await
        .is_err());
    let mut mismatch = grant_row.clone();
    mismatch.subject = format!("urn:aingle:approval:v1:{}", "e".repeat(64));
    let mut unknown = grant.clone();
    unknown["right"]["extra"] = json!(true);
    let mut positional = grant.clone();
    positional["left"] = json!([
        "bank",
        "transfers",
        pin(1),
        "account_id",
        "paidBy",
        "Account"
    ]);
    let tuple = json!([1, scope, grant["project"], grant["left"], grant["right"]]);
    for bad in [
        approval(&positional),
        row(
            &grant_row.subject,
            &grant_row.predicate,
            json!(tuple.to_string()),
        ),
        mismatch,
        approval(&unknown),
        row(
            &grant_row.subject,
            "urn:not-grant",
            grant_row.object.clone(),
        ),
        row(
            &grant_row.subject,
            &grant_row.predicate,
            json!({"node":"urn:reference"}),
        ),
    ] {
        denied(w.submit("alice", &w.user, &[bad], &[]).await);
    }
    let other = row("urn:other", "urn:name", json!("example"));
    denied(
        w.submit("alice", &w.user, &[other.clone(), grant_row.clone()], &[])
            .await,
    );
    w.submit("alice", &w.user, &[other], &[]).await.unwrap();
    let id = w
        .state
        .graph
        .read()
        .await
        .find(TriplePattern::any())
        .unwrap()[0]
        .id();
    denied(
        w.submit("alice", &w.user, std::slice::from_ref(&grant_row), &[&id])
            .await,
    );
    for (path, value) in [
        ("/version", json!(2)),
        ("/project", json!(pin(3))),
        ("/scope", json!("A".repeat(64))),
        ("/right/producer", json!(pin(3))),
        ("/left/feed", json!("orders")),
        ("/left/field", json!("not valid")),
        ("/left/entity", json!("Customer")),
        ("/right/predicate", json!("urn:bad")),
    ] {
        let mut bad = grant.clone();
        *bad.pointer_mut(path).unwrap() = value;
        denied(w.submit("alice", &w.user, &[approval(&bad)], &[]).await);
    }
    let roles = |role: &str| {
        fs::write(
            &w.registry,
            json!({"version":2,"accounts":{
                "alice":{"key":w.user.public_key_hex(),"role":role},
                "connect":{"key":connector.public_key_hex(),"role":"connect"}
            }})
            .to_string(),
        )
        .unwrap();
    };
    roles("editor");
    denied(
        w.submit("alice", &w.user, std::slice::from_ref(&grant_row), &[])
            .await,
    );
    roles("approver");
    denied(
        w.submit(
            "alice",
            &w.user,
            &[row("urn:other", "urn:edit", json!("x"))],
            &[],
        )
        .await,
    );
    let mut local = grant.clone();
    local["scope"] = json!("c".repeat(64));
    local["right"]["producer"] = json!(pin(1));
    local["right"]["source"] = json!("bank");
    w.submit("alice", &w.user, &[approval(&local)], &[])
        .await
        .unwrap();
    w.submit("alice", &w.user, std::slice::from_ref(&grant_row), &[])
        .await
        .unwrap();
    let id = w
        .state
        .graph
        .read()
        .await
        .find(TriplePattern::subject(aingle_graph::NodeId::named(
            &grant_row.subject,
        )))
        .unwrap()[0]
        .id();
    let mut override_grant = grant.clone();
    override_grant["left"]["predicate"] = json!("replacement");
    denied(
        w.submit("alice", &w.user, &[approval(&override_grant)], &[])
            .await,
    );
    denied(w.submit("alice", &w.user, &[grant_row], &[]).await);
    denied(w.submit("alice", &w.user, &[], &[&id]).await);
    for bad in [
        event("bank", "orders", 1, "paidBy", &target),
        event("bank", "transfers", 1, "customer", &target),
        event("bank", "transfers", 2, "paidBy", &target),
        event("other", "transfers", 3, "paidBy", &target),
        event(
            "bank",
            "transfers",
            1,
            "paidBy",
            &target.replace("Account", "Customer"),
        ),
        event(
            "bank",
            "transfers",
            1,
            "paidBy",
            &target.replace(&scope, &"c".repeat(64)),
        ),
        event(
            "bank",
            "transfers",
            1,
            "paidBy",
            &target.replace(&"b".repeat(64), &"B".repeat(64)),
        ),
        event("bank", "transfers", 1, "paidBy", &format!("{target}:extra")),
    ] {
        denied(w.submit("connect", &connector, &bad, &[]).await);
    }
    let mut altered = bank.clone();
    altered[0].object = json!({"node":target.replace(&"b".repeat(64),&"d".repeat(64))});
    denied(w.submit("connect", &connector, &altered, &[]).await);
    let mut forged = bank.clone();
    forged
        .iter_mut()
        .find(|r| r.predicate.ends_with(":proof"))
        .unwrap()
        .object = json!("0".repeat(128));
    denied(w.submit("connect", &connector, &forged, &[]).await);
    w.submit("connect", &connector, &bank, &[]).await.unwrap();
    // A forged proposal never reserves the subject. A successful write
    // must reserve it even for a different, valid producer-signed body.
    let changed = event(
        "bank",
        "transfers",
        1,
        "paidBy",
        &target.replace(&"b".repeat(64), &"d".repeat(64)),
    );
    denied(w.submit("connect", &connector, &changed, &[]).await);
    // Cold start with no materialized postings. Rebuild both the write-once
    // check and the grant from the verified tip, then authorize the other side.
    *w.state.studio_temporal.lock().await = temporal::Index::default();
    denied(w.submit("connect", &connector, &changed, &[]).await);
    w.submit(
        "connect",
        &connector,
        &event("shop", "orders", 2, "customer", &target),
        &[],
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn ordinary_revisions_cannot_forge_shared_links_in_either_direction() {
    let w = Writer::new();
    let target = format!(
        "urn:aingle:shared:v1:{}:Account:{}",
        "a".repeat(64),
        "b".repeat(64)
    );
    let predicate = "urn:aingle:relation:v1:paidBy";
    for bad in [
        row("urn:invoice", predicate, json!({"node":target})),
        row("urn:invoice", "urn:other", json!({"node":target})),
        row(&target, predicate, json!({"node":"urn:invoice"})),
    ] {
        denied(w.submit("alice", &w.user, &[bad], &[]).await);
    }
    // A literal mentioning the identifier is not an edge.
    w.submit(
        "alice",
        &w.user,
        &[row("urn:invoice", "urn:comment", json!(target))],
        &[],
    )
    .await
    .unwrap();
}
