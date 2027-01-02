// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: MPL-2.0

//! One signed change against a single expected tip on a shared Sled database.
use super::*;
use crate::{dag::DagVerifyingKey, Error, GraphDB, Predicate, Result, Triple, TripleId};
use sled::transaction::{ConflictableTransactionError, Transactional};

fn storage(e: impl std::fmt::Display) -> Error {
    Error::Storage(e.to_string())
}

const WITNESS_GROUP: &[u8] = b"_witness_group_v1";
const STUDIO_PAIR: &[u8] = b"_studio_pair_v1";

// Walk newest first. Only the last signed operation on each ID
// determines membership. Keep no action payloads across iterations.
#[derive(Default)]
struct Live {
    seen: HashMap<TripleId, bool>,
    count: usize,
}

impl Live {
    fn visit(&mut self, payload: &DagPayload) -> Result<()> {
        match payload {
            DagPayload::Batch { ops } => {
                for op in ops.iter().rev() {
                    self.visit(op)?;
                }
            }
            DagPayload::TripleInsert { triples } => {
                for row in triples {
                    if !row.object.is_string()
                        && !row.object.as_object().is_some_and(|o| {
                            o.len() == 1 && o.get("node").is_some_and(serde_json::Value::is_string)
                        })
                    {
                        return Err(storage("Unsupported Studio object"));
                    }
                    let id = TripleId::new(compute_triple_id_from_payload(row));
                    if let std::collections::hash_map::Entry::Vacant(slot) = self.seen.entry(id) {
                        slot.insert(true);
                        self.count += 1;
                    }
                }
            }
            DagPayload::TripleDelete { triple_ids, .. } => {
                for raw in triple_ids {
                    self.seen.entry(TripleId::new(*raw)).or_insert(false);
                }
            }
            DagPayload::Custom { .. } | DagPayload::Noop => {}
            _ => return Err(storage("Unsupported Studio revision")),
        }
        Ok(())
    }
}

impl GraphDB {
    /// Maximum live rows in a Studio workspace. History is never pruned to fit.
    pub const MAX_STUDIO_FACTS: usize = 10_000_000;

    /// Fingerprint the persisted, sealed Studio journal under the writer's
    /// read lock. A signed derived index can compare this with the exact bytes
    /// it replayed. This does not replace checking the history or live set.
    pub fn studio_journal_digest(
        &self,
        key: &DagVerifyingKey,
        tip: DagActionHash,
    ) -> Result<[u8; 32]> {
        let dag = self
            .dag_store
            .as_ref()
            .ok_or_else(|| storage("Missing DAG"))?;
        if !dag.compact
            || dag.tips()? != [tip]
            || dag.backend.get(TIPS_KEY)?.as_deref() != Some(&tip.0[..])
            || dag
                .backend
                .get(crate::backends::REVISION_SIGNER)?
                .as_deref()
                != Some(&key.as_bytes()[..])
            || dag.backend.get(b"_user_required")?.as_deref() != Some(&[1][..])
        {
            return Err(storage("Unexpected Studio revision seal or tip"));
        }
        let mut hasher = blake3::Hasher::new_derive_key("AIngle Studio sealed journal v1");
        let mut count = 0;
        // The compact writer uses Sled's ordered scan. Include both keys and
        // values, with explicit record boundaries, one borrowed batch at a time.
        dag.backend.visit_prefix(ACTION_PREFIX, &mut |k, v| {
            if k.len() != ACTION_PREFIX.len() + 32 {
                return Err(storage("Malformed Studio action key"));
            }
            hasher.update(k);
            hasher.update(&(v.len() as u64).to_be_bytes());
            hasher.update(v);
            count += 1;
            Ok(())
        })?;
        if count != dag.action_count() {
            return Err(storage("Unexpected Studio action count"));
        }
        Ok(*hasher.finalize().as_bytes())
    }

    /// Bounded compatibility listing on the private Studio transport.
    /// The temporal endpoint provides revision-pinned pages in signed order.
    pub fn studio_page(
        &self,
        pattern: &crate::TriplePattern,
        offset: usize,
        limit: usize,
    ) -> Result<Option<(Vec<Triple>, usize)>> {
        if !self.dag_store.as_ref().is_some_and(|dag| dag.compact) {
            return Ok(None);
        }
        if limit > 50_000 {
            return Err(storage("Use paged Studio reads"));
        }
        self.store.scan_page(pattern, offset, limit).map(Some)
    }

