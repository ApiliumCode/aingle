// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Storage factory for dynamic backend selection
//!
//! Creates the appropriate storage backend based on configuration.

use crate::config::{StorageBackendType, StorageConfig};
#[cfg(not(all(feature = "sqlite", feature = "rocksdb")))]
use crate::error::Error;
use crate::error::Result;
use crate::storage_trait::{StorageBackend, StorageStats};
use crate::types::{Action, Entry, Hash, Link, Record};

/// Dynamic storage wrapper that can hold any backend
pub enum DynamicStorage {
    #[cfg(not(any(feature = "sqlite", feature = "rocksdb")))]
    Memory(crate::memory_storage::MemoryStorage),
    #[cfg(feature = "sqlite")]
    Sqlite(crate::storage::Storage),
    #[cfg(feature = "rocksdb")]
    Rocksdb(crate::rocks_storage::RocksStorage),
}

impl DynamicStorage {
    /// Create storage from configuration
    pub fn from_config(config: StorageConfig) -> Result<Self> {
        match config.backend {
            #[cfg(feature = "sqlite")]
            StorageBackendType::Sqlite => {
                let storage = crate::storage::Storage::open(config)?;
                Ok(DynamicStorage::Sqlite(storage))
            }
            #[cfg(not(feature = "sqlite"))]
            StorageBackendType::Sqlite => Err(Error::storage(
                "SQLite backend not available. Compile with --features sqlite",
            )),

            #[cfg(feature = "rocksdb")]
            StorageBackendType::Rocksdb => {
                let storage = crate::rocks_storage::RocksStorage::open(config)?;
                Ok(DynamicStorage::Rocksdb(storage))
            }
            #[cfg(not(feature = "rocksdb"))]
            StorageBackendType::Rocksdb => Err(Error::storage(
                "RocksDB backend not available. Compile with --features rocksdb",
            )),

            #[cfg(feature = "sqlite")]
            StorageBackendType::Memory => {
                // Memory mode uses SQLite in-memory
                let storage = crate::storage::Storage::memory()?;
                Ok(DynamicStorage::Sqlite(storage))
            }
            #[cfg(all(not(feature = "sqlite"), feature = "rocksdb"))]
            StorageBackendType::Memory => {
                // Fallback to RocksDB temp storage
                let storage = crate::rocks_storage::RocksStorage::memory()?;
                Ok(DynamicStorage::Rocksdb(storage))
            }
            #[cfg(not(any(feature = "sqlite", feature = "rocksdb")))]
            StorageBackendType::Memory => Ok(Self::Memory(
                crate::memory_storage::MemoryStorage::new(config)?,
            )),
        }
    }

    fn backend(&self) -> &dyn StorageBackend {
        match self {
            #[cfg(not(any(feature = "sqlite", feature = "rocksdb")))]
            Self::Memory(storage) => storage,
            #[cfg(feature = "sqlite")]
            Self::Sqlite(storage) => storage,
            #[cfg(feature = "rocksdb")]
            Self::Rocksdb(storage) => storage,
        }
    }

    /// Get the backend type name
    pub fn backend_name(&self) -> &'static str {
        match self {
            #[cfg(not(any(feature = "sqlite", feature = "rocksdb")))]
            Self::Memory(_) => "memory",
            #[cfg(feature = "sqlite")]
            DynamicStorage::Sqlite(_) => "sqlite",
            #[cfg(feature = "rocksdb")]
            DynamicStorage::Rocksdb(_) => "rocksdb",
        }
    }
}

// Implement StorageBackend for DynamicStorage by delegating to inner storage
impl StorageBackend for DynamicStorage {
    fn put_action(&self, action: &Action) -> Result<Hash> {
        self.backend().put_action(action)
    }

    fn put_entry(&self, entry: &Entry) -> Result<Hash> {
        self.backend().put_entry(entry)
    }

    fn put_record(&self, record: &Record) -> Result<Hash> {
        self.backend().put_record(record)
    }

    fn put_records_batch(&self, records: &[Record]) -> Result<Vec<Hash>> {
        self.backend().put_records_batch(records)
    }

    fn get_action(&self, hash: &Hash) -> Result<Option<Action>> {
        self.backend().get_action(hash)
    }

