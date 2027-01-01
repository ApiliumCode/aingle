// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: MPL-2.0

//! A dedicated Córtex voter for one signed Studio project. No general graph,
//! join, remote snapshot install or signing endpoints are mounted here.
use crate::{
    cluster_init::{peer_addr, ClusterConfig, HttpRaftRpcSender},
    rest::raft_rpc::input,
    server::{ClusterPeer, TlsListener},
};
use aingle_raft::{
    log_store::CortexLogStore,
    network::{AppendReply, CortexNetworkFactory},
    studio::{
        StateTransfer, StudioCommand, StudioStateMachine, TransferOutcome, TransferRequest,
        MAX_TRANSFER_BYTES,
    },
    CortexNode, CortexRequest, CortexTypeConfig,
};
use aingle_wal::WalEntryKind;
use axum::{
    body::Bytes,
    extract::{ConnectInfo, DefaultBodyLimit, Path as Param, Request, State},
    http::StatusCode,
    middleware::{from_fn, Next},
    response::IntoResponse,
    routing::{get, post},
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use openraft::{
    raft::ReadPolicy, storage::RaftLogStorage, EntryPayload, Membership, Raft, SnapshotPolicy,
};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::Write,
    net::SocketAddr,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::{net::TcpListener, time::timeout};

type Failure = Box<dyn std::error::Error>;
type Reply<T> = Result<T, StatusCode>;
const UNAVAILABLE: StatusCode = StatusCode::SERVICE_UNAVAILABLE;
const MAX_COMMAND: usize = 32 * 1024 * 1024;
const MAX_APPEND: usize = 2 * MAX_COMMAND + 65536;
const ELECTION_MAX_MS: u64 = 1600;

// Keep the original JSON booleans. In particular, true must continue to
// require a strictly newer checkpoint, even on a repeated restart.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(try_from = "Value")]
enum CatchUp {
    #[default]
    Off,
    Required,
    Auto,
}

impl TryFrom<Value> for CatchUp {
    type Error = &'static str;

    fn try_from(value: Value) -> Result<Self, Self::Error> {
        match value {
            Value::Bool(false) => Ok(Self::Off),
            Value::Bool(true) => Ok(Self::Required),
            Value::String(s) if s == "auto" => Ok(Self::Auto),
            _ => Err("online_catch_up must be false, true or \"auto\""),
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    project: String,
    signer: String,
    binding: String,
    node_id: u64,
    members: [String; 3],
    api_port: u16,
    token_file: PathBuf,
    secret_file: PathBuf,
    wal_dir: PathBuf,
    #[serde(default)]
    online_catch_up: CatchUp,
    tls_ca: Option<String>,
    tls_cert: Option<String>,
    tls_key: Option<String>,
}

fn private(path: &Path) -> Result<(), Failure> {
    let meta = path.symlink_metadata()?;
    if !meta.is_file() {
        return Err("Expected a regular private file".into());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o077 != 0 {
            return Err("Config and credentials must be private".into());
        }
    }
    Ok(())
}

fn hex_digest(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

fn credential(path: &Path) -> Result<String, Failure> {
    private(path)?;
    let raw = fs::read_to_string(path)?;
    let key = raw
        .strip_suffix("\r\n")
        .or_else(|| raw.strip_suffix('\n'))
        .unwrap_or(&raw);
    if !path.is_absolute() || !hex_digest(key) {
        return Err("Require a private file containing a 256-bit lowercase hex value".into());
    }
    Ok(key.to_owned())
}

impl Settings {
    fn peers(&self) -> Result<[SocketAddr; 3], Failure> {
        if !(1..=3).contains(&self.node_id)
            || self.api_port == 0
            || !self.wal_dir.is_absolute()
            || self.project.is_empty()
            || self.project.len() > 80
            || !self
                .project
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
            || !hex_digest(&self.binding)
            || !hex_digest(&self.signer)
        {
            return Err("Invalid voter configuration".into());
        }
        let tls = self.tls_ca.is_some();
        let [a, b, c] = self.members.each_ref().map(|s| peer_addr(s, tls));
        let peers = [a?, b?, c?];
        if peers[0] == peers[1] || peers[0] == peers[2] || peers[1] == peers[2] {
            return Err("Expected three distinct voters".into());
        }
        Ok(peers)
    }

    fn transport(&self, token: &str) -> Result<(ClusterConfig, [u8; 32], StateTransfer), Failure> {
        let secret = credential(&self.secret_file)?;
        if secret == token {
            return Err("Client and inter-voter credentials must differ".into());
        }
        // Never let a peer with a different project, authorization policy or
        // membership acknowledge this group's entries, even if a key is reused.
        let domain = serde_json::to_vec(&(
            "studio-raft-v1",
            &self.project,
            &self.signer,
            &self.binding,
            &self.members,
        ))?;
        let key = blake3::Hash::from_hex(secret)?;
        let auth = blake3::keyed_hash(key.as_bytes(), &domain)
            .to_hex()
            .to_string();
        // This key is never used as a bearer token. A leaked RPC header
        // must not be sufficient to authenticate a local checkpoint.
        let mut checkpoint = blake3::Hasher::new_keyed(key.as_bytes());
        checkpoint.update(b"studio-checkpoint-v1");
        checkpoint.update(&self.node_id.to_be_bytes());
        checkpoint.update(&domain);
        let mut transfer = blake3::Hasher::new_keyed(key.as_bytes());
        transfer.update(b"studio-state-transfer-v1");
        transfer.update(&domain);
        Ok((
            ClusterConfig {
                enabled: true,
                node_id: self.node_id,
                peers: self.members.to_vec(),
                wal_dir: None,
                secret: Some(auth),
                tls: self.tls_ca.is_some(),
                tls_ca: self.tls_ca.clone(),
                tls_cert: self.tls_cert.clone(),
                tls_key: self.tls_key.clone(),
            },
            *checkpoint.finalize().as_bytes(),
            StateTransfer::new(self.node_id, *transfer.finalize().as_bytes())?,
        ))
    }

    fn publish_identity(&self, auth: &str) -> Result<(), Failure> {
        let wal = self.wal_dir.join("log");
        let identity = blake3::hash(format!("{}:{auth}", self.node_id).as_bytes()).to_hex();
        let mut file = File::create_new(wal.join("identity"))?;
        file.write_all(identity.as_bytes())?;
        file.sync_all()?;
        #[cfg(unix)]
        File::open(wal)?.sync_all()?;
        Ok(())
    }

    fn check_identity(&self, auth: &str) -> Result<(), Failure> {
        let wal = self.wal_dir.join("log");
        let pin = wal.join("identity");
        let identity = blake3::hash(format!("{}:{auth}", self.node_id).as_bytes()).to_hex();
        if !wal.symlink_metadata()?.is_dir()
            || !pin.symlink_metadata()?.is_file()
            || fs::read(pin)? != identity.as_bytes()
            || !wal.join("raft_studio.json").symlink_metadata()?.is_file()
        {
            return Err("Missing or mismatched voter state. Never re-enrol a lost voter".into());
        }
        Ok(())
    }

    fn open(
        &self,
        enroll: bool,
        auth: &str,
        defer_pin: bool,
    ) -> Result<(File, Arc<CortexLogStore>), Failure> {
        let dir = &self.wal_dir;
        if enroll {
            fs::create_dir(dir)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
            }
        }
        if !dir.try_exists()? || !dir.symlink_metadata()?.is_dir() {
            return Err("The voter requires its original data directory".into());
        }
        let lock = File::options()
            .create(enroll)
            .read(true)
            .write(true)
            .open(dir.join("voter.lock"))?;
        lock.try_lock()?;
        let wal = dir.join("log");
        if enroll {
            fs::create_dir(&wal)?;
            if !defer_pin {
                self.publish_identity(auth)?;
            }
        } else {
            self.check_identity(auth)?;
        }
        let store = Arc::new(CortexLogStore::open_studio(&wal)?);
        #[cfg(unix)]
        if enroll {
            File::open(dir)?.sync_all()?;
        }
        Ok((lock, store))
    }
}

#[derive(Clone)]
struct Voter {
    raft: Raft<CortexTypeConfig, Arc<StudioStateMachine>>,
    journal: Arc<StudioStateMachine>,
    membership: Arc<Membership<u64, CortexNode>>,
    transfer: StateTransfer,
    exporting: Arc<tokio::sync::Semaphore>,
}

impl Voter {
    async fn confirm(&self) -> Reply<()> {
        timeout(
            Duration::from_secs(3),
            self.raft.ensure_linearizable(ReadPolicy::ReadIndex),
        )
        .await
        .map_err(|_| UNAVAILABLE)?
        .map_err(|_| UNAVAILABLE)?;
        Ok(())
    }
}

async fn head(State(v): State<Voter>) -> Reply<Json<Value>> {
    v.confirm().await?;
    Ok(Json(v.journal.head().await))
}

async fn record(State(v): State<Voter>, Param(ordinal): Param<u64>) -> Reply<impl IntoResponse> {
    v.confirm().await?;
    v.journal
        .record(ordinal)
        .await
        .map(|body| {
            (
                [(axum::http::header::CONTENT_TYPE, "application/json")],
                body,
            )
        })
        .ok_or(StatusCode::NOT_FOUND)
}

// A page shares a single read barrier. Every action is still individually
// verified by the receiving workspace before that writer becomes ready.
async fn records(State(v): State<Voter>, Param(first): Param<u64>) -> Reply<impl IntoResponse> {
    if first == 0 {
        return Err(StatusCode::BAD_REQUEST);
    }
    v.confirm().await?;
    local_records(&v, first, 128).await
}

// Loopback-only prefetch for an inert private projection. The state machine
// contains applied entries, never uncommitted WAL records. This prefix may
// lag behind a majority and MUST NOT be used to serve reads or claim a term.
async fn mirror_head(State(v): State<Voter>) -> Json<Value> {
    Json(serde_json::json!({ "applied": v.journal.head().await }))
}

async fn mirror_records(
    State(v): State<Voter>,
    Param((first, last)): Param<(u64, u64)>,
) -> Reply<impl IntoResponse> {
    if first == 0 || last < first {
        return Err(StatusCode::BAD_REQUEST);
    }
    // Never return actions beyond the tip sampled by the standby, even
    // when the next commit has already landed while the page was in flight.
    local_records(&v, first, ((last - first).min(127) + 1) as usize).await
}

async fn local_records(v: &Voter, first: u64, limit: usize) -> Reply<impl IntoResponse> {
    let body = v
        .journal
        .records(first, limit, MAX_COMMAND + 2)
        .await
        .map_err(|_| UNAVAILABLE)?;
    Ok((
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        body,
    ))
}

// Local maintenance only. Neither this index nor a successful checkpoint
// grants leadership, acknowledges a client write, or allows remote restore.
async fn checkpoint(State(v): State<Voter>) -> Reply<Json<Value>> {
    let index = v
        .journal
        .checkpoint()
        .await
        .map_err(|_| UNAVAILABLE)?
        .ok_or(UNAVAILABLE)?;
    Ok(Json(
        serde_json::json!({"index":index, "restored_index":v.journal.restored_index()}),
    ))
}

async fn maintain(journal: Arc<StudioStateMachine>) {
    loop {
        tokio::time::sleep(Duration::from_secs(10)).await;
        if journal.checkpoint_if_due(256).await.is_err() {
            eprintln!("Studio checkpoint unavailable. Retaining the previous recovery state.");
        }
    }
}

// Local, authenticated maintenance only. Never provide a stale checkpoint
// as a substitute for missing quorum or a linearizable leader read.
async fn verify(State(v): State<Voter>, _: Bytes) -> Reply<impl IntoResponse> {
    let receipt = v
        .journal
        .verify_checkpoint()
        .await
        .map_err(|_| UNAVAILABLE)?;
    Ok((
        [(axum::http::header::CACHE_CONTROL, "no-store")],
        Json(receipt),
    ))
}

// Keep the marker secret local. Only its digest crosses the Raft transport or
// reaches the WAL. Public head fields alone must never release a reservation.
fn authorize_command(body: &[u8], headers: &axum::http::HeaderMap) -> Reply<()> {
    // Decode the same closed operation set used by the state machine, including
    // the recover alias. Keep the original bytes intact for signed replay.
    let command: StudioCommand =
        input::object(body, MAX_COMMAND).map_err(|_| StatusCode::BAD_REQUEST)?;
    if let Some(reservation) = command
        .required_proof()
        .map_err(|_| StatusCode::BAD_REQUEST)?
    {
        let mut proofs = headers.get_all("x-aingle-reservation-proof").iter();
        let marker = proofs
            .next()
            .filter(|value| proofs.next().is_none() && value.as_bytes().len() == 44)
            .and_then(|v| STANDARD.decode(v.as_bytes()).ok())
            .filter(|m| m.len() == 32)
            .ok_or(StatusCode::FORBIDDEN)?;
        let digest = format!("{:x}", Sha256::digest(marker));
        if !bool::from(digest.as_bytes().ct_eq(reservation.as_bytes())) {
            return Err(StatusCode::FORBIDDEN);
        }
    }
    Ok(())
}

async fn command(
    State(v): State<Voter>,
    headers: axum::http::HeaderMap,
    body: Bytes,
) -> Reply<Json<Value>> {
    authorize_command(&body, &headers)?;
    let json = String::from_utf8(body.to_vec()).map_err(|_| StatusCode::BAD_REQUEST)?;
    v.confirm().await?;
    let request = CortexRequest {
        kind: WalEntryKind::StudioCommand { json },
    };
    let result = timeout(Duration::from_secs(10), v.raft.client_write(request))
        .await
        .map_err(|_| UNAVAILABLE)?
        .map_err(|_| UNAVAILABLE)?;
    if !result.response().success {
        return Err(StatusCode::CONFLICT);
    }
    // A reply lost during a leadership change is ambiguous. Clients must
    // verify the replicated tip/reservation instead of replaying the edit.
    head(State(v)).await
}

async fn append(State(v): State<Voter>, body: Bytes) -> Reply<Vec<u8>> {
    let req = input::bounded_append(&body, MAX_APPEND).map_err(|_| StatusCode::BAD_REQUEST)?;
    for entry in &req.entries {
        match &entry.payload {
            EntryPayload::Membership(m)
                if entry.log_id.index == 0 && m == v.membership.as_ref() => {}
            EntryPayload::Blank if entry.log_id.index > 0 => (),
            EntryPayload::Normal(CortexRequest {
                kind: WalEntryKind::StudioCommand { .. },
            }) if entry.log_id.index > 0 => (),
            _ => return Err(StatusCode::BAD_REQUEST),
        }
    }
    let last = req.last_log_id();
    let result = v.raft.append_entries(req).await.map_err(|_| UNAVAILABLE)?;
    serde_json::to_vec(&AppendReply::from_result(result, last)).map_err(|_| UNAVAILABLE)
}

async fn vote(State(v): State<Voter>, body: Bytes) -> Reply<Vec<u8>> {
    let req = input::vote(&body).map_err(|_| StatusCode::BAD_REQUEST)?;
    let result = v.raft.vote(req).await.map_err(|_| UNAVAILABLE)?;
    serde_json::to_vec(&result).map_err(|_| UNAVAILABLE)
}

const PULL: &str = "/internal/raft/studio-image";

// Only an authenticated request for this voter's own applied state is
// accepted. The remote peer cannot submit any journal or membership bytes.
async fn export_image(State(v): State<Voter>, body: Bytes) -> Reply<Vec<u8>> {
    let request = input::object(&body, 2048).map_err(|_| StatusCode::BAD_REQUEST)?;
    let _permit = v.exporting.try_acquire().map_err(|_| UNAVAILABLE)?;
    v.transfer
        .export(&v.journal, request, || async {
            v.confirm()
                .await
                .map_err(|_| std::io::ErrorKind::NotConnected.into())
        })
        .await
        .map_err(|_| UNAVAILABLE)
}

async fn fetch_image(
    sender: &HttpRaftRpcSender,
    url: &str,
    request: TransferRequest,
    limit: usize,
) -> Result<Option<Vec<u8>>, Failure> {
    let Ok(mut response) = sender
        .post(url)
        .json(&request)
        .timeout(Duration::from_secs(60))
        .send()
        .await
    else {
        return Ok(None);
    };
    if response.status() == UNAVAILABLE {
        return Ok(None);
    }
    if response.status() != reqwest::StatusCode::OK {
        return Err(format!("Studio image request rejected ({})", response.status()).into());
    }
    if response
        .content_length()
        .is_some_and(|len| len > limit as u64)
    {
        return Err("Oversized Studio transfer response".into());
    }
    let mut bytes = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) if chunk.len() <= limit - bytes.len() => {
                bytes.extend_from_slice(&chunk)
            }
            Ok(Some(_)) => return Err("Oversized Studio transfer response".into()),
            Ok(None) => return Ok(Some(bytes)),
            Err(_) => return Ok(None),
        }
    }
}