    /// Check every persisted key against its decoded triple and a verified
    /// live set. Ordered iteration avoids millions of random disk reads.
    fn verify_live_ids(
        &self,
        expected: usize,
        mut contains: impl FnMut(&TripleId) -> bool,
    ) -> Result<()> {
        let mut count = 0;
        if let Some(sled) = self
            .store
            .backend_as_any()
            .downcast_ref::<crate::SledBackend>()
        {
            sled.scan(|key, bytes| {
                let triple =
                    Triple::from_bytes(bytes).ok_or_else(|| storage("Unreadable triple"))?;
                let id = triple.id();
                if key != id.as_bytes() || !contains(&id) {
                    return Err(storage("Invalid materialized triple"));
                }
                count += 1;
                Ok(())
            })?;
        } else {
            for triple in self.find(crate::TriplePattern::any())? {
                if !contains(&triple.id()) {
                    return Err(storage("Unexpected triple"));
                }
                count += 1;
            }
        }
        if count != expected {
            return Err(storage("Incomplete materialized graph"));
        }
        Ok(())
    }

    /// Persistent Studio pairing. The role byte prevents opening the replica
    /// as a standalone writer even when both Sled directories are moved.
    pub fn studio_pair(&self) -> Result<Option<(bool, [u8; 32])>> {
        let Some(dag) = self.dag_store.as_ref() else {
            return Ok(None);
        };
        let Some(pin) = dag.backend.get(STUDIO_PAIR)? else {
            return Ok(None);
        };
        match pin.as_slice() {
            [role @ (0 | 1), id @ ..] if id.len() == 32 => {
                Ok(Some((*role == 1, id.try_into().expect("checked length"))))
            }
            _ => Err(storage("Malformed Studio pairing")),
        }
    }

    /// Bind one sealed graph to its peer and role, without modifying a DAG action.
    pub fn pin_studio_pair(&mut self, standby: bool, id: [u8; 32]) -> Result<()> {
        let mut pin = [0; 33];
        pin[0] = u8::from(standby);
        pin[1..].copy_from_slice(&id);
        self.pin_revision_policy(STUDIO_PAIR, &pin)
    }

    /// Retrieve the immutable group policy independently of the peer journals.
    pub fn witness_group_pin(&self) -> Result<Option<[u8; 32]>> {
        let Some(dag) = self.dag_store.as_ref() else {
            return Ok(None);
        };
        dag.backend
            .get(WITNESS_GROUP)?
            .map(|pin| {
                pin.try_into()
                    .map_err(|_| storage("Malformed witness group pin"))
            })
            .transpose()
    }

    /// Enroll a sealed single-writer graph once. Missing external journals
    /// must never look like a new enrollment on the next boot.
    pub fn pin_witness_group(&mut self, policy: [u8; 32]) -> Result<()> {
        self.pin_revision_policy(WITNESS_GROUP, &policy)
    }

    fn pin_revision_policy(&mut self, name: &[u8], policy: &[u8]) -> Result<()> {
        let (db, _) = self.store.revision_parts()?;
        let log = db.open_tree("dag").map_err(storage)?;
        log.transaction(|history| {
            if history.get(crate::backends::REVISION_SIGNER)?.is_none()
                || history.get(b"_user_required")?.is_none()
                || history.get(name)?.is_some_and(|pin| pin.as_ref() != policy)
            {
                return Err(ConflictableTransactionError::Abort(
                    "Missing seal or incompatible revision policy",
                ));
            }
            history.insert(name, policy)?;
            Ok(())
        })
        .map_err(storage)?;
        db.flush().map_err(storage)?;
        Ok(())
    }

