// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: MPL-2.0

//! Local recovery and publication of authenticated, quorum-confirmed images.
//! The keyed tag authenticates the exact verified projection and physical
//! WAL prefix, including signatures, rejected commands and fencing changes.

use super::*;
use crate::log_store::CortexLogStore;
use openraft::{
    alias::VoteOf,
    storage::{RaftLogStorage, Snapshot},
    RaftLogReader,
};
use tokio::task::spawn_blocking;

pub(super) mod transfer;

type Image = SnapshotOf<C, Cursor<Vec<u8>>>;

pub(super) struct Persistence {
    pub(super) log: Arc<CortexLogStore>,
    key: [u8; 32],
    restored: Option<u64>,
    pub(super) publishing: Arc<tokio::sync::Mutex<()>>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Projection {
    version: u8,
    project: String,
    signer: String,
    binding: String,
    journal: Journal,
}

// TripleId is a byte array and cannot be a JSON object key.
pub(super) mod live_rows {
    use super::*;
    pub fn serialize<S: serde::Serializer>(
        live: &HashMap<TripleId, String>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        let mut rows: Vec<_> = live.iter().collect();
        rows.sort_unstable_by_key(|(id, _)| id.as_bytes());
        s.collect_seq(rows)
    }
    pub fn deserialize<'de, D: serde::Deserializer<'de>>(
        d: D,
    ) -> Result<HashMap<TripleId, String>, D::Error> {
        let rows = Vec::<(TripleId, String)>::deserialize(d)?;
        let count = rows.len();
        let live: HashMap<_, _> = rows.into_iter().collect();
        if live.len() != count {
            return Err(serde::de::Error::custom("duplicate Studio live row"));
        }
        Ok(live)
    }
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

impl Persistence {
    pub(super) async fn current(&self) -> io::Result<Option<Image>> {
        let log = self.log.clone();
        let key = self.key;
        spawn_blocking(move || {
            Ok(log.load_checkpoint(&key)?.map(|(meta, bytes)| Snapshot {
                meta,
                snapshot: Cursor::new(bytes),
            }))
        })
        .await?
    }
}

impl StudioStateMachine {
    /// Restore the published local checkpoint, or replay from zero if no
    /// checkpoint has ever been published. The caller pins group membership
    /// in the WAL and supplies a secret scoped to this Studio group.
    pub async fn open(
        project: String,
        signer: String,
        binding: String,
        log: Arc<CortexLogStore>,
        secret: [u8; 32],
    ) -> io::Result<Self> {
        let mut p = Persistence {
            log,
            key: blake3::derive_key("org.apilium.aingle.studio.raft.checkpoint.v1", &secret),
            restored: None,
            publishing: Default::default(),
        };
        let journal = if let Some(image) = p.current().await? {
            // Authenticate before parsing, then independently verify the
            // signed history, live rows and fencing invariants.
            let checkpoint: Projection = serde_json::from_slice(image.snapshot.get_ref())?;
            let j = checkpoint.journal;
            if checkpoint.version != 1
                || checkpoint.project != project
                || checkpoint.signer != signer
                || checkpoint.binding != binding
                || j.applied != image.meta.last_log_id
                || j.membership != image.meta.last_membership
            {
                return Err(invalid("Studio checkpoint identity or metadata mismatch"));
            }
            j.validate_chain(&signer)?;
            p.restored = j.applied.map(|id| id.index);
            j
        } else {
            Journal::default()
        };
        Ok(Self {
            project,
            signer,
            binding,
            journal: RwLock::new(journal),
            persistence: Some(p),
        })
    }

    /// Index loaded at startup, before replay of the committed suffix.
    pub fn restored_index(&self) -> Option<u64> {
        self.persistence.as_ref().and_then(|p| p.restored)
    }

    /// Publish once enough new logs have been applied. None means no write.
    pub async fn checkpoint_if_due(&self, min_entries: u64) -> io::Result<Option<u64>> {
        let p = self
            .persistence
            .as_ref()
            .ok_or(io::ErrorKind::Unsupported)?;
        let _guard = p.publishing.lock().await;
        let previous = p.log.checkpoint_index().await;
        let Some(id) = self.journal.read().await.applied else {
            return Ok(None);
        };
        let new_entries = previous.map_or_else(
            || id.index.saturating_add(1),
            |n| id.index.saturating_sub(n),
        );
        if new_entries < min_entries.max(1) {
            return Ok(None);
        }
        Ok(self.publish().await?.meta.last_log_id.map(|id| id.index))
    }

