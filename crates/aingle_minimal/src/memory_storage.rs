// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Volatile storage for small nodes without a native database.
//!
//! The budget counts retained records, keys and variable-length payloads.
//! Allocator overhead, spare container capacity and caller-owned results are
//! separate. With pruning enabled, retain the highest action sequences and
//! the most recent entries. Reject writes that cannot fit after pruning.

use crate::config::StorageConfig;
use crate::error::{Error, Result};
use crate::storage_trait::{StorageBackend, StorageStats};
use crate::types::{Action, Entry, Hash, Link, Record};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::mem::size_of;

pub struct MemoryStorage(RefCell<State>);

#[derive(Clone)]
struct State {
    max_size: usize,
    keep: usize,
    actions: VecDeque<(Hash, Action)>,
    entries: VecDeque<(Hash, Entry)>,
    links: Vec<(i64, Link)>,
    next_link: i64,
    metadata: Vec<(String, String)>,
}

impl MemoryStorage {
    pub(crate) fn new(config: StorageConfig) -> Result<Self> {
        config.validate_memory()?;
        Ok(Self(RefCell::new(State {
            max_size: config.max_size,
            keep: if config.aggressive_pruning {
                config.keep_recent
            } else {
                usize::MAX
            },
            actions: VecDeque::new(),
            entries: VecDeque::new(),
            links: Vec::new(),
            next_link: 1,
            metadata: Vec::new(),
        })))
    }
}

impl State {
    fn size(&self) -> usize {
        self.actions.len() * size_of::<(Hash, Action)>()
            + self.entries.len() * size_of::<(Hash, Entry)>()
            + self
                .entries
                .iter()
                .map(|(_, e)| e.content.len())
                .sum::<usize>()
            + self.links.len() * size_of::<(i64, Link)>()
            + self.links.iter().map(|(_, l)| l.tag.len()).sum::<usize>()
            + self.metadata.len() * size_of::<(String, String)>()
            + self
                .metadata
                .iter()
                .map(|(k, v)| k.len() + v.len())
                .sum::<usize>()
    }

    fn check_space(&self, added: usize, freed: usize) -> Result<()> {
        if added > self.max_size - (self.size() - freed) {
            return Err(Error::storage("Memory storage limit exceeded"));
        }
        Ok(())
    }

    fn put(&mut self, action: &Action, entry: Option<&Entry>) -> Result<Hash> {
        let hash = Hash::from_bytes(&serde_json::to_vec(action)?);
        self.insert(Some((hash.clone(), action)), entry.map(|e| (e.hash(), e)))?;
        Ok(hash)
    }

    // Preflight both halves before modifying either, even on a full node.
    fn insert(
        &mut self,
        action: Option<(Hash, &Action)>,
        entry: Option<(Hash, &Entry)>,
    ) -> Result<()> {
        let mut added = 0;
        let mut freed = 0;
        let action = action.filter(|(hash, _)| !self.actions.iter().any(|(key, _)| key == hash));
        let evict_action = action.is_some() && self.actions.len() == self.keep;
        if let Some((_, value)) = &action {
            if evict_action {
                if value.seq < self.actions[0].1.seq {
                    // A late sync must not displace a more recent reading.
                    return Ok(());
                }
                freed += size_of::<(Hash, Action)>();
            }
            added += size_of::<(Hash, Action)>();
        }

        let mut evict_entry = None;
        if let Some((hash, value)) = &entry {
            added += size_of::<(Hash, Entry)>() + value.content.len();
            evict_entry = self.entries.iter().position(|(key, _)| key == hash);
            if evict_entry.is_none() && self.entries.len() == self.keep {
                // Prefer a key no longer referenced by any retained action.
                evict_entry = self
                    .entries
                    .iter()
                    .position(|(key, _)| {
                        !self
                            .actions
                            .iter()
                            .skip(usize::from(evict_action))
                            .any(|(_, a)| a.entry_hash.as_ref() == Some(key))
                    })
                    .or(Some(0));
            }
            if let Some(i) = evict_entry {
                freed += size_of::<(Hash, Entry)>() + self.entries[i].1.content.len();
            }
        }
        self.check_space(added, freed)?;
        if evict_action {
            self.actions.pop_front();
        }
        if let Some((hash, action)) = action {
            let index = self.actions.partition_point(|(_, a)| a.seq <= action.seq);
            self.actions.insert(index, (hash, action.clone()));
        }
        if let Some((hash, entry)) = entry {
            if let Some(i) = evict_entry {
                self.entries.remove(i);
            }
            self.entries.push_back((hash, entry.clone()));
        }
        Ok(())
    }
}

