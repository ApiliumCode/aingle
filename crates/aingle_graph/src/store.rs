// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! The core graph storage engine.
//!
//! `GraphStore` orchestrates operations between the storage backend and the in-memory triple indexes.

use crate::{
    backends::StorageBackend, index::TripleIndex, Error, GraphStats, NodeId, Predicate, Result,
    Triple, TripleId, TriplePattern,
};
use std::collections::HashSet;
use std::sync::{Arc, RwLock};

/// The main storage engine for the graph database.
///
/// `GraphStore` provides a transactional interface for inserting, deleting,
/// and querying triples, while managing the underlying storage backend and
/// in-memory indexes for efficient lookups.
pub struct GraphStore {
    /// The pluggable storage backend (e.g., Sled, RocksDB, Memory).
    backend: Box<dyn StorageBackend>,
    // Only the dedicated revision writer skips secondary indexes. Its
    // exclusive transaction path maintains the count rebuilt on each open.
    revision_count: Option<usize>,
    /// The in-memory indexes (SPO, POS, OSP) for fast triple pattern matching.
    index: Arc<RwLock<TripleIndex>>,
}

impl GraphStore {
    /// Creates a new `GraphStore` with the given storage backend.
    ///
    /// This will also build the initial in-memory indexes from the data
    /// already present in the backend.
    pub fn new(backend: Box<dyn StorageBackend>) -> Result<Self> {
        let store = Self {
            backend,
            revision_count: None,
            index: Arc::new(RwLock::new(TripleIndex::new())),
        };
        store.rebuild_indexes()?;
        Ok(store)
    }

    #[cfg(all(feature = "dag", feature = "sled-backend", feature = "dag-sign"))]
    pub(crate) fn revision_parts(&mut self) -> Result<(sled::Db, &mut TripleIndex)> {
        let db = self
            .backend
            .as_any()
            .downcast_ref::<crate::backends::SledBackend>()
            .ok_or_else(|| Error::Config("Revision requires Sled".into()))?
            .db()
            .clone();
        let lock = Arc::get_mut(&mut self.index)
            .ok_or_else(|| Error::Index("Shared triple index".into()))?;
        Ok((
            db,
            lock.get_mut()
                .map_err(|_| Error::Index("lock poisoned".into()))?,
        ))
    }

    #[cfg(all(feature = "dag-sign", feature = "sled-backend"))]
    pub(crate) fn studio(backend: crate::backends::SledBackend) -> Result<Self> {
        let mut count = 0;
        backend.scan(|_, _| {
            count += 1;
            Ok(())
        })?;
        Ok(Self {
            backend: Box::new(backend),
            revision_count: Some(count),
            index: Arc::new(RwLock::new(TripleIndex::new())),
        })
    }

    #[cfg(all(feature = "dag-sign", feature = "sled-backend"))]
    pub(crate) fn update_revision_count(&mut self, inserted: usize, deleted: usize) {
        let n = self
            .revision_count
            .as_mut()
            .expect("compact revision store");
        *n = *n - deleted + inserted;
    }

    fn require_mutable(&self) -> Result<()> {
        if self.revision_count.is_some() {
            return Err(Error::Storage("Studio requires signed revisions".into()));
        }
        Ok(())
    }

    /// Rebuilds the in-memory indexes from the storage backend.
    fn rebuild_indexes(&self) -> Result<()> {
        let mut index = self
            .index
            .write()
            .map_err(|_| Error::Index("lock poisoned".into()))?;
        index.clear();

        for triple in self.backend.iter_all()? {
            let id = triple.id();
            index.insert(&triple, id);
        }

        Ok(())
    }

    /// Inserts a single `Triple` into the store.
    ///
    /// # Errors
    ///
    /// Returns an `Error::Duplicate` if a triple with the same content already exists.
    pub fn insert(&self, triple: Triple) -> Result<TripleId> {
        self.require_mutable()?;
        let mut index = self
            .index
            .write()
            .map_err(|_| Error::Index("lock poisoned".into()))?;
        let id = triple.id();

        // Check for duplicates
        if self.backend.get(&id)?.is_some() {
            return Err(Error::Duplicate(format!("triple {} already exists", id)));
        }

        // Store in backend
        self.backend.put(&id, &triple)?;

        // Update indexes
        index.insert(&triple, id.clone());

        Ok(id)
    }