    /// Verify the signed chain and exact materialized live set on both
    /// ordinary and compact writers, without constructing a second graph.
    pub fn verify_studio_history(&self, key: &DagVerifyingKey) -> Result<DagActionHash> {
        let mut live = Live::default();
        let dag = self
            .dag_store
            .as_ref()
            .ok_or_else(|| storage("Missing DAG"))?;
        let tips = dag.tips()?;
        if tips.len() != 1 {
            return Err(storage("Expected a single history"));
        }
        // The sealed writer is linear. Walk the sole chain backwards and
        // release each payload before decoding the next large signed batch.
        let root = DagStore::new().init_or_migrate(0)?;
        let previous = tips[0];
        let mut cursor = previous;
        let mut child_seq = None;
        let mut legacy = false;
        let mut remaining = dag.action_count();
        loop {
            remaining = remaining
                .checked_sub(1)
                .ok_or_else(|| storage("Incomplete history"))?;
            let action = dag
                .get(&cursor)?
                .ok_or_else(|| storage("Missing revision"))?;
            if action.compute_hash() != cursor {
                return Err(storage("Invalid revision hash"));
            }
            if cursor == root {
                if remaining != 0 || action.signature.is_some() {
                    return Err(storage("Incomplete history"));
                }
                break;
            }
            if action.parents.len() != 1
                || action.seq == 0
                || child_seq.is_some_and(|seq| action.seq >= seq)
                || !key.verify(&action)?
            {
                return Err(storage("Invalid revision ancestry"));
            }
            let user = crate::dag::UserProof::verify_action(&action, key)?.is_some();
            if legacy && user {
                return Err(storage("Missing user signature"));
            }
            live.visit(&action.payload)?;
            child_seq = Some(action.seq);
            legacy = !user;
            cursor = action.parents[0];
        }
        if live.count != self.count() {
            return Err(storage("Invalid Studio cardinality"));
        }
        self.verify_live_ids(live.count, |id| live.seen.get(id) == Some(&true))?;
        Ok(previous)
    }

    /// Verify and seal a single-signer history before accepting writes.
    /// No API exists to remove this policy or reopen it in a less strict mode.
    pub fn require_user_revisions(&mut self, key: &DagVerifyingKey) -> Result<()> {
        let previous = self.verify_studio_history(key)?;
        let (db, _) = self.store.revision_parts()?;
        let log = db.open_tree("dag").map_err(storage)?;
        let signer = key.as_bytes();
        log.transaction(|history| {
            if history
                .get(crate::backends::REVISION_SIGNER)?
                .is_some_and(|s| s.as_ref() != signer)
                || history.get(TIPS_KEY)?.as_deref() != Some(previous.0.as_slice())
            {
                return Err(ConflictableTransactionError::Abort(
                    "Unexpected revision signer or tip",
                ));
            }
            history.insert(crate::backends::REVISION_SIGNER, signer.as_slice())?;
            history.insert(b"_user_required", &[1u8][..])?;
            Ok(())
        })
        .map_err(storage)?;
        db.flush().map_err(storage)?;
        Ok(())
    }

