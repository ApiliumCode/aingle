// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

use super::Snapshot;
use aingle_graph::dag::{DagAction, DagPayload, DagVerifyingKey};
use serde::{Deserialize, Serialize};

pub(super) fn registration(digest: blake3::Hash, triples: usize, predicates: usize) -> DagPayload {
    DagPayload::Custom {
        subject: Some(format!("urn:aingle:index:{digest}")),
        payload_type: "rdf-index-v1".into(),
        payload_summary: format!("PSO/POS projection of {triples} RDF triples"),
        payload: Some(serde_json::json!({
            "blake3": digest.to_hex().as_str(), "triples": triples, "predicates": predicates
        })),
    }
}

/// Portable receipt for an index registration. The caller supplies both trust
/// anchors independently. The receipt covers the projection, not query results.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IndexProof {
    pub digest: String,
    pub triples: usize,
    pub predicates: usize,
    pub public_key: String,
    pub action_hash: String,
    pub action: DagAction,
}

impl IndexProof {
    pub(super) fn new(db: &Snapshot, public_key: String, action: DagAction) -> Self {
        Self {
            digest: db.digest.to_string(),
            triples: db.count,
            predicates: db.columns.len(),
            public_key,
            action_hash: action.compute_hash().to_hex(),
            action,
        }
    }

    /// Check the exact registration payload, action identity and Ed25519 signature.
    pub fn verify(&self, expected: blake3::Hash, trusted_key: &str) -> Result<(), String> {
        if self.digest != expected.to_hex().as_str()
            || self.action.payload != registration(expected, self.triples, self.predicates)
            || self.action_hash != self.action.compute_hash().to_hex()
        {
            return Err("index registration mismatch".into());
        }
        if !trusted_key.is_ascii() || self.public_key != trusted_key {
            return Err("untrusted index signing key".into());
        }
        let key = DagVerifyingKey::from_hex(trusted_key).map_err(|e| e.to_string())?;
        if !key.verify(&self.action).map_err(|e| e.to_string())? {
            return Err("invalid index signature".into());
        }
        Ok(())
    }

    /// Also compare the receipt with a locally opened and validated projection.
    pub fn verify_snapshot(&self, db: &Snapshot, trusted_key: &str) -> Result<(), String> {
        self.verify(db.digest, trusted_key)?;
        if self.triples != db.count || self.predicates != db.columns.len() {
            return Err("index cardinality mismatch".into());
        }
        Ok(())
    }
}
