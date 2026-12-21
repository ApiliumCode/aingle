// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Triple indexes for efficient querying
//!
//! Implements SPO, POS, and OSP indexes for O(1) lookups:
//! - SPO: Find all triples for a subject, or subject+predicate
//! - POS: Find all triples for a predicate, or predicate+object
//! - OSP: Find all triples pointing to an object

use crate::{NodeId, Predicate, Triple, TripleId, Value};
use std::collections::{BTreeMap, HashSet};

/// Types of indexes available
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IndexType {
    /// Subject-Predicate-Object index
    SPO,
    /// Predicate-Object-Subject index
    POS,
    /// Object-Subject-Predicate index
    OSP,
}

type Profile = Vec<(Vec<u8>, usize)>;
type Profiles = BTreeMap<Profile, usize>;

/// A triple index for efficient lookups
#[derive(Debug)]
pub struct TripleIndex {
    // Build the histogram on first use. Edits only move the affected subject.
    profiles: std::sync::OnceLock<Profiles>,
    hash_subjects: usize,
    /// SPO index: subject -> predicate -> object -> triple_id
    spo: BTreeMap<Vec<u8>, BTreeMap<Vec<u8>, HashSet<TripleId>>>,
    /// POS index: predicate -> object -> subject -> triple_id
    pos: BTreeMap<Vec<u8>, BTreeMap<Vec<u8>, HashSet<TripleId>>>,
    /// OSP index: object -> subject -> predicate -> triple_id
    osp: BTreeMap<Vec<u8>, BTreeMap<Vec<u8>, HashSet<TripleId>>>,
}

impl TripleIndex {
    /// Create a new empty index
    pub fn new() -> Self {
        Self {
            profiles: Default::default(),
            hash_subjects: 0,
            spo: BTreeMap::new(),
            pos: BTreeMap::new(),
            osp: BTreeMap::new(),
        }
    }

    fn profile(predicates: &BTreeMap<Vec<u8>, HashSet<TripleId>>) -> Profile {
        predicates
            .iter()
            .map(|(p, ids)| (p.clone(), ids.len()))
            .collect()
    }

    fn change_profile(&mut self, subject: &[u8], adding: bool) {
        let Some(hist) = self.profiles.get_mut() else {
            return;
        };
        let Some(ps) = self.spo.get(subject) else {
            return;
        };
        let profile = Self::profile(ps);
        if adding {
            *hist.entry(profile).or_default() += 1;
        } else if let Some(n) = hist.get_mut(&profile) {
            *n -= 1;
            if *n == 0 {
                hist.remove(&profile);
            }
        }
    }

    /// Count a star with independent object variables. Inner lists are
    /// alternative spellings for one predicate. None requests generic evaluation.
    pub fn count_star(&self, predicates: &[Vec<Predicate>]) -> Option<u64> {
        if predicates.is_empty() || (predicates.len() > 1 && self.hash_subjects != 0) {
            // A hash and a named urn:hash:... can denote the same RDF subject.
            return None;
        }
        let keys: Vec<Vec<_>> = predicates
            .iter()
            .map(|alts| alts.iter().map(Predicate::to_bytes).collect())
            .collect();
        let hist = self.profiles.get_or_init(|| {
            let mut profiles = Profiles::new();
            for ps in self.spo.values() {
                *profiles.entry(Self::profile(ps)).or_default() += 1;
            }
            profiles
        });
        hist.iter().try_fold(0u64, |sum, (profile, subjects)| {
            let mut n = *subjects as u64;
            for options in &keys {
                let degree = options
                    .iter()
                    .filter_map(|k| profile.binary_search_by(|(p, _)| p.cmp(k)).ok())
                    .map(|i| profile[i].1 as u64)
                    .sum::<u64>();
                n = n.checked_mul(degree)?;
                if n == 0 {
                    break;
                }
            }
            sum.checked_add(n)
        })
    }

