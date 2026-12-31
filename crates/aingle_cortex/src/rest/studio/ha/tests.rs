// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: MPL-2.0

use super::*;

fn primary(root: &Path, key: &DagVerifyingKey) -> GraphDB {
    let mut graph = GraphDB::studio_writer(root.join("primary").to_str().unwrap()).unwrap();
    graph.dag_store().unwrap().init_or_migrate(0).unwrap();
    graph.require_user_revisions(key).unwrap();
    graph
}

fn next(graph: &GraphDB, node: &DagSigningKey, subject: &str) -> DagAction {
    let actor = DagSigningKey::generate();
    let mut proof = UserProof {
        account: "alice".into(),
        key: actor.public_key_hex(),
        signature: vec![],
    };
    let parent = head(graph).unwrap();
    let ops = vec![DagPayload::TripleInsert {
        triples: vec![TripleInsertPayload {
            subject: subject.into(),
            predicate: "urn:p".into(),
            object: serde_json::json!("value"),
            provenance: None,
        }],
    }];
    proof.signature = actor.sign_hash(
        &proof
            .challenge(&node.verifying_key(), parent, &ops)
            .unwrap(),
    );
    let mut action = DagAction {
        parents: vec![parent],
        author: proof.author(),
        seq: graph.dag_store().unwrap().action_count() as u64,
        timestamp: aingle_time::Timestamp::now(),
        payload: proof.attach(ops).unwrap(),
        signature: None,
    };
    node.sign(&mut action);
    action
}

#[test]
fn ha_crash_after_replica_flush_recovers_exact_action() {
    const CHILD: &str = "AINGLE_TEST_HA_CRASH_DIR";
    let node = DagSigningKey::from_seed(&[19; 32]);
    let key = node.verifying_key();
    if let Some(dir) = std::env::var_os(CHILD) {
        let root = PathBuf::from(dir);
        let mut writer = primary(&root, &key);
        let mut peer =
            Standby::open(&mut writer, &key, &root.join("primary"), &root.join("peer")).unwrap();
        let action = next(&writer, &node, "urn:durable");
        let hash = peer.graph.commit_revision(&action, &key).unwrap();
        fs::write(root.join("expected"), hash.to_hex()).unwrap();
        // Exit with live DB handles, between the exact two storage transactions.
        std::process::exit(83);
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    // Test-only re-exec of this Cargo test binary to simulate a crash with live DB handles.
    // nosemgrep: rust.lang.security.current-exe.current-exe
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            &format!(
                "{}::ha_crash_after_replica_flush_recovers_exact_action",
                module_path!().split_once("::").unwrap().1
            ),
        ])
        .env(CHILD, root)
        .status()
        .unwrap();
    assert_eq!(result.code(), Some(83));
    let mut writer = primary(root, &key);
    assert_eq!(writer.count(), 0);
    let mut peer =
        Standby::open(&mut writer, &key, &root.join("primary"), &root.join("peer")).unwrap();
    let expected = fs::read_to_string(root.join("expected")).unwrap();
    assert_eq!(head(&writer).unwrap().to_hex(), expected);
    assert_eq!(writer.count(), 1);
    let action = next(&writer, &node, "urn:next");
    let hash = peer.commit(&mut writer, action, &node).unwrap();
    assert_eq!(head(&peer.graph).unwrap(), hash);
    assert_eq!(
        recovery::verify_graph(&writer, &key).unwrap().tip,
        hash.to_hex()
    );
}

#[test]
fn ha_different_signed_branches_never_merge() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let node = DagSigningKey::generate();
    let key = node.verifying_key();
    let mut writer = primary(root, &key);
    let mut peer =
        Standby::open(&mut writer, &key, &root.join("primary"), &root.join("peer")).unwrap();
    let a = next(&writer, &node, "urn:a");
    let b = next(&writer, &node, "urn:b");
    let original = writer.commit_revision(&a, &key).unwrap();
    let alternate = peer.graph.commit_revision(&b, &key).unwrap();
    assert!(replay(&peer.graph, &mut writer, &key).is_err());
    assert_eq!(head(&writer).unwrap(), original);
    assert_eq!(head(&peer.graph).unwrap(), alternate);
    assert!(!peer.available(original));
    assert!(peer
        .graph
        .pin_studio_pair(false, writer.studio_pair().unwrap().unwrap().1)
        .is_err());
}
