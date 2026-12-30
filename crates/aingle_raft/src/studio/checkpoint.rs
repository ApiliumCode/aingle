// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Local recovery only. Never accept state from the replication transport.
//! The keyed tag authenticates the exact verified projection and physical
//! WAL prefix, including signatures, rejected commands and fencing changes.

use super::*;
use crate::log_store::CortexLogStore;
use openraft::storage::Snapshot;
use tokio::task::spawn_blocking;

type Image = SnapshotOf<C, Cursor<Vec<u8>>>;

pub(super) struct Persistence {
    pub(super) log: Arc<CortexLogStore>,
    key: [u8; 32],
    restored: Option<u64>,
    publishing: tokio::sync::Mutex<()>,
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
        s.collect_seq(live.iter())
    }
    pub fn deserialize<'de, D: serde::Deserializer<'de>>(
        d: D,
    ) -> Result<HashMap<TripleId, String>, D::Error> {
        Ok(Vec::<(TripleId, String)>::deserialize(d)?
            .into_iter()
            .collect())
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
            // Authenticate before parsing. The signer and user proofs were
            // verified during apply, before the voter sealed this image.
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
        for (i, record) in self.records.iter().enumerate() {
            let action = &record.action;
            let linked = if i == 0 {
                action.is_genesis()
                    && action.signature.is_none()
                    && record.hash
                        == DagStore::new()
                            .init_or_migrate(0)
                            .map_err(io::Error::other)?
                            .to_hex()
            } else {
                let prev = &self.records[i - 1];
                action.parents.len() == 1
                    && action.parents[0].to_hex() == prev.hash
                    && action.seq > prev.action.seq
                    && action.signature.is_some()
            };
            if !linked || record.verify_hash(signer).is_none() {
                return Err(invalid("invalid Studio checkpoint action chain"));
            }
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
