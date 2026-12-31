// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: MPL-2.0

//! Raft log storage backed by WAL segments.
//!
//! Studio keeps its entire signed history. A checksummed manifest publishes the
//! durable WAL prefix, logical end of log, vote and committed ID atomically.
//! The general Cortex store also supports snapshots and legacy sidecars.

use crate::types::CortexTypeConfig;
use aingle_wal::{segment, WalEntry, WalEntryKind, WalWriter};
use openraft::alias::{EntryOf, LogIdOf, VoteOf};
use openraft::storage::{IOFlushed, LogState, RaftLogStorage};
use openraft::RaftLogReader;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt::Debug;
use std::fs::{self, File};
use std::io::{self, Write};
use std::ops::RangeBounds;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::RwLock;

type C = CortexTypeConfig;
type Vote = VoteOf<C>;
type LogId = LogIdOf<C>;
type Entry = EntryOf<C>;
type Log = BTreeMap<u64, Entry>;

const STUDIO_MANIFEST: &str = "raft_studio.json";

#[cfg(feature = "dag")]
mod checkpoint;

#[cfg(feature = "dag")]
pub(crate) enum InstallMode {
    Replace,
    Compact,
    CatchUp,
}

// Keep this format readable even without the dag feature. Omitting None
// preserves the checksum of pre-checkpoint Studio manifests byte for byte.
#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Checkpoint {
    applied: LogId,
    frames: u64,
    hash: [u8; 32],
    slot: bool,
    tag: [u8; 32],
}

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct HardState {
    vote: Option<Vote>,
    committed: Option<LogId>,
    // Physical WAL and logical Raft indices diverge after truncation.
    frames: u64,
    hash: [u8; 32],
    tail: Option<LogId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    checkpoint: Option<Checkpoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    base: Option<Base>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Base {
    purged: LogId,
    generation: u64,
}

impl HardState {
    fn segments_dir(&self, dir: &Path) -> PathBuf {
        match self.base {
            None => dir.to_owned(),
            Some(base) => dir.join(format!("raft-generation-{}", base.generation)),
        }
    }

    fn contains(&self, log: &Log, id: LogId) -> bool {
        self.base.is_some_and(|b| b.purged == id)
            || log.get(&id.index).is_some_and(|e| e.log_id == id)
    }
}

#[derive(Serialize, Deserialize)]
struct Truncation {
    next_seq: u64,
    keep: Option<LogId>,
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn decode_entry(index: u64, term: u64, data: &[u8]) -> io::Result<Entry> {
    let entry: Entry = serde_json::from_slice(data).map_err(|e| invalid(e.to_string()))?;
    if entry.log_id.index != index || entry.log_id.leader_id.term != term {
        return Err(invalid(format!(
            "Raft WAL header mismatch at index {index}"
        )));
    }
    Ok(entry)
}

/// Durable Raft log store backed by the AIngle WAL.
pub struct CortexLogStore {
    state: RwLock<HardState>,
    log: RwLock<Log>,
    purged_log_id: RwLock<Option<LogId>>,
    wal: Arc<WalWriter>,
    wal_dir: PathBuf,
    // Held for the lifetime of a Studio store, including recovery.
    studio_lock: Option<File>,
    // Physical frame zero is retained solely as the fixed membership anchor.
    anchor: Option<Entry>,
    #[cfg(feature = "dag")]
    checkpoint_lock: std::sync::Mutex<()>,
}

impl CortexLogStore {
    /// Open a general Cortex log, retaining support for existing sidecars.
    pub fn open(wal_dir: &Path) -> io::Result<Self> {
        if wal_dir.join(STUDIO_MANIFEST).try_exists()? {
            return Err(invalid("Studio WAL requires open_studio"));
        }
        let wal = Arc::new(WalWriter::open(wal_dir)?);
        let vote = Self::load_vote(wal_dir)?;
        let committed = Self::load_committed(wal_dir)?;
        let purged_log_id = Self::load_purged(wal_dir)?;
        let truncation = Self::load_truncation(wal_dir, &wal)?;
        let mut log = Log::new();
        for entry in aingle_wal::WalReader::open(wal_dir)?.read_from(0)? {
            if let WalEntryKind::RaftEntry { index, term, data } = entry.kind {
                if purged_log_id.is_some_and(|id| index <= id.index)
                    || truncation.as_ref().is_some_and(|t| {
                        entry.seq < t.next_seq && t.keep.is_none_or(|id| index > id.index)
                    })
                {
                    continue;
                }
                log.insert(index, decode_entry(index, term, &data)?);
            }
        }
        Ok(Self {
            state: RwLock::new(HardState {
                vote,
                committed,
                ..Default::default()
            }),
            log: RwLock::new(log),
            purged_log_id: RwLock::new(purged_log_id),
            wal,
            wal_dir: wal_dir.to_path_buf(),
            studio_lock: None,
            anchor: None,
            #[cfg(feature = "dag")]
            checkpoint_lock: Default::default(),
        })
    }

    /// Open an exclusive, full-history Studio log. Never treat a missing
    /// checkpoint in a populated WAL directory as a fresh voter.
    pub fn open_studio(wal_dir: &Path) -> io::Result<Self> {
        fs::create_dir_all(wal_dir)?;
        let lock = File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(wal_dir.join("raft_studio.lock"))?;
        lock.try_lock().map_err(io::Error::from)?;
        let path = wal_dir.join(STUDIO_MANIFEST);
        if !path.try_exists()? {
            for entry in fs::read_dir(wal_dir)? {
                let name = entry?.file_name();
                let name = name.to_string_lossy();
                if name.starts_with("raft-generation-") || name.starts_with("raft_studio_snapshot_")
                {
                    return Err(invalid(
                        "missing Studio Raft manifest for existing snapshot",
                    ));
                }
            }
            if !segment::list_segments(wal_dir)?.is_empty()
                || Self::vote_path(wal_dir).try_exists()?
                || Self::committed_path(wal_dir).try_exists()?
                || Self::purged_path(wal_dir).try_exists()?
                || Self::truncated_after_path(wal_dir).try_exists()?
            {
                return Err(invalid("missing Studio Raft manifest for existing WAL"));
            }
            Self::persist_studio(wal_dir, &HardState::default())?;
        }
        let (state, checksum): (HardState, [u8; 32]) =
            serde_json::from_slice(&fs::read(path)?).map_err(|e| invalid(e.to_string()))?;
        if checksum != *blake3::hash(&serde_json::to_vec(&state)?).as_bytes() {
            return Err(invalid("Studio Raft manifest checksum mismatch"));
        }
        let segments_dir = state.segments_dir(wal_dir);
        if !segments_dir.symlink_metadata()?.is_dir() {
            return Err(invalid("invalid Studio WAL generation"));
        }
        let segments = segment::list_segments(&segments_dir)?;
        for segment in &segments {
            let seq = segment::parse_segment_seq(segment)
                .ok_or_else(|| invalid("invalid Studio WAL segment filename"))?;
            if segment != &segments_dir.join(format!("wal-{seq:016}.seg"))
                || !segment.symlink_metadata()?.is_file()
            {
                return Err(invalid("unexpected Studio WAL segment"));
            }
        }
        let (log, anchor) = Self::recover_studio(&segments, state)?;
        let wal = Arc::new(WalWriter::open(&segments_dir)?);
        Ok(Self {
            state: RwLock::new(state),
            log: RwLock::new(log),
            purged_log_id: RwLock::new(state.base.map(|b| b.purged)),
            anchor,
            wal,
            wal_dir: wal_dir.to_path_buf(),
            studio_lock: Some(lock),
            #[cfg(feature = "dag")]
            checkpoint_lock: Default::default(),
        })
    }

    /// Only the initial membership can be present in a fixed Studio group.
    pub async fn validate_studio_membership(
        &self,
        expected: &openraft::Membership<u64, crate::CortexNode>,
    ) -> io::Result<()> {
        let entries = self.log.read().await;
        for entry in self.anchor.iter().chain(entries.values()) {
            let index = entry.log_id.index;
            match &entry.payload {
                openraft::EntryPayload::Membership(m) if index == 0 && m == expected => (),
                openraft::EntryPayload::Blank if index > 0 => (),
                openraft::EntryPayload::Normal(req)
                    if index > 0 && matches!(req.kind, WalEntryKind::StudioCommand { .. }) => {}
                _ => return Err(invalid("unexpected Studio log membership or payload")),
            }
        }
        Ok(())
    }

    fn persist_studio(dir: &Path, state: &HardState) -> io::Result<()> {
        let checksum = *blake3::hash(&serde_json::to_vec(state)?).as_bytes();
        Self::atomic_write(
            &dir.join(STUDIO_MANIFEST),
            &serde_json::to_vec(&(state, checksum))?,
        )
    }

    fn recover_studio(segments: &[PathBuf], state: HardState) -> io::Result<(Log, Option<Entry>)> {
        if let Some(base) = state.base {
            if base.purged.index == 0
                || base.purged.index == u64::MAX
                || state
                    .checkpoint
                    .is_none_or(|cp| cp.applied.index < base.purged.index)
                || state
                    .vote
                    .is_none_or(|v| v.leader_id < base.purged.leader_id)
            {
                return Err(invalid("invalid Studio WAL compaction boundary"));
            }
        }
        if let Some(cp) = state.checkpoint {
            if cp.frames == 0
                || cp.frames > state.frames
                || Some(cp.applied.index) > state.committed.map(|id| id.index)
            {
                return Err(invalid("Studio checkpoint outside durable committed WAL"));
            }
        }
        let mut log = Log::new();
        let mut seq = 0;
        let mut hash = [0; 32];
        let mut end = None;
        for (i, path) in segments.iter().enumerate() {
            if segment::parse_segment_seq(path) != Some(seq) {
                return Err(invalid(format!("expected WAL segment starting at {seq}")));
            }
            let (entries, offset) = segment::read_prefix(path, state.frames - seq)?;
            for frame in entries {
                if frame.seq != seq
                    || frame.prev_hash != hash
                    || frame.hash
                        != WalEntry::compute_hash(seq, &frame.timestamp, &frame.kind, &hash)
                {
                    return Err(invalid(format!("invalid Studio WAL hash chain at {seq}")));
                }
                let WalEntryKind::RaftEntry { index, term, data } = frame.kind else {
                    return Err(invalid(format!("non-Raft WAL frame at {seq}")));
                };
                let entry = decode_entry(index, term, &data)?;
                if state.base.is_some_and(|b| {
                    if seq == 0 {
                        index != 0
                            || !matches!(entry.payload, openraft::EntryPayload::Membership(_))
                    } else {
                        index <= b.purged.index
                    }
                }) {
                    return Err(invalid("invalid Studio WAL generation anchor or suffix"));
                }
                if let Some(cp) = state.checkpoint {
                    // Physical frames include discarded uncommitted tails.
                    // Nothing appended later may replace a checkpointed entry.
                    if (seq + 1 == cp.frames && frame.hash != cp.hash)
                        || (seq >= cp.frames && index <= cp.applied.index)
                    {
                        return Err(invalid("Studio checkpoint WAL prefix mismatch"));
                    }
                }
                // Appends are contiguous, so each surviving index is the
                // most recent occurrence at or below the published tail.
                if state.tail.is_some_and(|id| index <= id.index) {
                    log.insert(index, entry);
                }
                seq += 1;
                hash = frame.hash;
            }
            if seq == state.frames {
                end = Some((i, offset));
                break;
            }
        }
        if seq != state.frames || hash != state.hash {
            return Err(invalid("missing or corrupted durable Studio WAL prefix"));
        }
        let anchor = state.base.and_then(|_| log.remove(&0));
        let base = state.base.map(|b| b.purged);
        let start = base.map_or(0, |id| id.index + 1);
        if base.is_some() != anchor.is_some()
            || log.values().next_back().map(|e| e.log_id).or(base) != state.tail
            || log.keys().copied().ne((start..).take(log.len()))
            || state
                .checkpoint
                .is_some_and(|cp| !state.contains(&log, cp.applied))
            || state.committed.is_some_and(|id| !state.contains(&log, id))
        {
            return Err(invalid(
                "incomplete Studio Raft log or mismatched committed ID",
            ));
        }
        // Only after verifying the entire acknowledged prefix may we roll
        // back bytes from a batch interrupted before its manifest rename.
        if let Some((i, offset)) = end {
            let path = &segments[i];
            if fs::metadata(path)?.len() > offset {
                let file = File::options().write(true).open(path)?;
                file.set_len(offset)?;
                file.sync_all()?;
            }
            for extra in segments[i + 1..].iter().rev() {
                fs::remove_file(extra)?;
            }
        }
        Ok((log, anchor))
    }

    /// Get the WAL writer reference.
    pub fn wal(&self) -> &Arc<WalWriter> {
        &self.wal
    }

    // --- Atomic file write ---

    /// Atomically write data to a file: write to .tmp, fsync, rename.
    fn atomic_write(target: &Path, data: &[u8]) -> io::Result<()> {
        let tmp = target.with_extension("tmp");
        {
            let mut f = std::fs::File::create(&tmp)?;
            f.write_all(data)?;
            f.sync_all()?;
        }
        std::fs::rename(&tmp, target)?;
        // fsync the parent directory to ensure the rename is durable
        #[cfg(unix)]
        if let Some(parent) = target.parent() {
            File::open(parent)?.sync_all()?;
        }
        Ok(())
    }

    // --- Persistence helpers ---

    fn vote_path(dir: &Path) -> PathBuf {
        dir.join("raft_vote.json")
    }

    fn committed_path(dir: &Path) -> PathBuf {
        dir.join("raft_committed.json")
    }

    fn purged_path(dir: &Path) -> PathBuf {
        dir.join("raft_purged.json")
    }

    fn truncated_after_path(dir: &Path) -> PathBuf {
        dir.join("raft_truncated_after.json")
    }

    fn persist_vote(dir: &Path, vote: &Vote) -> io::Result<()> {
        let data = serde_json::to_vec_pretty(vote)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        Self::atomic_write(&Self::vote_path(dir), &data)
    }

    fn load_vote(dir: &Path) -> io::Result<Option<Vote>> {
        let path = Self::vote_path(dir);
        if !path.try_exists()? {
            return Ok(None);
        }
        let data = std::fs::read(&path)?;
        let vote: Vote = serde_json::from_slice(&data)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        Ok(Some(vote))
    }

    fn persist_committed(dir: &Path, committed: &Option<LogId>) -> io::Result<()> {
        let data = serde_json::to_vec_pretty(committed)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        Self::atomic_write(&Self::committed_path(dir), &data)
    }

    fn load_committed(dir: &Path) -> io::Result<Option<LogId>> {
        let path = Self::committed_path(dir);
        if !path.try_exists()? {
            return Ok(None);
        }
        let data = std::fs::read(&path)?;
        let committed: Option<LogId> = serde_json::from_slice(&data)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        Ok(committed)
    }

    fn persist_purged(dir: &Path, purged: &LogId) -> io::Result<()> {
        let data = serde_json::to_vec_pretty(purged)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        Self::atomic_write(&Self::purged_path(dir), &data)
    }

    fn load_purged(dir: &Path) -> io::Result<Option<LogId>> {
        let path = Self::purged_path(dir);
        if !path.try_exists()? {
            return Ok(None);
        }
        let data = std::fs::read(&path)?;
        let purged: LogId = serde_json::from_slice(&data)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        Ok(Some(purged))
    }

    fn load_truncation(dir: &Path, wal: &WalWriter) -> io::Result<Option<Truncation>> {
        let path = Self::truncated_after_path(dir);
        if !path.try_exists()? {
            return Ok(None);
        }
        let bytes = fs::read(&path)?;
        if let Ok(t) = serde_json::from_slice::<Truncation>(&bytes) {
            return Ok(Some(t));
        }
        // Older files stored just an optional log ID. Freeze the historical
        // cutoff once so it cannot hide replacements written after this open.
        let keep =
            serde_json::from_slice::<Option<LogId>>(&bytes).map_err(|e| invalid(e.to_string()))?;
        let t = Truncation {
            next_seq: wal.stats()?.next_seq,
            keep,
        };
        Self::atomic_write(&path, &serde_json::to_vec(&t)?)?;
        Ok(Some(t))
    }

    async fn append_inner<I>(&self, entries: I) -> io::Result<()>
    where
        I: IntoIterator<Item = Entry> + Send,
        I::IntoIter: Send,
    {
        let batch = entries
            .into_iter()
            .map(|entry| serde_json::to_vec(&entry).map(|data| (entry, data)))
            .collect::<Result<Vec<_>, _>>()?;
        if batch.is_empty() {
            return Ok(());
        }
        // Acquire every lock before I/O, in the same order as truncation.
        // Cancellation cannot split persistence from in-memory publication.
        let mut log = self.log.write().await;
        let mut state = self.state.write().await;
        let mut next = *state;
        let first = state.tail.map_or(0, |id| id.index.saturating_add(1));
        if self.studio_lock.is_some()
            && batch
                .iter()
                .map(|(e, _)| e.log_id.index)
                .ne((first..).take(batch.len()))
        {
            return Err(invalid("non-contiguous Studio Raft append"));
        }
        let mut appended = Vec::with_capacity(batch.len());
        for (entry, data) in batch {
            let frame = self.wal.append(WalEntryKind::RaftEntry {
                index: entry.log_id.index,
                term: entry.log_id.leader_id.term,
                data,
            })?;
            next.frames = frame.seq + 1;
            next.hash = frame.hash;
            next.tail = Some(entry.log_id);
            appended.push((entry.log_id.index, entry));
        }
        if self.studio_lock.is_some() {
            Self::persist_studio(&self.wal_dir, &next)?;
            *state = next;
        }
        log.extend(appended);
        Ok(())
    }

    // --- Legacy convenience methods ---

    pub async fn log_length(&self) -> u64 {
        let log = self.log.read().await;
        log.len() as u64
    }

    pub async fn last_log_id(&self) -> Option<LogId> {
        let log = self.log.read().await;
        log.values()
            .last()
            .map(|e| e.log_id)
            .or(*self.purged_log_id.read().await)
    }
}

// ============================================================================
// RaftLogReader implementation
// ============================================================================

impl RaftLogReader<C> for Arc<CortexLogStore> {
    async fn try_get_log_entries<RB: RangeBounds<u64> + Clone + Debug + Send>(
        &mut self,
        range: RB,
    ) -> Result<Vec<Entry>, io::Error> {
        let log = self.log.read().await;
        let entries: Vec<Entry> = log.range(range).map(|(_, e)| e.clone()).collect();
        Ok(entries)
    }

    async fn read_vote(&mut self) -> Result<Option<Vote>, io::Error> {
        Ok(self.state.read().await.vote)
    }
}

// ============================================================================
// RaftLogStorage implementation
// ============================================================================

impl RaftLogStorage<C> for Arc<CortexLogStore> {
    type LogReader = Arc<CortexLogStore>;

    async fn get_log_state(&mut self) -> Result<LogState<C>, io::Error> {
        // Hold both locks simultaneously to avoid TOCTOU race
        let log = self.log.read().await;
        let purged = self.purged_log_id.read().await;

        let last_log_id = log.values().last().map(|e| e.log_id).or_else(|| *purged);

        Ok(LogState {
            last_purged_log_id: *purged,
            last_log_id,
        })
    }

    async fn get_log_reader(&mut self) -> Self::LogReader {
        Arc::clone(self)
    }

    async fn save_vote(&mut self, vote: &Vote) -> io::Result<()> {
        let mut state = self.state.write().await;
        let next = HardState {
            vote: Some(*vote),
            ..*state
        };
        if self.studio_lock.is_some() {
            if state
                .vote
                .is_some_and(|old| !vote.partial_cmp(&old).is_some_and(|ord| ord.is_ge()))
            {
                return Err(invalid("regressing or conflicting Studio vote"));
            }
            CortexLogStore::persist_studio(&self.wal_dir, &next)?;
        } else {
            CortexLogStore::persist_vote(&self.wal_dir, vote)?;
        }
        *state = next;
        Ok(())
    }

    async fn save_committed(&mut self, committed: Option<LogId>) -> io::Result<()> {
        let log = self.log.read().await;
        let mut state = self.state.write().await;
        let next = HardState {
            committed,
            ..*state
        };
        if self.studio_lock.is_some() {
            if committed.map(|id| id.index) < state.committed.map(|id| id.index)
                || committed.is_some_and(|id| !state.contains(&log, id))
            {
                return Err(invalid("missing or regressing Studio commit"));
            }
            CortexLogStore::persist_studio(&self.wal_dir, &next)?;
        } else {
            CortexLogStore::persist_committed(&self.wal_dir, &committed)?;
        }
        *state = next;
        Ok(())
    }

    async fn read_committed(&mut self) -> io::Result<Option<LogId>> {
        Ok(self.state.read().await.committed)
    }

    async fn append<I>(&mut self, entries: I, callback: IOFlushed<C>) -> Result<(), io::Error>
    where
        I: IntoIterator<Item = Entry> + Send,
        I::IntoIter: Send,
    {
        // Always invoke the callback, even on error, to prevent openraft hangs.
        let result = self.append_inner(entries).await;
        callback.io_completed(
            result
                .as_ref()
                .map(|_| ())
                .map_err(|e| io::Error::new(e.kind(), e.to_string())),
        );
        result
    }

    async fn truncate_after(&mut self, last_log_id: Option<LogId>) -> io::Result<()> {
        let mut log = self.log.write().await;
        if self.studio_lock.is_some() {
            let mut state = self.state.write().await;
            if last_log_id.map(|id| id.index) < state.committed.map(|id| id.index)
                || last_log_id.is_some_and(|id| !state.contains(&log, id))
            {
                return Err(invalid(
                    "invalid Studio truncation or loss of committed prefix",
                ));
            }
            let next = HardState {
                tail: last_log_id,
                ..*state
            };
            CortexLogStore::persist_studio(&self.wal_dir, &next)?;
            *state = next;
        } else {
            let t = Truncation {
                next_seq: self.wal.stats()?.next_seq,
                keep: last_log_id,
            };
            CortexLogStore::atomic_write(
                &CortexLogStore::truncated_after_path(&self.wal_dir),
                &serde_json::to_vec(&t)?,
            )?;
        }
        match last_log_id {
            Some(id) => {
                if let Some(start) = id.index.checked_add(1) {
                    log.split_off(&start);
                }
            }
            None => log.clear(),
        }
        Ok(())
    }

    async fn purge(&mut self, log_id: LogId) -> io::Result<()> {
        if self.studio_lock.is_some() {
            return Err(invalid(
                "Studio compaction requires offline quorum agreement",
            ));
        }
        let mut log = self.log.write().await;
        let mut purged = self.purged_log_id.write().await;
        CortexLogStore::persist_purged(&self.wal_dir, &log_id)?;
        *purged = Some(log_id);
        log.retain(|index, _| *index > log_id.index);
        // WAL sequence numbers and Raft indices are not interchangeable.
        // Stop at the first unpurged entry and never unlink the active segment.
        let paths = segment::list_segments(&self.wal_dir)?;
        for path in paths.iter().take(paths.len().saturating_sub(1)) {
            let entries = segment::read_entries_from_path(path)?;
            if !entries.iter().all(|e| matches!(e.kind, WalEntryKind::RaftEntry { index, .. } if index <= log_id.index)) {
                break;
            }
            fs::remove_file(path)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openraft::entry::RaftEntry;
    use openraft::vote::leader_id_adv::CommittedLeaderId;
    use openraft::vote::RaftLeaderId;

    fn make_entry(index: u64, term: u64) -> Entry {
        Entry::new_blank(openraft::LogId::new(CommittedLeaderId::new(term, 0), index))
    }

    #[tokio::test]
    async fn studio_hard_restart_recovers_latest_commit_and_replacement() {
        const CHILD_DIR: &str = "AINGLE_TEST_STUDIO_HARD_RESTART_DIR";
        if let Some(path) = std::env::var_os(CHILD_DIR) {
            let path = PathBuf::from(path);
            let mut store = Arc::new(CortexLogStore::open_studio(&path).unwrap());
            store.save_vote(&Vote::new(1, 0)).await.unwrap();
            store
                .append((0..5).map(|i| make_entry(i, 1)), IOFlushed::noop())
                .await
                .unwrap();
            store
                .save_committed(Some(make_entry(0, 1).log_id))
                .await
                .unwrap();
            store.save_vote(&Vote::new(2, 0)).await.unwrap();
            store
                .truncate_after(Some(make_entry(0, 1).log_id))
                .await
                .unwrap();
            store
                .append([make_entry(1, 2), make_entry(2, 2)], IOFlushed::noop())
                .await
                .unwrap();
            store
                .save_committed(Some(make_entry(1, 2).log_id))
                .await
                .unwrap();
            // A torn final frame and a partial temporary manifest must not
            // replace the last published batch. Bypass Rust destructors.
            let segment = segment::list_segments(&path).unwrap().pop().unwrap();
            File::options()
                .append(true)
                .open(segment)
                .unwrap()
                .write_all(&[0, 0])
                .unwrap();
            fs::write(path.join("raft_studio.tmp"), b"{").unwrap();
            std::process::exit(77);
        }
        let dir = tempfile::tempdir().unwrap();
        // Test-only re-exec of this Cargo test binary to simulate abrupt Raft termination.
        // nosemgrep: rust.lang.security.current-exe.current-exe
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "log_store::tests::studio_hard_restart_recovers_latest_commit_and_replacement",
            ])
            .env(CHILD_DIR, dir.path())
            .status()
            .unwrap();
        assert_eq!(child.code(), Some(77));
        let mut store = Arc::new(CortexLogStore::open_studio(dir.path()).unwrap());
        assert_eq!(store.read_vote().await.unwrap(), Some(Vote::new(2, 0)));
        assert_eq!(
            store.read_committed().await.unwrap(),
            Some(make_entry(1, 2).log_id)
        );
        assert_eq!(
            store.try_get_log_entries(..).await.unwrap(),
            [make_entry(0, 1), make_entry(1, 2), make_entry(2, 2)]
        );
        store
            .append([make_entry(3, 2)], IOFlushed::noop())
            .await
            .unwrap();
        drop(store);
        let store = CortexLogStore::open_studio(dir.path()).unwrap();
        assert_eq!(store.last_log_id().await, Some(make_entry(3, 2).log_id));
    }

    #[tokio::test]
    async fn studio_recovery_across_segments_drops_only_unpublished_frames() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        let mut store = Arc::new(CortexLogStore::open_studio(path).unwrap());
        store
            .append((0..3).map(|i| make_entry(i, 1)), IOFlushed::noop())
            .await
            .unwrap();
        store
            .save_committed(Some(make_entry(2, 1).log_id))
            .await
            .unwrap();
        drop(store);
        // Re-segment the exact same hash chain and leave a torn rotated file.
        let first = segment::list_segments(path).unwrap().pop().unwrap();
        let (_, boundary) = segment::read_prefix(&first, 1).unwrap();
        let bytes = fs::read(&first).unwrap();
        fs::write(&first, &bytes[..boundary as usize]).unwrap();
        fs::write(
            path.join("wal-0000000000000001.seg"),
            &bytes[boundary as usize..],
        )
        .unwrap();
        fs::write(path.join("wal-0000000000000003.seg"), [0, 0, 0, 9]).unwrap();
        let mut store = Arc::new(CortexLogStore::open_studio(path).unwrap());
        assert_eq!(
            store.read_committed().await.unwrap(),
            Some(make_entry(2, 1).log_id)
        );
        store
            .append([make_entry(3, 2)], IOFlushed::noop())
            .await
            .unwrap();
        drop(store);
        let store = CortexLogStore::open_studio(path).unwrap();
        assert_eq!(store.log_length().await, 4);
    }

    #[tokio::test]
    async fn studio_rejects_lost_or_corrupt_durable_history() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path();
        let mut store = Arc::new(CortexLogStore::open_studio(path).unwrap());
        assert!(CortexLogStore::open_studio(path).is_err());
        assert!(CortexLogStore::open(path).is_err());
        store
            .append([make_entry(0, 1)], IOFlushed::noop())
            .await
            .unwrap();
        store
            .save_committed(Some(make_entry(0, 1).log_id))
            .await
            .unwrap();
        drop(store);
        let segment = segment::list_segments(path).unwrap().pop().unwrap();
        let mut bytes = fs::read(&segment).unwrap();
        fs::remove_file(&segment).unwrap();
        assert!(CortexLogStore::open_studio(path).is_err());
        assert!(!segment.exists());
        fs::write(&segment, &bytes[..bytes.len() - 1]).unwrap();
        assert!(CortexLogStore::open_studio(path).is_err());
        let needle = br#""index":0"#;
        let pos = bytes
            .windows(needle.len())
            .position(|s| s == needle)
            .unwrap()
            + needle.len()
            - 1;
        bytes[pos] = b'1';
        fs::write(&segment, &bytes).unwrap();
        assert!(CortexLogStore::open_studio(path).is_err());
        assert_eq!(fs::read(&segment).unwrap(), bytes);
        let manifest = path.join(STUDIO_MANIFEST);
        fs::write(&manifest, b"{}").unwrap();
        assert!(CortexLogStore::open_studio(path).is_err());
        fs::remove_file(manifest).unwrap();
        assert!(CortexLogStore::open_studio(path).is_err());
    }

    #[tokio::test]
    async fn studio_manifest_write_failure_leaves_previous_state_visible() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Arc::new(CortexLogStore::open_studio(dir.path()).unwrap());
        store.save_vote(&Vote::new(1, 0)).await.unwrap();
        store
            .append([make_entry(0, 1)], IOFlushed::noop())
            .await
            .unwrap();
        let tmp = dir.path().join("raft_studio.tmp");
        fs::create_dir(&tmp).unwrap();
        assert!(store.save_vote(&Vote::new(2, 0)).await.is_err());
        assert!(store
            .save_committed(Some(make_entry(0, 1).log_id))
            .await
            .is_err());
        assert!(store.truncate_after(None).await.is_err());
        assert!(store
            .append([make_entry(1, 1)], IOFlushed::noop())
            .await
            .is_err());
        assert_eq!(store.read_vote().await.unwrap(), Some(Vote::new(1, 0)));
        assert_eq!(store.read_committed().await.unwrap(), None);
        assert_eq!(store.log_length().await, 1);
        drop(store);
        fs::remove_dir(tmp).unwrap();
        let mut store = Arc::new(CortexLogStore::open_studio(dir.path()).unwrap());
        assert_eq!(store.read_vote().await.unwrap(), Some(Vote::new(1, 0)));
        assert_eq!(store.read_committed().await.unwrap(), None);
        assert_eq!(store.log_length().await, 1);
        store.truncate_after(None).await.unwrap();
        drop(store);
        assert_eq!(
            CortexLogStore::open_studio(dir.path())
                .unwrap()
                .log_length()
                .await,
            0
        );
    }

    #[tokio::test]
    async fn studio_refuses_gaps_and_commit_regression() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Arc::new(CortexLogStore::open_studio(dir.path()).unwrap());
        assert!(store
            .append([make_entry(1, 1)], IOFlushed::noop())
            .await
            .is_err());
        store
            .append([make_entry(0, 1), make_entry(1, 1)], IOFlushed::noop())
            .await
            .unwrap();
        assert!(store
            .save_committed(Some(make_entry(1, 2).log_id))
            .await
            .is_err());
        store
            .save_committed(Some(make_entry(1, 1).log_id))
            .await
            .unwrap();
        assert!(store
            .save_committed(Some(make_entry(0, 1).log_id))
            .await
            .is_err());
        assert!(store
            .truncate_after(Some(make_entry(0, 1).log_id))
            .await
            .is_err());
        assert!(store.purge(make_entry(0, 1).log_id).await.is_err());
        assert_eq!(store.log_length().await, 2);
    }

    #[tokio::test]
    async fn test_log_store_open_empty() {
        let dir = tempfile::tempdir().unwrap();
        let store = CortexLogStore::open(dir.path()).unwrap();
        let store = Arc::new(store);

        let mut reader = store.clone();
        assert!(reader.read_vote().await.unwrap().is_none());
        assert_eq!(store.log_length().await, 0);
    }

    #[tokio::test]
    async fn test_append_and_read() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(CortexLogStore::open(dir.path()).unwrap());
        let mut store_mut = store.clone();

        let entries = vec![make_entry(1, 1), make_entry(2, 1), make_entry(3, 1)];

        store_mut.append(entries, IOFlushed::noop()).await.unwrap();

        let mut reader = store.clone();
        let result = reader.try_get_log_entries(1..4).await.unwrap();
        assert_eq!(result.len(), 3);
        assert_eq!(result[0].log_id.index, 1);
        assert_eq!(result[2].log_id.index, 3);
    }

    #[tokio::test]
    async fn test_vote_persistence() {
        let dir = tempfile::tempdir().unwrap();

        // Write vote
        {
            let store = Arc::new(CortexLogStore::open(dir.path()).unwrap());
            let mut store_mut = store.clone();
            let vote = openraft::Vote::new(1, 0);
            store_mut.save_vote(&vote).await.unwrap();
        }

        // Reopen and verify
        {
            let store = Arc::new(CortexLogStore::open(dir.path()).unwrap());
            let mut reader = store.clone();
            let vote = reader.read_vote().await.unwrap();
            assert!(vote.is_some());
            assert_eq!(vote.unwrap().leader_id().term, 1);
        }
    }

    #[tokio::test]
    async fn test_truncate_after() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(CortexLogStore::open(dir.path()).unwrap());
        let mut store_mut = store.clone();

        let entries = vec![
            make_entry(1, 1),
            make_entry(2, 1),
            make_entry(3, 1),
            make_entry(4, 1),
        ];
        store_mut.append(entries, IOFlushed::noop()).await.unwrap();

        // Truncate after index 2
        let lid = openraft::LogId::new(CommittedLeaderId::new(1, 0), 2);
        store_mut.truncate_after(Some(lid)).await.unwrap();

        let mut reader = store.clone();
        let result = reader.try_get_log_entries(1..5).await.unwrap();
        assert_eq!(result.len(), 2);
    }

    #[tokio::test]
    async fn test_truncate_survives_restart() {
        let dir = tempfile::tempdir().unwrap();

        // Write entries and truncate
        {
            let store = Arc::new(CortexLogStore::open(dir.path()).unwrap());
            let mut store_mut = store.clone();

            let entries = vec![
                make_entry(1, 1),
                make_entry(2, 1),
                make_entry(3, 1),
                make_entry(4, 1),
            ];
            store_mut.append(entries, IOFlushed::noop()).await.unwrap();

            let lid = openraft::LogId::new(CommittedLeaderId::new(1, 0), 2);
            store_mut.truncate_after(Some(lid)).await.unwrap();
        }

        // Reopen — truncated entries must NOT reappear
        {
            let store = Arc::new(CortexLogStore::open(dir.path()).unwrap());
            let mut reader = store.clone();
            let result = reader.try_get_log_entries(1..5).await.unwrap();
            assert_eq!(
                result.len(),
                2,
                "truncated entries must not survive restart"
            );
        }
    }

    #[tokio::test]
    async fn replacement_survives_restart_without_old_suffix() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Arc::new(CortexLogStore::open(dir.path()).unwrap());
        store
            .append((0..4).map(|i| make_entry(i, 1)), IOFlushed::noop())
            .await
            .unwrap();
        store
            .truncate_after(Some(make_entry(0, 1).log_id))
            .await
            .unwrap();
        store
            .append([make_entry(1, 2)], IOFlushed::noop())
            .await
            .unwrap();
        drop(store);
        let mut store = Arc::new(CortexLogStore::open(dir.path()).unwrap());
        assert_eq!(
            store.try_get_log_entries(..).await.unwrap(),
            [make_entry(0, 1), make_entry(1, 2)]
        );
        store.truncate_after(None).await.unwrap();
        drop(store);
        let store = CortexLogStore::open(dir.path()).unwrap();
        assert_eq!(store.log_length().await, 0);
    }

    #[tokio::test]
    async fn test_purge() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(CortexLogStore::open(dir.path()).unwrap());
        let mut store_mut = store.clone();

        let entries = vec![make_entry(1, 1), make_entry(2, 1), make_entry(3, 1)];
        store_mut.append(entries, IOFlushed::noop()).await.unwrap();

        let purge_id = openraft::LogId::new(CommittedLeaderId::new(1, 0), 2);
        store_mut.purge(purge_id).await.unwrap();

        let mut reader = store.clone();
        let result = reader.try_get_log_entries(1..4).await.unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].log_id.index, 3);
    }

    #[tokio::test]
    async fn test_purge_survives_restart() {
        let dir = tempfile::tempdir().unwrap();

        // Write entries and purge
        {
            let store = Arc::new(CortexLogStore::open(dir.path()).unwrap());
            let mut store_mut = store.clone();

            let entries = vec![make_entry(1, 1), make_entry(2, 1), make_entry(3, 1)];
            store_mut.append(entries, IOFlushed::noop()).await.unwrap();

            let purge_id = openraft::LogId::new(CommittedLeaderId::new(1, 0), 2);
            store_mut.purge(purge_id).await.unwrap();
        }

        // Reopen — purged entries must NOT reappear
        {
            let store = Arc::new(CortexLogStore::open(dir.path()).unwrap());
            let mut reader = store.clone();
            let result = reader.try_get_log_entries(1..4).await.unwrap();
            assert_eq!(result.len(), 1, "purged entries must not survive restart");
            assert_eq!(result[0].log_id.index, 3);

            // purged_log_id should also be restored
            let mut store_mut = store.clone();
            let state = store_mut.get_log_state().await.unwrap();
            assert!(state.last_purged_log_id.is_some());
            assert_eq!(state.last_purged_log_id.unwrap().index, 2);
        }
    }

    #[tokio::test]
    async fn test_reopen_recovery() {
        let dir = tempfile::tempdir().unwrap();

        // Write entries
        {
            let store = Arc::new(CortexLogStore::open(dir.path()).unwrap());
            let mut store_mut = store.clone();

            let entries = vec![make_entry(1, 1), make_entry(2, 1)];
            store_mut.append(entries, IOFlushed::noop()).await.unwrap();
        }

        // Reopen and verify entries are recovered
        {
            let store = Arc::new(CortexLogStore::open(dir.path()).unwrap());
            let mut reader = store.clone();
            let result = reader.try_get_log_entries(1..3).await.unwrap();
            assert_eq!(result.len(), 2);
            assert_eq!(result[0].log_id.index, 1);
        }
    }

    #[tokio::test]
    async fn test_committed_persistence() {
        let dir = tempfile::tempdir().unwrap();

        {
            let store = Arc::new(CortexLogStore::open(dir.path()).unwrap());
            let mut store_mut = store.clone();
            let lid = openraft::LogId::new(CommittedLeaderId::new(1, 0), 5);
            store_mut.save_committed(Some(lid)).await.unwrap();
        }

        {
            let store = Arc::new(CortexLogStore::open(dir.path()).unwrap());
            let mut store_mut = store.clone();
            let committed = store_mut.read_committed().await.unwrap();
            assert!(committed.is_some());
            assert_eq!(committed.unwrap().index, 5);
        }
    }

    #[tokio::test]
    async fn test_get_log_state() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(CortexLogStore::open(dir.path()).unwrap());
        let mut store_mut = store.clone();

        let entries = vec![make_entry(1, 1), make_entry(2, 1)];
        store_mut.append(entries, IOFlushed::noop()).await.unwrap();

        let state = store_mut.get_log_state().await.unwrap();
        assert!(state.last_purged_log_id.is_none());
        assert_eq!(state.last_log_id.unwrap().index, 2);
    }

    #[tokio::test]
    async fn test_atomic_write_persists() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("test_atomic.json");
        CortexLogStore::atomic_write(&target, b"hello world").unwrap();
        let data = std::fs::read(&target).unwrap();
        assert_eq!(data, b"hello world");
        // tmp file should not exist
        assert!(!target.with_extension("tmp").exists());
    }
}