    /// Inserts a batch of `Triple`s into the store.
    ///
    /// In batch mode, duplicates are silently skipped instead of returning an error.
    /// Uses an atomic batch write when supported by the backend (e.g., Sled).
    pub fn insert_batch(&self, triples: Vec<Triple>) -> Result<Vec<TripleId>> {
        self.require_mutable()?;
        let mut index = self
            .index
            .write()
            .map_err(|_| Error::Index("lock poisoned".into()))?;
        // Phase 1: Collect non-duplicate triples and their IDs
        let mut new_triples: Vec<(TripleId, Triple)> = Vec::with_capacity(triples.len());
        let mut seen = std::collections::HashSet::new();
        let mut all_ids = Vec::with_capacity(triples.len());

        for triple in triples {
            let id = triple.id();
            if !seen.insert(id.clone()) || self.backend.get(&id)?.is_some() {
                // Duplicate — keep the ID but don't re-insert
                all_ids.push((id, true));
            } else {
                all_ids.push((id.clone(), false));
                new_triples.push((id, triple));
            }
        }

        // Phase 2: Atomic batch write to backend
        if !new_triples.is_empty() {
            let batch_items: Vec<(&TripleId, &Triple)> = new_triples
                .iter()
                .map(|(id, triple)| (id, triple))
                .collect();
            self.backend.apply_batch(&batch_items)?;
        }

        // Phase 3: Update indexes only after successful backend write
        if !new_triples.is_empty() {
            for (id, triple) in &new_triples {
                index.insert(triple, id.clone());
            }
        }

        Ok(all_ids.into_iter().map(|(id, _)| id).collect())
    }

    /// Retrieves a `Triple` by its `TripleId`.
    pub fn get(&self, id: &TripleId) -> Result<Option<Triple>> {
        self.backend.get(id)
    }

    /// Deletes a `Triple` by its `TripleId`.
    ///
    /// # Returns
    ///
    /// `Ok(true)` if the triple was found and deleted, `Ok(false)` otherwise.
    pub fn delete(&self, id: &TripleId) -> Result<bool> {
        self.require_mutable()?;
        let mut index = self
            .index
            .write()
            .map_err(|_| Error::Index("lock poisoned".into()))?;
        // Get the triple first to update indexes
        if let Some(triple) = self.backend.get(id)? {
            self.backend.delete(id)?;

            index.remove(&triple, id);

            Ok(true)
        } else {
            Ok(false)
        }
    }

    #[cfg(feature = "sled-backend")]
    pub(crate) fn scan_page(
        &self,
        pattern: &TriplePattern,
        offset: usize,
        limit: usize,
    ) -> Result<(Vec<Triple>, usize)> {
        let sled = self
            .backend
            .as_any()
            .downcast_ref::<crate::backends::SledBackend>()
            .ok_or_else(|| Error::Config("Expected Sled writer".into()))?;
        let mut rows = Vec::new();
        let mut total = 0;
        let mut budget = 32 * 1024 * 1024usize;
        sled.scan(|_, bytes| {
            let row = Triple::from_bytes(bytes)
                .ok_or_else(|| Error::Storage("Unreadable triple".into()))?;
            if pattern.matches(&row) {
                if total >= offset && rows.len() < limit {
                    if limit != usize::MAX {
                        budget = budget
                            .checked_sub(bytes.len())
                            .ok_or_else(|| Error::Config("Use smaller Studio pages".into()))?;
                    }
                    rows.push(row);
                }
                total += 1;
            }
            Ok(())
        })?;
        Ok((rows, total))
    }