    fn get_entry(&self, hash: &Hash) -> Result<Option<Entry>> {
        self.backend().get_entry(hash)
    }

    fn get_latest_seq(&self) -> Result<u32> {
        self.backend().get_latest_seq()
    }

    fn get_records_by_seq_range(
        &self,
        from_seq: u32,
        to_seq: u32,
        limit: u32,
    ) -> Result<Vec<Record>> {
        self.backend()
            .get_records_by_seq_range(from_seq, to_seq, limit)
    }

    fn stats(&self) -> Result<StorageStats> {
        self.backend().stats()
    }

    fn add_link(&self, link: &Link) -> Result<i64> {
        self.backend().add_link(link)
    }

    fn delete_link(&self, link_id: i64) -> Result<()> {
        self.backend().delete_link(link_id)
    }

    fn get_links(&self, base: &Hash, link_type: Option<u8>) -> Result<Vec<Link>> {
        self.backend().get_links(base, link_type)
    }

    fn set_metadata(&self, key: &str, value: &str) -> Result<()> {
        self.backend().set_metadata(key, value)
    }

    fn get_metadata(&self, key: &str) -> Result<Option<String>> {
        self.backend().get_metadata(key)
    }

    fn vacuum(&self) -> Result<()> {
        self.backend().vacuum()
    }

    fn check_limits(&self) -> Result<bool> {
        self.backend().check_limits()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::StorageConfig;

    #[test]
    #[cfg(feature = "sqlite")]
    fn test_create_sqlite_storage() {
        let config = StorageConfig::memory();
        let storage = DynamicStorage::from_config(config).unwrap();
        assert_eq!(storage.backend_name(), "sqlite");

        let stats = storage.stats().unwrap();
        assert_eq!(stats.action_count, 0);
    }

    #[test]
    #[cfg(feature = "rocksdb")]
    fn test_create_rocksdb_storage() {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);

        let unique_id = COUNTER.fetch_add(1, Ordering::SeqCst);
        let temp_dir = std::env::temp_dir().join(format!(
            "aingle_factory_test_{}_{}",
            std::process::id(),
            unique_id
        ));

        let config = StorageConfig {
            backend: StorageBackendType::Rocksdb,
            db_path: temp_dir.to_string_lossy().to_string(),
            ..Default::default()
        };

        let storage = DynamicStorage::from_config(config).unwrap();
        assert_eq!(storage.backend_name(), "rocksdb");

        let stats = storage.stats().unwrap();
        assert_eq!(stats.action_count, 0);
    }

    #[test]
    fn test_dynamic_storage_operations() {
        let config = StorageConfig::memory();
        let storage = DynamicStorage::from_config(config).unwrap();

        // Test metadata
        storage.set_metadata("test_key", "test_value").unwrap();
        let value = storage.get_metadata("test_key").unwrap();
        assert_eq!(value, Some("test_value".to_string()));

        // Test stats
        let stats = storage.stats().unwrap();
        assert_eq!(stats.action_count, 0);
    }

    #[test]
    fn test_dynamic_storage_action_operations() {
        use crate::types::{ActionType, AgentPubKey, Signature, Timestamp};

        let config = StorageConfig::memory();
        let storage = DynamicStorage::from_config(config).unwrap();

        // Create and store an action
        let action = Action {
            action_type: ActionType::Create,
            author: AgentPubKey([1u8; 32]),
            timestamp: Timestamp::now(),
            seq: 1,
            prev_action: None,
            entry_hash: Some(Hash::from_bytes(&[2u8; 32])),
            signature: Signature([0u8; 64]),
        };

        let hash = storage.put_action(&action).unwrap();
        assert!(!hash.0.is_empty());

        // Retrieve the action
        let retrieved = storage.get_action(&hash).unwrap();
        assert!(retrieved.is_some());
        let retrieved_action = retrieved.unwrap();
        assert!(matches!(retrieved_action.action_type, ActionType::Create));
        assert_eq!(retrieved_action.seq, 1);
    }