impl StorageBackend for MemoryStorage {
    fn put_action(&self, action: &Action) -> Result<Hash> {
        self.0.borrow_mut().put(action, None)
    }

    fn put_entry(&self, entry: &Entry) -> Result<Hash> {
        let hash = entry.hash();
        self.0
            .borrow_mut()
            .insert(None, Some((hash.clone(), entry)))?;
        Ok(hash)
    }

    fn put_record(&self, record: &Record) -> Result<Hash> {
        self.0
            .borrow_mut()
            .put(&record.action, record.entry.as_ref())
    }

    fn put_records_batch(&self, records: &[Record]) -> Result<Vec<Hash>> {
        if records.is_empty() {
            return Ok(Vec::new());
        }
        let mut state = self.0.borrow_mut();
        let mut staged = state.clone();
        let hashes = records
            .iter()
            .map(|r| staged.put(&r.action, r.entry.as_ref()))
            .collect::<Result<Vec<_>>>()?;
        *state = staged;
        Ok(hashes)
    }

    fn get_action(&self, hash: &Hash) -> Result<Option<Action>> {
        Ok(self
            .0
            .borrow()
            .actions
            .iter()
            .find(|(k, _)| k == hash)
            .map(|(_, a)| a.clone()))
    }

    fn get_entry(&self, hash: &Hash) -> Result<Option<Entry>> {
        Ok(self
            .0
            .borrow()
            .entries
            .iter()
            .find(|(k, _)| k == hash)
            .map(|(_, e)| e.clone()))
    }

    fn get_latest_seq(&self) -> Result<u32> {
        Ok(self.0.borrow().actions.back().map_or(0, |(_, a)| a.seq))
    }

    fn get_records_by_seq_range(
        &self,
        from_seq: u32,
        to_seq: u32,
        limit: u32,
    ) -> Result<Vec<Record>> {
        let state = self.0.borrow();
        Ok(state
            .actions
            .iter()
            .filter(|(_, a)| (from_seq..to_seq).contains(&a.seq))
            .take(limit as usize)
            .map(|(_, action)| Record {
                action: action.clone(),
                entry: action.entry_hash.as_ref().and_then(|hash| {
                    state
                        .entries
                        .iter()
                        .find(|(k, _)| k == hash)
                        .map(|(_, e)| e.clone())
                }),
            })
            .collect())
    }

    fn stats(&self) -> Result<StorageStats> {
        let state = self.0.borrow();
        Ok(StorageStats {
            action_count: state.actions.len() as u64,
            entry_count: state.entries.len() as u64,
            link_count: state.links.len() as u64,
            db_size: state.size(),
        })
    }

    fn add_link(&self, link: &Link) -> Result<i64> {
        let mut state = self.0.borrow_mut();
        state.check_space(size_of::<(i64, Link)>() + link.tag.len(), 0)?;
        let id = state.next_link;
        state.next_link = id
            .checked_add(1)
            .ok_or_else(|| Error::storage("Link IDs exhausted"))?;
        state.links.push((id, link.clone()));
        Ok(id)
    }

    fn delete_link(&self, link_id: i64) -> Result<()> {
        self.0.borrow_mut().links.retain(|(id, _)| *id != link_id);
        Ok(())
    }

    fn get_links(&self, base: &Hash, link_type: Option<u8>) -> Result<Vec<Link>> {
        Ok(self
            .0
            .borrow()
            .links
            .iter()
            .filter(|(_, l)| &l.base == base && link_type.is_none_or(|t| t == l.link_type))
            .map(|(_, link)| link.clone())
            .collect())
    }

    fn set_metadata(&self, key: &str, value: &str) -> Result<()> {
        let mut state = self.0.borrow_mut();
        if let Some(index) = state.metadata.iter().position(|(k, _)| k == key) {
            state.check_space(value.len(), state.metadata[index].1.len())?;
            state.metadata[index].1 = value.to_owned();
        } else {
            state.check_space(size_of::<(String, String)>() + key.len() + value.len(), 0)?;
            state.metadata.push((key.to_owned(), value.to_owned()));
        }
        Ok(())
    }

    fn get_metadata(&self, key: &str) -> Result<Option<String>> {
        Ok(self
            .0
            .borrow()
            .metadata
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone()))
    }

    fn vacuum(&self) -> Result<()> {
        let mut state = self.0.borrow_mut();
        state.actions.shrink_to_fit();
        state.entries.shrink_to_fit();
        state.links.shrink_to_fit();
        state.metadata.shrink_to_fit();
        Ok(())
    }

    fn check_limits(&self) -> Result<bool> {
        let state = self.0.borrow();
        Ok(state.size() <= state.max_size)
    }
}