    /// Insert a triple into all indexes
    pub fn insert(&mut self, triple: &Triple, id: TripleId) {
        let s = triple.subject.to_bytes();
        let p = triple.predicate.to_bytes();
        let o = triple.object.sort_key();

        self.change_profile(&s, false);
        // SPO index
        let inserted = self
            .spo
            .entry(s.clone())
            .or_default()
            .entry(p.clone())
            .or_default()
            .insert(id.clone());

        self.change_profile(&s, true);
        if !inserted {
            return;
        }
        if matches!(triple.subject, NodeId::Hash(_)) {
            self.hash_subjects += 1;
        }
        // POS index
        self.pos
            .entry(p.clone())
            .or_default()
            .entry(o.clone())
            .or_default()
            .insert(id.clone());

        // OSP index
        self.osp
            .entry(o)
            .or_default()
            .entry(s)
            .or_default()
            .insert(id);
    }

    /// Remove a triple from all indexes
    pub fn remove(&mut self, triple: &Triple, id: &TripleId) {
        let s = triple.subject.to_bytes();
        let p = triple.predicate.to_bytes();
        let o = triple.object.sort_key();

        self.change_profile(&s, false);
        // Remove from SPO
        if let Some(predicates) = self.spo.get_mut(&s) {
            if let Some(objects) = predicates.get_mut(&p) {
                if objects.remove(id) && matches!(triple.subject, NodeId::Hash(_)) {
                    self.hash_subjects -= 1;
                }
                if objects.is_empty() {
                    predicates.remove(&p);
                }
            }
            if predicates.is_empty() {
                self.spo.remove(&s);
            }
        }

        self.change_profile(&s, true);
        // Remove from POS
        if let Some(objects) = self.pos.get_mut(&p) {
            if let Some(subjects) = objects.get_mut(&o) {
                subjects.remove(id);
                if subjects.is_empty() {
                    objects.remove(&o);
                }
            }
            if objects.is_empty() {
                self.pos.remove(&p);
            }
        }

        // Remove from OSP
        if let Some(subjects) = self.osp.get_mut(&o) {
            if let Some(predicates) = subjects.get_mut(&s) {
                predicates.remove(id);
                if predicates.is_empty() {
                    subjects.remove(&s);
                }
            }
            if subjects.is_empty() {
                self.osp.remove(&o);
            }
        }
    }

