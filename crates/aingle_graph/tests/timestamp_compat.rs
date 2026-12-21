// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Signed actions and binary triple metadata captured from aingle_graph 0.10.0.
#![cfg(feature = "dag-sign")]

use aingle_graph::{
    dag::{DagAction, DagVerifyingKey},
    TripleMeta,
};

#[test]
fn signed_v010_history_and_binary_metadata_are_byte_stable() {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/dag-v010.json")).unwrap();
    let key = DagVerifyingKey::from_hex(fixture["public_key"].as_str().unwrap()).unwrap();
    let mut parents = Vec::new();
    for case in fixture["cases"].as_array().unwrap() {
        let wire = case["action"].as_str().unwrap().as_bytes();
        let action = DagAction::from_bytes(wire).unwrap();
        assert_eq!(action.parents, parents);
        assert_eq!(action.to_bytes(), wire);
        assert_eq!(action.timestamp.to_rfc3339(), case["canonical_timestamp"]);
        assert_eq!(action.compute_hash().to_hex(), case["hash"]);
        assert!(key.verify(&action).unwrap());
        parents = vec![action.compute_hash()];

        let bytes: Vec<u8> = serde_json::from_value(case["metadata"].clone()).unwrap();
        let config = bincode::config::standard();
        let (meta, used): (TripleMeta, _) =
            bincode::serde::decode_from_slice(&bytes, config).unwrap();
        assert_eq!(used, bytes.len());
        assert_eq!(meta.created_at, action.timestamp);
        assert_eq!(bincode::serde::encode_to_vec(meta, config).unwrap(), bytes);
    }
}
