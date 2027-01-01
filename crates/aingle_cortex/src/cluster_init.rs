// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: MPL-2.0

//! Cluster initialization — public API for setting up Raft consensus.
//!
//! This module extracts the cluster setup logic from `main.rs` into a
//! reusable API so it can be called both from the binary and from
//! integration tests.

#[cfg(feature = "cluster")]
use crate::error::Error;
#[cfg(feature = "cluster")]
use crate::server::CortexServer;

#[cfg(feature = "cluster")]
use aingle_raft::state_machine::{ProofSnapshot, ProofSnapshotProvider};

#[cfg(feature = "cluster")]
use crate::proofs::ProofStore;

#[cfg(feature = "cluster")]
impl ProofSnapshotProvider for ProofStore {
    fn export_proofs(&self) -> Vec<ProofSnapshot> {
        self.export_proofs_sync()
    }

    fn import_proofs(&self, proofs: &[ProofSnapshot]) {
        self.import_proofs_sync(proofs);
    }
}

/// Configuration for cluster mode.
#[cfg(feature = "cluster")]
#[derive(Debug, Clone)]
pub struct ClusterConfig {
    /// Whether cluster mode is enabled.
    pub enabled: bool,
    /// Unique Raft node ID (must be > 0).
    pub node_id: u64,
    /// Peer REST addresses to join (empty = bootstrap single-node).
    pub peers: Vec<String>,
    /// Directory for the Write-Ahead Log.
    pub wal_dir: Option<String>,
    /// Shared secret for authenticating internal cluster RPCs.
    pub secret: Option<String>,
    /// Whether to use TLS for inter-node communication.
    pub tls: bool,
    /// PEM trust bundle for the private cluster.
    pub tls_ca: Option<String>,
    /// Leaf-first PEM certificate chain for client and server authentication.
    pub tls_cert: Option<String>,
    /// Matching PEM private key.
    pub tls_key: Option<String>,
}

#[cfg(feature = "cluster")]
impl ClusterConfig {
    /// Parse cluster config from CLI arguments.
    pub fn from_args(args: &[String]) -> Self {
        let mut cfg = Self {
            enabled: false,
            node_id: 0,
            peers: Vec::new(),
            wal_dir: None,
            secret: None,
            tls: false,
            tls_ca: None,
            tls_cert: None,
            tls_key: None,
        };
        let mut i = 1;
        while i < args.len() {
            match args[i].as_str() {
                "--cluster" => cfg.enabled = true,
                "--cluster-node-id" => {
                    if i + 1 < args.len() {
                        cfg.node_id = args[i + 1].parse().unwrap_or(0);
                        i += 1;
                    }
                }
                "--cluster-peers" => {
                    if i + 1 < args.len() {
                        cfg.peers = args[i + 1]
                            .split(',')
                            .map(|s| s.trim().to_string())
                            .collect();
                        i += 1;
                    }
                }
                "--cluster-wal-dir" => {
                    if i + 1 < args.len() {
                        cfg.wal_dir = Some(args[i + 1].clone());
                        i += 1;
                    }
                }
                "--cluster-secret" => {
                    if i + 1 < args.len() {
                        cfg.secret = Some(args[i + 1].clone());
                        i += 1;
                    }
                }
                "--cluster-tls" => cfg.tls = true,
                flag @ ("--cluster-tls-ca" | "--cluster-tls-cert" | "--cluster-tls-key") => {
                    let path = args.get(i + 1).filter(|v| !v.starts_with("--"));
                    if path.is_some() {
                        i += 1;
                    }
                    let field = match flag {
                        "--cluster-tls-ca" => &mut cfg.tls_ca,
                        "--cluster-tls-cert" => &mut cfg.tls_cert,
                        _ => &mut cfg.tls_key,
                    };
                    *field = Some(path.cloned().unwrap_or_default());
                }
                _ => {}
            }
            i += 1;
        }
        cfg
    }

