// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! A dedicated Córtex peer attests one pinned node's head. It never accepts
//! graph operations, issues user credentials or participates in consensus.
pub(crate) mod group;
use crate::state::AppState;
use aingle_graph::dag::{DagActionHash, DagSigningKey, DagStore, DagVerifyingKey};
use axum::{
    extract::{DefaultBodyLimit, State},
    http::StatusCode,
    routing::post,
    Json, Router,
};
use serde::{Deserialize, Serialize};
use std::{path::Path, sync::Arc};

const BAD: StatusCode = StatusCode::BAD_REQUEST;
const IO: StatusCode = StatusCode::INTERNAL_SERVER_ERROR;
const FORK: StatusCode = StatusCode::CONFLICT;
type Result<T> = std::result::Result<T, StatusCode>;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Checkpoint {
    pub signer: String,
    pub parent: String,
    pub tip: String,
    pub seq: u64,
    pub signature: String,
}

fn digest(message: String) -> DagActionHash {
    DagActionHash(*blake3::hash(message.as_bytes()).as_bytes())
}

impl Checkpoint {
    pub fn signed(
        signer: &DagSigningKey,
        id: DagActionHash,
        action: &aingle_graph::dag::DagAction,
    ) -> Option<Self> {
        if action.parents.len() != 1
            || action.compute_hash() != id
            || !signer.verifying_key().verify(action).ok()?
        {
            return None;
        }
        let mut link = Self {
            signer: signer.public_key_hex(),
            parent: action.parents[0].to_hex(),
            tip: id.to_hex(),
            seq: action.seq,
            signature: String::new(),
        };
        link.signature = hex::encode(signer.sign_hash(&link.digest()));
        Some(link)
    }

    pub fn digest(&self) -> DagActionHash {
        digest(format!(
            "aingle-checkpoint-v1\n{}\n{}\n{}\n{}",
            self.signer, self.parent, self.tip, self.seq
        ))
    }
}

#[derive(Serialize, Deserialize)]
struct Head {
    signer: String,
    witness: String,
    tip: String,
    seq: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Query {
    nonce: String,
    checkpoint: Option<Checkpoint>,
}

struct Witness {
    db: sled::Db,
    source: DagVerifyingKey,
    key: Arc<DagSigningKey>,
    genesis: String,
}

fn valid(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
}

impl Witness {
    fn new(db: sled::Db, source: DagVerifyingKey, key: Arc<DagSigningKey>) -> Result<Self> {
        if key.public_key_hex() == source.to_hex() {
            return Err(BAD);
        }
        let genesis = DagStore::new().init_or_migrate(0).map_err(|_| IO)?;
        let first = Head {
            signer: source.to_hex(),
            witness: key.public_key_hex(),
            tip: genesis.to_hex(),
            seq: 0,
        };
        let raw = serde_json::to_vec(&first).map_err(|_| IO)?;
        if db.is_empty() {
            db.compare_and_swap(b"head", None::<&[u8]>, Some(raw))
                .map_err(|_| IO)?
                .map_err(|_| FORK)?;
            db.flush().map_err(|_| IO)?;
        }
        let peer = Self {
            db,
            source,
            key,
            genesis: genesis.to_hex(),
        };
        let head = peer.read()?;
        if head.signer != first.signer || head.witness != first.witness {
            return Err(FORK);
        }
        // A partial local rollback must not turn a previous checkpoint into
        // the latest attestation. Validate the complete journal on reopen.
        let mut tip = head.tip;
        let mut upper = None;
        let mut entries = 1;
        while tip != peer.genesis {
            let bytes = peer.db.get(tip.as_bytes()).map_err(|_| IO)?.ok_or(IO)?;
            let link: Checkpoint = serde_json::from_slice(&bytes).map_err(|_| IO)?;
            peer.verify_link(&link)?;
            let ordered = match upper {
                None => link.seq == head.seq,
                Some(child) => link.seq < child,
            };
            if link.tip != tip || !ordered || link.seq == 0 {
                return Err(FORK);
            }
            tip = link.parent;
            upper = Some(link.seq);
            entries += 1;
        }
        if entries != peer.db.len() || (entries == 1 && head.seq != 0) {
            return Err(FORK);
        }
        Ok(peer)
    }

    fn read(&self) -> Result<Head> {
        let bytes = self.db.get(b"head").map_err(|_| IO)?.ok_or(IO)?;
        serde_json::from_slice(&bytes).map_err(|_| IO)
    }

    fn verify_link(&self, c: &Checkpoint) -> Result<()> {
        if c.signer != self.source.to_hex()
            || !valid(&c.parent)
            || !valid(&c.tip)
            || c.tip == self.genesis
            || c.parent == c.tip
        {
            return Err(BAD);
        }
        self.source
            .verify_digest(&c.digest(), &hex::decode(&c.signature).map_err(|_| BAD)?)
            .map_err(|_| BAD)?;
        Ok(())
    }