    /// Append a verified insert, retraction, or mixed revision to a local persistent graph.
    /// The signed payload is the only source of mutations. Both trees commit together,
    /// before the exclusively borrowed graph publishes its updated in-memory indexes.
    pub fn commit_revision(
        &mut self,
        action: &DagAction,
        key: &DagVerifyingKey,
    ) -> Result<DagActionHash> {
        let dag = self
            .dag_store
            .as_mut()
            .ok_or_else(|| storage("Missing DAG"))?;
        if action.parents.len() != 1 || action.parents != dag.tips()? || !key.verify(action)? {
            return Err(storage("Invalid signature or stale revision"));
        }
        let parent = action.parents[0];
        let previous = dag.get(&parent)?.ok_or_else(|| storage("Missing parent"))?;
        if action.seq <= previous.seq
            || previous.compute_hash() != parent
            || (!previous.is_genesis() && !key.verify(&previous)?)
        {
            return Err(storage("Invalid parent"));
        }
        let user = crate::dag::UserProof::verify_action(action, key)?;
        let ops = match &action.payload {
            DagPayload::Batch { ops } if user.is_some() => &ops[..ops.len() - 1],
            DagPayload::Batch { ops } => ops.as_slice(),
            op => std::slice::from_ref(op),
        };
        let mut seen = HashSet::new();
        let mut changes = vec![];
        for op in ops {
            match op {
                DagPayload::TripleInsert { triples } => {
                    for row in triples {
                        let triple = Triple::new(
                            NodeId::named(&row.subject),
                            Predicate::named(&row.predicate),
                            json_to_graph_value(&row.object),
                        );
                        let id = triple.id();
                        if !seen.insert(id.clone())
                            || self.store.get(&id)?.is_some()
                            || Triple::from_bytes(&triple.to_bytes()).is_none()
                        {
                            return Err(storage("Duplicate or unsupported triple"));
                        }
                        changes.push((id, triple, true));
                    }
                }
                DagPayload::TripleDelete {
                    triple_ids,
                    subjects,
                } if subjects.len() == triple_ids.len() => {
                    for (raw, subject) in triple_ids.iter().zip(subjects) {
                        let id = TripleId::new(*raw);
                        let old = self
                            .store
                            .get(&id)?
                            .ok_or_else(|| storage("Missing triple"))?;
                        if !seen.insert(id.clone())
                            || old.subject.as_name() != Some(subject.as_str())
                        {
                            return Err(storage("Invalid retraction"));
                        }
                        changes.push((id, old, false));
                    }
                }
                _ => return Err(storage("Unsupported revision operation")),
            }
        }
        if changes.is_empty() {
            return Err(storage("Empty revision"));
        }
        let inserted = changes.iter().filter(|(_, _, insert)| *insert).count();
        let deleted = changes.len() - inserted;
        if dag.compact
            && self
                .store
                .count()
                .saturating_sub(deleted)
                .saturating_add(inserted)
                > Self::MAX_STUDIO_FACTS
        {
            return Err(storage("Studio workspace capacity exceeded"));
        }
        let (db, index) = self.store.revision_parts()?;
        let data = db.open_tree("triples").map_err(storage)?;
        let log = db.open_tree("dag").map_err(storage)?;
        let hash = action.compute_hash();
        let author = (action.author.to_string(), action.seq);
        let authors = dag.author_index.get_mut().map_err(storage)?;
        let affected = dag.affected_index.get_mut().map_err(storage)?;
        let subjects = dag.subject_index.get_mut().map_err(storage)?;
        let tips = dag.tips.get_mut().map_err(storage)?;
        let count = dag.count.get_mut().map_err(storage)?;
        if authors
            .keys()
            .any(|(a, s)| a == &author.0 && *s >= action.seq)
        {
            return Err(storage("Non-monotonic author sequence"));
        }
        let mut writes = sled::Batch::default();
        for (id, triple, insert) in &changes {
            if *insert {
                writes.insert(id.as_bytes().as_slice(), triple.to_bytes());
            } else {
                writes.remove(id.as_bytes().as_slice());
            }
        }
        let signer = key.as_bytes();
        let key = action_key(&hash.0);
        let bytes = action.to_bytes();
        let parent_key = action_key(&parent.0);
        let parent_bytes = previous.to_bytes();
        let next = serialize_tips(&[hash.0]);
        (&data, &log)
            .transaction(|(triples, history)| {
                if history.get(TIPS_KEY)?.as_deref() != Some(parent.0.as_slice())
                    || history.get(&parent_key)?.as_deref() != Some(parent_bytes.as_slice())
                    || history.get(&key)?.is_some()
                {
                    return Err(ConflictableTransactionError::Abort(
                        "Stale or duplicate action",
                    ));
                }
                match history.get(crate::backends::REVISION_SIGNER)? {
                    Some(pin) if pin.as_ref() != signer => {
                        return Err(ConflictableTransactionError::Abort(
                            "Revision signer changed",
                        ));
                    }
                    None => {
                        history.insert(crate::backends::REVISION_SIGNER, signer.as_slice())?;
                    }
                    _ => {}
                }
                if user.is_some() {
                    history.insert(b"_user_required", &[1u8][..])?;
                } else if history.get(b"_user_required")?.is_some() {
                    return Err(ConflictableTransactionError::Abort(
                        "Missing individual signature",
                    ));
                }
                triples.apply_batch(&writes)?;
                history.insert(key.as_slice(), bytes.as_slice())?;
                history.insert(TIPS_KEY, next.as_slice())?;
                Ok(())
            })
            .map_err(storage)?;
        authors.insert(author, hash.0);
        if dag.compact {
            self.store.update_revision_count(inserted, deleted);
        } else {
            for (id, triple, insert) in changes {
                if insert {
                    index.insert(&triple, id);
                } else {
                    index.remove(&triple, &id);
                }
            }
            for id in extract_affected_triple_ids(&action.payload) {
                affected.entry(id).or_default().push(hash.0);
            }
            for id in extract_subject_hashes(&action.payload) {
                subjects.entry(id).or_default().push(hash.0);
            }
        }
        tips.advance(hash, &action.parents);
        *count += 1;
        db.flush().map_err(storage)?;
        Ok(hash)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dag::{DagSigningKey, TripleInsertPayload};
    use crate::{NodeId, Predicate, Triple, TriplePattern, Value};
    use aingle_time::Timestamp;

    // Sled background workers may briefly retain the file lock after drop.
    // Retry only that transient error on a test-owned path. Persistent locks,
    // corrupt storage and all revision policy failures must still fail the test.
    fn reopen<T>(mut open: impl FnMut() -> Result<T>) -> T {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            match open() {
                Err(Error::Storage(message))
                    if message.contains("could not acquire lock")
                        && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                result => return result.unwrap(),
            }
        }
    }

