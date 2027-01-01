// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: MPL-2.0

use super::*;
use aingle_graph::dag::DagSigningKey;
use serde_json::{json, Value};
use std::fs;

mod analytics;
mod collection;
mod grants;
mod ha_tests;
mod pages;
mod reasoning;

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
        let mut graph = GraphDB::studio_writer(dir.path().join("graph").to_str().unwrap()).unwrap();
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
        let insert: Vec<_> = insert
            .iter()
            .map(|&(s, p)| TripleInsertPayload {
                subject: s.into(),
                predicate: p.into(),
                object: json!("value"),
                provenance: None,
            })
            .collect();
        self.signed_rows("alice", &self.user, insert, remove).await
    }

    async fn signed_rows(
        &self,
        account: &str,
        key: &DagSigningKey,
        insert: Vec<TripleInsertPayload>,
        remove: &[&TripleId],
    ) -> Change {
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
        if !insert.is_empty() {
            ops.push(DagPayload::TripleInsert {
                triples: insert.clone(),
            });
        }
        let mut actor = UserProof {
            account: account.into(),
            key: key.public_key_hex(),
            signature: vec![],
        };
        let node = self.state.dag_signing_key.as_ref().unwrap().verifying_key();
        actor.signature = key.sign_hash(&actor.challenge(&node, parent, &ops).unwrap());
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

async fn temporal_query(w: &Writer, cache: &temporal::Cache, query: Value) -> Result<Value> {
    let request = serde_json::from_value(query).map_err(|_| invalid())?;
    temporal::query(
        State(w.state.clone()),
        axum::Extension(cache.clone()),
        Json(request),
    )
    .await
    .map(|response| response.0)
}

#[tokio::test]
async fn editable_pages_pin_order_total_and_origin_across_signed_retractions() {
    let w = Writer::new();
    w.set(&w.rules(json!({"actions":["insert","remove"],"subject_prefix":"*","predicate":"*"})));
    let cache = temporal::Cache::default();
    let root = w
        .state
        .graph
        .read()
        .await
        .dag_store()
        .unwrap()
        .tips()
        .unwrap()[0]
        .to_hex();
    let frame = |base: &str, target: &str, offset: usize, limit: usize| json!({"op":"frame","base":base,"target":target,"offset":offset,"limit":limit});
    let genesis = temporal_query(&w, &cache, json!({"op":"frame","base":root,"target":root}))
        .await
        .unwrap();
    assert_eq!(genesis["paged"], true);
    assert_eq!(genesis["total"], 0);
    assert_eq!(genesis["estimatedBytes"], 0);
    assert_eq!(genesis["next"], Value::Null);
    let first = w
        .write(
            &[("urn:z", "urn:p"), ("urn:a", "urn:p"), ("urn:b", "urn:p")],
            &[],
        )
        .await
        .unwrap();
    let page = temporal_query(&w, &cache, frame(&first, &first, 0, 2))
        .await
        .unwrap();
    assert_eq!(page["total"], 3);
    assert_eq!(page["next"], 2);
    assert_eq!(page["rows"][0]["subject"], "urn:z");
    assert_eq!(page["rows"][1]["subject"], "urn:a");
    assert_eq!(page["rows"][1]["origin"], first);
    let removed = TripleId::from_hex(page["rows"][0]["id"].as_str().unwrap()).unwrap();
    let next = w.write(&[("urn:c", "urn:p")], &[&removed]).await.unwrap();
    assert!(temporal_query(&w, &cache, frame(&first, &first, 2, 2))
        .await
        .is_err());
    let old = temporal_query(&w, &cache, frame(&next, &first, 2, 2))
        .await
        .unwrap();
    assert_eq!(old["rows"][0]["subject"], "urn:b");
    assert_eq!(old["next"], Value::Null);
    assert_eq!(old["estimatedBytes"], page["estimatedBytes"]);
    let live = temporal_query(&w, &cache, frame(&next, &next, 1, 2))
        .await
        .unwrap();
    assert_eq!(live["rows"][0]["subject"], "urn:b");
    assert_eq!(live["rows"][1]["origin"], next);
    assert_eq!(live["next"], Value::Null);
    for limit in [0, 513] {
        assert!(temporal_query(&w, &cache, frame(&next, &next, 0, limit))
            .await
            .is_err());
    }
    assert!(temporal_query(
        &w,
        &cache,
        json!({"op":"frame","base":next,"target":next,"offset":1})
    )
    .await
    .is_err());
}

#[tokio::test]
async fn editable_reader_queued_behind_a_commit_rejects_the_old_cursor() {
    let w = Writer::new();
    w.set(&w.rules(json!({"actions":["insert","remove"],"subject_prefix":"*","predicate":"*"})));
    let cache = temporal::Cache::default();
    let base = w
        .write(&[("urn:a", "urn:p"), ("urn:b", "urn:p")], &[])
        .await
        .unwrap();
    let page = temporal_query(
        &w,
        &cache,
        json!({"op":"frame", "base":base, "target":base, "limit":1}),
    )
    .await
    .unwrap();
    let id = TripleId::from_hex(page["rows"][0]["id"].as_str().unwrap()).unwrap();
    let change = w.signed(&[("urn:c", "urn:p")], &[&id]).await;

    // Queue the write first on Tokio's fair RwLock. This interleaving is
    // deterministic without a timer or a test-only hook in the handler.
    let hold = w.state.graph.read().await;
    let writer = commit_with_files(&w.state, change, &w.registry, Some(&w.policy));
    let reader = temporal_query(
        &w,
        &cache,
        json!({
            "op":"frame","base":base,"target":base,"limit":1,"offset":page["next"]
        }),
    );
    tokio::pin!(writer, reader);
    assert!(futures::poll!(&mut writer).is_pending());
    assert!(futures::poll!(&mut reader).is_pending());
    drop(hold);
    let (result, stale_page) = tokio::join!(writer, reader);
    let tip = result.unwrap().0;
    assert!(matches!(stale_page, Err(Error::InvalidInput(_))));
    let stale_preview = json!({"op":"preview","base":base,"remove":[],
        "insert":[{"subject":"urn:d","predicate":"urn:p","object":"valid"}]});
    assert!(temporal_query(&w, &cache, stale_preview).await.is_err());
    for (target, expected) in [(&base, "urn:b"), (&tip, "urn:c")] {
        let frame = temporal_query(
            &w,
            &cache,
            json!({
                "op":"frame","base":tip,"target":target,"limit":1,"offset":1
            }),
        )
        .await
        .unwrap();
        assert_eq!(frame["rows"][0]["subject"], expected);
    }
}

#[tokio::test]
async fn editable_preview_rejects_a_mixed_batch_above_the_commit_limit() {
    let w = Writer::new();
    let change = w.signed(&[("urn:a", "urn:p")], &[]).await;
    let base = commit_with_files(&w.state, change, &w.registry, None)
        .await
        .unwrap()
        .0;
    let cache = temporal::Cache::default();
    let frame = temporal_query(&w, &cache, json!({"op":"frame","base":base,"target":base}))
        .await
        .unwrap();
    let request = temporal::Query::Preview {
        base,
        insert: (0..50_000)
            .map(|i| TripleInsertPayload {
                subject: "urn:b".into(),
                predicate: "urn:p".into(),
                object: json!(i.to_string()),
                provenance: None,
            })
            .collect(),
        remove: vec![frame["rows"][0]["id"].as_str().unwrap().into()],
    };
    let result = temporal::query(
        State(w.state.clone()),
        axum::Extension(cache),
        Json(request),
    )
    .await;
    assert!(matches!(result, Err(Error::InvalidInput(_))));
}

#[tokio::test]
async fn editable_preview_checks_global_labels_shapes_and_exact_replacements_without_writes() {
    let w = Writer::new();
    let label = "http://www.w3.org/2000/01/rdf-schema#label";
    w.set(&w.rules(
        json!({"actions":["insert","remove"],"subject_prefix":"*","predicate":"*","schema":true}),
    ));
    let cache = temporal::Cache::default();
    let base = w
        .write(&[("urn:z", "urn:p"), ("urn:a", label)], &[])
        .await
        .unwrap();
    let page = temporal_query(&w, &cache, json!({"op":"frame","base":base,"target":base}))
        .await
        .unwrap();
    let label_id = &page["rows"][1]["id"];
    let preview = |insert: Value, remove: Value| json!({"op":"preview","base":base,"insert":insert,"remove":remove});
    let renamed = json!({"subject":"urn:a","predicate":label,"object":"new name"});
    let unchanged = json!({"subject":"urn:z","predicate":"urn:p","object":"value"});
    let conflict = temporal_query(&w, &cache, preview(json!([renamed]), json!([])))
        .await
        .unwrap();
    assert_eq!(conflict["labelConflict"], true);
    let plan = temporal_query(
        &w,
        &cache,
        preview(json!([unchanged, renamed, renamed]), json!([label_id])),
    )
    .await
    .unwrap();
    assert_eq!(plan["labelConflict"], false);
    assert_eq!(plan["total"], 2);
    assert_eq!(plan["hasShapes"], false);
    assert_eq!(plan["duplicates"], 2);
    assert_eq!(plan["addIndices"], json!([1]));
    assert_eq!(plan["add"], json!([renamed]));
    assert_eq!(plan["remove"][0]["id"], *label_id);
    assert_eq!(plan["remove"][0]["object"], "value");
    assert_eq!(
        plan["estimatedBytes"].as_u64().unwrap(),
        page["estimatedBytes"].as_u64().unwrap() + 3
    );
    let shape = json!({"subject":"urn:x","predicate":"urn:aingle:studio:shacl","object":"Turtle"});
    let schema = temporal_query(&w, &cache, preview(json!([shape]), json!([])))
        .await
        .unwrap();
    assert_eq!(schema["hasShapes"], true);
    let noop = temporal_query(
        &w,
        &cache,
        preview(json!([unchanged]), json!([page["rows"][0]["id"]])),
    )
    .await
    .unwrap();
    assert_eq!(noop["remove"], json!([]));
    assert_eq!(noop["add"], json!([]));
    let mut sourced = renamed.clone();
    sourced["provenance"] =
        json!({"source_path":"data.csv","line_start":2,"line_end":3,"content_hash":"a".repeat(64)});
    let valid = temporal_query(&w, &cache, preview(json!([sourced]), json!([label_id])))
        .await
        .unwrap();
    assert_eq!(valid["add"][0], sourced);
    sourced["provenance"]["line_end"] = json!(1);
    assert!(
        temporal_query(&w, &cache, preview(json!([sourced]), json!([label_id])))
            .await
            .is_err()
    );
    assert!(
        temporal_query(&w, &cache, preview(json!([]), json!([label_id, label_id])))
            .await
            .is_err()
    );
    assert!(
        temporal_query(&w, &cache, preview(json!([]), json!(["0".repeat(64)])))
            .await
            .is_err()
    );
    assert_eq!(
        w.state
            .graph
            .read()
            .await
            .dag_store()
            .unwrap()
            .action_count(),
        2
    );
}

#[tokio::test]
async fn editable_retry_rejects_replayed_or_altered_signatures() {
    let w = Writer::new();
    let original = w.signed(&[("urn:z", "urn:p")], &[]).await;
    let retry = w.signed(&[("urn:z", "urn:p")], &[]).await;
    let mut altered = w.signed(&[("urn:z", "urn:p")], &[]).await;
    altered.insert[0].object = json!("tampered");
    let tip = commit_with_files(&w.state, original, &w.registry, None)
        .await
        .unwrap()
        .0;
    assert!(commit_with_files(&w.state, altered, &w.registry, None)
        .await
        .is_err());
    assert!(commit_with_files(&w.state, retry, &w.registry, None)
        .await
        .is_err());
    assert_eq!(
        w.state
            .graph
            .read()
            .await
            .dag_store()
            .unwrap()
            .tips()
            .unwrap()[0]
            .to_hex(),
        tip
    );
    assert_eq!(
        w.state
            .graph
            .read()
            .await
            .dag_store()
            .unwrap()
            .action_count(),
        2
    );
}

async fn studio_api(router: &Router, path: &str, body: Option<&Value>) -> (StatusCode, Value) {
    use tower::ServiceExt;
    let request = axum::http::Request::builder()
        .uri(format!("/api/v1/{path}"))
        .method(if body.is_some() { "POST" } else { "GET" })
        .header("x-aingle-studio-token", "test")
        .header("content-type", "application/json")
        .body(axum::body::Body::from(
            body.map(|b| b.to_string()).unwrap_or_default(),
        ))
        .unwrap();
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn per_action_backup_authenticates_the_head_and_restores_only_in_order() {
    let w = Writer::new();
    w.set(&w.rules(json!({"actions":["insert","remove"],"subject_prefix":"*","predicate":"*"})));
    let change = w.signed(&[("urn:a", "urn:p")], &[]).await;
    let root = change.base.clone();
    let first = commit_with_files(&w.state, change, &w.registry, None)
        .await
        .unwrap()
        .0;
    let old = w
        .state
        .graph
        .read()
        .await
        .find(TriplePattern::any())
        .unwrap()[0]
        .id();
    let tip = w.write(&[("urn:b", "urn:p")], &[&old]).await.unwrap();
    let signer = w.state.dag_signing_key.as_ref().unwrap().public_key_hex();
    let live = router(w.state.clone(), "test".into(), false);
    let status = json!({"signer":signer,"tip":tip,"actions":3,"count":1});
    assert_eq!(
        studio_api(&live, "studio/recovery", None).await,
        (StatusCode::OK, status.clone())
    );
    assert_eq!(studio_api(&live, "studio/verified-tip", None).await.1, tip);
    let frame = studio_api(
        &live,
        "studio/temporal",
        Some(&json!({"op":"frame","base":tip,"target":tip})),
    )
    .await
    .1;
    assert_eq!(frame["maxEditableFacts"], 10_000_000);
    assert_eq!(frame["archiveByAction"], true);
    let old_archive = studio_api(&live, "studio/archive", None).await.1;
    let mut records = Vec::new();
    for (i, hash) in [&root, &first, &tip].into_iter().enumerate() {
        let path = format!("studio/archive/{hash}?base={tip}");
        let (code, record) = studio_api(&live, &path, None).await;
        assert_eq!(code, StatusCode::OK);
        assert_eq!(
            record,
            json!({"format":"aingle-studio-action-v1","hash":hash,"signer":signer,"action":old_archive["actions"][i]})
        );
        assert_eq!(
            studio_api(&live, "studio/check/action", Some(&record))
                .await
                .1,
            *hash
        );
        records.push(record);
    }
    assert_eq!(
        studio_api(&live, &format!("studio/archive/{first}?base={first}"), None)
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        studio_api(&live, "studio/restore/action", Some(&records[0]))
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    let dir = tempfile::tempdir().unwrap();
    let mut copy =
        AppState::with_graph(GraphDB::studio_writer(dir.path().to_str().unwrap()).unwrap());
    copy.graph
        .read()
        .await
        .dag_store()
        .unwrap()
        .init_or_migrate(0)
        .unwrap();
    copy.dag_restore_key = w.state.dag_verifying_key();
    let staging = router(copy.clone(), "test".into(), true);
    let post = "studio/restore/action";
    assert_eq!(
        studio_api(&staging, post, Some(&records[1])).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(studio_api(&staging, post, Some(&records[0])).await.1, root);
    assert_eq!(
        studio_api(&staging, post, Some(&records[2])).await.0,
        StatusCode::BAD_REQUEST
    );
    let mut forged = records[1].clone();
    forged["action"]["seq"] = json!(9);
    for (app, path) in [(&live, "studio/check/action"), (&staging, post)] {
        assert_eq!(
            studio_api(app, path, Some(&forged)).await.0,
            StatusCode::BAD_REQUEST
        );
    }
    let mut other = records[1].clone();
    other["signer"] = json!(DagSigningKey::generate().public_key_hex());
    assert_eq!(
        studio_api(&staging, post, Some(&other)).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(studio_api(&staging, post, Some(&records[1])).await.1, first);
    assert_eq!(
        studio_api(&staging, post, Some(&records[1])).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(studio_api(&staging, post, Some(&records[2])).await.1, tip);
    assert!(copy.dag_signing_key.is_none());
    let reopened = router(copy, "test".into(), true);
    let impact = json!({"op":"impact","base":tip,"target":first,"subject":"urn:a"});
    let expected = studio_api(&live, "studio/temporal", Some(&impact)).await;
    assert_eq!(expected.0, StatusCode::OK);
    assert_eq!(expected.1["signer"], signer);
    assert_eq!(
        studio_api(&reopened, "studio/temporal", Some(&impact)).await,
        expected
    );
    for denied in [
        json!({"op":"frame","base":tip,"target":first}),
        json!({"op":"preview","base":tip,"insert":[],"remove":[]}),
        json!({"op":"memory","base":tip,"target":first,"subject":"urn:a"}),
        json!({"op":"compare","base":tip,"from":first,"to":tip}),
        json!({"op":"slice","base":tip,"target":tip,"subjects":[]}),
        json!({"op":"lineage","base":tip,"target":tip,"id":"x"}),
        json!({"op":"resolve","base":tip,"target":tip,"fact":{"subject":"urn:a","predicate":"urn:p","object":"v"}}),
    ] {
        assert_eq!(
            studio_api(&reopened, "studio/temporal", Some(&denied))
                .await
                .0,
            StatusCode::FORBIDDEN,
            "{denied}"
        );
    }
    assert_eq!(
        studio_api(&reopened, post, Some(&records[0])).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        studio_api(&reopened, "studio/recovery", None).await,
        (StatusCode::OK, status)
    );
}

mod approvals;

#[tokio::test]
async fn project_roles_are_checked_at_commit_and_cannot_widen_policy() {
    let w = Writer::new();
    let register = |role: &str| {
        fs::write(
            &w.registry,
            json!({"version":2, "accounts":{
                "alice":{"key":w.user.public_key_hex(),"role":role}
            }})
            .to_string(),
        )
        .unwrap();
    };
    w.set(
        &w.rules(
            json!({"actions":["insert"],"subject_prefix":"urn:team:","predicate":"urn:title"}),
        ),
    );
    let binding = json!({"key":w.user.public_key_hex(),"role":"editor"});
    for malformed in [
        format!(r#"[2,{{"alice":{binding}}}]"#),
        format!(r#"{{"version":2,"accounts":{{"alice":{binding},"alice":{binding}}}}}"#),
        format!(r#"{{"version":2,"accounts":{{"alice":{binding},"bob":{binding}}}}}"#),
    ] {
        fs::write(&w.registry, &malformed).unwrap();
        assert!(
            w.write(&[("urn:team:alice", "urn:title")], &[])
                .await
                .is_err(),
            "{malformed}"
        );
    }
    register("editor");
    let pending = w.signed(&[("urn:team:alice", "urn:title")], &[]).await;
    register("reader");
    assert!(commit_with_files(&w.state, pending, &w.registry, None)
        .await
        .is_err());
    for role in ["reader", "approver", "connect", "admin"] {
        register(role);
        assert!(w
            .write(&[("urn:team:alice", "urn:title")], &[])
            .await
            .is_err());
    }
    for role in ["editor", "maintainer"] {
        register(role);
        denied(w.write(&[("urn:other:alice", "urn:title")], &[]).await);
        w.write(&[(&format!("urn:team:{role}"), "urn:title")], &[])
            .await
            .unwrap();
    }
    let id = w
        .state
        .graph
        .read()
        .await
        .find(TriplePattern::any())
        .unwrap()[0]
        .id();
    for role in ["reader", "approver", "connect"] {
        register(role);
        let change = w.signed(&[], &[&id]).await;
        assert!(commit_with_files(&w.state, change, &w.registry, None)
            .await
            .is_err());
    }
    register("editor");
    let change = w.signed(&[], &[&id]).await;
    let _ = commit_with_files(&w.state, change, &w.registry, None)
        .await
        .unwrap();
}
