// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Capabilities for immutable, single-subject slices. The wire protocol has
//! no query strings, graph access, URLs or witness commands.
use super::*;
use crate::rest::studio::temporal;
use axum::Extension;
use std::sync::Mutex;

pub(super) type Reply = oneshot::Sender<Option<Value>>;
pub(super) type Grants = Arc<Mutex<BTreeMap<String, (Instant, Offer)>>>;
#[derive(Debug, Deserialize, Serialize)]
pub(super) enum Request {
    List,
    Fetch(String),
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Offer {
    id: String,
    signer: String,
    reader: String,
    subject: String,
    target: String,
    base: String,
    revision: u64,
    expires: u64,
    rows: Vec<Value>,
    signature: String,
}
impl Offer {
    fn hash(&self) -> DagActionHash {
        digest(format!(
            "aingle-federated-slice-v1\n{}",
            json!([
                self.id,
                self.signer,
                self.reader,
                self.subject,
                self.target,
                self.base,
                self.revision,
                self.expires,
                self.rows
            ])
        ))
    }
    fn summary(&self) -> Value {
        json!({"id":self.id,"signer":self.signer,"reader":self.reader,"subject":self.subject,
            "target":self.target,"base":self.base,"revision":self.revision,"expires":self.expires,"count":self.rows.len()})
    }
    fn verify(&self, reader: &str, signer: &str, id: &str) -> bool {
        self.reader == reader
            && self.signer == signer
            && self.id == id
            && self.expires > now()
            && self.rows.len() <= 64
            && self
                .rows
                .iter()
                .all(|r| r["subject"].as_str() == Some(&self.subject))
            && DagVerifyingKey::from_hex(signer).is_ok_and(|k| {
                hex::decode(&self.signature)
                    .is_ok_and(|sig| k.verify_digest(&self.hash(), &sig).is_ok())
            })
    }
}

pub(super) fn answer(grants: &Grants, reader: &str, req: Request) -> Option<Value> {
    let mut store = grants.lock().ok()?;
    store.retain(|_, (end, g)| *end > Instant::now() && g.expires > now());
    match req {
        Request::List => Some(
            json!({"items":store.values().filter(|(_,g)|g.reader==reader).map(|(_,g)|g.summary()).collect::<Vec<_>>()}),
        ),
        Request::Fetch(id) => store
            .get(&id)
            .filter(|(_, g)| g.reader == reader)
            .map(|(_, g)| json!(g)),
    }
}
#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", deny_unknown_fields)]
pub(crate) enum Action {
    Grants,
    GrantRead {
        peer: String,
        subject: String,
        base: String,
        target: String,
        ttl: u64,
    },
    RevokeRead {
        id: String,
    },
    Offers {
        peer: String,
    },
    FetchRead {
        peer: String,
        id: String,
    },
    #[cfg(feature = "sparql")]
    Plan {
        query: String,
    },
    #[cfg(feature = "sparql")]
    Select {
        query: String,
        graphs: BTreeMap<String, Vec<[String; 3]>>,
    },
}
fn peer_id(net: &Handle, key: &str) -> Result<PeerId, StatusCode> {
    net.peers
        .iter()
        .find(|(_, k)| *k == key)
        .map(|(id, _)| *id)
        .ok_or(BAD)
}
async fn remote(net: &Handle, peer: &str, req: Request) -> Result<Value, StatusCode> {
    let (tx, rx) = oneshot::channel();
    net.tx
        .try_send(Command::Read(peer_id(net, peer)?, req, tx))
        .map_err(|_| StatusCode::TOO_MANY_REQUESTS)?;
    tokio::time::timeout(Duration::from_secs(4), rx)
        .await
        .ok()
        .and_then(Result::ok)
        .flatten()
        .ok_or(FORK)
}
pub(crate) async fn handle(
    State(s): State<AppState>,
    Extension(cache): Extension<temporal::Cache>,
    Json(input): Json<Action>,
) -> Result<Json<Value>, StatusCode> {
    #[cfg(feature = "sparql")]
    if let Action::Plan { query } = input {
        return select::explain(&query).map(Json);
    }
    #[cfg(feature = "sparql")]
    if let Action::Select { query, graphs } = input {
        return tokio::task::spawn_blocking(move || select::run(&query, graphs))
            .await
            .map_err(|_| IO)?
            .map(Json);
    }
    let group = s.witness_group.as_ref().ok_or(BAD)?;
    let net = group.network.as_ref().ok_or(BAD)?;
    let key = s.dag_signing_key.as_ref().ok_or(BAD)?;
    if group.conflict.load(Ordering::Acquire)
        && !matches!(input, Action::RevokeRead { .. } | Action::Grants)
    {
        return Err(FORK);
    }
    let result = match input {
        Action::Grants => {
            let mut store = net.grants.lock().map_err(|_| IO)?;
            store.retain(|_, (end, g)| *end > Instant::now() && g.expires > now());
            json!({"items":store.values().map(|(_,g)|g.summary()).collect::<Vec<_>>()})
        }
        Action::RevokeRead { id } => {
            net.grants.lock().map_err(|_| IO)?.remove(&id);
            json!({"revoked":true})
        }
        Action::GrantRead {
            peer,
            subject,
            base,
            target,
            ttl,
        } => {
            peer_id(net, &peer)?;
            if !(1..=900).contains(&ttl)
                || subject.is_empty()
                || subject.len() > 1024
                || !valid(&base)
                || !valid(&target)
            {
                return Err(BAD);
            }
            let mut rows = Vec::new();
            let revision = loop {
                let Json(page) = temporal::query(
                    State(s.clone()),
                    Extension(cache.clone()),
                    Json(temporal::Query::Frame {
                        base: base.clone(),
                        target: target.clone(),
                        subject: Some(subject.clone()),
                        offset: rows.len(),
                        limit: None,
                    }),
                )
                .await
                .map_err(|_| FORK)?;
                if page["total"].as_u64().ok_or(IO)? > 64 {
                    return Err(StatusCode::PAYLOAD_TOO_LARGE);
                }
                rows.extend_from_slice(page["rows"].as_array().ok_or(IO)?);
                if page["next"].is_null() {
                    break page["ordinal"].as_u64().ok_or(IO)?;
                }
            };
            if rows.is_empty() {
                return Err(BAD);
            }
            let mut g = Offer {
                id: hex::encode(rand::random::<[u8; 32]>()),
                reader: peer,
                signer: key.public_key_hex(),
                subject,
                target,
                base,
                revision,
                expires: now() + ttl,
                rows,
                signature: String::new(),
            };
            g.signature = hex::encode(key.sign_hash(&g.hash()));
            if serde_json::to_vec(&g).map_err(|_| IO)?.len() > 98304 {
                return Err(StatusCode::PAYLOAD_TOO_LARGE);
            }
            let mut store = net.grants.lock().map_err(|_| IO)?;
            store.retain(|_, (end, g)| *end > Instant::now() && g.expires > now());
            if group.conflict() {
                return Err(FORK);
            }
            if store.len() >= 32 {
                return Err(StatusCode::TOO_MANY_REQUESTS);
            }
            let summary = g.summary();
            store.insert(g.id.clone(), (Instant::now() + Duration::from_secs(ttl), g));
            summary
        }
        Action::Offers { peer } => remote(net, &peer, Request::List).await?,
        Action::FetchRead { peer, id } => {
            if !valid(&id) {
                return Err(BAD);
            }
            let data = remote(net, &peer, Request::Fetch(id.clone())).await?;
            let g: Offer = serde_json::from_value(data).map_err(|_| FORK)?;
            if !g.verify(&key.public_key_hex(), &peer, &id) {
                return Err(FORK);
            }
            json!(g)
        }
        #[cfg(feature = "sparql")]
        Action::Select { .. } | Action::Plan { .. } => unreachable!(),
    };
    Ok(Json(result))
}

#[cfg(feature = "sparql")]
mod select;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn grant_binds_reader_revision_and_rows() {
        let k = DagSigningKey::generate();
        let signer = k.public_key_hex();
        let mut grant = Offer {
            id: "cap".into(),
            signer: signer.clone(),
            reader: "reader".into(),
            subject: "urn:s".into(),
            target: "one".into(),
            base: "two".into(),
            revision: 1,
            expires: now() + 120,
            rows: vec![json!({"subject":"urn:s","object":"a"})],
            signature: String::new(),
        };
        grant.signature = hex::encode(k.sign_hash(&grant.hash()));
        assert!(grant.verify("reader", &signer, "cap"));
        assert!(!grant.verify("other", &signer, "cap"));
        assert!(!grant.verify("reader", &signer, "another"));
        grant.revision = 2;
        assert!(!grant.verify("reader", &signer, "cap"));
        grant.revision = 1;
        grant.rows[0]["object"] = json!("b");
        assert!(!grant.verify("reader", &signer, "cap"));
        let grants = Grants::default();
        grants
            .lock()
            .unwrap()
            .insert("cap".into(), (Instant::now(), grant));
        assert!(answer(&grants, "reader", Request::Fetch("cap".into())).is_none());
    }
}