    /// Validate the cluster configuration. Returns an error message on failure.
    pub fn validate(&self) -> Result<(), String> {
        let files = [&self.tls_ca, &self.tls_cert, &self.tls_key];
        if !self.enabled && (self.tls || files.iter().any(|f| f.is_some())) {
            return Err("cluster TLS settings require --cluster".into());
        }
        if self.tls
            && !files
                .iter()
                .all(|f| f.as_deref().is_some_and(|path| !path.is_empty()))
        {
            return Err(
                "--cluster-tls requires --cluster-tls-ca, --cluster-tls-cert and --cluster-tls-key"
                    .into(),
            );
        }
        if !self.tls && files.iter().any(|f| f.is_some()) {
            return Err("cluster TLS files require --cluster-tls".into());
        }
        for peer in &self.peers {
            peer_addr(peer, self.tls)?;
        }
        if self.node_id == 0 {
            return Err("--cluster-node-id must be > 0".into());
        }
        if let Some(ref secret) = self.secret {
            if secret.len() < 16 {
                return Err("--cluster-secret must be at least 16 bytes".into());
            }
        }
        Ok(())
    }
}

/// Raft addresses are socket addresses, never URLs with credentials or paths.
/// Plaintext is reserved for local development.
pub(crate) fn peer_addr(value: &str, tls: bool) -> Result<std::net::SocketAddr, String> {
    let addr: std::net::SocketAddr = value.parse().map_err(|_| "expected a Raft peer IP:port")?;
    if addr.port() == 0 || addr.ip().is_unspecified() {
        return Err("Raft peers must advertise a concrete IP and port".into());
    }
    if !tls && !addr.ip().is_loopback() {
        return Err("Raft outside loopback requires --cluster-tls".into());
    }
    Ok(addr)
}

/// HTTP-based Raft RPC sender with exponential backoff.
///
/// Routes Raft protocol messages to target nodes via their internal HTTP
/// endpoints (`/internal/raft/{append-entries,vote,snapshot}`).
#[cfg(feature = "cluster")]
pub struct HttpRaftRpcSender {
    client: reqwest::Client,
    cluster_secret: Option<String>,
    use_tls: bool,
}

#[cfg(feature = "cluster")]
impl HttpRaftRpcSender {
    /// Build both sides of the transport before starting Raft or touching its WAL.
    pub fn from_config(
        config: &ClusterConfig,
    ) -> Result<(Self, Option<rustls::ServerConfig>), Error> {
        config.validate().map_err(Error::Internal)?;
        let mut builder = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .https_only(config.tls)
            .timeout(std::time::Duration::from_secs(10));
        let listener = if config.tls {
            let read = |file: &Option<String>, label: &str| {
                let path = file
                    .as_deref()
                    .ok_or_else(|| Error::Internal(format!("Missing {label}")))?;
                std::fs::read(path).map_err(|e| Error::Internal(format!("Read {label}: {e}")))
            };
            let (inbound, outbound) = aingle_quic::Credentials::from_pem(
                &read(&config.tls_ca, "cluster CA")?,
                &read(&config.tls_cert, "cluster certificate")?,
                &read(&config.tls_key, "cluster key")?,
            )
            .and_then(|identity| identity.raft_http_configs())
            .map_err(|e| Error::Internal(format!("Cluster TLS: {e}")))?;
            builder = builder.use_preconfigured_tls(outbound);
            Some(inbound)
        } else {
            None
        };
        let client = builder
            .build()
            .map_err(|e| Error::Internal(format!("Build Raft HTTP client: {e}")))?;
        Ok((
            Self {
                client,
                cluster_secret: config.secret.clone(),
                use_tls: config.tls,
            },
            listener,
        ))
    }

    pub(crate) fn post(&self, url: &str) -> reqwest::RequestBuilder {
        let request = self.client.post(url);
        if let Some(secret) = &self.cluster_secret {
            request.header("x-cluster-secret", secret)
        } else {
            request
        }
    }

    /// Follow at most one authenticated leader hint. Rebuild the destination
    /// from a checked socket address and never forward a secret to an arbitrary URL.
    async fn join(
        &self,
        peer: &str,
        body: &serde_json::Value,
    ) -> Result<reqwest::Response, String> {
        const PATH: &str = "/api/v1/cluster/join";
        let scheme = self.scheme();
        let addr = peer_addr(peer, self.use_tls)?;
        let send = |addr: std::net::SocketAddr| {
            self.post(&format!("{scheme}://{addr}{PATH}"))
                .timeout(std::time::Duration::from_secs(5))
                .json(body)
                .send()
        };
        let response = send(addr).await.map_err(|e| e.to_string())?;
        if self.use_tls && response.status() == reqwest::StatusCode::TEMPORARY_REDIRECT {
            let leader = response
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.strip_prefix("https://"))
                .and_then(|v| v.strip_suffix(PATH))
                .ok_or("invalid Raft leader redirect")?;
            return send(peer_addr(leader, true)?)
                .await
                .map_err(|e| e.to_string());
        }
        Ok(response)
    }

    fn scheme(&self) -> &str {
        if self.use_tls {
            "https"
        } else {
            "http"
        }
    }
}

