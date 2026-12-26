// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! A user's countersignature travels inside the node-signed action. The existing
//! v1 canonical format and hashes of previously stored actions remain unchanged.
use super::{DagAction, DagActionHash, DagPayload, DagVerifyingKey};
use crate::{Error, NodeId, Result};
use serde::{Deserialize, Serialize};

const DOMAIN: &str = "aingle-user-v1";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserProof {
    pub account: String,
    pub key: String,
    pub signature: Vec<u8>,
}

fn invalid() -> Error {
    Error::Config("Invalid user signature or account".into())
}

impl UserProof {
    pub fn author(&self) -> NodeId {
        NodeId::named(format!("user:{}", self.account))
    }

    /// The browser signs the raw 32-byte digest. The node key, parent and
    /// exact ordered operations are all covered, including provenance.
    pub fn challenge(
        &self,
        node: &DagVerifyingKey,
        parent: DagActionHash,
        ops: &[DagPayload],
    ) -> Result<DagActionHash> {
        if self.account.is_empty()
            || self.account.len() > 80
            || !self
                .account
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-@".contains(&b))
            || !self.key.is_ascii()
            || self.key != DagVerifyingKey::from_hex(&self.key)?.to_hex()
            || self.key == node.to_hex()
            || ops.is_empty()
            || !ops.iter().all(|op| {
                matches!(
                    op,
                    DagPayload::TripleInsert { .. } | DagPayload::TripleDelete { .. }
                )
            })
        {
            return Err(invalid());
        }
        let bytes = serde_json::to_vec(ops).map_err(|_| invalid())?;
        let operations = blake3::hash(&bytes).to_hex();
        let message = format!(
            "{DOMAIN}\n{}\n{}\n{}\n{}\n{}",
            node.to_hex(),
            parent.to_hex(),
            self.account,
            self.key,
            operations
        );
        Ok(DagActionHash(*blake3::hash(message.as_bytes()).as_bytes()))
    }

    pub fn attach(&self, mut ops: Vec<DagPayload>) -> Result<DagPayload> {
        ops.push(DagPayload::Custom {
            payload_type: DOMAIN.into(),
            payload_summary: self.account.clone(),
            payload: Some(serde_json::to_value(self).map_err(|_| invalid())?),
            subject: None,
        });
        Ok(DagPayload::Batch { ops })
    }

    /// A legacy node-only revision has no actor. A malformed claim never
    /// falls back to node-only verification.
    pub fn verify_action(action: &DagAction, node: &DagVerifyingKey) -> Result<Option<Self>> {
        let claims_user = action
            .author
            .as_name()
            .is_some_and(|id| id.starts_with("user:"));
        if let DagPayload::Batch { ops } = &action.payload {
            if let Some((
                DagPayload::Custom {
                    payload_type,
                    payload_summary,
                    payload: Some(raw),
                    subject: None,
                },
                changes,
            )) = ops.split_last()
            {
                if payload_type == DOMAIN {
                    let user: Self = serde_json::from_value(raw.clone()).map_err(|_| invalid())?;
                    if action.author != user.author()
                        || action.parents.len() != 1
                        || *payload_summary != user.account
                    {
                        return Err(invalid());
                    }
                    let message = user.challenge(node, action.parents[0], changes)?;
                    DagVerifyingKey::from_hex(&user.key)?
                        .verify_digest(&message, &user.signature)?;
                    return Ok(Some(user));
                }
            }
            if ops
                .iter()
                .any(|op| matches!(op,DagPayload::Custom{payload_type,..} if payload_type==DOMAIN))
            {
                return Err(invalid());
            }
        }
        if claims_user {
            return Err(invalid());
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dag::{DagSigningKey, TripleInsertPayload};
    use aingle_time::Timestamp;

    #[test]
    fn user_signature_binds_name_parent_graph_and_exact_changes() {
        let user = DagSigningKey::generate();
        let node = DagSigningKey::generate();
        let parent = DagActionHash([3; 32]);
        let mut actor = UserProof {
            account: "alice".into(),
            key: user.public_key_hex(),
            signature: vec![],
        };
        let change = DagPayload::TripleInsert {
            triples: vec![TripleInsertPayload {
                subject: "urn:s".into(),
                predicate: "urn:p".into(),
                object: serde_json::json!("old"),
                provenance: None,
            }],
        };
        let ops = vec![change];
        actor.signature = user.sign_hash(
            &actor
                .challenge(&node.verifying_key(), parent, &ops)
                .unwrap(),
        );
        let mut action = DagAction {
            author: actor.author(),
            parents: vec![parent],
            seq: 1,
            timestamp: Timestamp::now(),
            payload: actor.attach(ops).unwrap(),
            signature: None,
        };
        node.sign(&mut action);
        let check = |a: &DagAction| {
            UserProof::verify_action(a, &node.verifying_key()).is_ok_and(|p| p.is_some())
        };
        assert!(check(&action));
        assert!(
            UserProof::verify_action(&action, &DagSigningKey::generate().verifying_key()).is_err()
        );
        let mut altered = action.clone();
        altered.author = NodeId::named("user:bob");
        node.sign(&mut altered);
        assert!(!check(&altered));
        altered = action.clone();
        altered.parents[0] = DagActionHash([4; 32]);
        node.sign(&mut altered);
        assert!(!check(&altered));
        if let DagPayload::Batch { ref mut ops } = action.payload {
            if let DagPayload::TripleInsert { ref mut triples } = ops[0] {
                triples[0].object = serde_json::json!("new");
            }
        }
        node.sign(&mut action);
        assert!(!check(&action));
    }
}