    #[test]
    fn sealed_journal_digest_checks_persisted_bytes_even_with_cached_tips() {
        let dir = tempfile::tempdir().unwrap();
        let mut graph = GraphDB::studio_writer(dir.path().to_str().unwrap()).unwrap();
        let tip = graph.dag_store().unwrap().init_or_migrate(0).unwrap();
        let key = DagSigningKey::generate().verifying_key();
        assert!(graph.studio_journal_digest(&key, tip).is_err());
        graph.require_user_revisions(&key).unwrap();
        let before = graph.studio_journal_digest(&key, tip).unwrap();
        let (db, _) = graph.store.revision_parts().unwrap();
        let raw = db.open_tree("dag").unwrap();
        raw.insert(action_key(&tip.0), b"altered").unwrap();
        assert_ne!(before, graph.studio_journal_digest(&key, tip).unwrap());
        raw.remove(action_key(&tip.0)).unwrap();
        assert!(graph.studio_journal_digest(&key, tip).is_err());
        raw.insert(TIPS_KEY, &[1u8; 32]).unwrap();
        assert_eq!(graph.dag_store().unwrap().tips().unwrap(), [tip]);
        assert!(graph.studio_journal_digest(&key, tip).is_err());
    }

    #[test]
    fn witness_membership_survives_reopen_and_cannot_be_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_str().unwrap();
        let mut graph = GraphDB::sled_with_dag(path).unwrap();
        graph.dag_store().unwrap().init_or_migrate(0).unwrap();
        assert_eq!(graph.witness_group_pin().unwrap(), None);
        assert!(graph.pin_witness_group([1; 32]).is_err());
        let signer = DagSigningKey::generate();
        graph
            .require_user_revisions(&signer.verifying_key())
            .unwrap();
        graph.pin_witness_group([1; 32]).unwrap();
        drop(graph);
        let mut graph = reopen(|| GraphDB::sled_with_dag(path));
        assert_eq!(graph.witness_group_pin().unwrap(), Some([1; 32]));
        assert!(graph.pin_witness_group([2; 32]).is_err());
        graph.pin_witness_group([1; 32]).unwrap();
    }

    #[test]
    fn sealing_at_genesis_persists_without_a_first_write() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_str().unwrap();
        let key = DagSigningKey::generate();
        let pk = key.verifying_key();
        let mut graph = GraphDB::sled_with_dag(path).unwrap();
        let root = graph.dag_store().unwrap().init_or_migrate(0).unwrap();
        graph.require_user_revisions(&pk).unwrap();
        drop(graph);
        let mut graph = reopen(|| GraphDB::sled_with_dag(path));
        assert!(graph
            .require_user_revisions(&DagSigningKey::generate().verifying_key())
            .is_err());
        let mut action = DagAction {
            author: NodeId::named("node:local"),
            parents: vec![root],
            seq: 1,
            timestamp: Timestamp::now(),
            payload: DagPayload::TripleInsert {
                triples: vec![TripleInsertPayload {
                    subject: "urn:a".into(),
                    predicate: "urn:p".into(),
                    object: serde_json::json!("value"),
                    provenance: None,
                }],
            },
            signature: None,
        };
        key.sign(&mut action);
        assert!(graph.commit_revision(&action, &pk).is_err());
        assert_eq!(graph.count(), 0);
        assert_eq!(graph.dag_store().unwrap().tips().unwrap(), vec![root]);
    }

    #[test]
    fn immutable_revision_store_rejects_bypasses_even_after_plain_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_str().unwrap();
        let key = DagSigningKey::generate();
        let pk = key.verifying_key();
        let mut graph = GraphDB::sled_with_dag(path).unwrap();
        let root = graph.dag_store().unwrap().init_or_migrate(0).unwrap();
        let mut a = DagAction {
            author: NodeId::named("node:local"),
            parents: vec![root],
            seq: 1,
            timestamp: Timestamp::now(),
            payload: DagPayload::TripleInsert {
                triples: vec![TripleInsertPayload {
                    subject: "urn:a".into(),
                    predicate: "urn:p".into(),
                    object: serde_json::json!("old"),
                    provenance: None,
                }],
            },
            signature: None,
        };
        key.sign(&mut a);
        let head = graph.commit_revision(&a, &pk).unwrap();
        let triple = graph.find(TriplePattern::any()).unwrap().pop().unwrap();
        let altered = Triple::new(
            NodeId::named("urn:a"),
            Predicate::named("urn:p"),
            Value::String("new".into()),
        );
        drop(graph);
        let plain = reopen(|| GraphDB::sled(path));
        assert!(plain.insert(altered.clone()).is_err());
        assert!(plain.insert_batch(vec![altered]).is_err());
        assert!(plain.delete(&triple.id()).is_err());
        assert!(plain.delete_by_subject_prefix("urn:").is_err());
        drop(plain);
        let graph = reopen(|| GraphDB::sled_with_dag(path));
        let dag = graph.dag_store().unwrap();
        assert!(dag.prune(&RetentionPolicy::KeepLast(0), false).is_err());
        assert!(dag.restore_tips(vec![root.0]).is_err());
        let mut forged = a.clone();
        forged.signature = None;
        assert!(dag.put(&forged).is_err());
        forged.seq = 2;
        assert!(dag.ingest(&forged).is_err());
        assert_eq!(dag.tips().unwrap(), vec![head]);
        assert_eq!(dag.get(&head).unwrap().unwrap().signature, a.signature);
        assert!(graph.get(&triple.id()).unwrap().is_some());
        assert_eq!(dag.action_count(), 2);
    }

    #[test]
    fn revisions_preserve_old_edges_and_reject_stale_tampered_or_partial_edits() {
        exercise_revisions(GraphDB::sled_with_dag);
    }

    #[test]
    fn studio_revisions_preserve_history_and_rebuild_after_reopen() {
        exercise_revisions(GraphDB::studio_writer);
    }

    fn exercise_revisions(open: fn(&str) -> Result<GraphDB>) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_str().unwrap();
        let mut graph = open(path).unwrap();
        let root = graph.dag_store().unwrap().init_or_migrate(0).unwrap();
        let key = DagSigningKey::generate();
        let pk = key.verifying_key();
        let make = |parent, seq, payload| {
            let mut action = DagAction {
                author: NodeId::named("node:local"),
                parents: vec![parent],
                seq,
                payload,
                timestamp: Timestamp::now(),
                signature: None,
            };
            key.sign(&mut action);
            action
        };
        let add = |name| DagPayload::TripleInsert {
            triples: vec![TripleInsertPayload {
                subject: "urn:a".into(),
                predicate: "urn:p".into(),
                object: serde_json::json!({"node": name}),
                provenance: None,
            }],
        };
        let first = make(root, 1, add("urn:b"));
        let h1 = graph.commit_revision(&first, &pk).unwrap();
        let id = Triple::new(
            NodeId::named("urn:a"),
            Predicate::named("urn:p"),
            Value::Node(NodeId::named("urn:b")),
        )
        .id();
        let remove = DagPayload::TripleDelete {
            triple_ids: vec![*id.as_bytes()],
            subjects: vec!["urn:a".into()],
        };
        assert!(graph
            .commit_revision(&make(root, 2, add("urn:c")), &pk)
            .is_err());
        let mut changed = make(h1, 2, add("urn:c"));
        changed.payload = add("urn:bad");
        assert!(graph.commit_revision(&changed, &pk).is_err());
        let invalid = make(
            h1,
            2,
            DagPayload::Batch {
                ops: vec![
                    add("urn:c"),
                    DagPayload::TripleDelete {
                        triple_ids: vec![[0; 32]],
                        subjects: vec!["urn:a".into()],
                    },
                ],
            },
        );
        assert!(graph.commit_revision(&invalid, &pk).is_err());
        assert_eq!(graph.count(), 1);
        assert!(graph.get(&id).unwrap().is_some());
        assert_eq!(graph.dag_store().unwrap().tips().unwrap(), vec![h1]);
        let mut stale_seq = make(h1, 1, add("urn:other"));
        stale_seq.author = NodeId::named("node:other");
        key.sign(&mut stale_seq);
        assert!(graph.commit_revision(&stale_seq, &pk).is_err());
        let edit = make(
            h1,
            2,
            DagPayload::Batch {
                ops: vec![remove, add("urn:c")],
            },
        );
        let h2 = graph.commit_revision(&edit, &pk).unwrap();
        assert_eq!(
            graph
                .dag_store()
                .unwrap()
                .history(id.as_bytes(), 10)
                .unwrap()
                .len(),
            2
        );
        drop(graph);
        let mut graph = reopen(|| open(path));
        assert!(graph
            .require_user_revisions(&DagSigningKey::generate().verifying_key())
            .is_err());
        graph.require_user_revisions(&pk).unwrap();
        assert_eq!(graph.dag_store().unwrap().tips().unwrap(), vec![h2]);
        assert_eq!(graph.dag_store().unwrap().action_count(), 3);
        assert_eq!(
            first.to_bytes(),
            graph
                .dag_store()
                .unwrap()
                .get(&h1)
                .unwrap()
                .unwrap()
                .to_bytes()
        );
        assert!(graph.dag_at(&h1).unwrap().0.get(&id).unwrap().is_some());
        assert!(graph.get(&id).unwrap().is_none());
        let current = graph.find(TriplePattern::any()).unwrap();
        assert_eq!(current.len(), 1);
        assert_eq!(graph.count(), 1);
        let expected = current[0].id();
        if let Some((page, n)) = graph.studio_page(&TriplePattern::any(), 1, 1).unwrap() {
            assert_eq!(n, 1);
            assert!(page.is_empty());
            assert!(graph.studio_page(&TriplePattern::any(), 0, 50_001).is_err());
        }
        graph.verify_live_ids(1, |id| id == &expected).unwrap();
        assert!(graph.verify_live_ids(2, |_| true).is_err());
        assert!(graph.verify_live_ids(1, |_| false).is_err());
        assert_eq!(
            graph
                .dag_store()
                .unwrap()
                .history(id.as_bytes(), 10)
                .unwrap()
                .len(),
            2
        );
        assert!(!graph
            .dag_store()
            .unwrap()
            .history_by_subject("urn:a", 10)
            .unwrap()
            .is_empty());
        assert_eq!(
            graph
                .find(TriplePattern::subject(NodeId::named("urn:a")))
                .unwrap()
                .len(),
            1
        );
        assert_eq!(current[0].object, Value::Node(NodeId::named("urn:c")));
        assert_eq!(
            graph
                .dag_at(&h2)
                .unwrap()
                .0
                .find(TriplePattern::any())
                .unwrap()[0]
                .id(),
            current[0].id()
        );
        // A substituted key and value are internally consistent but do
        // not match the signed log. Cardinality alone cannot detect this.
        drop(graph);
        let db = reopen(|| sled::open(path).map_err(storage));
        let data = db.open_tree("triples").unwrap();
        let impostor = Triple::new(
            NodeId::named("urn:a"),
            Predicate::named("urn:p"),
            Value::String("substitute".into()),
        );
        data.remove(expected.as_bytes()).unwrap();
        data.insert(impostor.id().as_bytes(), impostor.to_bytes())
            .unwrap();
        db.flush().unwrap();
        drop(data);
        drop(db);
        let mut corrupt = reopen(|| open(path));
        assert_eq!(corrupt.count(), 1);
        assert!(corrupt.verify_studio_history(&pk).is_err());
        assert!(corrupt.require_user_revisions(&pk).is_err());
    }
}