#[cfg(feature = "cluster")]
impl aingle_raft::network::RaftRpcSender for HttpRaftRpcSender {
    fn send_rpc(
        &self,
        addr: std::net::SocketAddr,
        msg: aingle_raft::network::RaftMessage,
    ) -> std::pin::Pin<
        Box<
            dyn std::future::Future<Output = Result<aingle_raft::network::RaftMessage, String>>
                + Send
                + '_,
        >,
    > {
        use aingle_raft::network::RaftMessage;

        Box::pin(async move {
            let (path, payload) = match msg {
                RaftMessage::AppendEntries { payload } => ("append-entries", payload),
                RaftMessage::Vote { payload } => ("vote", payload),
                RaftMessage::InstallSnapshot { payload } => ("snapshot", payload),
                // Streaming snapshot chunks are routed to the chunk endpoint
                ref chunk @ RaftMessage::SnapshotChunk { .. } => {
                    let payload = serde_json::to_vec(&chunk)
                        .map_err(|e| format!("Serialize snapshot chunk: {e}"))?;
                    ("snapshot-chunk", payload)
                }
                other => {
                    return Err(format!(
                        "Unsupported RaftMessage variant for HTTP RPC: {:?}",
                        std::mem::discriminant(&other)
                    ))
                }
            };

            peer_addr(&addr.to_string(), self.use_tls)?;
            let url = format!("{}://{}/internal/raft/{}", self.scheme(), addr, path);

            // Exponential backoff: 3 attempts with delays 0ms, 100ms, 400ms
            let backoff_delays = [0u64, 100, 400];
            let mut last_err = String::new();

            for (attempt, delay_ms) in backoff_delays.iter().enumerate() {
                if *delay_ms > 0 {
                    tokio::time::sleep(std::time::Duration::from_millis(*delay_ms)).await;
                }

                let req = self
                    .post(&url)
                    .header("content-type", "application/octet-stream")
                    .body(payload.clone());

                match req.send().await {
                    Ok(resp) => {
                        if resp.status().is_client_error() || resp.status().is_redirection() {
                            let status = resp.status();
                            let body = resp.text().await.unwrap_or_default();
                            return Err(format!("Raft RPC {url} returned {status}: {body}"));
                        }

                        if !resp.status().is_success() {
                            let status = resp.status();
                            let body = resp.text().await.unwrap_or_default();
                            last_err = format!("Raft RPC {url} returned {status}: {body}");
                            tracing::debug!(
                                attempt = attempt + 1,
                                error = %last_err,
                                "Raft RPC failed, retrying"
                            );
                            continue;
                        }

                        let response_payload = resp
                            .bytes()
                            .await
                            .map_err(|e| format!("Read Raft RPC response from {url}: {e}"))?
                            .to_vec();

                        let response = match path {
                            "append-entries" => RaftMessage::AppendEntriesResponse {
                                payload: response_payload,
                            },
                            "vote" => RaftMessage::VoteResponse {
                                payload: response_payload,
                            },
                            "snapshot" => RaftMessage::InstallSnapshotResponse {
                                payload: response_payload,
                            },
                            "snapshot-chunk" => {
                                // Could be SnapshotChunkAck or InstallSnapshotResponse
                                match serde_json::from_slice(&response_payload) {
                                    Ok(msg) => msg,
                                    Err(e) => {
                                        tracing::warn!(
                                            "Failed to deserialize snapshot-chunk response: {e}, \
                                             treating as InstallSnapshotResponse"
                                        );
                                        RaftMessage::InstallSnapshotResponse {
                                            payload: response_payload,
                                        }
                                    }
                                }
                            }
                            _ => unreachable!(),
                        };

                        return Ok(response);
                    }
                    Err(e) => {
                        last_err = format!("Raft RPC to {url}: {e}");
                        tracing::debug!(
                            attempt = attempt + 1,
                            error = %last_err,
                            "Raft RPC failed, retrying"
                        );
                    }
                }
            }

            Err(last_err)
        })
    }
}

