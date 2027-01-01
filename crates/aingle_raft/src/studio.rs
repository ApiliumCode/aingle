// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: MPL-2.0

//! One Studio project per Raft group. Restore an authenticated local
//! checkpoint before OpenRaft replays the remaining committed log entries.
//! A returning voter may also pull a verified image from both live peers.
//! Keep all signed records and never accept a generic snapshot push.

mod checkpoint;
pub use checkpoint::transfer::{
    StateTransfer, TransferOutcome, TransferRequest, MAX_TRANSFER_BYTES,
};

use crate::{CortexResponse, CortexTypeConfig as C};
use aingle_graph::{
    dag::{DagAction, DagPayload, DagStore, DagVerifyingKey, UserProof},
    NodeId, Predicate, Triple, TripleId,
};
use aingle_wal::WalEntryKind;
use futures_util::StreamExt;
use openraft::{
    alias::{LogIdOf, SnapshotMetaOf, SnapshotOf, StoredMembershipOf},
    storage::{EntryResponder, RaftSnapshotBuilder, RaftStateMachine},
    EntryPayload, StoredMembership,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::HashMap, io, io::Cursor, sync::Arc};
use tokio::sync::RwLock;

/// Typed wire command shared by HTTP admission and deterministic WAL replay.
/// Its fields remain private so callers cannot bypass the admission rules.
#[derive(Deserialize)]
pub struct StudioCommand {
    project: String,
    signer: String,
    binding: String,
    epoch: u64,
    tip: String,
    actions: u64,
    #[serde(flatten)]
    operation: Operation,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "lowercase", deny_unknown_fields)]
enum Operation {
    Init {
        record: Record,
        final_tip: String,
        final_actions: u64,
    },
    Import {
        record: Record,
    },
    Claim {
        owner: String,
    },
    Reserve {
        owner: String,
        reservation: String,
    },
    // Recovery requires the same old owner and reservation. The operator
    // must physically fence the former writer before requesting recovery.
    #[serde(alias = "recover")]
    Publish {
        owner: String,
        reservation: String,
        // Missing must never be treated as an explicit cancellation.
        #[serde(deserialize_with = "Option::deserialize")]
        record: Option<Record>,
    },
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    format: String,
    signer: String,
    hash: String,
    action: DagAction,
}

/// In-memory projection of a single project's replicated journal.
pub struct StudioStateMachine {
    project: String,
    signer: String,
    binding: String,
    journal: RwLock<Journal>,
    persistence: Option<checkpoint::Persistence>,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    applied: Option<LogIdOf<C>>,
    membership: StoredMembershipOf<C>,
    epoch: u64,
    owner: Option<String>,
    reservation: Option<String>,
    import_target: Option<(String, u64)>,
    records: Vec<Arc<Record>>,
    user_required: bool,
    // Check that every accepted revision can be replayed by commit_revision.
    #[serde(with = "checkpoint::live_rows")]
    live: HashMap<TripleId, String>,
}

fn digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl StudioCommand {
    /// Check wire invariants before replication and identify the only operation
    /// that can consume a reservation. The state machine independently checks
    /// the current head, permissions and signed records at apply time.
    pub fn required_proof(&self) -> io::Result<Option<&str>> {
        let invalid = || io::Error::from(io::ErrorKind::InvalidInput);
        if self.project.is_empty()
            || self.project.len() > 80
            || !self
                .project
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
            || !digest(&self.signer)
            || !digest(&self.binding)
            || (self.actions == 0 && !self.tip.is_empty())
            || (self.actions != 0 && !digest(&self.tip))
        {
            return Err(invalid());
        }
        match &self.operation {
            Operation::Init {
                final_tip,
                final_actions,
                ..
            } if self.actions == 0
                && self.epoch == 0
                && *final_actions > 0
                && digest(final_tip) =>
            {
                Ok(None)
            }
            Operation::Import { .. } if self.epoch == 0 && self.actions != 0 => Ok(None),
            Operation::Claim { owner } if self.actions != 0 && digest(owner) => Ok(None),
            Operation::Reserve { owner, reservation }
            | Operation::Publish {
                owner, reservation, ..
            } if self.actions != 0 && self.epoch != 0 && digest(owner) && digest(reservation) => {
                Ok(matches!(&self.operation, Operation::Publish { .. })
                    .then_some(reservation.as_str()))
            }
            _ => Err(invalid()),
        }
    }
}

struct PageWriter<'a>(&'a mut Vec<u8>, usize);