    fn advance(&self, c: &Checkpoint) -> Result<()> {
        self.verify_link(c)?;
        let raw = serde_json::to_vec(c).map_err(|_| IO)?;
        use sled::transaction::{ConflictableTransactionError::Abort, TransactionError};
        self.db
            .transaction(|tx| {
                let mut head: Head = serde_json::from_slice(&tx.get(b"head")?.ok_or(Abort(IO))?)
                    .map_err(|_| Abort(IO))?;
                if head.tip == c.tip
                    && head.seq == c.seq
                    && tx.get(c.tip.as_bytes())?.as_deref() == Some(raw.as_slice())
                {
                    return Ok(());
                }
                if head.tip != c.parent || head.seq >= c.seq || tx.get(c.tip.as_bytes())?.is_some()
                {
                    return Err(Abort(FORK));
                }
                head.seq = c.seq;
                head.tip.clone_from(&c.tip);
                tx.insert(c.tip.as_bytes(), raw.as_slice())?;
                tx.insert(b"head", serde_json::to_vec(&head).map_err(|_| Abort(IO))?)?;
                Ok(())
            })
            .map_err(|e| match e {
                TransactionError::Abort(status) => status,
                _ => IO,
            })?;
        Ok(())
    }

    fn answer(&self, query: Query) -> Result<Json<serde_json::Value>> {
        if !valid(&query.nonce) {
            return Err(BAD);
        }
        if let Some(c) = query.checkpoint {
            self.advance(&c)?;
        }
        let head = self.read()?;
        // Never sign a state that might only exist in the write buffer.
        self.db.flush().map_err(|_| IO)?;
        let hash = digest(format!(
            "aingle-witness-v1\n{}\n{}\n{}\n{}\n{}",
            head.witness, head.signer, head.tip, head.seq, query.nonce
        ));
        Ok(Json(
            serde_json::json!({"witness":head.witness,"signer":head.signer,"tip":head.tip,"seq":head.seq,"nonce":query.nonce,"signature":hex::encode(self.key.sign_hash(&hash))}),
        ))
    }
}

async fn answer(
    State(peer): State<Arc<Witness>>,
    Json(q): Json<Query>,
) -> Result<Json<serde_json::Value>> {
    tokio::task::spawn_blocking(move || peer.answer(q))
        .await
        .map_err(|_| IO)?
}

pub(crate) fn router(dir: &Path, state: &AppState) -> Router {
    let signer =
        std::fs::read_to_string(dir.join("source.pub")).expect("Missing pinned source key");
    let source = DagVerifyingKey::from_hex(signer.trim()).expect("Invalid source key");
    let key = state.dag_signing_key.clone().expect("Missing witness key");
    let path = dir.join("checkpoints.sled");
    let db = sled::open(path).expect("Cannot open witness journal");
    assert!(
        !db.is_empty() || std::env::var("AINGLE_WITNESS_INIT").as_deref() == Ok("1"),
        "Refusing to initialize a new witness journal without explicit enrollment"
    );
    let peer = Witness::new(db, source, key).expect("Witness identity or journal mismatch");
    Router::new()
        .route("/api/v1/witness", post(answer))
        .layer(DefaultBodyLimit::max(2048))
        .with_state(Arc::new(peer))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_valid_successor_can_advance_a_witness() {
        let node = DagSigningKey::generate();
        let other = DagSigningKey::generate();
        let witness = DagSigningKey::generate();
        let db = sled::Config::new().temporary(true).open().unwrap();
        let peer = Witness::new(db, node.verifying_key(), Arc::new(witness)).unwrap();
        let head = peer.read().unwrap();
        let link = |key: &DagSigningKey, parent: &str, name: &str, seq| {
            let mut c = Checkpoint {
                signer: key.public_key_hex(),
                parent: parent.into(),
                tip: blake3::hash(name.as_bytes()).to_hex().to_string(),
                seq,
                signature: String::new(),
            };
            c.signature = hex::encode(key.sign_hash(&c.digest()));
            c
        };
        let next = link(&node, &head.tip, "one", 1);
        assert!(peer.advance(&link(&other, &head.tip, "one", 1)).is_err());
        let mut tampered = next.clone();
        tampered.seq = 5;
        assert!(peer.advance(&tampered).is_err());
        peer.advance(&next).unwrap();
        peer.advance(&next).unwrap();
        assert!(peer.advance(&link(&node, &head.tip, "fork", 2)).is_err());
        assert!(peer.advance(&link(&node, &next.tip, "bad", 1)).is_err());
        let mut cycle = link(&node, &next.tip, "cycle", 2);
        cycle.tip.clone_from(&head.tip);
        cycle.signature = hex::encode(node.sign_hash(&cycle.digest()));
        assert!(peer.advance(&cycle).is_err());
        assert_eq!(peer.read().unwrap().tip, next.tip);
        let db = peer.db.clone();
        assert!(Witness::new(db.clone(), node.verifying_key(), peer.key.clone()).is_ok());
        db.insert(b"head", serde_json::to_vec(&head).unwrap())
            .unwrap();
        assert!(Witness::new(db, node.verifying_key(), peer.key.clone()).is_err());
        assert!(peer
            .answer(Query {
                nonce: "invalid".into(),
                checkpoint: None
            })
            .is_err());
    }
}