/// Ensure the Semantic DAG is enabled and ready for *signed* writes.
///
/// Enables the DAG on the graph (persistent when `db_path` is a real path,
/// in-memory otherwise), initializes genesis, sets the DAG author from the
/// cluster node id when present, and loads/generates the Ed25519 signing key.
///
/// This lives in the library (not only in `main.rs`) so that library consumers
/// and the cluster integration tests — which call [`init_cluster`] directly,
/// bypassing `main()` — get a fully-initialized, signable DAG. Without it,
/// cluster DAG writes are emitted unsigned and rejected with
/// "DagAction rejected: missing Ed25519 signature".
#[cfg(feature = "dag")]
pub async fn ensure_dag_ready(state: &mut crate::state::AppState, db_path: Option<&str>) {
    // Enable DAG on the GraphDB (persistent for Sled, in-memory otherwise).
    {
        let mut graph = state.graph.write().await;
        match db_path {
            Some(p) if p != ":memory:" => {
                graph.enable_dag_persistent(p).unwrap_or_else(|e| {
                    panic!(
                        "Failed to enable persistent DAG at '{}': {e}. \
                         Refusing to start with volatile DAG — fix the storage path or permissions.",
                        p
                    );
                });
                tracing::info!("DAG persistence enabled (Sled)");
            }
            _ => {
                tracing::warn!("DAG using in-memory backend — data will NOT survive restarts");
                graph.enable_dag();
            }
        }
        let triple_count = graph.count();
        if let Some(dag_store) = graph.dag_store() {
            match dag_store.init_or_migrate(triple_count) {
                Ok(genesis_hash) => {
                    tracing::info!(
                        hash = %genesis_hash,
                        triples = triple_count,
                        "DAG initialized (genesis)"
                    );
                }
                Err(e) => {
                    tracing::error!("DAG initialization failed: {e}");
                }
            }
        }
    }

    let standby = std::env::var_os("AINGLE_STUDIO_STANDBY").map(std::path::PathBuf::from);
    let pairing = state
        .graph
        .read()
        .await
        .studio_pair()
        .expect("Invalid Studio pairing");
    if let Some((replica, _)) = pairing {
        assert!(
            !replica
                && standby.is_some()
                && std::env::var_os("AINGLE_STUDIO_TOKEN").is_some()
                && std::env::var_os("AINGLE_STUDIO_RESTORE_KEY").is_none(),
            "An enrolled Studio graph requires its original writer and standby"
        );
    }

    // Set DAG author from cluster node ID (no-op when not in cluster mode).
    if let Some(node_id) = state.cluster_node_id {
        state.dag_author = Some(aingle_graph::NodeId::named(format!("node:{}", node_id)));
    }

    // A restore can verify the original signer, but must never create a
    // replacement identity in the staged directory or read a private key.
    if std::env::var_os("AINGLE_STUDIO_TOKEN").is_some() {
        if let Some(raw) = std::env::var_os("AINGLE_STUDIO_RESTORE_KEY") {
            let pin = raw
                .to_str()
                .filter(|s| s.is_ascii())
                .expect("Invalid Studio restore key");
            let key = aingle_graph::dag::DagVerifyingKey::from_hex(pin)
                .expect("Invalid Studio restore key");
            assert_eq!(key.to_hex(), pin, "Noncanonical Studio restore key");
            state
                .graph
                .read()
                .await
                .verify_studio_history(&key)
                .expect("Studio restore history or materialized graph failed verification");
            state.dag_signing_key = None;
            state.dag_restore_key = Some(key);
            return;
        }
    }

    // Initialize the Ed25519 signing key for DAG actions.
    // Persistent nodes reuse the `node.key` seed next to the DB; in-memory
    // nodes generate an ephemeral key.
    let key = match db_path {
        Some(p) if p != ":memory:" => {
            let key_path = std::path::Path::new(p)
                .parent()
                .unwrap_or(std::path::Path::new("."))
                .join("node.key");
            assert!(
                pairing.is_none() || key_path.is_file(),
                "The enrolled Studio writer needs its original signing key"
            );
            if key_path.exists() {
                match std::fs::read(&key_path) {
                    Ok(seed) if seed.len() == 32 => {
                        let mut arr = [0u8; 32];
                        arr.copy_from_slice(&seed);
                        Some(aingle_graph::dag::DagSigningKey::from_seed(&arr))
                    }
                    _ => None,
                }
            } else {
                let key = aingle_graph::dag::DagSigningKey::generate();
                let seed = key.seed();
                if let Some(parent) = key_path.parent() {
                    std::fs::create_dir_all(parent).ok();
                }
                #[cfg(unix)]
                {
                    use std::io::Write;
                    use std::os::unix::fs::OpenOptionsExt;
                    match std::fs::OpenOptions::new()
                        .create(true)
                        .write(true)
                        .truncate(true)
                        .mode(0o600)
                        .open(&key_path)
                    {
                        Ok(mut f) => {
                            if let Err(e) = f.write_all(&seed).and_then(|_| f.sync_all()) {
                                tracing::error!("Failed to persist DAG signing key: {e}");
                            }
                        }
                        Err(e) => {
                            tracing::error!(
                                "Failed to open DAG key file {}: {e}",
                                key_path.display()
                            );
                        }
                    }
                }
                #[cfg(not(unix))]
                {
                    if let Err(e) = std::fs::write(&key_path, seed) {
                        tracing::error!("Failed to persist DAG signing key: {e}");
                    }
                }
                Some(key)
            }
        }
        _ => {
            // In-memory mode: generate ephemeral key.
            Some(aingle_graph::dag::DagSigningKey::generate())
        }
    };

    if let Some(ref k) = key {
        tracing::info!(
            public_key = %k.public_key_hex(),
            "DAG signing key loaded (Ed25519)"
        );
    }
    state.dag_signing_key = key.map(std::sync::Arc::new);
    if let Some(dir) = std::env::var_os("AINGLE_WITNESS_DIR") {
        assert!(
            db_path.is_some_and(|p| p != ":memory:")
                && state.raft.is_none()
                && std::env::var_os("AINGLE_STUDIO_TOKEN").is_none(),
            "Use a dedicated persistent Córtex peer for witnessing"
        );
        let dir = std::path::PathBuf::from(dir);
        let read =
            |file: &str| std::fs::read(dir.join(file)).expect("Missing witness TLS credential");
        let config = aingle_quic::Credentials::from_pem(
            &read("ca.pem"),
            &read("cert.pem"),
            &read("key.pem"),
        )
        .and_then(|identity| identity.witness_http_config())
        .expect("Invalid witness mTLS configuration");
        state.tls_server_config = Some(std::sync::Arc::new(config));
    }
    if std::env::var_os("AINGLE_STUDIO_TOKEN").is_some()
        && std::env::var_os("AINGLE_STUDIO_RESTORE_KEY").is_none()
    {
        let signer = state
            .dag_signing_key
            .as_ref()
            .expect("Studio requires a persistent signing key");
        let mut graph = state.graph.write().await;
        graph
            .require_user_revisions(&signer.verifying_key())
            .expect("Studio could not seal and verify the revision store");
        if let Some(path) = db_path.filter(|p| *p != ":memory:") {
            state.studio_temporal =
                crate::rest::studio::temporal::Index::persistent(std::path::Path::new(path));
        }
        if let Some(path) = standby {
            let replica = crate::rest::studio::ha::Standby::open(
                &mut graph,
                &signer.verifying_key(),
                std::path::Path::new(db_path.expect("Studio requires --db")),
                &path,
            )
            .expect("Studio standby verification or recovery failed");
            state.studio_standby = Some(std::sync::Arc::new(std::sync::Mutex::new(replica)));
        }
    }

    tracing::info!("Semantic DAG enabled");
}