    /// Durably checkpoint new entries and return the published log index.
    pub async fn checkpoint(&self) -> io::Result<Option<u64>> {
        let p = self
            .persistence
            .as_ref()
            .ok_or(io::ErrorKind::Unsupported)?;
        self.checkpoint_if_due(1).await?;
        Ok(p.log.checkpoint_index().await)
    }

    /// Authenticate a published local checkpoint and replay the signed DAG
    /// against its live set. This observer never writes, waits for a new
    /// checkpoint, runs a quorum read, or treats a follower as authoritative.
    pub async fn verify_checkpoint(self: &Arc<Self>) -> io::Result<Value> {
        let p = self
            .persistence
            .as_ref()
            .ok_or(io::ErrorKind::Unsupported)?;
        // Do not queue arbitrarily many full replays. The worker keeps this
        // permit even when the requesting client disconnects mid-audit.
        let guard = p
            .publishing
            .clone()
            .try_lock_owned()
            .map_err(|_| io::ErrorKind::WouldBlock)?;
        let sm = self.clone();
        let (id, receipt) = spawn_blocking(move || {
            let _guard = guard;
            let p = sm.persistence.as_ref().ok_or(io::ErrorKind::Unsupported)?;
            let (meta, bytes) = p
                .log
                .load_checkpoint(&p.key)?
                .ok_or_else(|| invalid("missing Studio checkpoint"))?;
            let journal = sm.journal.blocking_read().clone();
            let id = journal
                .applied
                .ok_or_else(|| invalid("uninitialized Studio voter"))?;
            if journal.records.is_empty()
                || meta.last_log_id != Some(id)
                || meta.last_membership != journal.membership
            {
                return Err(invalid("stale Studio checkpoint"));
            }
            let view = Projection {
                version: 1,
                project: sm.project.clone(),
                signer: sm.signer.clone(),
                binding: sm.binding.clone(),
                journal,
            };
            // Authenticate stored bytes first, then compare the entire typed
            // projection, including the owner's fence and any reservation.
            let hash = blake3::hash(&bytes);
            drop(bytes);
            let mut observed = blake3::Hasher::new();
            serde_json::to_writer(&mut observed, &view)?;
            if observed.finalize() != hash {
                return Err(invalid("Studio checkpoint differs from applied state"));
            }
            view.journal.validate_chain(&view.signer)?;
            Ok((
                id,
                json!({
                    "index":id.index, "signer":view.signer, "tip":view.journal.tip(),
                    "actions":view.journal.records.len(), "live":view.journal.live.len(),
                    "projection_blake3":hash.to_hex().as_str()
                }),
            ))
        })
        .await??;
        if self.journal.read().await.applied != Some(id)
            || p.log.clone().read_committed().await? != Some(id)
        {
            return Err(invalid("Studio voter advanced during verification"));
        }
        Ok(receipt)
    }

    /// The caller holds all voter directory locks and pins the same group
    /// credentials and three distinct IDs before calling this method.
    /// No bytes supplied by a network peer are ever accepted here.
    pub async fn compact_offline(
        self,
        target_id: u64,
        sources: [&Self; 2],
        replacement: bool,
    ) -> io::Result<u64> {
        let (image, vote) = sources[0].offline_image().await?;
        let (other, ballot) = sources[1].offline_image().await?;
        let membership = image.meta.last_membership.membership();
        if vote != ballot
            || image.meta != other.meta
            || image.snapshot != other.snapshot
            || membership.voter_ids().ne(1..=3)
            || !(1..=3).contains(&target_id)
            || !(1..=3).contains(&vote.leader_id.node_id)
            || (replacement && vote.leader_id.node_id == target_id)
            || sources.iter().any(|sm| {
                sm.project != self.project || sm.signer != self.signer || sm.binding != self.binding
            })
        {
            return Err(invalid(
                "surviving Studio voters disagree or lack a current leader",
            ));
        }
        let p = self
            .persistence
            .as_ref()
            .ok_or(io::ErrorKind::Unsupported)?;
        let [a, b] = sources.map(|sm| sm.persistence.as_ref().ok_or(io::ErrorKind::Unsupported));
        let (a, b) = (a?, b?);
        if Arc::ptr_eq(&a.log, &b.log) || Arc::ptr_eq(&a.log, &p.log) || Arc::ptr_eq(&b.log, &p.log)
        {
            return Err(invalid("expected distinct offline Studio voters"));
        }
        if !replacement {
            let (local, local_vote) = self.offline_image().await?;
            if local_vote != vote || local.meta != image.meta || local.snapshot != image.snapshot {
                return Err(invalid("Studio compaction target is not caught up"));
            }
        }
        let p = self.persistence.ok_or(io::ErrorKind::Unsupported)?;
        let log = Arc::try_unwrap(p.log).map_err(|_| invalid("Studio target is still in use"))?;
        let applied = image
            .meta
            .last_log_id
            .ok_or_else(|| invalid("empty Studio image"))?;
        spawn_blocking(move || {
            log.compact_studio(
                &p.key,
                &image.meta,
                vote,
                image.snapshot.get_ref(),
                if replacement {
                    crate::log_store::InstallMode::Replace
                } else {
                    crate::log_store::InstallMode::Compact
                },
            )
        })
        .await??;
        Ok(applied.index)
    }