    #[test]
    fn test_dynamic_storage_entry_operations() {
        use crate::types::EntryType;

        let config = StorageConfig::memory();
        let storage = DynamicStorage::from_config(config).unwrap();

        // Create and store an entry
        let entry = Entry {
            entry_type: EntryType::App,
            content: b"test content".to_vec(),
        };

        let hash = storage.put_entry(&entry).unwrap();
        assert!(!hash.0.is_empty());

        // Retrieve the entry
        let retrieved = storage.get_entry(&hash).unwrap();
        assert!(retrieved.is_some());
        let retrieved_entry = retrieved.unwrap();
        assert!(matches!(retrieved_entry.entry_type, EntryType::App));
        assert_eq!(retrieved_entry.content, b"test content");
    }

    #[test]
    fn test_dynamic_storage_record_operations() {
        use crate::types::{ActionType, AgentPubKey, EntryType, Signature, Timestamp};

        let config = StorageConfig::memory();
        let storage = DynamicStorage::from_config(config).unwrap();

        let action = Action {
            action_type: ActionType::Create,
            author: AgentPubKey([1u8; 32]),
            timestamp: Timestamp::now(),
            seq: 1,
            prev_action: None,
            entry_hash: Some(Hash::from_bytes(&[2u8; 32])),
            signature: Signature([0u8; 64]),
        };

        let entry = Entry {
            entry_type: EntryType::App,
            content: b"record content".to_vec(),
        };

        let record = Record {
            action: action.clone(),
            entry: Some(entry),
        };

        let hash = storage.put_record(&record).unwrap();
        assert!(!hash.0.is_empty());
    }

    #[test]
    fn test_dynamic_storage_sequence() {
        use crate::types::{ActionType, AgentPubKey, Signature, Timestamp};

        let config = StorageConfig::memory();
        let storage = DynamicStorage::from_config(config).unwrap();

        let seq = storage.get_latest_seq().unwrap();
        assert_eq!(seq, 0);

        // Add an action to increment sequence
        let action = Action {
            action_type: ActionType::Create,
            author: AgentPubKey([1u8; 32]),
            timestamp: Timestamp::now(),
            seq: 1,
            prev_action: None,
            entry_hash: Some(Hash::from_bytes(&[2u8; 32])),
            signature: Signature([0u8; 64]),
        };
        storage.put_action(&action).unwrap();

        let seq_after = storage.get_latest_seq().unwrap();
        assert!(seq_after >= 1);
    }

