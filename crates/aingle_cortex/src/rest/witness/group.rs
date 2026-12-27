// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! One writer can witness other writers without exposing its graph. Discovery
//! only maps pre-authorized node keys to short-lived network endpoints.
use super::{digest, valid, Checkpoint, Query, Witness, BAD, FORK, IO};
use crate::{server::TlsListener, state::AppState};
use aingle_graph::{
    dag::{DagActionHash, DagSigningKey, DagStore, DagVerifyingKey},
    GraphDB,
};
use axum::{
    extract::{DefaultBodyLimit, State},
    http::StatusCode,
    routing::post,
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    net::{Ipv4Addr, SocketAddrV4},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::{Notify, RwLock};

#[cfg(feature = "witness-internet")]
pub(crate) mod internet;

const GROUP: Ipv4Addr = Ipv4Addr::new(239, 255, 42, 17);
const FRESH: u64 = 12;
const ROUND: Duration = Duration::from_secs(3);
const MAX_LINKS: usize = 64;
type Fallible<T> = std::result::Result<T, String>;
type Members = BTreeMap<String, Arc<Witness>>;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    signer: String,
    listen: SocketAddrV4,
    discovery_port: u16,
    members: Vec<String>,
    threshold: usize,
    #[serde(default)]
    contacts: BTreeMap<String, SocketAddrV4>,
    #[cfg(feature = "witness-internet")]
    internet: Option<internet::Config>,
}

fn allowed_ip(ip: Ipv4Addr) -> bool {
    ip.is_private() || ip.is_loopback() || ip.is_link_local()
}

impl Config {
    fn group_id(&self, own: &str, ca: &[u8]) -> Fallible<String> {
        let mut members = self.members.clone();
        members.sort();
        members.dedup();
        if self.signer != own
            || !(2..=9).contains(&members.len())
            || members.len() != self.members.len()
            || !members.iter().any(|k| k == own)
            || members
                .iter()
                .any(|k| !valid(k) || DagVerifyingKey::from_hex(k).is_err())
            || !(1..members.len()).contains(&self.threshold)
            || self.discovery_port == 0
            || !allowed_ip(*self.listen.ip())
            || self.contacts.iter().any(|(key, addr)| {
                key == own || !members.contains(key) || !self.valid_address(*addr)
            })
        {
            return Err("Invalid witness membership, threshold or network interface".into());
        }
        Ok(blake3::hash(
            format!(
                "aingle-group-v1\n{}\n{}\n{}",
                self.threshold,
                blake3::hash(ca),
                members.join("\n")
            )
            .as_bytes(),
        )
        .to_hex()
        .to_string())
    }

    fn valid_address(&self, addr: SocketAddrV4) -> bool {
        addr.port() != 0
            && allowed_ip(*addr.ip())
            && addr.ip().is_loopback() == self.listen.ip().is_loopback()
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Beacon {
    group: String,
    key: String,
    listen: SocketAddrV4,
    issued: u64,
    signature: String,
}

impl Beacon {
    fn hash(&self) -> DagActionHash {
        digest(format!(
            "aingle-discovery-v1\n{}\n{}\n{}\n{}",
            self.group, self.key, self.listen, self.issued
        ))
    }

    fn issue(node: &DagSigningKey, group: &str, listen: SocketAddrV4, issued: u64) -> Self {
        let mut b = Self {
            group: group.into(),
            key: node.public_key_hex(),
            listen,
            issued,
            signature: String::new(),
        };
        b.signature = hex::encode(node.sign_hash(&b.hash()));
        b
    }

    fn accept(
        &self,
        c: &Config,
        id: &str,
        own: &str,
        from: Ipv4Addr,
        clock: u64,
        seen: &mut BTreeMap<String, Beacon>,
    ) -> bool {
        if self.group != id
            || self.key == own
            || !c.members.contains(&self.key)
            || self.issued.abs_diff(clock) > FRESH
            || self.listen.ip() != &from
            || !c.valid_address(self.listen)
            || seen
                .get(&self.key)
                .is_some_and(|prior| prior.issued >= self.issued)
        {
            return false;
        }
        let (Ok(pk), Ok(sig)) = (
            DagVerifyingKey::from_hex(&self.key),
            hex::decode(&self.signature),
        ) else {
            return false;
        };
        if pk.verify_digest(&self.hash(), &sig).is_err() {
            return false;
        }
        seen.insert(self.key.clone(), self.clone());
        true
    }
}

type Routes = Arc<RwLock<BTreeMap<String, Beacon>>>;

fn sockets(c: &Config) -> std::io::Result<(tokio::net::UdpSocket, tokio::net::UdpSocket)> {
    use socket2::{Domain, Protocol, Socket, Type};
    let ip = c.listen.ip();
    let rx = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    rx.set_reuse_address(true)?;
    rx.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, c.discovery_port).into())?;
    rx.join_multicast_v4(&GROUP, ip)?;
    rx.set_nonblocking(true)?;
    let tx = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    tx.bind(&SocketAddrV4::new(*ip, 0).into())?;
    tx.set_multicast_if_v4(ip)?;
    tx.set_multicast_loop_v4(true)?;
    tx.set_multicast_ttl_v4(if ip.is_loopback() { 0 } else { 1 })?;
    tx.set_nonblocking(true)?;
    Ok((
        tokio::net::UdpSocket::from_std(rx.into())?,
        tokio::net::UdpSocket::from_std(tx.into())?,
    ))
}

