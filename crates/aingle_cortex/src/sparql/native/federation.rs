// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: MPL-2.0

//! Exact, read-only star counts across disjoint immutable RDF indexes.
//! Each subject belongs to exactly one worker. Object IDs are always local.
use super::{counts::runs, Snapshot};
use aingle_graph::dag::{DagActionHash, DagSigningKey};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, io};

mod coordinator;
pub(super) mod lookup;
pub use coordinator::command;

const MAX_WIDTH: usize = 16;
type Failure = Box<dyn std::error::Error>;

/// Stable placement uses the first 64 BLAKE3 bits in little-endian order
/// over the canonical N-Triples spelling, including angle brackets.
pub fn partition(subject: &str, width: usize) -> io::Result<usize> {
    if !(1..=MAX_WIDTH).contains(&width) {
        return Err(io::Error::other("invalid shard width"));
    }
    let iri = subject
        .parse::<oxrdf::NamedNode>()
        .map_err(|_| io::Error::other("shards require IRI subjects"))?;
    let hash = blake3::hash(iri.to_string().as_bytes());
    let prefix: [u8; 8] = hash.as_bytes()[..8].try_into().expect("fixed hash prefix");
    Ok((u64::from_le_bytes(prefix) % width as u64) as usize)
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Partition {
    slot: usize,
    width: usize,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {
    partition: Partition,
    revision: String,
    nonce: String,
    predicates: Vec<String>,
}

fn valid_hash(value: &str) -> bool {
    blake3::Hash::from_hex(value).is_ok_and(|hash| hash.to_hex().as_str() == value)
}

fn valid_predicates(predicates: &[String]) -> bool {
    (1..=8).contains(&predicates.len())
        && predicates
            .iter()
            .all(|p| p.len() <= 512 && oxrdf::NamedNode::new(p.as_str()).is_ok())
        && predicates.iter().collect::<HashSet<_>>().len() == predicates.len()
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Summary {
    triples: Vec<u64>,
    subjects: Vec<u64>,
    matching_subjects: u64,
    solutions: u64,
}

impl Summary {
    fn zero(n: usize) -> Self {
        Self {
            triples: vec![0; n],
            subjects: vec![0; n],
            matching_subjects: 0,
            solutions: 0,
        }
    }

    fn count(db: &Snapshot, predicates: &[String]) -> Result<Self, &'static str> {
        let mut result = Self::zero(predicates.len());
        let mut ids = Vec::new();
        for (i, p) in predicates.iter().enumerate() {
            if let Some(id) = db.id(&format!("<{p}>")) {
                if let Some(col) = db.columns.get(&id) {
                    result.triples[i] = col.rows(false).len() as u64;
                    result.subjects[i] = col.distinct[0] as u64;
                    ids.push(id);
                }
            }
        }
        if ids.len() != predicates.len() {
            return Ok(result);
        }
        // Every subject with this predicate profile contributes the product
        // of its object multiplicities. Never join snapshot-local object IDs.
        'profiles: for (profile, &subjects) in &db.profiles {
            let mut product = Some(subjects);
            for id in &ids {
                let Ok(i) = profile.binary_search_by_key(id, |pair| pair.0) else {
                    continue 'profiles;
                };
                product = product.and_then(|m| m.checked_mul(u64::from(profile[i].1)));
            }
            result.matching_subjects = result
                .matching_subjects
                .checked_add(subjects)
                .ok_or("subject overflow")?;
            result.solutions = result
                .solutions
                .checked_add(product.ok_or("join overflow")?)
                .ok_or("count overflow")?;
        }
        Ok(result)
    }

    fn add(&mut self, part: &Self, triples: u64) -> Result<(), &'static str> {
        if part.triples.len() != self.triples.len()
            || part.subjects.len() != self.subjects.len()
            || part.matching_subjects > part.solutions
            || part
                .subjects
                .iter()
                .zip(&part.triples)
                .any(|(&n, &m)| n > m || m > triples || n < part.matching_subjects)
        {
            return Err("invalid shard counts");
        }
        for (sum, n) in self
            .triples
            .iter_mut()
            .chain(&mut self.subjects)
            .chain([&mut self.matching_subjects, &mut self.solutions])
            .zip(
                part.triples
                    .iter()
                    .chain(&part.subjects)
                    .chain([&part.matching_subjects, &part.solutions]),
            )
        {
            *sum = sum.checked_add(*n).ok_or("global count overflow")?;
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Contribution {
    summary: Summary,
    signature: Vec<u8>,
}

fn challenge(
    request: &Request,
    digest: &str,
    action: &str,
    summary: &Summary,
) -> Result<DagActionHash, &'static str> {
    let bytes = serde_json::to_vec(&(
        "aingle.rdf.subject-shard.counts.v1",
        request,
        digest,
        action,
        summary,
    ))
    .map_err(|_| "invalid shard receipt")?;
    Ok(DagActionHash(*blake3::hash(&bytes).as_bytes()))
}

impl Partition {
    pub(super) fn configured(db: &Snapshot) -> Result<Option<Self>, Failure> {
        let Some(value) = std::env::var_os("AINGLE_INDEX_PARTITION") else {
            return Ok(None);
        };
        let (slot, width) = value
            .to_str()
            .and_then(|v| v.split_once('/'))
            .ok_or("expected zero-based slot/width")?;
        let (slot, width) = (slot.parse::<usize>()?, width.parse::<usize>()?);
        if !(1..=MAX_WIDTH).contains(&width) || slot >= width || db.count == 0 {
            return Err("invalid or empty subject partition".into());
        }
        for col in db.columns.values() {
            for (id, _) in runs(col.rows(false)) {
                if partition(db.text(id), width)? != slot {
                    return Err("snapshot contains a subject owned by another shard".into());
                }
            }
        }
        Ok(Some(Self { slot, width }))
    }

    pub(super) fn contribute(
        self,
        db: &Snapshot,
        action: &DagActionHash,
        key: &DagSigningKey,
        request: Request,
    ) -> Result<Contribution, &'static str> {
        if request.partition != self
            || !valid_predicates(&request.predicates)
            || !valid_hash(&request.nonce)
            || !valid_hash(&request.revision)
        {
            return Err("invalid shard request");
        }
        let summary = Summary::count(db, &request.predicates)?;
        let hash = challenge(&request, &db.digest.to_hex(), &action.to_hex(), &summary)?;
        Ok(Contribution {
            summary,
            signature: key.sign_hash(&hash),
        })
    }
}
