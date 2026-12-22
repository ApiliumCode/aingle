// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Raw storage records captured with bincode 2.0.1 before the codec migration.
use aingle_graph::{NodeId, Predicate, Triple, Value};

#[test]
fn legacy_storage_records_round_trip_byte_for_byte() {
    let node = NodeId::Blank(65_536);
    let value = Value::integer(-4321);
    let mut triple = Triple::new(node.clone(), Predicate::named("urn:reading"), value.clone());
    triple.meta.created_at = "2024-02-29T11:22:33.123456789Z".parse().unwrap();
    let node_bytes = b"\x02\xfc\x00\x00\x01\x00";
    let value_bytes = b"\x02\xfb\xc1\x21";
    let triple_bytes = b"\x02\xfc\x00\x00\x01\x00\x0burn:reading\x02\xfb\xc1\x21\
                         \x1e2024-02-29T11:22:33.123456789Z\x00\x00\x00\x00\x00\x00";

    assert_eq!(node.to_bytes(), node_bytes);
    assert_eq!(NodeId::from_storage_bytes(node_bytes), Some(node));
    assert_eq!(value.to_bytes(), value_bytes);
    assert_eq!(Value::from_bytes(value_bytes), Some(value));
    assert_eq!(triple.to_bytes(), triple_bytes);
    let restored = Triple::from_bytes(triple_bytes).unwrap();
    assert_eq!(restored, triple);
    assert_eq!(restored.to_bytes(), triple_bytes);
}
