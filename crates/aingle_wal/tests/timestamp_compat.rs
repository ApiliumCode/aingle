// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Raw entries captured from the WAL shipped with AIngle 0.10.0.
use aingle_wal::WalEntry;

#[test]
fn v010_log_retains_wire_bytes_and_hash_chain() {
    let entries: Vec<String> =
        serde_json::from_str(include_str!("fixtures/wal-v010.json")).unwrap();
    let mut prev = [0; 32];
    for wire in entries {
        let entry: WalEntry = serde_json::from_str(&wire).unwrap();
        assert_eq!(entry.prev_hash, prev);
        assert_eq!(serde_json::to_string(&entry).unwrap(), wire);
        assert_eq!(
            entry.hash,
            WalEntry::compute_hash(entry.seq, &entry.timestamp, &entry.kind, &prev)
        );
        prev = entry.hash;
    }
}
