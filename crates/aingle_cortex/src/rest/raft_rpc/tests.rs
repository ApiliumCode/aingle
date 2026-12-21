// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

use super::*;
use aingle_raft::network::{RaftMessage, SnapshotHeader};
use aingle_raft::state_machine::ClusterSnapshot;
use openraft::alias::{EntryOf, SnapshotMetaOf, VoteOf};
use openraft::entry::RaftEntry;
use openraft::vote::{leader_id_adv::CommittedLeaderId, RaftLeaderId};
use serde_json::json;

#[test]
fn ballot_requires_a_single_object_and_a_valid_term() {
    let mut vote = openraft::raft::VoteRequest::<C>::new(VoteOf::<C>::new(2, 1), None);
    let valid = serde_json::to_vec(&vote).unwrap();
    assert_eq!(input::vote(&valid).unwrap(), vote);
    assert!(input::vote(&[valid.as_slice(), b"{}"].concat()).is_err());
    let mut extra = serde_json::to_value(&vote).unwrap();
    extra["entries"] = json!([]);
    assert!(input::vote(&serde_json::to_vec(&extra).unwrap()).is_err());
    vote.last_log_id = Some(openraft::LogId::new(CommittedLeaderId::new(3, 1), 1));
    assert!(input::vote(&serde_json::to_vec(&vote).unwrap()).is_err());
}

#[test]
fn ballots_preserve_the_authorizing_leader_for_transfers() {
    let mut vote = openraft::raft::VoteRequest::<C>::new(VoteOf::<C>::new(3, 2), None);
    vote.leadership_transfer_from = Some(VoteOf::<C>::new_committed(2, 1));
    assert_eq!(
        input::vote(&serde_json::to_vec(&vote).unwrap()).unwrap(),
        vote
    );
    vote.leadership_transfer_from = Some(VoteOf::<C>::new(2, 1));
    assert!(input::vote(&serde_json::to_vec(&vote).unwrap()).is_err());
    vote.leadership_transfer_from = Some(VoteOf::<C>::new_committed(4, 1));
    assert!(input::vote(&serde_json::to_vec(&vote).unwrap()).is_err());
}

#[test]
fn heartbeats_and_contiguous_logs_round_trip_but_gaps_are_rejected() {
    let id = |index| openraft::LogId::new(CommittedLeaderId::new(2, 1), index);
    let mut request = openraft::raft::AppendEntriesRequest::<C> {
        vote: VoteOf::<C>::new_committed(2, 1),
        prev_log_id: Some(id(8)),
        entries: vec![],
        leader_commit: Some(id(8)),
    };
    let parse = |r: &_| input::append(&serde_json::to_vec(r).unwrap());
    assert!(parse(&request).unwrap().entries.is_empty());
    request.entries.push(EntryOf::<C>::new_blank(id(9)));
    assert_eq!(parse(&request).unwrap().entries.len(), 1);
    request.entries.push(EntryOf::<C>::new_blank(id(11)));
    assert!(parse(&request).is_err());
    request.prev_log_id = Some(id(u64::MAX));
    assert!(parse(&request).is_err());
}

fn chunk(id: &str, offset: usize, total: usize, data: &[u8]) -> Vec<u8> {
    serde_json::to_vec(&RaftMessage::SnapshotChunk {
        snapshot_id: id.into(),
        offset: offset as u64,
        total_size: total as u64,
        is_final: offset.checked_add(data.len()) == Some(total),
        data: data.to_vec(),
    })
    .unwrap()
}

#[test]
fn chunk_limits_apply_to_decoded_and_declared_sizes() {
    let data = vec![255; input::CHUNK_BYTES];
    assert!(input::chunk(&chunk("max", 0, data.len(), &data)).is_ok());
    assert!(input::chunk(&chunk(
        "oversize",
        0,
        input::CHUNK_BYTES + 1,
        &vec![1; input::CHUNK_BYTES + 1]
    ))
    .is_err());
    assert!(input::chunk(&chunk("large", 0, input::MAX_SNAPSHOT_BYTES + 1, b"x")).is_err());
    assert!(input::chunk(&chunk("overflow", usize::MAX, 1, b"x")).is_err());
    assert!(input::chunk(&chunk("", 0, 1, b"x")).is_err());
    assert!(input::chunk(&chunk(&"x".repeat(257), 0, 1, b"x")).is_err());
}

#[test]
fn reservations_are_shared_per_router_and_expire() {
    let pool = SnapshotBuffers::default();
    let first = input::chunk(&chunk("a", 0, input::MAX_SNAPSHOT_BYTES, b"a")).unwrap();
    let second = input::chunk(&chunk("b", 0, 2, b"b")).unwrap();
    assert!(pool.accept(&first).unwrap().is_none());
    assert!(matches!(
        pool.clone().accept(&second),
        Err(Error::RateLimitExceeded(_))
    ));
    assert!(SnapshotBuffers::default().accept(&second).is_ok());
    pool.0.lock().unwrap().get_mut("a").unwrap().created -= BUFFER_TTL;
    assert!(pool.accept(&second).unwrap().is_none());
    let final_chunk = input::chunk(&chunk("b", 1, 2, b"c")).unwrap();
    assert_eq!(pool.accept(&final_chunk).unwrap().unwrap(), b"bc");
    assert!(pool.0.lock().unwrap().is_empty());
}

#[test]
fn direct_and_reassembled_snapshots_require_consistent_state() {
    let mut meta = SnapshotHeader::from(SnapshotMetaOf::<C>::default());
    assert_eq!(meta.snapshot_id, "snap-0-0");
    let vote = VoteOf::<C>::new_committed(1, 1);
    let state = ClusterSnapshot::empty();
    let envelope = |meta: &SnapshotHeader, data: &[u8]| {
        serde_json::to_vec(&json!({"vote":vote,"meta":meta,"data":data})).unwrap()
    };
    let data = state.to_bytes().unwrap();
    let message = envelope(&meta, &data);
    assert!(input::snapshot(&message, input::MIB).is_ok());
    let mut missing_id = serde_json::from_slice::<serde_json::Value>(&message).unwrap();
    missing_id["meta"]["snapshot_id"] = json!("");
    assert!(input::snapshot(&serde_json::to_vec(&missing_id).unwrap(), input::MIB).is_err());
    let pool = SnapshotBuffers::default();
    let (a, b) = message.split_at(message.len() / 2);
    assert!(pool
        .accept(&input::chunk(&chunk("s", 0, message.len(), a)).unwrap())
        .unwrap()
        .is_none());
    let complete = pool
        .accept(&input::chunk(&chunk("s", a.len(), message.len(), b)).unwrap())
        .unwrap()
        .unwrap();
    let decoded = input::snapshot(&complete, input::MAX_SNAPSHOT_BYTES).unwrap();
    assert_eq!(decoded.data, data);
    assert!(input::snapshot(
        &envelope(&meta, &serde_json::to_vec(&state).unwrap()),
        input::MIB
    )
    .is_err());
    let mut changed: serde_json::Value = serde_json::from_slice(&data).unwrap();
    changed["ineru_ltm"] = json!([42]);
    assert!(input::snapshot(
        &envelope(&meta, &serde_json::to_vec(&changed).unwrap()),
        input::MIB
    )
    .is_err());
    meta.last_log_id = Some(openraft::LogId::new(CommittedLeaderId::new(1, 1), 1));
    assert!(input::snapshot(&envelope(&meta, &data), input::MIB).is_err());
}