async fn discover(
    c: Config,
    id: String,
    key: Arc<DagSigningKey>,
    routes: Routes,
    status: Arc<Status>,
    (rx, tx): (tokio::net::UdpSocket, tokio::net::UdpSocket),
) {
    let own = key.public_key_hex();
    let dest = SocketAddrV4::new(GROUP, c.discovery_port);
    let mut timer = tokio::time::interval(ROUND);
    timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut buf = [0u8; 769];
    let mut budget = 128;
    loop {
        tokio::select! {
            _=timer.tick()=>{
                budget=128;
                let b=Beacon::issue(&key,&id,c.listen,now());
                if let Ok(raw)=serde_json::to_vec(&b){
                    if let Err(e)=tx.send_to(&raw,dest).await{tracing::warn!("Witness announcement failed: {e}");}
                }
            }
            packet=rx.recv_from(&mut buf), if budget>0=>{
                budget-=1;
                let Ok((size,std::net::SocketAddr::V4(from)))=packet else {continue};
                if size>=buf.len(){continue;}
                let Ok(b)=serde_json::from_slice::<Beacon>(&buf[..size]) else {continue};
                let mut map=routes.write().await;
                let changed=map.get(&b.key).is_none_or(|p|p.listen!=b.listen || now().abs_diff(p.issued)>FRESH);
                if b.accept(&c,&id,&own,*from.ip(),now(),&mut map) && changed{
                    status.wake.notify_one();
                }
            }
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Request {
    group: String,
    signer: String,
    witness: String,
    nonce: String,
    checkpoint: Option<Checkpoint>,
    signature: String,
}

impl Request {
    fn hash(&self) -> DagActionHash {
        digest(format!(
            "aingle-witness-query-v1\n{}\n{}\n{}\n{}\n{}",
            self.group,
            self.signer,
            self.witness,
            self.nonce,
            self.checkpoint
                .as_ref()
                .map(|c| c.digest().to_hex())
                .unwrap_or_default()
        ))
    }
}

struct Listener {
    group: String,
    own: String,
    peers: Members,
}

async fn receive(
    State(server): State<Arc<Listener>>,
    Json(req): Json<Request>,
) -> Result<Json<Value>, StatusCode> {
    if req.group != server.group || req.witness != server.own || !valid(&req.nonce) {
        return Err(BAD);
    }
    let peer = server
        .peers
        .get(&req.signer)
        .ok_or(StatusCode::FORBIDDEN)?
        .clone();
    peer.source
        .verify_digest(&req.hash(), &hex::decode(&req.signature).map_err(|_| BAD)?)
        .map_err(|_| StatusCode::FORBIDDEN)?;
    tokio::task::spawn_blocking(move || {
        peer.answer(Query {
            nonce: req.nonce,
            checkpoint: req.checkpoint,
        })
    })
    .await
    .map_err(|_| IO)?
}

#[derive(Debug, Deserialize, Serialize, Clone)]
#[serde(deny_unknown_fields)]
struct Receipt {
    witness: String,
    signer: String,
    tip: String,
    seq: u64,
    nonce: String,
    signature: String,
}

impl Receipt {
    fn authentic(&self, req: &Request) -> bool {
        if self.witness != req.witness
            || self.signer != req.signer
            || self.nonce != req.nonce
            || !valid(&self.tip)
        {
            return false;
        }
        let hash = digest(format!(
            "aingle-witness-v1\n{}\n{}\n{}\n{}\n{}",
            self.witness, self.signer, self.tip, self.seq, self.nonce
        ));
        let (Ok(key), Ok(sig)) = (
            DagVerifyingKey::from_hex(&self.witness),
            hex::decode(&self.signature),
        ) else {
            return false;
        };
        key.verify_digest(&hash, &sig).is_ok()
    }
}

enum Failure {
    Offline,
    Conflict,
}

#[derive(Copy, Clone)]
enum Route {
    Lan(SocketAddrV4),
    #[cfg(feature = "witness-internet")]
    Internet,
}

struct Client {
    #[cfg(feature = "witness-internet")]
    network: Option<internet::Handle>,
    id: String,
    key: Arc<DagSigningKey>,
    tls: rustls::ClientConfig,
    connections: std::sync::Mutex<HashMap<String, (SocketAddrV4, reqwest::Client)>>,
}

impl Client {
    // Pin the TLS name to the enrolled signing key, even when DHCP changes
    // the endpoint. Override resolution locally and never consult public DNS.
    fn connection(
        &self,
        peer: &str,
        addr: SocketAddrV4,
    ) -> Result<(String, reqwest::Client), Failure> {
        if !valid(peer) {
            return Err(Failure::Offline);
        }
        let name = format!("{}.{}.witness.invalid", &peer[..32], &peer[32..]);
        let mut pool = self.connections.lock().map_err(|_| Failure::Offline)?;
        if let Some((cached, client)) = pool.get(peer) {
            if *cached == addr {
                return Ok((name, client.clone()));
            }
        }
        let http = reqwest::Client::builder()
            .https_only(true)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(2))
            .resolve(&name, addr.into())
            .use_preconfigured_tls(self.tls.clone())
            .build()
            .map_err(|_| Failure::Offline)?;
        pool.insert(peer.into(), (addr, http.clone()));
        Ok((name, http))
    }

    async fn query(
        &self,
        peer: &str,
        route: Route,
        link: Option<Checkpoint>,
    ) -> Result<Receipt, Failure> {
        let mut req = Request {
            group: self.id.clone(),
            signer: self.key.public_key_hex(),
            witness: peer.into(),
            nonce: hex::encode(rand::random::<[u8; 32]>()),
            checkpoint: link,
            signature: String::new(),
        };
        req.signature = hex::encode(self.key.sign_hash(&req.hash()));
        let addr = match route {
            Route::Lan(addr) => addr,
            #[cfg(feature = "witness-internet")]
            Route::Internet => {
                let network = self.network.as_ref().ok_or(Failure::Offline)?;
                let receipt = network.query(&req).await.ok_or(Failure::Offline)?;
                return if receipt.authentic(&req) {
                    Ok(receipt)
                } else {
                    Err(Failure::Offline)
                };
            }
        };
        let (name, http) = self.connection(peer, addr)?;
        let mut response = http
            .post(format!(
                "https://{name}:{}/api/v1/witness/group",
                addr.port()
            ))
            .json(&req)
            .send()
            .await
            .map_err(|_| Failure::Offline)?;
        if response.status() == FORK {
            return Err(Failure::Conflict);
        }
        if !response.status().is_success() {
            return Err(Failure::Offline);
        }
        let mut raw = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| Failure::Offline)? {
            if raw.len() + chunk.len() > 2048 {
                return Err(Failure::Offline);
            }
            raw.extend_from_slice(&chunk);
        }
        let receipt: Receipt = serde_json::from_slice(&raw).map_err(|_| Failure::Offline)?;
        if !receipt.authentic(&req) {
            return Err(Failure::Offline);
        }
        Ok(receipt)
    }
}

#[derive(Default)]
struct Round {
    tip: String,
    receipts: Vec<Receipt>,
    observed: Option<Instant>,
    discovered: usize,
    online: Vec<String>,
    latency: BTreeMap<String, u64>,
}

pub(crate) struct Status {
    #[cfg(feature = "witness-internet")]
    network: Option<internet::Handle>,
    pub(crate) wake: Notify,
    conflict: AtomicBool,
    directory: PathBuf,
    total: usize,
    threshold: usize,
    last: RwLock<Round>,
}

impl Status {
    pub(crate) fn conflict(&self) -> bool {
        self.conflict.load(Ordering::Acquire)
    }
    fn freeze(&self, receipt: &Receipt) {
        self.conflict.store(true, Ordering::Release);
        #[cfg(feature = "witness-internet")]
        if let Some(net) = &self.network {
            net.clear_grants();
        }
        if serde_json::to_vec(receipt)
            .ok()
            .and_then(|b| fs::write(self.directory.join("conflict.json"), b).ok())
            .is_none()
        {
            tracing::error!("Could not persist conflicting witness receipt");
        }
        tracing::error!("Witness reports a different history. New revisions are blocked.");
    }
}

pub(crate) async fn report(State(state): State<AppState>) -> Result<Json<Value>, StatusCode> {
    let Some(status) = &state.witness_group else {
        return Ok(Json(json!({"status":"local"})));
    };
    let graph = state.graph.read().await;
    let tips = graph.dag_store().ok_or(IO)?.tips().map_err(|_| IO)?;
    if tips.len() != 1 {
        return Err(FORK);
    }
    let tip = tips[0].to_hex();
    let signer = state.dag_signing_key.as_ref().ok_or(IO)?.public_key_hex();
    let round = status.last.read().await;
    let fresh = round
        .observed
        .is_some_and(|at| at.elapsed() < Duration::from_secs(FRESH));
    let receipts: &[Receipt] = if fresh && round.tip == tip && !status.conflict() {
        &round.receipts
    } else {
        &[]
    };
    let label = if status.conflict() {
        "conflict"
    } else if receipts.len() >= status.threshold {
        "witnessed"
    } else {
        "pending"
    };
    let online: &[String] = if fresh { &round.online } else { &[] };
    Ok(Json(json!({
        "mode":"group","status":label,"count":receipts.len(),"threshold":status.threshold,
        "total":status.total,"online":online,"latency":round.latency,"discovered":if fresh{round.discovered}else{0},
        "tip":tip,"signer":signer,"receipts":receipts
    })))
}

// Work is proportional to the revisions since the last round. Never send
// user proofs, graph contents or file metadata to a remote peer.
struct History {
    tip: DagActionHash,
    positions: HashMap<String, (usize, u64)>,
    links: Vec<Checkpoint>,
}

impl History {
    fn new() -> Fallible<Self> {
        let tip = DagStore::new()
            .init_or_migrate(0)
            .map_err(|e| e.to_string())?;
        Ok(Self {
            tip,
            positions: HashMap::from([(tip.to_hex(), (0, 0))]),
            links: Vec::new(),
        })
    }
    fn refresh(&mut self, graph: &GraphDB, key: &DagSigningKey) -> Fallible<()> {
        let store = graph.dag_store().ok_or("Missing DAG")?;
        let tips = store.tips().map_err(|e| e.to_string())?;
        if tips.len() != 1 {
            return Err("Expected one revision tip".into());
        }
        let mut current = tips[0];
        let mut pending = Vec::new();
        while current != self.tip {
            let action = store
                .get(&current)
                .map_err(|e| e.to_string())?
                .ok_or("Missing action")?;
            let link =
                Checkpoint::signed(key, current, &action).ok_or("Invalid signed revision")?;
            pending.push(link);
            current = action.parents[0];
            if pending.len() > store.action_count() {
                return Err("Unreachable history".into());
            }
        }
        for link in pending.into_iter().rev() {
            self.positions
                .insert(link.tip.clone(), (self.links.len() + 1, link.seq));
            self.links.push(link);
        }
        self.tip = tips[0];
        Ok(())
    }
}

struct Worker {
    config: Config,
    graph: Arc<RwLock<GraphDB>>,
    client: Arc<Client>,
    routes: Routes,
    status: Arc<Status>,
    history: History,
}

impl Worker {
    async fn sync(&mut self) -> Fallible<()> {
        {
            let graph = self.graph.read().await;
            self.history.refresh(&graph, &self.client.key)?;
        }
        let mut targets: BTreeMap<_, _> = self
            .config
            .contacts
            .iter()
            .map(|(key, addr)| (key.clone(), Route::Lan(*addr)))
            .collect();
        #[cfg(feature = "witness-internet")]
        if let Some(network) = &self.client.network {
            for key in network.connected().await {
                targets.insert(key, Route::Internet);
            }
        }
        let clock = now();
        for (key, ad) in self.routes.read().await.iter() {
            if ad.issued.abs_diff(clock) <= FRESH {
                targets.insert(key.clone(), Route::Lan(ad.listen));
            }
        }
        let mut round = Round {
            tip: self.history.tip.to_hex(),
            observed: Some(Instant::now()),
            discovered: targets.len(),
            online: Vec::new(),
            latency: BTreeMap::new(),
            receipts: Vec::new(),
        };
        let mut jobs = tokio::task::JoinSet::new();
        for (key, addr) in targets {
            let client = self.client.clone();
            jobs.spawn(async move {
                let started = Instant::now();
                (
                    addr,
                    client.query(&key, addr, None).await,
                    started.elapsed().as_millis() as u64,
                )
            });
        }
        let mut updates = Vec::new();
        // Compare every available signed head before extending any of them.
        while let Some(done) = jobs.join_next().await {
            let Ok((addr, Ok(r), ms)) = done else {
                continue;
            };
            round.latency.insert(r.witness.clone(), ms);
            round.online.push(r.witness.clone());
            match self.history.positions.get(&r.tip) {
                Some(&(pos, seq)) if seq == r.seq => {
                    if pos == self.history.links.len() {
                        round.receipts.push(r);
                    } else {
                        updates.push((r.witness, addr, pos));
                    }
                }
                _ => {
                    // A concurrent local commit can only advance this writer.
                    // A later peer tip is checked against the latest local history.
                    let graph = self.graph.write().await;
                    self.history.refresh(&graph, &self.client.key)?;
                    if self
                        .history
                        .positions
                        .get(&r.tip)
                        .is_some_and(|&(_, seq)| seq == r.seq)
                    {
                        return Ok(());
                    }
                    self.status.freeze(&r);
                    return Ok(());
                }
            }
        }
        let mut catchup = tokio::task::JoinSet::new();
        for (peer, addr, pos) in updates {
            let client = self.client.clone();
            let links = self.history.links[pos..]
                .iter()
                .take(MAX_LINKS)
                .cloned()
                .collect::<Vec<_>>();
            catchup.spawn(async move {
                let mut last = None;
                for link in links {
                    let r = client.query(&peer, addr, Some(link.clone())).await.ok()?;
                    if r.tip != link.tip || r.seq != link.seq {
                        return None;
                    }
                    last = Some(r);
                }
                last
            });
        }
        let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
        while let Ok(Some(result)) = tokio::time::timeout_at(deadline, catchup.join_next()).await {
            if let Ok(Some(r)) = result {
                if r.tip == round.tip {
                    round.receipts.push(r);
                } else {
                    self.status.wake.notify_one();
                }
            }
        }
        *self.status.last.write().await = round;
        Ok(())
    }

    async fn run(mut self) {
        while !self.status.conflict() {
            if let Err(e) = self.sync().await {
                self.status.conflict.store(true, Ordering::Release);
                tracing::error!("Witness history check stopped: {e}");
                break;
            }
            tokio::select! {
                _=tokio::time::sleep(ROUND)=>{},
                _=self.status.wake.notified()=>{},
            }
        }
    }
}

pub(crate) async fn start(
    state: &AppState,
    path: &Path,
    directory: &Path,
) -> Fallible<Arc<Status>> {
    let key = state
        .dag_signing_key
        .as_ref()
        .ok_or("Missing node identity")?
        .clone();
    let own = key.public_key_hex();
    let mut c: Config = serde_json::from_slice(&fs::read(path).map_err(|e| e.to_string())?)
        .map_err(|e| e.to_string())?;
    let dir = path.parent().ok_or("Missing group directory")?;
    let read =
        |name: &str| fs::read(dir.join(name)).map_err(|e| format!("Cannot read {name}: {e}"));
    let ca = read("ca.pem")?;
    let id = c.group_id(&own, &ca)?;
    let (inbound, outbound) =
        aingle_quic::Credentials::from_pem(&ca, &read("cert.pem")?, &read("key.pem")?)?
            .witness_http_configs()?;
    let listener = tokio::net::TcpListener::bind(c.listen)
        .await
        .map_err(|e| e.to_string())?;
    c.listen
        .set_port(listener.local_addr().map_err(|e| e.to_string())?.port());
    #[cfg(feature = "witness-internet")]
    let local_discovery = c.internet.is_none();
    #[cfg(not(feature = "witness-internet"))]
    let local_discovery = true;
    let sockets = local_discovery
        .then(|| sockets(&c))
        .transpose()
        .map_err(|e| format!("Cannot bind witness discovery: {e}"))?;
    #[cfg(feature = "witness-internet")]
    let overlay = c
        .internet
        .clone()
        .map(|cfg| internet::Overlay::prepare(cfg, dir, &c.members, &own))
        .transpose()?;
    let listener = TlsListener {
        inner: listener,
        acceptor: tokio_rustls::TlsAcceptor::from(Arc::new(inbound)),
    };
    let pin = directory.join("membership");
    let enrolled = directory.try_exists().map_err(|e| e.to_string())?;
    // The operator may renew the TLS bundle. Membership and the required
    // number of distinct Ed25519 keys stay fixed across transport rotations.
    let policy = format!("{own}\n{}", c.group_id(&own, b"membership-v1")?);
    let fingerprint = *blake3::hash(policy.as_bytes()).as_bytes();
    if let Some(prior) = state
        .graph
        .read()
        .await
        .witness_group_pin()
        .map_err(|e| e.to_string())?
    {
        if !enrolled || prior != fingerprint {
            return Err("Missing witness journals or incompatible membership".into());
        }
    }
    if enrolled && fs::read_to_string(&pin).map_err(|_| "Missing witness group pin")? != policy {
        return Err("Unexpected witness group, key or threshold".into());
    }
    let mut history = History::new()?;
    {
        let mut graph = state.graph.write().await;
        graph
            .require_user_revisions(&key.verifying_key())
            .map_err(|e| e.to_string())?;
        history.refresh(&graph, &key)?;
    }
    let mut peers = Members::new();
    for source in c.members.iter().filter(|k| **k != own) {
        let journal = directory.join(source);
        if enrolled && !journal.is_dir() {
            return Err("Missing peer journal".into());
        }
        let db = sled::open(journal).map_err(|e| e.to_string())?;
        if enrolled && db.is_empty() {
            return Err("Empty peer journal".into());
        }
        let peer = Witness::new(
            db,
            DagVerifyingKey::from_hex(source).map_err(|e| e.to_string())?,
            key.clone(),
        )
        .map_err(|_| "Invalid peer journal")?;
        peers.insert(source.clone(), Arc::new(peer));
    }
    if !enrolled {
        fs::write(&pin, policy).map_err(|e| e.to_string())?;
    }
    state
        .graph
        .write()
        .await
        .pin_witness_group(fingerprint)
        .map_err(|e| e.to_string())?;
    let service = Arc::new(Listener {
        group: id.clone(),
        own,
        peers,
    });
    #[cfg(feature = "witness-internet")]
    let network = overlay.map(|net| net.start(service.clone()));
    let status = Arc::new(Status {
        #[cfg(feature = "witness-internet")]
        network: network.clone(),
        wake: Notify::new(),
        conflict: AtomicBool::new(directory.join("conflict.json").exists()),
        directory: directory.to_owned(),
        total: service.peers.len(),
        threshold: c.threshold,
        last: RwLock::new(Round::default()),
    });
    let router = Router::new()
        .route("/api/v1/witness/group", post(receive))
        .layer(DefaultBodyLimit::max(2048))
        .with_state(service);
    let routes = Routes::default();
    let worker = Worker {
        config: c.clone(),
        client: Arc::new(Client {
            #[cfg(feature = "witness-internet")]
            network,
            id: id.clone(),
            key: key.clone(),
            tls: outbound,
            connections: Default::default(),
        }),
        status: status.clone(),
        history,
        routes: routes.clone(),
        graph: state.graph.clone(),
    };
    tracing::info!(address=%c.listen, "Reciprocal Córtex witnesses enabled");
    tokio::spawn(async move {
        if let Err(e) = axum::serve(listener, router).await {
            tracing::error!("Witness listener stopped: {e}");
        }
    });
    if let Some(sockets) = sockets {
        tokio::spawn(discover(c, id, key, routes, status.clone(), sockets));
    }
    tokio::spawn(worker.run());
    Ok(status)
}
#[cfg(test)]
mod tests {
    use super::*;
    fn policy(a: &str, b: &str) -> Config {
        Config {
            signer: a.to_owned(),
            listen: "127.0.0.1:0".parse().unwrap(),
            members: vec![a.to_owned(), b.to_owned()],
            threshold: 1,
            discovery_port: 49271,
            contacts: BTreeMap::new(),
            #[cfg(feature = "witness-internet")]
            internet: None,
        }
    }

    #[test]
    fn membership_is_pinned_and_addresses_are_not_identities() {
        let a = DagSigningKey::generate().public_key_hex();
        let b = DagSigningKey::generate().public_key_hex();
        let mut c = policy(&a, &b);
        let id = c.group_id(&a, b"ca").unwrap();
        c.members.reverse();
        c.signer.clone_from(&b);
        c.listen.set_port(9123);
        assert_eq!(c.group_id(&b, b"ca").unwrap(), id);
        c.signer.clone_from(&a);
        assert_ne!(c.group_id(&a, b"other").unwrap(), id);
        assert!(c
            .group_id(&DagSigningKey::generate().public_key_hex(), b"ca")
            .is_err());
        c.threshold = 2;
        assert!(c.group_id(&a, b"ca").is_err());
        c.threshold = 1;
        c.members.push(b);
        assert!(c.group_id(&a, b"ca").is_err());
    }

    #[test]
    fn discovery_rejects_spoofs_replays_self_and_foreign_groups() {
        let a = DagSigningKey::generate();
        let b = DagSigningKey::generate();
        let c = policy(&a.public_key_hex(), &b.public_key_hex());
        let id = c.group_id(&a.public_key_hex(), b"ca").unwrap();
        let addr = "127.0.0.1:20980".parse().unwrap();
        let mut ad = Beacon::issue(&b, &id, addr, 100);
        let mut seen = BTreeMap::new();
        let mut accept = |beacon: &Beacon, now, from| {
            beacon.accept(&c, &id, &a.public_key_hex(), from, now, &mut seen)
        };
        assert!(!accept(&ad, 100, "127.0.0.2".parse().unwrap()));
        assert!(!accept(&ad, 140, *addr.ip()));
        assert!(!accept(&ad, 50, *addr.ip()));
        assert!(!accept(&Beacon::issue(&a, &id, addr, 100), 100, *addr.ip()));
        assert!(!accept(
            &Beacon::issue(&b, "wrong", addr, 100),
            100,
            *addr.ip()
        ));
        assert!(!accept(
            &Beacon::issue(&DagSigningKey::generate(), &id, addr, 100),
            100,
            *addr.ip()
        ));
        assert!(accept(&ad, 100, *addr.ip()));
        assert!(!accept(&ad, 101, *addr.ip()));
        ad.listen.set_port(20981);
        ad.issued = 102;
        assert!(!accept(&ad, 102, *addr.ip()));
        assert!(accept(
            &Beacon::issue(&b, &id, ad.listen, 103),
            103,
            *addr.ip()
        ));
        assert_eq!(seen[&b.public_key_hex()].listen, ad.listen);
    }
}