async fn catch_up(
    cfg: &Settings,
    sender: &HttpRaftRpcSender,
    transfer: &StateTransfer,
    mut store: Arc<CortexLogStore>,
    mut journal: Arc<StudioStateMachine>,
) -> Result<TransferOutcome, Failure> {
    // Replay the original committed suffix before comparing signed prefixes.
    // Keep the outer voter directory lock until the new generation is open.
    openraft::StorageHelper::new(&mut store, &mut journal)
        .with_id(cfg.node_id)
        .get_initial_state()
        .await?;
    drop(store);
    let local = Arc::try_unwrap(journal).map_err(|_| "Studio target is still in use")?;
    let scheme = if cfg.tls_ca.is_some() {
        "https"
    } else {
        "http"
    };
    let urls: Vec<_> = cfg
        .peers()?
        .into_iter()
        .enumerate()
        .filter(|(i, _)| *i as u64 + 1 != cfg.node_id)
        .map(|(_, addr)| format!("{scheme}://{addr}{PULL}"))
        .collect();
    // Concurrent writes may move one source ahead. Never combine attestations
    // across attempts, even if an earlier response verified individually.
    // A supervisor can restart the old leader before the surviving pair has
    // held its election. Four fast 503 responses used to exhaust all retries
    // before even one full election timeout. Extend only the availability
    // window in auto mode. Never retry more than four mismatched witnesses.
    let until = tokio::time::Instant::now() + Duration::from_millis(6 * ELECTION_MAX_MS);
    let mut mismatches = 0;
    for attempt in 0..32 {
        if attempt != 0 {
            if attempt >= 4
                && (cfg.online_catch_up != CatchUp::Auto || tokio::time::Instant::now() >= until)
            {
                break;
            }
            // Avoid repeatedly sampling at the same phase of a periodic
            // writer or the 250 ms heartbeat.
            tokio::time::sleep(Duration::from_millis(rand::random_range(260..=540))).await;
        }
        let nonce = rand::random();
        let [a, b] = transfer.requests(nonce);
        let (Some(image), Some(witness)) = tokio::try_join!(
            fetch_image(sender, &urls[0], a, MAX_TRANSFER_BYTES),
            fetch_image(sender, &urls[1], b, 32)
        )?
        else {
            continue;
        };
        let verified = match transfer.verify(nonce, image, &witness) {
            Ok(verified) => verified,
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                mismatches += 1;
                if mismatches >= 4 {
                    break;
                }
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        return match cfg.online_catch_up {
            CatchUp::Auto => Ok(verified.reconcile(local).await?),
            CatchUp::Required => Ok(TransferOutcome::Installed(verified.install(local).await?)),
            CatchUp::Off => Err("Online catch-up disabled".into()),
        };
    }
    Err("Studio catch-up requires matching authenticated responses from both live voters".into())
}

fn protect(router: Router, header: &'static str, key: String, tls: bool) -> Router {
    router.layer(from_fn(move |req: Request, next: Next| {
        let mut credentials = req.headers().get_all(header).iter();
        let authenticated = credentials
            .next()
            .is_some_and(|h| bool::from(h.as_bytes().ct_eq(key.as_bytes())))
            && credentials.next().is_none()
            && (!tls
                || req
                    .extensions()
                    .get::<ConnectInfo<ClusterPeer>>()
                    .is_some_and(|p| p.0.verified));
        async move {
            if authenticated {
                next.run(req).await
            } else {
                StatusCode::FORBIDDEN.into_response()
            }
        }
    }))
}

fn member_map(peers: [SocketAddr; 3]) -> BTreeMap<u64, CortexNode> {
    peers
        .into_iter()
        .enumerate()
        .map(|(i, addr)| {
            (
                i as u64 + 1,
                CortexNode {
                    rest_addr: addr.to_string(),
                    p2p_addr: String::new(),
                },
            )
        })
        .collect()
}

struct OfflineConfig {
    cfg: Settings,
    key: [u8; 32],
    auth: String,
}

impl OfflineConfig {
    fn load(path: &Path) -> Result<Self, Failure> {
        private(path)?;
        let cfg: Settings = serde_json::from_slice(&fs::read(path)?)?;
        cfg.peers()?;
        let (transport, key, _) = cfg.transport(&credential(&cfg.token_file)?)?;
        transport.validate()?;
        let auth = transport.secret.ok_or("Missing cluster credential")?;
        Ok(Self { cfg, key, auth })
    }

    async fn recover(&self, fresh: bool) -> Result<(File, StudioStateMachine), Failure> {
        let cfg = &self.cfg;
        let (lock, mut store) = cfg.open(fresh, &self.auth, fresh)?;
        let membership = Membership::from(member_map(cfg.peers()?));
        store.validate_studio_membership(&membership).await?;
        let mut sm = Arc::new(
            StudioStateMachine::open(
                cfg.project.clone(),
                cfg.signer.clone(),
                cfg.binding.clone(),
                store.clone(),
                self.key,
            )
            .await?,
        );
        if !fresh {
            openraft::StorageHelper::new(&mut store, &mut sm)
                .with_id(cfg.node_id)
                .get_initial_state()
                .await?;
        }
        Ok((
            lock,
            Arc::try_unwrap(sm).map_err(|_| "Studio voter still in use")?,
        ))
    }
}

/// All original directories must be stopped and exclusively locked. The
/// replacement flag is the operator's attestation of permanent fencing.
pub async fn offline(paths: [&Path; 3], replace_fenced: bool) -> Result<(), Failure> {
    let [target, a, b] = paths.map(OfflineConfig::load);
    let (target, a, b) = (target?, a?, b?);
    let mut ids = [target.cfg.node_id, a.cfg.node_id, b.cfg.node_id];
    ids.sort_unstable();
    if ids != [1, 2, 3] || target.auth != a.auth || target.auth != b.auth {
        return Err("Require the three distinct pinned voters of one Studio group".into());
    }
    let (_a_lock, first) = a.recover(false).await?;
    let (_b_lock, second) = b.recover(false).await?;
    let (_target_lock, local) = target.recover(replace_fenced).await?;
    let index = local
        .compact_offline(target.cfg.node_id, [&first, &second], replace_fenced)
        .await?;
    // A crash before publication must not leave a startable empty voter.
    if replace_fenced {
        target.cfg.publish_identity(&target.auth)?;
    }
    println!(
        "{}",
        serde_json::json!({"voter":target.cfg.node_id,"index":index,"replaced":replace_fenced})
    );
    Ok(())
}

/// Run a voter with a private, loopback-only Studio API and a separate Raft transport.
pub async fn serve(path: &Path, enroll: bool) -> Result<(), Failure> {
    private(path)?;
    let cfg: Settings = serde_json::from_slice(&fs::read(path)?)?;
    let peers = cfg.peers()?;
    let token = credential(&cfg.token_file)?;
    if cfg.online_catch_up != CatchUp::Off && enroll {
        return Err("Online catch-up requires an existing Studio voter".into());
    }
    let (transport, checkpoint_key, transfer) = cfg.transport(&token)?;
    let (sender, tls) = HttpRaftRpcSender::from_config(&transport)?;
    let auth = transport.secret.ok_or("Missing cluster credential")?;
    let listener = TcpListener::bind(peers[cfg.node_id as usize - 1]).await?;
    let local = TcpListener::bind(("127.0.0.1", cfg.api_port)).await?;
    let (_lock, mut store) = cfg.open(enroll, &auth, false)?;
    let members = member_map(peers);
    let membership = Arc::new(Membership::from(members.clone()));
    store.validate_studio_membership(&membership).await?;
    let open_journal = |store: &Arc<CortexLogStore>| {
        StudioStateMachine::open(
            cfg.project.clone(),
            cfg.signer.clone(),
            cfg.binding.clone(),
            store.clone(),
            checkpoint_key,
        )
    };
    let mut journal = Arc::new(open_journal(&store).await?);
    if cfg.online_catch_up != CatchUp::Off {
        let outcome = catch_up(&cfg, &sender, &transfer, store, journal).await?;
        cfg.check_identity(&auth)?;
        store = Arc::new(CortexLogStore::open_studio(&cfg.wal_dir.join("log"))?);
        store.validate_studio_membership(&membership).await?;
        journal = Arc::new(open_journal(&store).await?);
        match outcome {
            TransferOutcome::Installed(index) => {
                if journal.restored_index() != Some(index) {
                    return Err(
                        "Studio catch-up checkpoint did not reopen at the verified index".into(),
                    );
                }
                eprintln!(
                    "Studio voter {} recovered at committed index {index}",
                    cfg.node_id
                );
            }
            // The local checkpoint can be older than the verified commit.
            // Normal Raft initialization replays its preserved WAL suffix.
            TransferOutcome::Current(index) => {
                if store.read_committed().await?.map(|id| id.index) != Some(index) {
                    return Err("Studio WAL did not reopen at the verified commit".into());
                }
                eprintln!(
                    "Studio voter {} already current at committed index {index}",
                    cfg.node_id
                );
            }
        }
    }
    let raft = Raft::new(
        cfg.node_id,
        Arc::new(openraft::Config {
            heartbeat_interval: 250,
            election_timeout_min: 900,
            election_timeout_max: ELECTION_MAX_MS,
            max_payload_entries: 1,
            // Local checkpoints accelerate replay. Keep the complete signed history.
            snapshot_policy: SnapshotPolicy::Never,
            max_in_snapshot_log_to_keep: u64::MAX,
            ..Default::default()
        }),
        CortexNetworkFactory::new(Arc::new(sender)),
        store,
        journal.clone(),
    )
    .await?;
    if enroll && cfg.node_id == 1 {
        raft.initialize(members).await?;
    }
    let v = Voter {
        raft,
        journal: journal.clone(),
        membership,
        transfer,
        exporting: Arc::new(tokio::sync::Semaphore::new(1)),
    };
    let api = Router::new()
        .route("/api/v1/studio/raft/head", get(head))
        .route("/api/v1/studio/raft/record/{ordinal}", get(record))
        .route("/api/v1/studio/raft/records/{first}", get(records))
        .route("/api/v1/studio/raft/mirror/head", get(mirror_head))
        .route(
            "/api/v1/studio/raft/mirror/records/{first}/{last}",
            get(mirror_records),
        )
        .route("/api/v1/studio/raft/checkpoint", post(checkpoint))
        .route(
            "/api/v1/studio/raft/verify",
            post(verify).layer(DefaultBodyLimit::max(0)),
        )
        .route("/api/v1/studio/raft/command", post(command))
        .layer(DefaultBodyLimit::max(MAX_COMMAND))
        .with_state(v.clone());
    let rpc = Router::new()
        .route(
            "/internal/raft/vote",
            post(vote).layer(DefaultBodyLimit::max(8192)),
        )
        .route("/internal/raft/append-entries", post(append))
        .route(PULL, post(export_image).layer(DefaultBodyLimit::max(2048)))
        .layer(DefaultBodyLimit::max(MAX_APPEND))
        .with_state(v);
    let rpc = protect(rpc, "x-cluster-secret", auth, tls.is_some());
    let rpc_server = async move {
        if let Some(config) = tls {
            let listener = TlsListener {
                inner: listener,
                acceptor: tokio_rustls::TlsAcceptor::from(Arc::new(config)),
            };
            axum::serve(
                listener,
                rpc.into_make_service_with_connect_info::<ClusterPeer>(),
            )
            .await
        } else {
            axum::serve(listener, rpc).await
        }
    };
    let api = protect(api, "x-aingle-studio-token", token, false);
    tokio::select! {
        () = maintain(journal) => return Err("Checkpoint worker stopped".into()),
        result = rpc_server => result?,
        result = axum::serve(local,api) => result?,
    }
    Ok(())
}

#[cfg(test)]
mod command_tests {
    use super::*;
    use axum::http::{HeaderMap, HeaderValue};
    use serde_json::json;

    #[test]
    fn catch_up_stays_opt_in_and_rejects_unknown_modes() {
        assert_eq!(CatchUp::default(), CatchUp::Off);
        for (setting, expected) in [
            (json!(false), CatchUp::Off),
            (json!(true), CatchUp::Required),
            (json!("auto"), CatchUp::Auto),
        ] {
            assert_eq!(
                serde_json::from_value::<CatchUp>(setting).unwrap(),
                expected
            );
        }
        for bad in [
            json!(null),
            json!("true"),
            json!("AUTO"),
            json!(1),
            json!({}),
        ] {
            assert!(serde_json::from_value::<CatchUp>(bad).is_err());
        }
    }

    fn command() -> Value {
        json!({
            "project":"test", "signer":"a".repeat(64), "binding":"b".repeat(64),
            "epoch":1, "tip":"c".repeat(64), "actions":2,
            "op":"claim", "owner":"d".repeat(64)
        })
    }

    #[test]
    fn rejects_incomplete_and_ambiguous_commands_before_replication() {
        let headers = HeaderMap::new();
        let body = command().to_string();
        assert!(authorize_command(body.as_bytes(), &headers).is_ok());
        for malformed in [
            r#"{"op":"claim"}"#.to_string(),
            body.replace("claim", "unknown"),
            body.replace("test", "bad/project"),
            body.replace(&"d".repeat(64), "invalid"),
            body.replacen('{', r#"{"op":"recover","#, 1),
            body.replacen('{', r#"{"unexpected":true,"#, 1),
            format!("{body}{{}}"),
            format!("[{body}]"),
        ] {
            assert_eq!(
                authorize_command(malformed.as_bytes(), &headers),
                Err(StatusCode::BAD_REQUEST)
            );
        }
    }

    #[test]
    fn both_publication_names_require_one_matching_proof_and_an_explicit_record() {
        let key = Sha256::digest(b"test-only proof");
        let value = HeaderValue::from_str(&STANDARD.encode(key)).unwrap();
        let mut headers = HeaderMap::new();
        let name = "x-aingle-reservation-proof";
        headers.insert(name, value.clone());
        for op in ["publish", "recover"] {
            let mut action = command();
            action["op"] = json!(op);
            action["reservation"] = json!(format!("{:x}", Sha256::digest(key)));
            assert_eq!(
                authorize_command(action.to_string().as_bytes(), &headers),
                Err(StatusCode::BAD_REQUEST)
            );
            action["record"] = Value::Null;
            let body = action.to_string();
            assert!(authorize_command(body.as_bytes(), &headers).is_ok());
            assert_eq!(
                authorize_command(body.as_bytes(), &HeaderMap::new()),
                Err(StatusCode::FORBIDDEN)
            );
            let mut duplicate = headers.clone();
            duplicate.append(name, value.clone());
            assert_eq!(
                authorize_command(body.as_bytes(), &duplicate),
                Err(StatusCode::FORBIDDEN)
            );
            action["reservation"] = json!("0".repeat(64));
            assert_eq!(
                authorize_command(action.to_string().as_bytes(), &headers),
                Err(StatusCode::FORBIDDEN)
            );
        }
    }
}