    async fn offline_image(&self) -> io::Result<(Image, VoteOf<C>)> {
        let mut log = self
            .persistence
            .as_ref()
            .ok_or(io::ErrorKind::Unsupported)?
            .log
            .clone();
        let vote = log
            .read_vote()
            .await?
            .ok_or_else(|| invalid("missing Studio vote"))?;
        let journal = self.journal.read().await.clone();
        let id = journal
            .applied
            .ok_or_else(|| invalid("uninitialized Studio voter"))?;
        if !vote.is_committed()
            || vote.leader_id != id.leader_id
            || id.index == 0
            || log.read_committed().await? != Some(id)
            || log.get_log_state().await?.last_log_id != Some(id)
            || journal.membership.log_id().is_none_or(|m| m.index != 0)
        {
            return Err(invalid(
                "Studio voter has uncommitted entries or no current-term commit",
            ));
        }
        journal.validate_chain(&self.signer)?;
        let meta = SnapshotMetaOf::<C> {
            last_log_id: Some(id),
            last_membership: journal.membership.clone(),
        };
        let projection = Projection {
            version: 1,
            project: self.project.clone(),
            signer: self.signer.clone(),
            binding: self.binding.clone(),
            journal,
        };
        Ok((
            Snapshot {
                meta,
                snapshot: Cursor::new(serde_json::to_vec(&projection)?),
            },
            vote,
        ))
    }

    async fn publish(&self) -> io::Result<Image> {
        let p = self
            .persistence
            .as_ref()
            .ok_or(io::ErrorKind::Unsupported)?;
        let key = p.key;
        let log = p.log.clone();
        let projection = Projection {
            version: 1,
            project: self.project.clone(),
            signer: self.signer.clone(),
            binding: self.binding.clone(),
            journal: self.journal.read().await.clone(),
        };
        spawn_blocking(move || {
            let meta = SnapshotMetaOf::<C> {
                last_log_id: projection.journal.applied,
                last_membership: projection.journal.membership.clone(),
            };
            let bytes = serde_json::to_vec(&projection)?;
            log.save_checkpoint(&key, &meta, &bytes)?;
            Ok(Snapshot {
                meta,
                snapshot: Cursor::new(bytes),
            })
        })
        .await?
    }
}

impl Journal {
    fn validate_chain(&self, signer: &str) -> io::Result<()> {
        self.validate_chain_from(signer, u64::MAX)
    }

    fn validate_chain_from(&self, signer: &str, required_from: u64) -> io::Result<()> {
        let mut replay = Journal::default();
        if let Some(first) = self.records.first() {
            if !first.action.is_genesis()
                || first.action.signature.is_some()
                || first.verify_hash(signer).is_none()
                || first.hash
                    != DagStore::new()
                        .init_or_migrate(0)
                        .map_err(io::Error::other)?
                        .to_hex()
            {
                return Err(invalid("invalid Studio checkpoint genesis"));
            }
            replay.records.push(first.clone());
            for record in &self.records[1..] {
                replay.user_required |= replay.records.len() as u64 >= required_from;
                replay.append(record.clone(), signer).ok_or_else(|| {
                    invalid("invalid Studio checkpoint signature, proof or transition")
                })?;
            }
        }
        let count = self.records.len() as u64;
        let valid_fence = match (self.epoch, &self.import_target, &self.owner) {
            (0, None, None) => count == 0 && self.reservation.is_none(),
            (0, Some((tip, n)), None) => {
                count > 0
                    && count <= *n
                    && digest(tip)
                    && (count == *n) == (tip == self.tip())
                    && self.reservation.is_none()
            }
            (1.., None, Some(owner)) => {
                count > 0 && digest(owner) && self.reservation.as_deref().is_none_or(digest)
            }
            _ => false,
        };
        if !valid_fence
            || self.user_required != (self.epoch > 0 || replay.user_required)
            || replay.live != self.live
        {
            return Err(invalid("inconsistent Studio checkpoint projection"));
        }
        Ok(())
    }
}

impl RaftSnapshotBuilder<C> for Arc<StudioStateMachine> {
    type SnapshotData = Cursor<Vec<u8>>;
    async fn build_snapshot(&mut self) -> io::Result<Image> {
        self.publish().await
    }
}