    /// Find all triple IDs for a given subject
    pub fn find_by_subject(&self, subject: &NodeId) -> Vec<TripleId> {
        let s = subject.to_bytes();
        self.spo
            .get(&s)
            .map(|predicates| {
                predicates
                    .values()
                    .flat_map(|ids| ids.iter().cloned())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Find all triple IDs for a given predicate
    pub fn find_by_predicate(&self, predicate: &Predicate) -> Vec<TripleId> {
        self.predicate_prefix(predicate, usize::MAX)
    }

    /// Stop the POS scan before allocating identifiers for the entire predicate.
    pub(crate) fn predicate_prefix(&self, predicate: &Predicate, limit: usize) -> Vec<TripleId> {
        let p = predicate.to_bytes();
        self.pos
            .get(&p)
            .map(|objects| {
                objects
                    .values()
                    .flat_map(|ids| ids.iter().cloned())
                    .take(limit)
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Find all triple IDs for a given object
    pub fn find_by_object(&self, object: &Value) -> Vec<TripleId> {
        let o = object.sort_key();
        self.osp
            .get(&o)
            .map(|subjects| {
                subjects
                    .values()
                    .flat_map(|ids| ids.iter().cloned())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Find triple IDs for subject + predicate
    pub fn find_by_subject_predicate(
        &self,
        subject: &NodeId,
        predicate: &Predicate,
    ) -> Vec<TripleId> {
        let s = subject.to_bytes();
        let p = predicate.to_bytes();
        self.spo
            .get(&s)
            .and_then(|predicates| predicates.get(&p))
            .map(|ids| ids.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Find triple IDs for predicate + object
    pub fn find_by_predicate_object(&self, predicate: &Predicate, object: &Value) -> Vec<TripleId> {
        let p = predicate.to_bytes();
        let o = object.sort_key();
        self.pos
            .get(&p)
            .and_then(|objects| objects.get(&o))
            .map(|ids| ids.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Find triple IDs for object + subject
    pub fn find_by_object_subject(&self, object: &Value, subject: &NodeId) -> Vec<TripleId> {
        let o = object.sort_key();
        let s = subject.to_bytes();
        self.osp
            .get(&o)
            .and_then(|subjects| subjects.get(&s))
            .map(|ids| ids.iter().cloned().collect())
            .unwrap_or_default()
    }

    /// Find exact triple ID (all three components)
    pub fn find_exact(
        &self,
        subject: &NodeId,
        predicate: &Predicate,
        object: &Value,
    ) -> Option<TripleId> {
        let ids = self.find_by_subject_predicate(subject, predicate);
        let o = object.sort_key();

        // Check if any of these also match the object
        for id in ids {
            if let Some(subjects) = self.osp.get(&o) {
                let s = subject.to_bytes();
                if let Some(predicates) = subjects.get(&s) {
                    if predicates.contains(&id) {
                        return Some(id);
                    }
                }
            }
        }
        None
    }

    /// Get count of unique subjects
    pub fn subject_count(&self) -> usize {
        self.spo.len()
    }

    /// Get count of unique predicates
    pub fn predicate_count(&self) -> usize {
        self.pos.len()
    }

    /// Get count of unique objects
    pub fn object_count(&self) -> usize {
        self.osp.len()
    }

    /// Clear all indexes
    pub fn clear(&mut self) {
        self.profiles.take();
        self.hash_subjects = 0;
        self.spo.clear();
        self.pos.clear();
        self.osp.clear();
    }
}

impl Default for TripleIndex {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_triple() -> Triple {
        Triple::new(
            NodeId::named("user:alice"),
            Predicate::named("has_name"),
            Value::literal("Alice"),
        )
    }

    #[test]
    fn test_insert_and_find_by_subject() {
        let mut index = TripleIndex::new();
        let triple = test_triple();
        let id = triple.id();

        index.insert(&triple, id.clone());

        let found = index.find_by_subject(&NodeId::named("user:alice"));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0], id);
    }

    #[test]
    fn test_find_by_predicate() {
        let mut index = TripleIndex::new();
        let triple = test_triple();
        let id = triple.id();

        index.insert(&triple, id.clone());

        let found = index.find_by_predicate(&Predicate::named("has_name"));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0], id);
    }

    #[test]
    fn test_find_by_object() {
        let mut index = TripleIndex::new();
        let triple = test_triple();
        let id = triple.id();

        index.insert(&triple, id.clone());

        let found = index.find_by_object(&Value::literal("Alice"));
        assert_eq!(found.len(), 1);
        assert_eq!(found[0], id);
    }

    #[test]
    fn test_remove() {
        let mut index = TripleIndex::new();
        let triple = test_triple();
        let id = triple.id();

        index.insert(&triple, id.clone());
        assert_eq!(index.find_by_subject(&triple.subject).len(), 1);

        index.remove(&triple, &id);
        assert_eq!(index.find_by_subject(&triple.subject).len(), 0);
    }

    #[test]
    fn test_find_exact() {
        let mut index = TripleIndex::new();
        let triple = test_triple();
        let id = triple.id();

        index.insert(&triple, id.clone());

        let found = index.find_exact(
            &NodeId::named("user:alice"),
            &Predicate::named("has_name"),
            &Value::literal("Alice"),
        );
        assert_eq!(found, Some(id));

        // Not found with different object
        let not_found = index.find_exact(
            &NodeId::named("user:alice"),
            &Predicate::named("has_name"),
            &Value::literal("Bob"),
        );
        assert_eq!(not_found, None);
    }

    #[test]
    fn test_multiple_triples() {
        let mut index = TripleIndex::new();

        let t1 = Triple::new(
            NodeId::named("user:alice"),
            Predicate::named("has_name"),
            Value::literal("Alice"),
        );
        let t2 = Triple::new(
            NodeId::named("user:alice"),
            Predicate::named("has_age"),
            Value::integer(30),
        );
        let t3 = Triple::new(
            NodeId::named("user:bob"),
            Predicate::named("has_name"),
            Value::literal("Bob"),
        );

        index.insert(&t1, t1.id());
        index.insert(&t2, t2.id());
        index.insert(&t3, t3.id());

        // Alice has 2 triples
        let alice_triples = index.find_by_subject(&NodeId::named("user:alice"));
        assert_eq!(alice_triples.len(), 2);

        // has_name has 2 triples
        let name_triples = index.find_by_predicate(&Predicate::named("has_name"));
        assert_eq!(name_triples.len(), 2);

        // Count checks
        assert_eq!(index.subject_count(), 2); // alice, bob
        assert_eq!(index.predicate_count(), 2); // has_name, has_age
    }
}
