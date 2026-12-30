// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Local Studio checkpoints. Two alternating files let the manifest rename
//! publish the new image and its WAL anchor in a single durable operation.

use super::*;
use openraft::{alias::SnapshotMetaOf, EntryPayload, StoredMembership};

impl Checkpoint {
    fn path(&self, dir: &Path) -> PathBuf {
        dir.join(format!("raft_studio_snapshot_{}.json", u8::from(self.slot)))
    }

    fn authenticate(&self, key: &[u8; 32], body: &[u8], base: Option<Base>) -> blake3::Hash {
        let mut mac = blake3::Hasher::new_keyed(key);
        if let Some(base) = base {
            mac.update(b"studio-compact-v1");
            mac.update(&base.generation.to_le_bytes());
            mac.update(&base.purged.index.to_le_bytes());
            mac.update(&base.purged.leader_id.term.to_le_bytes());
            mac.update(&base.purged.leader_id.node_id.to_le_bytes());
        }
        mac.update(&self.frames.to_le_bytes());
        mac.update(&self.hash);
        mac.update(body);
        mac.finalize()
    }
}

impl CortexLogStore {
    /// Only application of a contiguous, committed log prefix can produce
    /// an authenticated checkpoint. Log IDs alone do not identify payloads.
    pub(crate) async fn check_studio_entry(&self, entry: &Entry) -> io::Result<()> {
        let log = self.log.read().await;
        if self.studio_lock.is_none()
            || Some(entry.log_id.index) > self.state.read().await.committed.map(|id| id.index)
            || log.get(&entry.log_id.index) != Some(entry)
        {
            return Err(invalid("Studio entry differs from committed WAL"));
        }
        Ok(())
    }

    pub(crate) async fn checkpoint_index(&self) -> Option<u64> {
        self.state
            .read()
            .await
            .checkpoint
            .map(|cp| cp.applied.index)
    }

    fn checkpoint_meta(&self, applied: LogId) -> io::Result<SnapshotMetaOf<C>> {
        let log = self.log.blocking_read();
        let Some(Entry {
            log_id,
            payload: EntryPayload::Membership(m),
        }) = self.anchor.as_ref().or_else(|| log.get(&0))
        else {
            return Err(invalid("missing Studio checkpoint membership"));
        };
        Ok(SnapshotMetaOf::<C> {
            last_log_id: Some(applied),
            last_membership: StoredMembership::new(Some(*log_id), m.clone()),
        })
    }

    // Called on the blocking pool. Serialize slot selection and file I/O,
    // leaving appends and votes free until the short manifest transaction.
    pub(crate) fn load_checkpoint(
        &self,
        key: &[u8; 32],
    ) -> io::Result<Option<(SnapshotMetaOf<C>, Vec<u8>)>> {
        if self.studio_lock.is_none() {
            return Err(invalid("expected an exclusive Studio WAL"));
        }
        let _guard = self
            .checkpoint_lock
            .lock()
            .map_err(|_| invalid("Studio checkpoint lock poisoned"))?;
        let state = *self.state.blocking_read();
        let Some(cp) = state.checkpoint else {
            return Ok(None);
        };
        let path = cp.path(&self.wal_dir);
        if !path.symlink_metadata()?.is_file() {
            return Err(invalid("expected a regular Studio checkpoint file"));
        }
        let bytes = fs::read(path)?;
        if cp.authenticate(key, &bytes, state.base) != blake3::Hash::from(cp.tag) {
            return Err(invalid("Studio checkpoint authentication failed"));
        }
        Ok(Some((self.checkpoint_meta(cp.applied)?, bytes)))
    }