    /// Finds all triples that match a given `TriplePattern`.
    ///
    /// The store will attempt to use the most efficient index based on the
    /// components specified in the pattern.
    pub fn find(&self, pattern: TriplePattern) -> Result<Vec<Triple>> {
        #[cfg(feature = "sled-backend")]
        if self.revision_count.is_some() {
            return self
                .scan_page(&pattern, 0, usize::MAX)
                .map(|(rows, _)| rows);
        }
        let index = self
            .index
            .read()
            .map_err(|_| Error::Index("lock poisoned".into()))?;

        // Determine the best index to use based on pattern
        let ids = match (&pattern.subject, &pattern.predicate, &pattern.object) {
            // Exact match - use SPO with all components
            (Some(s), Some(p), Some(o)) => {
                if let Some(id) = index.find_exact(s, p, o) {
                    vec![id]
                } else {
                    vec![]
                }
            }
            // Subject + Predicate - use SPO
            (Some(s), Some(p), None) => index.find_by_subject_predicate(s, p),
            // Predicate + Object - use POS
            (None, Some(p), Some(o)) => index.find_by_predicate_object(p, o),
            // Object + Subject - use OSP
            (Some(s), None, Some(o)) => index.find_by_object_subject(o, s),
            // Subject only - use SPO
            (Some(s), None, None) => index.find_by_subject(s),
            // Predicate only - use POS
            (None, Some(p), None) => index.find_by_predicate(p),
            // Object only - use OSP
            (None, None, Some(o)) => index.find_by_object(o),
            // Wildcard - scan all
            (None, None, None) => {
                return self.backend.iter_all();
            }
        };

        // Fetch full triples from the backend using the retrieved IDs.
        let mut triples = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(triple) = self.backend.get(&id)? {
                triples.push(triple);
            }
        }