impl io::Write for PageWriter<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let n = data.len().min(self.1.saturating_sub(self.0.len()));
        self.0.extend_from_slice(&data[..n]);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl StudioStateMachine {
    pub fn new(project: String, signer: String, binding: String) -> Self {
        Self {
            project,
            signer,
            binding,
            journal: RwLock::default(),
            persistence: None,
        }
    }

    /// The caller must pass a Raft read barrier for a linearizable read.
    pub async fn head(&self) -> Value {
        let j = self.journal.read().await;
        json!({
            "project": self.project, "signer": self.signer, "binding": self.binding,
            "epoch": j.epoch, "tip": j.tip(), "actions": j.records.len(),
            "owner": j.owner, "reservation": j.reservation,
            "final_tip": j.import_target.as_ref().map(|t| &t.0),
            "final_actions": j.import_target.as_ref().map(|t| t.1),
        })
    }

    /// One-based action ordinal, including deterministic genesis.
    /// Serialize the typed action directly. Passing through a JSON Value
    /// sorts struct fields and breaks byte-for-byte author proof replay.
    pub async fn record(&self, ordinal: u64) -> Option<Vec<u8>> {
        let index = usize::try_from(ordinal.checked_sub(1)?).ok()?;
        serde_json::to_vec(self.journal.read().await.records.get(index)?).ok()
    }

    /// One-based, byte- and count-bounded page for a caller that has passed
    /// a read barrier. Keep the typed field order used by individual proofs.
    pub async fn records(&self, first: u64, limit: usize, max_bytes: usize) -> io::Result<Vec<u8>> {
        if first == 0 || limit == 0 || max_bytes < 2 {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let start = usize::try_from(first - 1).unwrap_or(usize::MAX);
        let rows: Vec<_> = self
            .journal
            .read()
            .await
            .records
            .iter()
            .skip(start)
            .take(limit)
            .cloned()
            .collect();
        let mut page = vec![b'['];
        for row in rows {
            let len = page.len();
            if len > 1 {
                page.push(b',');
            }
            // Write directly to the response and reserve one byte for ']'.
            // The first row must fit, otherwise [] would suggest end of log.
            let mut writer = PageWriter(&mut page, max_bytes - 1);
            if let Err(e) = serde_json::to_writer(&mut writer, &row) {
                if e.io_error_kind() != Some(io::ErrorKind::WriteZero) {
                    return Err(e.into());
                }
                if len == 1 {
                    return Err(io::ErrorKind::InvalidInput.into());
                }
                page.truncate(len);
                break;
            }
        }
        page.push(b']');
        Ok(page)
    }

    // Invalid commands are deterministic no-ops, including on WAL replay.
    // Validate the entire transition before mutating any journal field.
    fn execute(&self, j: &mut Journal, kind: &WalEntryKind) -> Option<()> {
        let WalEntryKind::StudioCommand { json } = kind else {
            return None;
        };
        let cmd: StudioCommand = serde_json::from_str(json).ok()?;
        if cmd.project != self.project
            || cmd.signer != self.signer
            || cmd.binding != self.binding
            || cmd.epoch != j.epoch
            || cmd.tip != j.tip()
            || cmd.actions != j.records.len() as u64
        {
            return None;
        }

        match cmd.operation {
            Operation::Init {
                record,
                final_tip,
                final_actions,
            } => {
                if !j.records.is_empty()
                    || final_actions == 0
                    || !digest(&final_tip)
                    || (final_actions == 1) != (record.hash == final_tip)
                    || !record.action.is_genesis()
                    || record.action.signature.is_some()
                    || record.hash != DagStore::new().init_or_migrate(0).ok()?.to_hex()
                {
                    return None;
                }
                record.verify_hash(&self.signer)?;
                j.records.push(Arc::new(record));
                j.import_target = Some((final_tip, final_actions));
            }
            Operation::Import { record } => {
                let (tip, actions) = j.import_target.as_ref()?;
                if j.epoch != 0
                    || cmd.actions >= *actions
                    || (cmd.actions + 1 == *actions) != (record.hash == *tip)
                {
                    return None;
                }
                j.append(Arc::new(record), &self.signer)?;
            }
            Operation::Claim { owner } => {
                if j.records.is_empty()
                    || !digest(&owner)
                    || j.reservation.is_some()
                    || j.import_target
                        .as_ref()
                        .is_some_and(|(tip, n)| *tip != cmd.tip || *n != cmd.actions)
                {
                    return None;
                }
                j.epoch = j.epoch.checked_add(1)?;
                j.owner = Some(owner);
                j.import_target = None;
                j.user_required = true;
            }
            Operation::Reserve { owner, reservation } => {
                if j.owner.as_ref() != Some(&owner)
                    || j.reservation.is_some()
                    || !digest(&reservation)
                {
                    return None;
                }
                j.reservation = Some(reservation);
            }
            Operation::Publish {
                owner,
                reservation,
                record,
            } => {
                if j.owner.as_ref() != Some(&owner) || j.reservation.as_ref() != Some(&reservation)
                {
                    return None;
                }
                if let Some(record) = record {
                    j.append(Arc::new(record), &self.signer)?;
                }
                j.reservation = None;
            }
        }
        Some(())
    }
}

impl Record {
    fn verify_hash(&self, signer: &str) -> Option<DagVerifyingKey> {
        let key = DagVerifyingKey::from_hex(signer).ok()?;
        (self.format == "aingle-studio-action-v1"
            && self.signer == signer
            && key.to_hex() == signer
            && self.hash == self.action.compute_hash().to_hex())
        .then_some(key)
    }
}

impl Journal {
    fn tip(&self) -> &str {
        self.records.last().map_or("", |r| r.hash.as_str())
    }

    fn append(&mut self, record: Arc<Record>, signer: &str) -> Option<()> {
        let previous = self.records.last()?;
        let key = record.verify_hash(signer)?;
        let action = &record.action;
        if action.parents.len() != 1
            || action.parents[0].to_hex() != previous.hash
            || action.seq <= previous.action.seq
            || !key.verify(action).ok()?
        {
            return None;
        }
        let individual = UserProof::verify_action(action, &key).ok()?.is_some();
        if self.user_required && !individual {
            return None;
        }
        let ops = match &action.payload {
            DagPayload::Batch { ops } if individual => ops.split_last()?.1,
            DagPayload::Batch { ops } => ops.as_slice(),
            op => std::slice::from_ref(op),
        };
        let mut changes = HashMap::new();
        for op in ops {
            match op {
                DagPayload::TripleInsert { triples } => {
                    for row in triples {
                        let value = match &row.object {
                            Value::String(s) => aingle_graph::Value::String(s.clone()),
                            Value::Object(o) if o.len() == 1 => {
                                aingle_graph::Value::node(NodeId::named(o.get("node")?.as_str()?))
                            }
                            _ => return None,
                        };
                        let id = Triple::new(
                            NodeId::named(&row.subject),
                            Predicate::named(&row.predicate),
                            value,
                        )
                        .id();
                        if self.live.contains_key(&id)
                            || changes.insert(id, Some(row.subject.clone())).is_some()
                        {
                            return None;
                        }
                    }
                }
                DagPayload::TripleDelete {
                    triple_ids,
                    subjects,
                } if triple_ids.len() == subjects.len() => {
                    for (raw, subject) in triple_ids.iter().zip(subjects) {
                        let id = TripleId::new(*raw);
                        if self.live.get(&id) != Some(subject) || changes.insert(id, None).is_some()
                        {
                            return None;
                        }
                    }
                }
                _ => return None,
            }
        }
        if changes.is_empty() {
            return None;
        }
        for (id, subject) in changes {
            if let Some(name) = subject {
                self.live.insert(id, name);
            } else {
                self.live.remove(&id);
            }
        }
        self.user_required |= individual;
        self.records.push(record);
        Some(())
    }
}

impl RaftStateMachine<C> for Arc<StudioStateMachine> {
    type SnapshotData = Cursor<Vec<u8>>;
    type SnapshotBuilder = Self;

    async fn applied_state(&mut self) -> io::Result<(Option<LogIdOf<C>>, StoredMembershipOf<C>)> {
        let j = self.journal.read().await;
        Ok((j.applied, j.membership.clone()))
    }

    async fn apply<Strm>(&mut self, mut entries: Strm) -> io::Result<()>
    where
        Strm: futures_util::Stream<Item = io::Result<EntryResponder<C>>> + Unpin + Send,
    {
        while let Some(item) = entries.next().await {
            let (entry, responder) = item?;
            if let Some(p) = &self.persistence {
                p.log.check_studio_entry(&entry).await?;
            }
            let mut j = self.journal.write().await;
            if entry.log_id.index != j.applied.map_or(0, |id| id.index.saturating_add(1)) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "non-contiguous Studio apply",
                ));
            }
            let success = match entry.payload {
                EntryPayload::Blank => true,
                EntryPayload::Membership(membership) => {
                    j.membership = StoredMembership::new(Some(entry.log_id), membership);
                    true
                }
                EntryPayload::Normal(req) => self.execute(&mut j, &req.kind).is_some(),
            };
            j.applied = Some(entry.log_id);
            drop(j);
            if let Some(tx) = responder {
                tx.send(CortexResponse {
                    success,
                    detail: None,
                    id: None,
                });
            }
        }
        Ok(())
    }

    async fn get_snapshot_builder(&mut self) -> Self::SnapshotBuilder {
        self.clone()
    }

    async fn install_snapshot(
        &mut self,
        _: &SnapshotMetaOf<C>,
        _: Self::SnapshotData,
    ) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }

    async fn get_current_snapshot(
        &mut self,
    ) -> io::Result<Option<SnapshotOf<C, Self::SnapshotData>>> {
        match &self.persistence {
            Some(p) => p.current().await,
            None => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{log_store::CortexLogStore, CortexRequest};
    use aingle_graph::dag::{DagActionHash, DagSigningKey, TripleInsertPayload};
    use openraft::{
        alias::EntryOf,
        entry::RaftEntry,
        storage::{IOFlushed, RaftLogStorage},
        vote::{leader_id_adv::CommittedLeaderId, RaftLeaderId},
        StorageHelper,
    };

    fn node() -> DagSigningKey {
        DagSigningKey::from_seed(&[1; 32])
    }

    fn machine() -> Arc<StudioStateMachine> {
        Arc::new(StudioStateMachine::new(
            "demo".into(),
            node().public_key_hex(),
            "pair".into(),
        ))
    }

    fn genesis() -> DagAction {
        let dag = DagStore::new();
        dag.get(&dag.init_or_migrate(0).unwrap()).unwrap().unwrap()
    }

    #[test]
    fn lab_records_match_their_hashes_and_individual_signatures() {
        let records: Vec<Arc<Record>> =
            serde_json::from_str(include_str!("../lab-records.json")).unwrap();
        assert_eq!(records.len(), 3);
        let signer = node().public_key_hex();
        let mut replay = Journal::default();
        for (i, record) in records.iter().enumerate() {
            assert_eq!(record.action.compute_hash().to_hex(), record.hash);
            let key = record.verify_hash(&signer).unwrap();
            if i == 0 {
                assert!(record.action.is_genesis());
                assert!(record.action.signature.is_none());
                assert_eq!(record.hash, genesis().compute_hash().to_hex());
                replay.records.push(record.clone());
                replay.user_required = true;
            } else {
                assert!(key.verify(&record.action).unwrap());
                let proof = UserProof::verify_action(&record.action, &key)
                    .unwrap()
                    .unwrap();
                assert_eq!(proof.account, "lab-user");
                replay.append(record.clone(), &signer).unwrap();
            }
        }
        assert_eq!(replay.live.len(), 2);
    }

    fn record(action: &DagAction) -> Value {
        json!({"format":"aingle-studio-action-v1","signer":node().public_key_hex(),
            "hash":action.compute_hash().to_hex(), "action":action})
    }

    fn revision(parent: &DagAction, seq: u64, individual: bool) -> DagAction {
        let change = DagPayload::TripleInsert {
            triples: vec![TripleInsertPayload {
                subject: format!("s{seq}"),
                predicate: "p".into(),
                object: json!("v"),
                provenance: None,
            }],
        };
        signed(parent, seq, individual, change)
    }

    fn signed(parent: &DagAction, seq: u64, individual: bool, change: DagPayload) -> DagAction {
        let mut action = genesis();
        let hash = parent.compute_hash();
        action.parents = vec![hash];
        action.seq = seq;
        if individual {
            let user = DagSigningKey::from_seed(&[2; 32]);
            let mut proof = UserProof {
                account: "alice".into(),
                key: user.public_key_hex(),
                signature: vec![],
            };
            let ops = vec![change];
            proof.signature = user.sign_hash(
                &proof
                    .challenge(&node().verifying_key(), hash, &ops)
                    .unwrap(),
            );
            action.author = proof.author();
            action.payload = proof.attach(ops).unwrap();
        } else {
            action.payload = change;
        }
        node().sign(&mut action);
        action
    }

    fn init(last: &DagAction, count: u64) -> Value {
        json!({"op":"init", "record":record(&genesis()), "final_tip":last.compute_hash().to_hex(), "final_actions":count})
    }

    fn claim() -> Value {
        json!({"op":"claim","owner":"a".repeat(64)})
    }

    fn reserved(op: &str) -> Value {
        json!({"op":op,"owner":"a".repeat(64),"reservation":"b".repeat(64)})
    }

    async fn command(sm: &StudioStateMachine, mut op: Value) -> WalEntryKind {
        let head = sm.head().await;
        for key in ["project", "signer", "binding", "epoch", "tip", "actions"] {
            if op.get(key).is_none() {
                op[key] = head[key].clone();
            }
        }
        WalEntryKind::StudioCommand {
            json: op.to_string(),
        }
    }

    async fn send(sm: &StudioStateMachine, op: Value) -> bool {
        let kind = command(sm, op).await;
        let mut j = sm.journal.write().await;
        sm.execute(&mut j, &kind).is_some()
    }

    #[tokio::test]
    async fn migration_requires_the_pinned_history_before_first_claim() {
        let sm = machine();
        let first = revision(&genesis(), 2, false);
        let last = revision(&first, 7, true);
        assert!(!send(&sm, claim()).await);
        assert!(!send(&sm, init(&last, 1)).await);
        let mut forged = init(&genesis(), 1);
        forged["record"]["action"]["seq"] = json!(1);
        assert!(!send(&sm, forged).await);
        assert!(send(&sm, init(&last, 3)).await);
        assert!(!send(&sm, claim()).await);
        assert!(!send(&sm, json!({"op":"import","record":record(&last)})).await);
        assert!(send(&sm, json!({"op":"import","record":record(&first)})).await);
        assert!(
            !send(
                &sm,
                json!({"op":"import","record":record(&revision(&first,6,true))})
            )
            .await
        );
        assert!(send(&sm, json!({"op":"import","record":record(&last)})).await);
        assert_eq!(sm.head().await["final_actions"], 3);
        assert!(send(&sm, claim()).await);
        assert!(sm.head().await["final_tip"].is_null());
        assert!(
            !send(
                &sm,
                json!({"op":"import","record":record(&revision(&last,9,true))})
            )
            .await
        );
        assert!(sm.record(0).await.is_none());
        assert_eq!(
            serde_json::from_slice::<Value>(&sm.record(3).await.unwrap()).unwrap(),
            record(&last)
        );
        assert!(sm.record(4).await.is_none());
    }

    #[tokio::test]
    async fn migration_cannot_drop_user_proofs_or_import_irreplayable_changes() {
        let sm = machine();
        let first = revision(&genesis(), 1, true);
        let id = Triple::new(
            NodeId::named("s1"),
            Predicate::named("p"),
            aingle_graph::Value::String("v".into()),
        )
        .id();
        let retract = |subject: &str| DagPayload::TripleDelete {
            triple_ids: vec![*id.as_bytes()],
            subjects: vec![subject.into()],
        };
        let removed = signed(&first, 2, true, retract("s1"));
        let last = revision(&removed, 3, true);
        assert!(send(&sm, init(&last, 4)).await);
        let import = |action: &DagAction| json!({"op":"import","record":record(action)});
        assert!(send(&sm, import(&first)).await);
        assert!(!send(&sm, import(&revision(&first, 2, false))).await);
        assert!(!send(&sm, import(&signed(&first, 2, true, retract("wrong")))).await);
        let DagPayload::Batch { ops } = &first.payload else {
            unreachable!()
        };
        assert!(!send(&sm, import(&signed(&first, 2, true, ops[0].clone()))).await);
        assert!(send(&sm, import(&removed)).await);
        assert!(send(&sm, import(&last)).await);
        assert!(send(&sm, claim()).await);
        assert!(!sm.journal.read().await.live.contains_key(&id));
    }

    #[tokio::test]
    async fn every_transition_checks_prefix_and_reservations_cannot_be_stolen() {
        let sm = machine();
        assert!(send(&sm, init(&genesis(), 1)).await);
        for (k, v) in [
            ("project", json!("other")),
            ("binding", json!("different")),
            ("signer", json!("bad")),
            ("tip", json!("")),
            ("actions", json!(0)),
            ("epoch", json!(1)),
            ("extra", json!(true)),
        ] {
            let mut op = claim();
            op[k] = v;
            assert!(!send(&sm, op).await, "{k}");
        }
        assert!(send(&sm, claim()).await);
        assert!(send(&sm, reserved("reserve")).await);
        let head = sm.head().await;
        assert!(!send(&sm, claim()).await);
        assert!(!send(&sm, reserved("reserve")).await);
        assert!(!send(&sm, reserved("publish")).await);
        for field in ["owner", "reservation"] {
            let mut op = reserved("recover");
            op["record"] = Value::Null;
            op[field] = json!("c".repeat(64));
            assert!(!send(&sm, op).await);
        }
        assert_eq!(head, sm.head().await);
        let mut release = reserved("recover");
        release["record"] = Value::Null;
        assert!(send(&sm, release).await);
        let stale = command(&sm, reserved("reserve")).await;
        assert!(send(&sm, claim()).await);
        assert_eq!(sm.head().await["epoch"], 2);
        let mut j = sm.journal.write().await;
        assert!(sm.execute(&mut j, &stale).is_none());
        assert!(sm.execute(&mut j, &WalEntryKind::Noop).is_none());
    }

    #[tokio::test]
    async fn invalid_signed_records_do_not_consume_the_reservation() {
        let sm = machine();
        assert!(send(&sm, init(&genesis(), 1)).await);
        assert!(send(&sm, claim()).await);
        assert!(send(&sm, reserved("reserve")).await);
        let head = sm.head().await;
        let good = revision(&genesis(), 1, true);
        let mut invalid_user = good.clone();
        invalid_user.author = NodeId::named("user:mallory");
        node().sign(&mut invalid_user);
        let mut bad_parent = good.clone();
        bad_parent.parents = vec![DagActionHash([8; 32])];
        node().sign(&mut bad_parent);
        let mut invalid_signature = good.clone();
        invalid_signature.signature = Some(vec![0; 64]);
        let mut publish = reserved("publish");
        for bad in [
            revision(&genesis(), 1, false),
            revision(&genesis(), 0, true),
            invalid_user,
            bad_parent,
            invalid_signature,
        ] {
            publish["record"] = record(&bad);
            assert!(!send(&sm, publish.clone()).await);
            assert_eq!(head, sm.head().await);
        }
        publish["record"] = record(&good);
        assert!(send(&sm, publish.clone()).await);
        assert!(!send(&sm, publish).await);
        assert_eq!(
            serde_json::from_slice::<Value>(&sm.record(2).await.unwrap()).unwrap(),
            record(&good)
        );
        assert!(sm.head().await["reservation"].is_null());
    }

    #[tokio::test]
    async fn startup_replays_only_committed_wal_including_pending_reservation() {
        let dir = tempfile::tempdir().unwrap();
        let sm = machine();
        let id = |i| openraft::LogId::new(CommittedLeaderId::new(1, 1), i);
        let mut entries = vec![EntryOf::<C>::new_blank(id(0))];
        let mut release = reserved("publish");
        release["record"] = Value::Null;
        for op in [init(&genesis(), 1), claim(), reserved("reserve"), release] {
            let kind = command(&sm, op.clone()).await;
            assert!(send(&sm, op).await);
            entries.push(EntryOf::<C>::new_normal(
                id(entries.len() as u64),
                CortexRequest { kind },
            ));
        }
        {
            let mut log = Arc::new(CortexLogStore::open_studio(dir.path()).unwrap());
            log.append(entries, IOFlushed::noop()).await.unwrap();
            log.save_committed(Some(id(3))).await.unwrap();
        }
        let mut log = Arc::new(CortexLogStore::open_studio(dir.path()).unwrap());
        let mut restored = machine();
        StorageHelper::new(&mut log, &mut restored)
            .with_id(1)
            .get_initial_state()
            .await
            .unwrap();
        assert_eq!(restored.applied_state().await.unwrap().0, Some(id(3)));
        assert_eq!(restored.head().await["reservation"], "b".repeat(64));
        assert_eq!(
            serde_json::from_slice::<Value>(&restored.record(1).await.unwrap()).unwrap(),
            record(&genesis())
        );
        assert!(restored.get_current_snapshot().await.unwrap().is_none());
    }

    #[tokio::test]
    async fn bounded_pages_preserve_exact_signed_record_bytes() {
        let sm = machine();
        let last = revision(&genesis(), 1, true);
        assert!(send(&sm, init(&last, 2)).await);
        assert!(send(&sm, json!({"op":"import","record":record(&last)})).await);
        let first = sm.record(1).await.unwrap();
        let second = sm.record(2).await.unwrap();
        let page = [b"[".as_slice(), &first, b",", &second, b"]"].concat();
        assert_eq!(sm.records(1, 2, page.len()).await.unwrap(), page);
        assert_eq!(
            sm.records(1, 2, page.len() - 1).await.unwrap(),
            sm.records(1, 1, page.len()).await.unwrap()
        );
        assert_eq!(
            sm.records(2, 1, page.len()).await.unwrap(),
            [b"[".as_slice(), &second, b"]"].concat()
        );
        assert_eq!(sm.records(3, 10, 2).await.unwrap(), b"[]");
        assert!(sm.records(1, 1, first.len() + 1).await.is_err());
        assert!(sm.records(0, 1, 2048).await.is_err());
        assert!(sm.records(1, 0, 2048).await.is_err());
    }

    async fn durable(log: &Arc<CortexLogStore>) -> io::Result<Arc<StudioStateMachine>> {
        StudioStateMachine::open(
            "demo".into(),
            node().public_key_hex(),
            "pair".into(),
            log.clone(),
            [7; 32],
        )
        .await
        .map(Arc::new)
    }

    async fn commit(
        log: &mut Arc<CortexLogStore>,
        sm: &mut Arc<StudioStateMachine>,
        op: Option<Value>,
    ) {
        let id = openraft::LogId::new(CommittedLeaderId::new(1, 1), log.log_length().await);
        let entry = if let Some(op) = op {
            EntryOf::<C>::new_normal(
                id,
                CortexRequest {
                    kind: command(sm, op).await,
                },
            )
        } else {
            EntryOf::<C>::new_membership(
                id,
                openraft::Membership::from(std::collections::BTreeMap::from([(
                    1,
                    crate::CortexNode::default(),
                )])),
            )
        };
        log.append([entry.clone()], IOFlushed::noop())
            .await
            .unwrap();
        log.save_committed(Some(id)).await.unwrap();
        sm.apply(futures_util::stream::iter([Ok((entry, None))]))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn checkpoint_restores_import_then_replays_only_committed_suffix() {
        let dir = tempfile::tempdir().unwrap();
        let last = revision(&genesis(), 1, true);
        let mut log = Arc::new(CortexLogStore::open_studio(dir.path()).unwrap());
        let mut sm = durable(&log).await.unwrap();
        assert_eq!(sm.checkpoint().await.unwrap(), None);
        commit(&mut log, &mut sm, None).await;
        commit(&mut log, &mut sm, Some(init(&last, 2))).await;
        assert_eq!(sm.checkpoint_if_due(3).await.unwrap(), None);
        assert_eq!(sm.checkpoint_if_due(2).await.unwrap(), Some(1));
        assert_eq!(sm.checkpoint_if_due(1).await.unwrap(), None);
        let importing = sm.head().await;
        let membership = sm.applied_state().await.unwrap().1;
        for op in [
            json!({"op":"import","record":record(&last)}),
            claim(),
            reserved("reserve"),
        ] {
            commit(&mut log, &mut sm, Some(op)).await;
        }
        let head = sm.head().await;
        let mut release = reserved("recover");
        release["record"] = Value::Null;
        let uncommitted = EntryOf::<C>::new_normal(
            openraft::LogId::new(CommittedLeaderId::new(1, 1), 5),
            CortexRequest {
                kind: command(&sm, release).await,
            },
        );
        log.append([uncommitted.clone()], IOFlushed::noop())
            .await
            .unwrap();
        drop((sm, log));
        let mut log = Arc::new(CortexLogStore::open_studio(dir.path()).unwrap());
        let mut sm = durable(&log).await.unwrap();
        assert_eq!(sm.restored_index(), Some(1));
        assert_eq!(sm.head().await, importing);
        assert_eq!(sm.applied_state().await.unwrap().1, membership);
        StorageHelper::new(&mut log, &mut sm)
            .with_id(1)
            .get_initial_state()
            .await
            .unwrap();
        assert_eq!(sm.head().await, head);
        assert!(!sm.journal.read().await.live.is_empty());
        assert!(sm
            .apply(futures_util::stream::iter([Ok((uncommitted, None))]))
            .await
            .is_err());
        let snap = sm
            .get_snapshot_builder()
            .await
            .build_snapshot()
            .await
            .unwrap();
        assert_eq!(snap.meta.last_log_id.unwrap().index, 4);
        assert_eq!(
            sm.get_current_snapshot().await.unwrap().unwrap().snapshot,
            snap.snapshot
        );
        assert!(sm
            .install_snapshot(&snap.meta, snap.snapshot)
            .await
            .is_err());
        drop((sm, log));
        let mut log = Arc::new(CortexLogStore::open_studio(dir.path()).unwrap());
        let sm = durable(&log).await.unwrap();
        assert_eq!(sm.restored_index(), Some(4));
        assert_eq!(sm.head().await, head);
        assert_eq!(sm.journal.read().await.live.len(), 1);
        assert!(log.purge(snap.meta.last_log_id.unwrap()).await.is_err());
        assert_eq!(log.log_length().await, 6);
    }

    #[tokio::test]
    async fn local_audit_requires_current_authenticated_checkpoint_and_valid_live_dag() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = Arc::new(CortexLogStore::open_studio(dir.path()).unwrap());
        let mut sm = durable(&log).await.unwrap();
        assert!(sm.verify_checkpoint().await.is_err());
        let last = revision(&genesis(), 1, true);
        commit(&mut log, &mut sm, None).await;
        commit(&mut log, &mut sm, Some(init(&last, 2))).await;
        sm.checkpoint().await.unwrap();
        commit(
            &mut log,
            &mut sm,
            Some(json!({"op":"import","record":record(&last)})),
        )
        .await;
        assert!(sm.verify_checkpoint().await.is_err(), "stale checkpoint");
        sm.checkpoint().await.unwrap();
        let verified = sm.verify_checkpoint().await.unwrap();
        assert_eq!(verified["tip"], last.compute_hash().to_hex());
        assert_eq!(verified["index"], 2);
        assert_eq!(verified["actions"], 2);
        assert_eq!(verified["live"], 1);
        assert_eq!(verified["signer"], node().public_key_hex());
        let guard = sm.persistence.as_ref().unwrap().publishing.lock().await;
        assert_eq!(
            sm.verify_checkpoint().await.unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
        drop(guard);
        let path = dir.path().join("raft_studio_snapshot_0.json");
        let original = std::fs::read(&path).unwrap();
        assert_eq!(
            verified["projection_blake3"],
            blake3::hash(&original).to_hex().as_str()
        );
        std::fs::write(&path, &original[..original.len() - 1]).unwrap();
        assert!(sm.verify_checkpoint().await.is_err());
        std::fs::write(&path, original).unwrap();
        assert_eq!(verified, sm.verify_checkpoint().await.unwrap());
        sm.journal.write().await.live.clear();
        assert!(
            sm.verify_checkpoint().await.is_err(),
            "divergent in-memory state"
        );
        // Even a freshly authenticated file cannot make invalid replay valid.
        sm.build_snapshot().await.unwrap();
        assert!(sm.verify_checkpoint().await.is_err(), "forged live set");
    }

    #[tokio::test]
    async fn checkpoints_reject_identity_changes_wrong_keys_stale_data_and_forgery() {
        use std::fs;
        let dir = tempfile::tempdir().unwrap();
        let mut log = Arc::new(CortexLogStore::open_studio(dir.path()).unwrap());
        let mut sm = durable(&log).await.unwrap();
        commit(&mut log, &mut sm, None).await;
        commit(&mut log, &mut sm, Some(init(&genesis(), 1))).await;
        sm.checkpoint().await.unwrap();
        commit(&mut log, &mut sm, Some(claim())).await;
        commit(&mut log, &mut sm, Some(reserved("reserve"))).await;
        sm.checkpoint().await.unwrap();
        drop(sm);
        let signer = node().public_key_hex();
        for (project, key, binding, secret) in [
            ("other", signer.as_str(), "pair", [7; 32]),
            ("demo", "other", "pair", [7; 32]),
            ("demo", signer.as_str(), "other", [7; 32]),
            ("demo", signer.as_str(), "pair", [8; 32]),
        ] {
            assert!(StudioStateMachine::open(
                project.into(),
                key.into(),
                binding.into(),
                log.clone(),
                secret
            )
            .await
            .is_err());
        }
        let path = dir.path().join("raft_studio_snapshot_0.json");
        let original = fs::read(&path).unwrap();
        let mut forged: Value = serde_json::from_slice(&original).unwrap();
        forged["journal"]["reservation"] = Value::Null;
        let forged = serde_json::to_vec(&forged).unwrap();
        for bytes in [
            fs::read(dir.path().join("raft_studio_snapshot_1.json")).unwrap(),
            original[..original.len() - 1].to_vec(),
            forged,
        ] {
            fs::write(&path, bytes).unwrap();
            assert!(durable(&log).await.is_err());
        }
        fs::remove_file(&path).unwrap();
        assert!(durable(&log).await.is_err());
        fs::write(&path, original).unwrap();
        assert_eq!(
            durable(&log).await.unwrap().head().await["reservation"],
            "b".repeat(64)
        );
    }

    #[tokio::test]
    async fn unpublished_checkpoint_is_ignored_and_replaced_after_replay() {
        use std::fs;
        let dir = tempfile::tempdir().unwrap();
        let mut log = Arc::new(CortexLogStore::open_studio(dir.path()).unwrap());
        let mut sm = durable(&log).await.unwrap();
        commit(&mut log, &mut sm, None).await;
        commit(&mut log, &mut sm, Some(init(&genesis(), 1))).await;
        assert_eq!(sm.checkpoint().await.unwrap(), Some(1));
        commit(&mut log, &mut sm, Some(claim())).await;
        let tmp = dir.path().join("raft_studio.tmp");
        fs::create_dir(&tmp).unwrap();
        assert!(sm.checkpoint().await.is_err());
        assert_eq!(log.checkpoint_index().await, Some(1));
        drop((sm, log));
        fs::remove_dir(tmp).unwrap();
        let mut log = Arc::new(CortexLogStore::open_studio(dir.path()).unwrap());
        let mut sm = durable(&log).await.unwrap();
        assert_eq!(sm.restored_index(), Some(1));
        assert_eq!(sm.head().await["epoch"], 0);
        StorageHelper::new(&mut log, &mut sm)
            .with_id(1)
            .get_initial_state()
            .await
            .unwrap();
        assert_eq!(sm.head().await["epoch"], 1);
        let (a, b) = tokio::join!(sm.checkpoint_if_due(1), sm.checkpoint_if_due(1));
        let mut written = [a.unwrap(), b.unwrap()];
        written.sort();
        assert_eq!(written, [None, Some(2)]);
        assert_eq!(durable(&log).await.unwrap().restored_index(), Some(2));
    }
    #[tokio::test]
    async fn authenticated_snapshot_rechecks_signatures_and_rebuilds_live_rows() {
        let dir = tempfile::tempdir().unwrap();
        let mut log = Arc::new(CortexLogStore::open_studio(dir.path()).unwrap());
        let mut sm = durable(&log).await.unwrap();
        let last = revision(&genesis(), 1, true);
        commit(&mut log, &mut sm, None).await;
        commit(&mut log, &mut sm, Some(init(&last, 2))).await;
        commit(
            &mut log,
            &mut sm,
            Some(json!({"op":"import","record":record(&last)})),
        )
        .await;
        commit(&mut log, &mut sm, Some(claim())).await;
        commit(&mut log, &mut sm, Some(reserved("reserve"))).await;
        let snap = sm.build_snapshot().await.unwrap();
        let original: Value = serde_json::from_slice(snap.snapshot.get_ref()).unwrap();
        for pointer in [
            "/journal/records/1/action/signature",
            "/journal/live",
            "/journal/owner",
            "/journal/user_required",
        ] {
            let mut bad = original.clone();
            *bad.pointer_mut(pointer).unwrap() = match pointer {
                "/journal/live" => json!([]),
                "/journal/owner" => Value::Null,
                "/journal/user_required" => json!(false),
                _ => json!(vec![0; 64]),
            };
            let store = log.clone();
            let meta = snap.meta.clone();
            tokio::task::spawn_blocking(move || {
                let key =
                    blake3::derive_key("org.apilium.aingle.studio.raft.checkpoint.v1", &[7; 32]);
                store
                    .save_checkpoint(&key, &meta, &serde_json::to_vec(&bad).unwrap())
                    .unwrap();
            })
            .await
            .unwrap();
            assert!(durable(&log).await.is_err(), "accepted invalid {pointer}");
        }
    }

    async fn enrolled(path: &std::path::Path) -> (Arc<CortexLogStore>, Arc<StudioStateMachine>) {
        let mut log = Arc::new(CortexLogStore::open_studio(path).unwrap());
        let mut sm = durable(&log).await.unwrap();
        let vote = openraft::alias::VoteOf::<C>::new_committed(1, 1);
        log.save_vote(&vote).await.unwrap();
        let membership = openraft::Membership::from(
            (1..=3)
                .map(|id| (id, crate::CortexNode::default()))
                .collect::<std::collections::BTreeMap<_, _>>(),
        );
        let id = openraft::LogId::new(vote.leader_id, 0);
        let entry = EntryOf::<C>::new_membership(id, membership);
        log.append([entry.clone()], IOFlushed::noop())
            .await
            .unwrap();
        log.save_committed(Some(id)).await.unwrap();
        sm.apply(futures_util::stream::iter([Ok((entry, None))]))
            .await
            .unwrap();
        (log, sm)
    }

    async fn stopped(path: &std::path::Path, pending: bool) -> StudioStateMachine {
        let last = if pending {
            reserved("reserve")
        } else {
            claim()
        };
        stopped_with_last(path, last).await
    }

    async fn stopped_with_last(path: &std::path::Path, last: Value) -> StudioStateMachine {
        let (mut log, mut sm) = enrolled(path).await;
        let signed = revision(&genesis(), 1, true);
        for op in [
            init(&signed, 2),
            json!({"op":"import","record":record(&signed)}),
            claim(),
            last,
        ] {
            commit(&mut log, &mut sm, Some(op)).await;
        }
        Arc::try_unwrap(sm).ok().unwrap()
    }

    #[tokio::test]
    async fn online_transfer_requires_distinct_fresh_agreeing_sources_and_a_quorum_read() {
        let dirs = [(); 3].map(|_| tempfile::tempdir().unwrap());
        let [a, b, c] = dirs.each_ref().map(|dir| dir.path());
        let leader = stopped(a, true).await;
        let follower = stopped(b, true).await;
        let divergent = stopped(c, false).await;
        let key = rand::random();
        let peer = |id| StateTransfer::new(id, key).unwrap();
        let target = peer(3);
        let nonce = rand::random();
        let [a, b] = target.requests(nonce);
        assert!(peer(1)
            .export(&leader, a, || async {
                Err(io::ErrorKind::NotConnected.into())
            })
            .await
            .is_err());
        assert!(peer(1)
            .export(&leader, b, || async { Ok(()) })
            .await
            .is_err());
        let [a, _] = target.requests(nonce);
        assert!(StateTransfer::new(1, rand::random())
            .unwrap()
            .export(&leader, a, || async { Ok(()) })
            .await
            .is_err());
        let [a, b] = target.requests(nonce);
        let image = peer(1)
            .export(&leader, a, || async { Ok(()) })
            .await
            .unwrap();
        let witness = peer(2)
            .export(&follower, b, || async { Ok(()) })
            .await
            .unwrap();
        let [_, b] = target.requests(nonce);
        let other = peer(2)
            .export(&divergent, b, || async { Ok(()) })
            .await
            .unwrap();
        for invalid in [&[][..], &other, &image[image.len() - 32..], &witness[1..]] {
            assert!(target.verify(nonce, image.clone(), invalid).is_err());
        }
        assert!(target
            .verify(rand::random(), image.clone(), &witness)
            .is_err());
        assert!(peer(2).verify(nonce, image.clone(), &witness).is_err());
        let mut modified = image.clone();
        modified[0] ^= 1;
        assert_eq!(
            target
                .verify(nonce, modified, &witness)
                .err()
                .unwrap()
                .kind(),
            io::ErrorKind::InvalidData
        );
        // Even genuine, identical images cannot replace the same log index.
        let stale = target.verify(nonce, image.clone(), &witness).unwrap();
        assert!(stale.install(divergent).await.is_err());
        assert!(!c.join("raft-generation-1").exists());
        assert!(target
            .verify(nonce, image, &witness)
            .unwrap()
            .install(follower)
            .await
            .is_err());
        assert!(!dirs[1].path().join("raft-generation-1").exists());
    }

    #[tokio::test]
    async fn automatic_transfer_requires_exact_projection_vote_and_tail_for_normal_start() {
        let dirs = [(); 4].map(|_| tempfile::tempdir().unwrap());
        let [a, b, c, d] = dirs.each_ref().map(|dir| dir.path());
        let leader = stopped(a, true).await;
        let follower = stopped(b, true).await;
        let current = stopped(c, true).await;
        // Same log ID, epoch, signer, records and owner, different reservation.
        let mut other = reserved("reserve");
        other["reservation"] = json!("c".repeat(64));
        let divergent = stopped_with_last(d, other).await;
        let key = rand::random();
        let peer = |id| StateTransfer::new(id, key).unwrap();
        let verify = async || {
            let nonce = rand::random();
            let [a, b] = peer(3).requests(nonce);
            let image = peer(1)
                .export(&leader, a, || async { Ok(()) })
                .await
                .unwrap();
            let witness = peer(2)
                .export(&follower, b, || async { Ok(()) })
                .await
                .unwrap();
            peer(3).verify(nonce, image, &witness).unwrap()
        };
        let error = verify().await.reconcile(divergent).await.unwrap_err();
        assert!(error
            .to_string()
            .contains("state differs at the same committed index"));
        assert!(!d.join("raft-generation-1").exists());
        let manifest = c.join("raft_studio.json");
        let before = std::fs::read(&manifest).unwrap();
        assert_eq!(
            verify().await.reconcile(current).await.unwrap(),
            TransferOutcome::Current(4)
        );
        assert_eq!(std::fs::read(manifest).unwrap(), before);
        assert!(!c.join("raft-generation-1").exists());

        // A later committed no-op leaves the same signed graph and fence.
        // Even so, a stale quorum image may never authorize startup.
        let ahead = tempfile::tempdir().unwrap();
        let mut local = Arc::new(stopped(ahead.path(), true).await);
        let mut store = local.persistence.as_ref().unwrap().log.clone();
        commit(&mut store, &mut local, Some(claim())).await;
        drop(store);
        let local = Arc::try_unwrap(local).ok().unwrap();
        assert!(verify().await.reconcile(local).await.is_err());
        assert!(!ahead.path().join("raft-generation-1").exists());

        for newer_vote in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let local = stopped(dir.path(), true).await;
            let mut store = local.persistence.as_ref().unwrap().log.clone();
            if newer_vote {
                store
                    .save_vote(&openraft::alias::VoteOf::<C>::new(2, 3))
                    .await
                    .unwrap();
            } else {
                let id = openraft::LogId::new(CommittedLeaderId::new(1, 1), 5);
                store
                    .append([EntryOf::<C>::new_blank(id)], IOFlushed::noop())
                    .await
                    .unwrap();
            }
            drop(store);
            assert!(verify().await.reconcile(local).await.is_err());
            assert!(!dir.path().join("raft-generation-1").exists());
        }
    }

    #[tokio::test]
    async fn online_transfer_retries_a_write_between_reads_without_mixing_attempts() {
        let dirs = [(); 3].map(|_| tempfile::tempdir().unwrap());
        let [a, b, c] = dirs.each_ref().map(|dir| dir.path());
        let mut first = Arc::new(stopped(a, false).await);
        let mut second = Arc::new(stopped(b, false).await);
        let local = stopped(c, false).await;
        let key = rand::random();
        let peer = |id| StateTransfer::new(id, key).unwrap();
        let nonce = rand::random();
        let [a, b] = peer(3).requests(nonce);
        let before = peer(1)
            .export(&first, a, || async { Ok(()) })
            .await
            .unwrap();
        // Both stores now commit the same command, after just one read.
        for sm in [&mut first, &mut second] {
            let mut store = sm.persistence.as_ref().unwrap().log.clone();
            commit(&mut store, sm, Some(reserved("reserve"))).await;
        }
        let after = peer(2)
            .export(&second, b, || async { Ok(()) })
            .await
            .unwrap();
        assert_eq!(
            peer(3).verify(nonce, before, &after).err().unwrap().kind(),
            io::ErrorKind::WouldBlock
        );
        assert!(!c.join("raft-generation-1").exists());

        let nonce = rand::random();
        let [a, b] = peer(3).requests(nonce);
        let image = peer(1)
            .export(&first, a, || async {
                // A later commit during the barrier must not invalidate an
                // already committed image both peers captured before that write.
                let mut sm = first.clone();
                let mut store = sm.persistence.as_ref().unwrap().log.clone();
                let mut release = reserved("recover");
                release["record"] = Value::Null;
                commit(&mut store, &mut sm, Some(release)).await;
                Ok(())
            })
            .await
            .unwrap();
        let witness = peer(2)
            .export(&second, b, || async { Ok(()) })
            .await
            .unwrap();
        assert!(peer(3).verify(nonce, image.clone(), &after).is_err());
        let verified = peer(3).verify(nonce, image, &witness).unwrap();
        assert_eq!(
            verified.reconcile(local).await.unwrap(),
            TransferOutcome::Installed(5)
        );
        let store = Arc::new(CortexLogStore::open_studio(c).unwrap());
        let restored = durable(&store).await.unwrap();
        assert_eq!(restored.head().await["reservation"], "b".repeat(64));
        assert!(first.head().await["reservation"].is_null());
    }

    #[tokio::test]
    async fn online_transfer_rejects_bad_signatures_newer_local_votes_and_failed_publication() {
        let dirs = [(); 3].map(|_| tempfile::tempdir().unwrap());
        let [a, b, c] = dirs.each_ref().map(|dir| dir.path());
        let mut first = Arc::new(stopped(a, false).await);
        let mut second = Arc::new(stopped(b, false).await);
        let local = stopped(c, false).await;
        for sm in [&mut first, &mut second] {
            let mut store = sm.persistence.as_ref().unwrap().log.clone();
            commit(&mut store, sm, Some(reserved("reserve"))).await;
        }
        let transfer = async || {
            let key = rand::random();
            let voter = |n| StateTransfer::new(n, key).unwrap();
            let nonce = rand::random();
            let [a, b] = voter(3).requests(nonce);
            let image = voter(1)
                .export(&first, a, || async { Ok(()) })
                .await
                .unwrap();
            let witness = voter(2)
                .export(&second, b, || async { Ok(()) })
                .await
                .unwrap();
            voter(3).verify(nonce, image, &witness).unwrap()
        };
        let reopen = || async {
            let mut store = Arc::new(CortexLogStore::open_studio(c).unwrap());
            let mut sm = durable(&store).await.unwrap();
            StorageHelper::new(&mut store, &mut sm)
                .with_id(3)
                .get_initial_state()
                .await
                .unwrap();
            Arc::try_unwrap(sm).ok().unwrap()
        };
        let manifest = c.join("raft_studio.json");
        let original = std::fs::read(&manifest).unwrap();
        let block = c.join("raft_studio.tmp");
        std::fs::create_dir(&block).unwrap();
        assert!(transfer().await.install(local).await.is_err());
        assert_eq!(std::fs::read(&manifest).unwrap(), original);
        std::fs::remove_dir(&block).unwrap();
        let local = reopen().await;
        assert!(local.head().await["reservation"].is_null());
        let mut store = local.persistence.as_ref().unwrap().log.clone();
        store
            .save_vote(&openraft::alias::VoteOf::<C>::new(2, 3))
            .await
            .unwrap();
        drop(store);
        assert!(transfer().await.install(local).await.is_err());
        // Simulate two authenticated but corrupted in-memory projections.
        for sm in [&first, &second] {
            let mut j = sm.journal.write().await;
            let mut record: Record =
                serde_json::from_slice(&serde_json::to_vec(&j.records[1]).unwrap()).unwrap();
            record.action.signature = None;
            j.records[1] = Arc::new(record);
        }
        let err = transfer().await.install(reopen().await).await.unwrap_err();
        assert!(err.to_string().contains("signature"));
        assert!(reopen().await.head().await["reservation"].is_null());
    }

    #[tokio::test]
    async fn online_transfer_cannot_reclassify_post_claim_actions_as_legacy_imports() {
        let dirs = [(); 3].map(|_| tempfile::tempdir().unwrap());
        let [a, b, c] = dirs.each_ref().map(|dir| dir.path());
        let mut sources = Vec::new();
        let legacy = revision(&genesis(), 1, false);
        for path in [a, b] {
            // Both peers represent a valid, but different, initial import.
            let (mut log, mut sm) = enrolled(path).await;
            for op in [
                init(&legacy, 2),
                json!({"op":"import","record":record(&legacy)}),
                claim(),
                reserved("reserve"),
            ] {
                commit(&mut log, &mut sm, Some(op)).await;
            }
            sources.push(sm);
        }
        let (mut log, mut local) = enrolled(c).await;
        commit(&mut log, &mut local, Some(init(&genesis(), 1))).await;
        commit(&mut log, &mut local, Some(claim())).await;
        drop(log);
        let local = Arc::try_unwrap(local).ok().unwrap();
        let key = rand::random();
        let peer = |id| StateTransfer::new(id, key).unwrap();
        let nonce = rand::random();
        let [a, b] = peer(3).requests(nonce);
        let image = peer(1)
            .export(&sources[0], a, || async { Ok(()) })
            .await
            .unwrap();
        let witness = peer(2)
            .export(&sources[1], b, || async { Ok(()) })
            .await
            .unwrap();
        let transfer = peer(3).verify(nonce, image, &witness).unwrap();
        assert!(transfer.install(local).await.is_err());
    }

    #[tokio::test]
    async fn online_transfer_advances_an_enrolled_voter_and_keeps_pending_reservation() {
        let dirs = [(); 3].map(|_| tempfile::tempdir().unwrap());
        let [a, b, c] = dirs.each_ref().map(|dir| dir.path());
        let mut first = Arc::new(stopped(a, false).await);
        let mut second = Arc::new(stopped(b, false).await);
        let local = stopped(c, false).await;
        for sm in [&mut first, &mut second] {
            let mut store = sm.persistence.as_ref().unwrap().log.clone();
            commit(&mut store, sm, Some(reserved("reserve"))).await;
        }
        let original = first.record(2).await.unwrap();
        let key = rand::random();
        let target = StateTransfer::new(3, key).unwrap();
        let nonce = rand::random();
        let [a, b] = target.requests(nonce);
        let image = StateTransfer::new(1, key)
            .unwrap()
            .export(&first, a, || async { Ok(()) })
            .await
            .unwrap();
        let witness = StateTransfer::new(2, key)
            .unwrap()
            .export(&second, b, || async { panic!("follower barrier") })
            .await
            .unwrap();
        assert_eq!(witness.len(), 32);
        let transfer = target.verify(nonce, image, &witness).unwrap();
        let index = transfer.install(local).await.unwrap();
        assert_eq!(index, 5);
        let mut store = Arc::new(CortexLogStore::open_studio(c).unwrap());
        let mut sm = durable(&store).await.unwrap();
        assert_eq!(sm.restored_index(), Some(5));
        assert_eq!(sm.record(2).await.unwrap(), original);
        assert_eq!(sm.head().await["reservation"], "b".repeat(64));
        assert!(!send(&sm, claim()).await);
        let mut release = reserved("recover");
        release["record"] = Value::Null;
        let entry = EntryOf::<C>::new_normal(
            openraft::LogId::new(CommittedLeaderId::new(1, 1), 6),
            CortexRequest {
                kind: command(&sm, release).await,
            },
        );
        store
            .append([entry.clone()], IOFlushed::noop())
            .await
            .unwrap();
        store.save_committed(Some(entry.log_id)).await.unwrap();
        sm.apply(futures_util::stream::iter([Ok((entry, None))]))
            .await
            .unwrap();
        assert!(sm.head().await["reservation"].is_null());
        drop((store, sm));
        let mut store = Arc::new(CortexLogStore::open_studio(c).unwrap());
        let mut sm = durable(&store).await.unwrap();
        StorageHelper::new(&mut store, &mut sm)
            .with_id(3)
            .get_initial_state()
            .await
            .unwrap();
        assert!(sm.head().await["reservation"].is_null());
        assert_eq!(sm.record(2).await.unwrap(), original);
    }

    #[tokio::test]
    async fn compact_requires_agreement_and_atomic_publication_before_reclaiming_wal() {
        use std::fs;
        let dirs = [(); 4].map(|_| tempfile::tempdir().unwrap());
        let [a, b, c, d] = dirs.each_ref().map(|dir| dir.path());
        let first = stopped(a, true).await;
        let second = stopped(b, true).await;
        let divergent = stopped(d, false).await;
        let local = stopped(c, true).await;
        let original = local.record(2).await.unwrap();
        let segment = c.join("wal-0000000000000000.seg");
        let bytes = fs::read(&segment).unwrap();
        assert!(local
            .compact_offline(3, [&first, &divergent], false)
            .await
            .is_err());
        let reopen = || async {
            let mut store = Arc::new(CortexLogStore::open_studio(c).unwrap());
            let mut sm = durable(&store).await.unwrap();
            StorageHelper::new(&mut store, &mut sm)
                .with_id(3)
                .get_initial_state()
                .await
                .unwrap();
            Arc::try_unwrap(sm).ok().unwrap()
        };
        let tmp = c.join("raft_studio.tmp");
        fs::create_dir(&tmp).unwrap();
        assert!(reopen()
            .await
            .compact_offline(3, [&first, &second], false)
            .await
            .is_err());
        assert_eq!(fs::read(&segment).unwrap(), bytes);
        fs::remove_dir(&tmp).unwrap();
        let recovered = reopen().await;
        assert_eq!(recovered.head().await, first.head().await);
        assert_eq!(
            recovered
                .compact_offline(3, [&first, &second], false)
                .await
                .unwrap(),
            4
        );
        assert!(!segment.exists());
        let mut store = Arc::new(CortexLogStore::open_studio(c).unwrap());
        let mut sm = durable(&store).await.unwrap();
        assert_eq!(sm.record(2).await.unwrap(), original);
        assert_eq!(sm.head().await, first.head().await);
        assert_eq!(store.log_length().await, 0);
        let id = |index| openraft::LogId::new(CommittedLeaderId::new(1, 1), index);
        let state = store.get_log_state().await.unwrap();
        assert_eq!(state.last_purged_log_id, Some(id(4)));
        assert_eq!(state.last_log_id, Some(id(4)));
        assert!(store.truncate_after(Some(id(3))).await.is_err());
        let entry = EntryOf::<C>::new_blank(id(5));
        store
            .append([entry.clone()], IOFlushed::noop())
            .await
            .unwrap();
        store.save_committed(Some(id(5))).await.unwrap();
        sm.apply(futures_util::stream::iter([Ok((entry, None))]))
            .await
            .unwrap();
        assert_eq!(sm.checkpoint().await.unwrap(), Some(5));
        drop((sm, store));
        let current = reopen().await;
        assert_eq!(current.restored_index(), Some(5));
        assert_eq!(current.record(2).await.unwrap(), original);
        assert_eq!(current.head().await, first.head().await);
    }
}