    pub(crate) fn save_checkpoint(
        &self,
        key: &[u8; 32],
        meta: &SnapshotMetaOf<C>,
        data: &[u8],
    ) -> io::Result<()> {
        let _guard = self
            .checkpoint_lock
            .lock()
            .map_err(|_| invalid("Studio checkpoint lock poisoned"))?;
        let applied = meta
            .last_log_id
            .ok_or_else(|| invalid("empty Studio checkpoint"))?;
        let prev = *self.state.blocking_read();
        let actual = self
            .log
            .blocking_read()
            .get(&applied.index)
            .map(|e| e.log_id);
        if self.studio_lock.is_none()
            || Some(applied.index) > prev.committed.map(|id| id.index)
            || prev
                .checkpoint
                .is_some_and(|cp| applied.index < cp.applied.index)
            || (actual != Some(applied) && prev.base.map(|b| b.purged) != Some(applied))
            || self.checkpoint_meta(applied)? != *meta
        {
            return Err(invalid("stale or uncommitted Studio checkpoint"));
        }
        let mut cp = Checkpoint {
            applied,
            frames: prev.frames,
            hash: prev.hash,
            slot: !prev.checkpoint.is_some_and(|cp| cp.slot),
            tag: [0; 32],
        };
        cp.tag = *cp.authenticate(key, data, prev.base).as_bytes();
        Self::atomic_write(&cp.path(&self.wal_dir), data)?;
        // Preserve any durable votes, commits or appends made during I/O.
        let mut state = self.state.blocking_write();
        let next = HardState {
            checkpoint: Some(cp),
            ..*state
        };
        Self::persist_studio(&self.wal_dir, &next)?;
        *state = next;
        Ok(())
    }
    /// Target must be stopped. Consuming the store ensures no append can race the
    /// generation switch or use the previous writer after publication.
    pub(crate) fn compact_studio(
        self,
        key: &[u8; 32],
        meta: &SnapshotMetaOf<C>,
        vote: Vote,
        data: &[u8],
        mode: InstallMode,
    ) -> io::Result<()> {
        use openraft::entry::RaftEntry;
        let old = *self.state.blocking_read();
        let applied = meta
            .last_log_id
            .ok_or_else(|| invalid("empty Studio image"))?;
        let valid = match mode {
            InstallMode::Replace => {
                old.frames == 0 && old.vote.is_none() && old.committed.is_none()
            }
            InstallMode::Compact => {
                old.tail == Some(applied)
                    && old.committed == old.tail
                    && old.vote == Some(vote)
                    && self.checkpoint_meta(applied)? == *meta
            }
            InstallMode::CatchUp => {
                old.committed.is_some()
                    && old.tail.is_some_and(|id| {
                        id.index < applied.index && id.leader_id <= applied.leader_id
                    })
                    && old.vote.is_some_and(|v| vote >= v)
                    && vote.is_committed()
                    && vote.leader_id == applied.leader_id
                    && self.checkpoint_meta(applied)? == *meta
            }
        };
        if self.studio_lock.is_none() || Arc::strong_count(&self.wal) != 1 || !valid {
            return Err(invalid("unexpected target state for Studio maintenance"));
        }
        let membership_id = meta
            .last_membership
            .log_id()
            .ok_or_else(|| invalid("no membership anchor"))?;
        let entry = Entry::new_membership(membership_id, meta.last_membership.membership().clone());
        let mut next = HardState {
            vote: Some(vote),
            committed: Some(applied),
            tail: Some(applied),
            ..Default::default()
        };
        // Never reuse an unpublished directory left by a crash.
        let mut generation = old.base.map_or(0, |b| b.generation);
        let dir = loop {
            generation = generation
                .checked_add(1)
                .ok_or_else(|| invalid("Studio generation exhausted"))?;
            next.base = Some(Base {
                purged: applied,
                generation,
            });
            let path = next.segments_dir(&self.wal_dir);
            match fs::create_dir(&path) {
                Ok(()) => break path,
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        };
        let frame = WalWriter::open(&dir)?.append(WalEntryKind::RaftEntry {
            index: membership_id.index,
            term: membership_id.leader_id.term,
            data: serde_json::to_vec(&entry)?,
        })?;
        next.frames = 1;
        next.hash = frame.hash;
        let mut cp = Checkpoint {
            applied,
            frames: 1,
            hash: frame.hash,
            slot: !old.checkpoint.is_some_and(|c| c.slot),
            tag: [0; 32],
        };
        cp.tag = *cp.authenticate(key, data, next.base).as_bytes();
        next.checkpoint = Some(cp);
        let path = cp.path(&self.wal_dir);
        Self::atomic_write(&path, data)?;
        // Read both staged artifacts back before the sole commit point.
        let (_, anchor) = Self::recover_studio(&segment::list_segments(&dir)?, next)?;
        if anchor != Some(entry)
            || cp.authenticate(key, &fs::read(path)?, next.base) != blake3::Hash::from(cp.tag)
        {
            return Err(invalid("unverified Studio generation"));
        }
        Self::persist_studio(&self.wal_dir, &next)?;
        // Old files cannot be reached through the new manifest. Only the
        // previous generation's known WAL segments may be unlinked.
        let previous = old.segments_dir(&self.wal_dir);
        drop(self.wal);
        for path in segment::list_segments(&previous)? {
            fs::remove_file(path)?;
        }
        if old.base.is_some() {
            fs::remove_dir(previous)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openraft::{
        entry::RaftEntry,
        vote::{leader_id_adv::CommittedLeaderId, RaftLeaderId},
        Membership,
    };

    #[tokio::test]
    async fn rechecks_wal_anchor_even_with_recomputed_manifest_checksum() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Arc::new(CortexLogStore::open_studio(dir.path()).unwrap());
        let id = |index| LogId::new(CommittedLeaderId::new(1, 1), index);
        let members = Membership::from(BTreeMap::from([(1, crate::CortexNode::default())]));
        store
            .append(
                [
                    Entry::new_membership(id(0), members),
                    Entry::new_blank(id(1)),
                    Entry::new_blank(id(2)),
                ],
                IOFlushed::noop(),
            )
            .await
            .unwrap();
        store.save_committed(Some(id(1))).await.unwrap();
        let log = store.clone();
        tokio::task::spawn_blocking(move || {
            let meta = log.checkpoint_meta(id(1)).unwrap();
            log.save_checkpoint(&[7; 32], &meta, b"authenticated")
                .unwrap();
            assert!(log
                .save_checkpoint(&[7; 32], &log.checkpoint_meta(id(0)).unwrap(), b"old")
                .is_err());
            assert!(log
                .save_checkpoint(&[7; 32], &log.checkpoint_meta(id(2)).unwrap(), b"future")
                .is_err());
        })
        .await
        .unwrap();
        let mut state = *store.state.read().await;
        drop(store);
        let cp = state.checkpoint.unwrap();
        for bad in [
            Checkpoint { frames: 0, ..cp },
            Checkpoint {
                frames: cp.frames + 1,
                ..cp
            },
            Checkpoint {
                hash: [0; 32],
                ..cp
            },
            Checkpoint {
                applied: id(2),
                ..cp
            },
            Checkpoint {
                applied: LogId::new(CommittedLeaderId::new(2, 1), 1),
                ..cp
            },
        ] {
            state.checkpoint = Some(bad);
            CortexLogStore::persist_studio(dir.path(), &state).unwrap();
            assert!(CortexLogStore::open_studio(dir.path()).is_err());
        }
        // A public hash and a valid manifest checksum confer no authority.
        fs::write(cp.path(dir.path()), b"forged").unwrap();
        state.checkpoint = Some(Checkpoint {
            tag: *blake3::hash(b"forged").as_bytes(),
            ..cp
        });
        CortexLogStore::persist_studio(dir.path(), &state).unwrap();
        let store = CortexLogStore::open_studio(dir.path()).unwrap();
        tokio::task::spawn_blocking(move || assert!(store.load_checkpoint(&[7; 32]).is_err()))
            .await
            .unwrap();
    }
}