        Ok(triples)
    }

    /// Returns `true` if a triple with the same content already exists in the store.
    pub fn contains(&self, triple: &Triple) -> Result<bool> {
        let id = triple.id();
        Ok(self.backend.get(&id)?.is_some())
    }

    /// Traverses the graph starting from a node and following a set of predicates.
    pub fn traverse(&self, start: &NodeId, predicates: &[Predicate]) -> Result<Vec<NodeId>> {
        let mut visited = HashSet::new();
        let mut result = Vec::new();
        let mut frontier = vec![start.clone()];

        visited.insert(start.clone());

        while let Some(current) = frontier.pop() {
            // Find all outgoing edges
            let triples = if predicates.is_empty() {
                // Follow all predicates
                self.find(TriplePattern::subject(current.clone()))?
            } else {
                // Follow specific predicates
                let mut all_triples = Vec::new();
                for pred in predicates {
                    let pattern =
                        TriplePattern::subject(current.clone()).with_predicate(pred.clone());
                    all_triples.extend(self.find(pattern)?);
                }
                all_triples
            };

            // Collect connected nodes
            for triple in triples {
                if let Some(node) = triple.object.as_node() {
                    if !visited.contains(node) {
                        visited.insert(node.clone());
                        result.push(node.clone());
                        frontier.push(node.clone());
                    }
                }
            }
        }

        Ok(result)
    }

    /// Evaluate an unrestricted subject-star count under the index read lock.
    pub fn count_star(&self, predicates: &[Vec<crate::Predicate>]) -> Result<Option<u64>> {
        if self.revision_count.is_some() {
            return Ok(None);
        }
        Ok(self
            .index
            .read()
            .map_err(|_| Error::Index("lock poisoned".into()))?
            .count_star(predicates))
    }

    /// Return at most `limit` triples in native predicate index order.
    pub fn predicate_prefix(
        &self,
        predicate: &crate::Predicate,
        limit: usize,
    ) -> Result<Vec<Triple>> {
        #[cfg(feature = "sled-backend")]
        if self.revision_count.is_some() {
            let pattern = TriplePattern::any().with_predicate(predicate.clone());
            return self.scan_page(&pattern, 0, limit).map(|(rows, _)| rows);
        }
        let index = self
            .index
            .read()
            .map_err(|_| Error::Index("lock poisoned".into()))?;
        let ids = index.predicate_prefix(predicate, limit);
        let mut rows = Vec::with_capacity(ids.len());
        for id in ids {
            if let Some(t) = self.backend.get(&id)? {
                rows.push(t);
            }
        }
        Ok(rows)
    }

    /// Returns the total number of triples in the store.
    pub fn count(&self) -> usize {
        self.revision_count.unwrap_or_else(|| self.backend.count())
    }

    /// Access the underlying storage backend as `Any` for downcasting
    /// (e.g. to reach the Sled `Db` for the shared persistent DAG).
    pub fn backend_as_any(&self) -> &dyn std::any::Any {
        self.backend.as_any()
    }

    /// Flushes any buffered writes to the underlying storage backend.
    ///
    /// For persistent backends (e.g., Sled), this ensures all data is
    /// written to disk. For in-memory backends, this is a no-op.
    pub fn flush(&self) -> Result<()> {
        self.backend.flush()
    }

    /// Returns statistics about the graph, such as triple and node counts.
    pub fn stats(&self) -> GraphStats {
        let index = self.index.read().ok();

        GraphStats {
            triple_count: self.count(),
            subject_count: index.as_ref().map(|i| i.subject_count()).unwrap_or(0),
            predicate_count: index.as_ref().map(|i| i.predicate_count()).unwrap_or(0),
            object_count: index.as_ref().map(|i| i.object_count()).unwrap_or(0),
            storage_bytes: self.backend.size_bytes(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backends::memory::MemoryBackend;
    use crate::Value;

    fn test_store() -> GraphStore {
        let backend = MemoryBackend::new();
        GraphStore::new(Box::new(backend)).unwrap()
    }

    #[test]
    fn test_insert_and_get() {
        let store = test_store();
        let triple = Triple::new(
            NodeId::named("user:alice"),
            Predicate::named("has_name"),
            Value::literal("Alice"),
        );

        let id = store.insert(triple.clone()).unwrap();
        let retrieved = store.get(&id).unwrap().unwrap();

        assert_eq!(retrieved.subject, triple.subject);
        assert_eq!(retrieved.predicate, triple.predicate);
        assert_eq!(retrieved.object, triple.object);
    }

    #[test]
    fn test_duplicate_insert() {
        let store = test_store();
        let triple = Triple::new(
            NodeId::named("a"),
            Predicate::named("p"),
            Value::literal("b"),
        );

        store.insert(triple.clone()).unwrap();
        let result = store.insert(triple);

        assert!(matches!(result, Err(Error::Duplicate(_))));
    }

    #[test]
    fn test_find_by_subject() {
        let store = test_store();

        store
            .insert(Triple::new(
                NodeId::named("user:alice"),
                Predicate::named("has_name"),
                Value::literal("Alice"),
            ))
            .unwrap();

        store
            .insert(Triple::new(
                NodeId::named("user:alice"),
                Predicate::named("has_age"),
                Value::integer(30),
            ))
            .unwrap();

        store
            .insert(Triple::new(
                NodeId::named("user:bob"),
                Predicate::named("has_name"),
                Value::literal("Bob"),
            ))
            .unwrap();

        let alice_triples = store
            .find(TriplePattern::subject(NodeId::named("user:alice")))
            .unwrap();
        assert_eq!(alice_triples.len(), 2);
    }

    #[test]
    fn test_delete() {
        let store = test_store();
        let triple = Triple::new(
            NodeId::named("a"),
            Predicate::named("p"),
            Value::literal("b"),
        );

        let id = store.insert(triple).unwrap();
        assert_eq!(store.count(), 1);

        let deleted = store.delete(&id).unwrap();
        assert!(deleted);
        assert_eq!(store.count(), 0);
    }

    #[test]
    fn test_traverse() {
        let store = test_store();

        // Create a simple graph: alice -> bob -> charlie
        store
            .insert(Triple::link(
                NodeId::named("user:alice"),
                Predicate::named("knows"),
                NodeId::named("user:bob"),
            ))
            .unwrap();

        store
            .insert(Triple::link(
                NodeId::named("user:bob"),
                Predicate::named("knows"),
                NodeId::named("user:charlie"),
            ))
            .unwrap();

        let reachable = store
            .traverse(&NodeId::named("user:alice"), &[Predicate::named("knows")])
            .unwrap();

        assert_eq!(reachable.len(), 2);
        assert!(reachable.contains(&NodeId::named("user:bob")));
        assert!(reachable.contains(&NodeId::named("user:charlie")));
    }
}