/// Initialize the Raft cluster on a `CortexServer`.
///
/// This sets up the WAL, state machine, network factory, and Raft instance.
/// Must be called after `CortexServer::new()` and before `run()`.
///
/// Returns the bind address used for the REST API (needed for join requests).
#[cfg(feature = "cluster")]
pub async fn init_cluster(
    server: &mut CortexServer,
    config: &ClusterConfig,
    bind_addr: &str,
    p2p_addr: &str,
) -> Result<(), Error> {
    peer_addr(bind_addr, config.tls).map_err(Error::Internal)?;
    if !config.tls
        && !server
            .config()
            .host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
    {
        return Err(Error::Internal(
            "Raft outside loopback requires --cluster-tls".into(),
        ));
    }
    let (sender, tls_config) = HttpRaftRpcSender::from_config(config)?;
    let rpc_sender = std::sync::Arc::new(sender);

    let wal_dir = config.wal_dir.as_deref().unwrap_or("wal");
    let wal_path = std::path::Path::new(wal_dir);

    let log_store = match aingle_raft::log_store::CortexLogStore::open(wal_path) {
        Ok(ls) => std::sync::Arc::new(ls),
        Err(e) => return Err(Error::Internal(format!("Failed to initialize WAL: {e}"))),
    };

    server.state_mut().wal = Some(log_store.wal().clone());
    server.state_mut().cluster_secret = config.secret.clone();

    let state_machine = {
        let mut sm = aingle_raft::state_machine::CortexStateMachine::new(
            server.state().graph.clone(),
            server.state().memory.clone(),
        );
        sm.set_proof_provider(server.state().proof_store.clone());
        std::sync::Arc::new(sm)
    };

    let node_id = config.node_id;

    let network = aingle_raft::network::CortexNetworkFactory::new(rpc_sender.clone());

    let raft_config = openraft::Config {
        heartbeat_interval: 500,
        election_timeout_min: 1500,
        election_timeout_max: 3000,
        ..Default::default()
    };

    let raft = openraft::Raft::new(
        node_id,
        std::sync::Arc::new(raft_config),
        network,
        log_store,
        state_machine,
    )
    .await
    .map_err(|e| Error::Internal(format!("Failed to create Raft instance: {e}")))?;

    if config.peers.is_empty() {
        // Bootstrap single-node cluster
        let mut members = std::collections::BTreeMap::new();
        members.insert(
            node_id,
            aingle_raft::CortexNode {
                rest_addr: bind_addr.to_string(),
                p2p_addr: p2p_addr.to_string(),
            },
        );
        if let Err(e) = raft.initialize(members).await {
            use openraft::errors::RaftError;
            match e {
                RaftError::APIError(openraft::errors::InitializeError::NotAllowed(_)) => {
                    tracing::debug!("Raft already initialized: {e}");
                }
                other => {
                    return Err(Error::Internal(format!(
                        "Raft initialization failed: {other}"
                    )));
                }
            }
        }
    } else {
        // Multi-node join with exponential backoff
        let peers = config.peers.clone();
        let join_rest_addr = bind_addr.to_string();
        let join_p2p_addr = p2p_addr.to_string();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;

            let join_body = serde_json::json!({
                "node_id": node_id,
                "rest_addr": join_rest_addr,
                "p2p_addr": join_p2p_addr,
            });

            let mut attempt = 0u32;
            let max_attempts = 10;
            loop {
                attempt += 1;
                let mut joined = false;

                for peer in &peers {
                    tracing::info!(%peer, attempt, "Attempting to join cluster");
                    match rpc_sender.join(peer, &join_body).await {
                        Ok(resp) => {
                            let status = resp.status();
                            let text = resp.text().await.unwrap_or_default();
                            if status.is_success() {
                                tracing::info!(
                                    peer = %peer,
                                    response = %text,
                                    "Successfully joined cluster"
                                );
                                joined = true;
                                break;
                            } else {
                                tracing::warn!(
                                    peer = %peer,
                                    status = %status,
                                    response = %text,
                                    "Join request rejected, trying next peer"
                                );
                            }
                        }
                        Err(e) => {
                            tracing::warn!(
                                peer = %peer,
                                error = %e,
                                "Failed to reach peer, trying next"
                            );
                        }
                    }
                }

                if joined {
                    break;
                }
                if attempt >= max_attempts {
                    tracing::error!("Exhausted {max_attempts} join attempts — giving up");
                    break;
                }
                let base = std::time::Duration::from_secs(2u64.pow(attempt.min(5)));
                let jitter = std::time::Duration::from_millis(rand::random::<u64>() % 1000);
                let backoff = base + jitter;
                tracing::warn!(attempt, "Join failed, retrying in {:?}", backoff);
                tokio::time::sleep(backoff).await;
            }
        });
    }

    server.state_mut().tls_server_config = tls_config.map(std::sync::Arc::new);
    server.state_mut().raft = Some(raft);
    server.state_mut().cluster_node_id = Some(node_id);
    tracing::info!(node_id, "Raft consensus initialized");

    // Enable + sign the DAG on this node. The binary's `main()` does this for
    // standalone mode; cluster nodes (including library/test callers that reach
    // here without going through `main()`) must do it too, otherwise DAG writes
    // are unsigned and rejected by the Raft state machine.
    #[cfg(feature = "dag")]
    {
        let db_path = server.config().db_path.clone();
        ensure_dag_ready(server.state_mut(), db_path.as_deref()).await;
    }

    Ok(())
}