    #[test]
    fn test_dynamic_storage_link_operations() {
        use crate::types::Timestamp;

        let config = StorageConfig::memory();
        let storage = DynamicStorage::from_config(config).unwrap();

        let base = Hash::from_bytes(&[1u8; 32]);
        let target = Hash::from_bytes(&[2u8; 32]);

        // Initially no links
        let links = storage.get_links(&base, None).unwrap();
        assert!(links.is_empty());

        // Add a link
        let link = Link {
            base: base.clone(),
            target: target.clone(),
            link_type: 1,
            tag: b"test_tag".to_vec(),
            timestamp: Timestamp::now(),
        };
        let link_id = storage.add_link(&link).unwrap();
        assert!(link_id > 0);

        // Retrieve the link
        let links = storage.get_links(&base, None).unwrap();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].link_type, 1);

        // Filter by link type
        let links_filtered = storage.get_links(&base, Some(1)).unwrap();
        assert_eq!(links_filtered.len(), 1);

        let links_wrong_type = storage.get_links(&base, Some(2)).unwrap();
        assert!(links_wrong_type.is_empty());

        // Delete the link
        storage.delete_link(link_id).unwrap();
        let links_after = storage.get_links(&base, None).unwrap();
        assert!(links_after.is_empty());
    }

    #[test]
    fn test_dynamic_storage_vacuum() {
        let config = StorageConfig::memory();
        let storage = DynamicStorage::from_config(config).unwrap();

        // Vacuum should work on empty storage
        let result = storage.vacuum();
        assert!(result.is_ok());
    }

    #[test]
    fn test_dynamic_storage_check_limits() {
        let config = StorageConfig::memory();
        let storage = DynamicStorage::from_config(config).unwrap();

        // Check limits should return within limits for empty storage
        let within_limits = storage.check_limits().unwrap();
        assert!(within_limits);
    }

    #[test]
    fn test_dynamic_storage_metadata_overwrite() {
        let config = StorageConfig::memory();
        let storage = DynamicStorage::from_config(config).unwrap();

        storage.set_metadata("key", "value1").unwrap();
        let v1 = storage.get_metadata("key").unwrap();
        assert_eq!(v1, Some("value1".to_string()));

        storage.set_metadata("key", "value2").unwrap();
        let v2 = storage.get_metadata("key").unwrap();
        assert_eq!(v2, Some("value2".to_string()));
    }

    #[test]
    fn test_dynamic_storage_metadata_not_found() {
        let config = StorageConfig::memory();
        let storage = DynamicStorage::from_config(config).unwrap();

        let value = storage.get_metadata("nonexistent").unwrap();
        assert!(value.is_none());
    }

    #[test]
    fn test_dynamic_storage_get_action_not_found() {
        let config = StorageConfig::memory();
        let storage = DynamicStorage::from_config(config).unwrap();

        let hash = Hash::from_bytes(&[99u8; 32]);
        let result = storage.get_action(&hash).unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn test_dynamic_storage_get_entry_not_found() {
        let config = StorageConfig::memory();
        let storage = DynamicStorage::from_config(config).unwrap();

        let hash = Hash::from_bytes(&[99u8; 32]);
        let result = storage.get_entry(&hash).unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn test_dynamic_storage_multiple_links() {
        use crate::types::Timestamp;

        let config = StorageConfig::memory();
        let storage = DynamicStorage::from_config(config).unwrap();

        let base = Hash::from_bytes(&[1u8; 32]);

        // Add multiple links
        for i in 0..5 {
            let target = Hash::from_bytes(&[(i + 10) as u8; 32]);
            let link = Link {
                base: base.clone(),
                target,
                link_type: (i % 2) as u8,
                tag: format!("tag_{}", i).into_bytes(),
                timestamp: Timestamp(1234567890 + i as u64),
            };
            storage.add_link(&link).unwrap();
        }

        let all_links = storage.get_links(&base, None).unwrap();
        assert_eq!(all_links.len(), 5);

        // Filter by type 0
        let type_0 = storage.get_links(&base, Some(0)).unwrap();
        assert_eq!(type_0.len(), 3); // indices 0, 2, 4

        // Filter by type 1
        let type_1 = storage.get_links(&base, Some(1)).unwrap();
        assert_eq!(type_1.len(), 2); // indices 1, 3
    }

    #[test]
    fn test_dynamic_storage_stats_after_operations() {
        use crate::types::{ActionType, AgentPubKey, Signature, Timestamp};

        let config = StorageConfig::memory();
        let storage = DynamicStorage::from_config(config).unwrap();

        // Add some actions and entries
        for i in 0..3u64 {
            let action = Action {
                action_type: ActionType::Create,
                author: AgentPubKey([1u8; 32]),
                timestamp: Timestamp(1234567890 + i),
                seq: i as u32,
                prev_action: None,
                entry_hash: Some(Hash::from_bytes(&[(i + 10) as u8; 32])),
                signature: Signature([0u8; 64]),
            };
            storage.put_action(&action).unwrap();
        }

        let stats = storage.stats().unwrap();
        assert!(stats.action_count >= 3);
    }
}

#[cfg(all(test, not(any(feature = "sqlite", feature = "rocksdb"))))]
mod memory_tests {
    use super::*;
    use crate::{ActionType, AgentPubKey, Config, EntryType, MinimalNode, Signature, Timestamp};

    fn reading(seq: u32) -> Record {
        let entry = Entry {
            entry_type: EntryType::App,
            content: seq.to_le_bytes().to_vec(),
        };
        Record {
            action: Action {
                action_type: ActionType::Create,
                author: AgentPubKey([1; 32]),
                timestamp: Timestamp(u64::from(seq)),
                seq,
                prev_action: None,
                entry_hash: Some(entry.hash()),
                signature: Signature([3; 64]),
            },
            entry: Some(entry),
        }
    }

    #[test]
    fn unavailable_persistent_backends_are_never_silently_volatile() {
        for config in [
            StorageConfig::sqlite("unused"),
            StorageConfig::rocksdb("unused"),
        ] {
            assert!(DynamicStorage::from_config(config).is_err());
        }
    }

    #[test]
    fn sensor_loop_keeps_only_recent_readings() -> Result<()> {
        use crate::{sensors::adapters::Dht22Sensor, Sensor, TransportConfig};

        let config = Config {
            transport: TransportConfig::Memory,
            enable_mdns: false,
            storage: StorageConfig {
                keep_recent: 16,
                aggressive_pruning: true,
                max_size: 16 * 1024,
                ..StorageConfig::memory()
            },
            ..Config::iot_mode()
        };
        let mut node = MinimalNode::new(config)?;
        let sensor = Dht22Sensor::new();
        // Hold the simulated temperature constant so every window has equal payload size.
        let mut pair = [sensor.read()?, sensor.read_humidity()?];
        let mut full_window_size = None;
        for sample in 0..512 {
            for reading in &mut pair {
                // Simulate timed samples without sleeping or repeating content hashes.
                reading.timestamp = 1_800_000_000_000 + sample * 5000;
                node.create_entry(reading)?;
            }
            if sample >= 7 {
                let stats = node.stats()?;
                assert_eq!((stats.actions_count, stats.entries_count), (16, 16));
                assert!((1..=16 * 1024).contains(&stats.storage_used));
                assert_eq!(
                    stats.storage_used,
                    *full_window_size.get_or_insert(stats.storage_used)
                );
            }
        }
        for (sample, retained) in [(503, false), (504, true), (511, true)] {
            for reading in &mut pair {
                reading.timestamp = 1_800_000_000_000 + sample * 5000;
                let hash = Entry::app(reading)?.hash();
                assert_eq!(node.get_entry(&hash)?.is_some(), retained);
            }
        }
        Ok(())
    }

    #[test]
    fn pruned_history_preserves_hashes_and_sorted_half_open_ranges() -> Result<()> {
        let storage = DynamicStorage::from_config(StorageConfig {
            keep_recent: 3,
            aggressive_pruning: true,
            ..StorageConfig::memory()
        })?;
        let batch = [reading(1), reading(4), reading(2), reading(3)];
        let hashes = storage.put_records_batch(&batch)?;
        assert_eq!(hashes[1], batch[1].action.hash());
        assert!(storage.get_action(&hashes[0])?.is_none());
        assert_eq!(storage.get_latest_seq()?, 4);
        storage.put_record(&batch[2])?;
        assert_eq!(storage.stats()?.action_count, 3);
        assert_eq!(storage.stats()?.entry_count, 3);
        let page = storage.get_records_by_seq_range(2, 4, 10)?;
        assert_eq!(
            page.iter().map(|r| r.action.seq).collect::<Vec<_>>(),
            [2, 3]
        );
        assert_eq!(page[0].entry.as_ref().unwrap().content, 2u32.to_le_bytes());
        assert_eq!(page[0].action.signature.0, [3; 64]);
        assert_eq!(storage.get_records_by_seq_range(3, 5, 1)?.len(), 1);
        assert!(storage.get_records_by_seq_range(1, 5, 0)?.is_empty());
        Ok(())
    }

    #[test]
    fn rejected_writes_preserve_existing_data_and_batch_atomicity() -> Result<()> {
        let storage = DynamicStorage::from_config(StorageConfig {
            max_size: 1024,
            ..StorageConfig::memory()
        })?;
        let original = storage.put_record(&reading(1))?;
        storage.set_metadata("key", "original")?;
        let mut oversized = reading(3);
        oversized.entry.as_mut().unwrap().content = vec![7; 1024];
        oversized.action.entry_hash = oversized.entry.as_ref().map(Entry::hash);
        assert!(storage
            .put_records_batch(&[reading(2), oversized.clone()])
            .is_err());
        assert!(storage.put_record(&oversized).is_err());
        assert!(storage.set_metadata("key", &"x".repeat(1024)).is_err());
        assert!(storage
            .add_link(&Link {
                base: original.clone(),
                target: original.clone(),
                link_type: 1,
                tag: vec![1; 1024],
                timestamp: Timestamp(0),
            })
            .is_err());
        assert_eq!(storage.get_metadata("key")?.as_deref(), Some("original"));
        assert!(storage.get_action(&original)?.is_some());
        assert_eq!(storage.get_latest_seq()?, 1);
        let stats = storage.stats()?;
        assert_eq!(
            (stats.action_count, stats.entry_count, stats.link_count),
            (1, 1, 0)
        );
        assert!(storage.check_limits()?);
        Ok(())
    }
}
