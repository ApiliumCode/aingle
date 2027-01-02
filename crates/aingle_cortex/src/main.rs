// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: MPL-2.0

//! AIngle Córtex API Server
//!
//! REST/GraphQL/SPARQL interface for AIngle semantic graphs.

use aingle_cortex::{CortexConfig, CortexServer};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt, Layer};

// argv[0] is controlled by the parent process. Keep a fixed program slot for
// the existing cluster and DAG parsers, and retain native paths for offline commands.
fn command_args(raw: clap_lex::RawArgs) -> Vec<std::ffi::OsString> {
    let mut cursor = raw.cursor();
    raw.next_os(&mut cursor);
    std::iter::once(std::ffi::OsString::from("aingle-cortex"))
        .chain(raw.remaining(&mut cursor).map(ToOwned::to_owned))
        .collect()
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args = command_args(clap_lex::RawArgs::from_args());
    if args.iter().any(|a| {
        matches!(
            a.to_str(),
            Some(
                "--shard-revision"
                    | "--shard-coordinator"
                    | "--verify-shard-report"
                    | "--verify-shard-lookup"
            )
        )
    }) {
        #[cfg(all(feature = "dag", feature = "sparql"))]
        return aingle_cortex::sparql::native::federation::command(&args).await;
        #[cfg(not(all(feature = "dag", feature = "sparql")))]
        return Err("Sharded reads require the dag and sparql features".into());
    }
    if args
        .iter()
        .any(|a| a.to_string_lossy().starts_with("--studio-raft-") && a != "--studio-raft-init")
    {
        #[cfg(feature = "dag")]
        if args.len() == 5
            && (args[1] == "--studio-raft-compact" || args[1] == "--studio-raft-replace-fenced")
        {
            return aingle_cortex::studio_raft::offline(
                [&args[2], &args[3], &args[4]].map(std::path::Path::new),
                args[1] == "--studio-raft-replace-fenced",
            )
            .await;
        }
        return Err(
            "Use --studio-raft-compact or --studio-raft-replace-fenced TARGET PEER_A PEER_B".into(),
        );
    }
    if args
        .iter()
        .any(|a| a == "--studio-raft" || a == "--studio-raft-init")
    {
        #[cfg(feature = "dag")]
        if args.len() == 3 && (args[1] == "--studio-raft" || args[1] == "--studio-raft-init") {
            return aingle_cortex::studio_raft::serve(
                std::path::Path::new(&args[2]),
                args[1] == "--studio-raft-init",
            )
            .await;
        }
        return Err("Use a DAG build with --studio-raft[-init] CONFIG and no other options".into());
    }
    // In MCP mode, stdout is reserved for the JSON-RPC stream, so all logging
    // must be redirected to stderr. Detect the flag before subscriber init.
    let mcp_mode = args.iter().any(|a| a == "--mcp");

    // Initialize logging
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| "aingle_cortex=info,tower_http=debug".into());
    let fmt_layer = if mcp_mode {
        tracing_subscriber::fmt::layer()
            .with_writer(std::io::stderr)
            .boxed()
    } else {
        tracing_subscriber::fmt::layer().boxed()
    };
    tracing_subscriber::registry()
        .with(filter)
        .with(fmt_layer)
        .init();

    // Parse command line arguments
    let args: Vec<String> = args
        .into_iter()
        .map(|arg| arg.into_string().map_err(|_| "Expected a UTF-8 argument"))
        .collect::<Result<_, _>>()?;
    if std::env::var_os("AINGLE_WITNESS_DIR").is_some()
        && (!cfg!(feature = "dag")
            || std::env::var_os("AINGLE_STUDIO_TOKEN").is_some()
            || args.iter().any(|a| {
                matches!(
                    a.as_str(),
                    "--p2p" | "--cluster" | "--native-index" | "--mcp" | "--memory"
                )
            }))
    {
        return Err(
            "Witness mode requires an exclusive persistent Córtex node with DAG support".into(),
        );
    }

    #[cfg(all(feature = "dag", feature = "sparql"))]
    if args.get(1).is_some_and(|arg| arg == "--verify-index-proof") {
        use aingle_cortex::sparql::native::{IndexProof, Snapshot};
        if !(5..=6).contains(&args.len()) {
            return Err(
                "Usage: --verify-index-proof FILE DIGEST TRUSTED_PUBLIC_KEY [INDEX_DIR]".into(),
            );
        }
        let proof: IndexProof = serde_json::from_reader(std::fs::File::open(&args[2])?)?;
        let expected = blake3::Hash::from_hex(&args[3])?;
        proof.verify(expected, &args[4])?;
        if let Some(dir) = args.get(5) {
            proof.verify_snapshot(&Snapshot::open(std::path::Path::new(dir))?, &args[4])?;
        }
        println!(
            "{}",
            serde_json::json!({"valid":true,"action_hash":proof.action_hash,
            "digest":proof.digest,"snapshot_checked":args.len()==6})
        );
        return Ok(());
    }

    // Handle --version before anything else (no server init needed)
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("AIngle Cortex v{}", env!("CARGO_PKG_VERSION"));
        println!("Copyright 2019-2026 Apilium Technologies OÜ");
        println!("License: MPL-2.0");
        println!("https://github.com/ApiliumCode/aingle");
        return Ok(());
    }

    let mut config = CortexConfig {
        embed_model: std::env::var("AINGLE_EMBED_MODEL").ok(),
        ..Default::default()
    };

    #[cfg(all(feature = "dag", feature = "sparql"))]
    let mut index = None;
    let mut group_path = None;
    // Simple argument parsing
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--host" | "-h" => {
                if i + 1 < args.len() {
                    config.host = args[i + 1].clone();
                    i += 1;
                }
            }
            "--port" | "-p" => {
                if i + 1 < args.len() {
                    config.port = args[i + 1].parse().unwrap_or(19090);
                    i += 1;
                }
            }
            "--public" => {
                config.host = "0.0.0.0".to_string();
            }
            "--witness-group" => {
                let file = args.get(i + 1).ok_or("Missing witness group file")?;
                if !cfg!(feature = "dag")
                    || group_path.replace(std::path::PathBuf::from(file)).is_some()
                {
                    return Err(
                        "Supply one witness group file and build with the DAG feature".into(),
                    );
                }
                i += 1;
            }
            "--db" => {
                if i + 1 < args.len() {
                    config.db_path = Some(args[i + 1].clone());
                    i += 1;
                }
            }
            "--embed-model" => {
                if i + 1 < args.len() {
                    config.embed_model = Some(args[i + 1].clone());
                    i += 1;
                }
            }
            "--memory" => {
                config.db_path = Some(":memory:".to_string());
            }
            "--mcp" => {
                config.mcp_mode = true;
            }
            "--mcp-http-token" => {
                if i + 1 < args.len() {
                    config.mcp_http_token = Some(args[i + 1].clone());
                    i += 1;
                }
            }
            "--mcp-http-allow-anonymous" => {
                config.mcp_http_allow_anonymous = true;
            }
            "--mcp-oauth-issuer" => {
                if i + 1 < args.len() {
                    config.mcp_oauth_issuer = Some(args[i + 1].clone());
                    i += 1;
                }
            }
            "--mcp-oauth-resource" => {
                if i + 1 < args.len() {
                    config.mcp_oauth_resource = Some(args[i + 1].clone());
                    i += 1;
                }
            }
            "--mcp-oauth-jwks-url" => {
                if i + 1 < args.len() {
                    config.mcp_oauth_jwks_url = Some(args[i + 1].clone());
                    i += 1;
                }
            }
            #[cfg(all(feature = "dag", feature = "sparql"))]
            "--native-index" => {
                let dir = args.get(i + 1).ok_or("missing native index directory")?;
                let digest = args
                    .get(i + 2)
                    .ok_or("missing expected index digest")?
                    .parse::<blake3::Hash>()?;
                index = Some((dir, digest));
                i += 2;
            }
            "--rate-limit-rpm" => {
                config.rate_limit_rpm = args
                    .get(i + 1)
                    .ok_or("missing rate limit")?
                    .parse::<std::num::NonZeroU32>()?
                    .get();
                i += 1;
            }
            "--flush-interval" => {
                if i + 1 < args.len() {
                    config.flush_interval_secs = args[i + 1].parse().unwrap_or(300);
                    i += 1;
                }
            }
            "--help" => {
                print_help();
                return Ok(());
            }
            _ => {}
        }
        i += 1;
    }

    // Fall back to the environment for the MCP HTTP bearer token if not given as a flag.
    if config.mcp_http_token.is_none() {
        config.mcp_http_token = std::env::var("AINGLE_MCP_HTTP_TOKEN").ok();
    }
    if config.mcp_oauth_issuer.is_none() {
        config.mcp_oauth_issuer = std::env::var("AINGLE_OAUTH_ISSUER").ok();
    }
    if config.mcp_oauth_resource.is_none() {
        config.mcp_oauth_resource = std::env::var("AINGLE_OAUTH_RESOURCE").ok();
    }
    if config.mcp_oauth_jwks_url.is_none() {
        config.mcp_oauth_jwks_url = std::env::var("AINGLE_OAUTH_JWKS_URL").ok();
    }

    // If --mcp was requested but the binary was built without the `mcp` feature,
    // fail loudly instead of silently falling through to the TCP REST server.
    #[cfg(not(feature = "mcp"))]
    if config.mcp_mode {
        eprintln!("error: --mcp requires building with the `mcp` feature: cargo build -p aingle_cortex --features mcp");
        std::process::exit(2);
    }

    // Parse P2P flags (feature-gated at compile time).
    #[cfg(feature = "p2p")]
    let p2p_config = {
        let p2p = aingle_cortex::p2p::config::P2pConfig::from_args(&args);
        if let Err(e) = p2p.validate() {
            eprintln!("Invalid P2P config: {}", e);
            std::process::exit(1);
        }
        p2p
    };

    // Resolve the snapshot directory for Ineru persistence
    let snapshot_dir = match &config.db_path {
        Some(p) if p == ":memory:" => None,
        Some(p) => std::path::Path::new(p).parent().map(|p| p.to_path_buf()),
        None => {
            let home = dirs::home_dir().unwrap_or_else(|| std::path::PathBuf::from("."));
            Some(home.join(".aingle").join("cortex"))
        }
    };

    // Parse and validate cluster config (feature-gated at compile time).
    #[cfg(feature = "cluster")]
    let cluster_config = {
        let cfg = aingle_cortex::cluster_init::ClusterConfig::from_args(&args);
        if cfg.enabled
            || cfg.tls
            || cfg.tls_ca.is_some()
            || cfg.tls_cert.is_some()
            || cfg.tls_key.is_some()
        {
            if let Err(e) = cfg.validate() {
                eprintln!("Error: {e}");
                std::process::exit(1);
            }
        }
        cfg
    };

    if std::env::var_os("AINGLE_STUDIO_STANDBY").is_some()
        && (!cfg!(feature = "dag")
            || config.host != "127.0.0.1"
            || config.db_path.as_deref().is_none_or(|p| p == ":memory:")
            || std::env::var("AINGLE_STUDIO_TOKEN").map_or(true, |s| s.len() < 32)
            || std::env::var_os("AINGLE_STUDIO_RESTORE_KEY").is_some()
            || std::env::var_os("AINGLE_WITNESS_DIR").is_some()
            || args.iter().any(|a| {
                matches!(
                    a.as_str(),
                    "--p2p" | "--cluster" | "--mcp" | "--native-index"
                )
            }))
    {
        return Err("Studio standby requires a dedicated persistent loopback writer".into());
    }

    if group_path.is_some()
        && (config.host != "127.0.0.1"
            || config.db_path.as_deref().is_none_or(|p| p == ":memory:")
            || std::env::var_os("AINGLE_STUDIO_RESTORE_KEY").is_some()
            || std::env::var_os("AINGLE_WITNESS_DIR").is_some()
            || args.iter().any(|a| {
                matches!(
                    a.as_str(),
                    "--p2p" | "--cluster" | "--mcp" | "--native-index"
                )
            }))
    {
        return Err("Witness groups need a dedicated persistent local writer and a separate witness listener".into());
    }

    if std::env::var_os("AINGLE_INDEX_PARTITION").is_some()
        && (!cfg!(all(feature = "dag", feature = "sparql"))
            || !args.iter().any(|a| a == "--native-index")
            || !config
                .host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
            || std::env::var_os("AINGLE_STUDIO_PROJECTION_KEY").is_some()
            || std::env::var_os("AINGLE_STUDIO_TOKEN").is_some())
    {
        return Err("Shards require an immutable loopback native index".into());
    }

    // Capture bind address and db_path before config is moved
    #[allow(unused_variables)]
    let bind_host = config.host.clone();
    #[allow(unused_variables)]
    let bind_port = config.port;
    #[allow(unused_variables)]
    let db_path = config.db_path.clone();
    let flush_interval_secs = config.flush_interval_secs;

    // Create and run server
    #[allow(unused_mut)]
    let mut server = CortexServer::new(config)?;

    // Initialize Raft cluster if enabled.
    #[cfg(feature = "cluster")]
    if cluster_config.enabled {
        let this_rest_addr = format!("{}:{}", bind_host, bind_port);
        #[cfg(feature = "p2p")]
        let this_p2p_addr = format!("{}:{}", bind_host, p2p_config.port);
        #[cfg(not(feature = "p2p"))]
        let this_p2p_addr = "127.0.0.1:19091".to_string();

        if let Err(e) = aingle_cortex::cluster_init::init_cluster(
            &mut server,
            &cluster_config,
            &this_rest_addr,
            &this_p2p_addr,
        )
        .await
        {
            tracing::error!("Cluster initialization failed: {e}");
            std::process::exit(1);
        }

        tracing::info!(
            node_id = cluster_config.node_id,
            peers = ?cluster_config.peers,
            "Cluster mode enabled"
        );
    }

    // Initialize the Semantic DAG (enable, genesis, author, signing key).
    // In cluster mode this was already done inside `init_cluster`, so only the
    // standalone path needs to do it here — avoiding a double initialization.
    #[cfg(feature = "dag")]
    if !cluster_config.enabled {
        aingle_cortex::cluster_init::ensure_dag_ready(server.state_mut(), db_path.as_deref()).await;
    }

    #[cfg(feature = "dag")]
    if let Some(db) = db_path.as_deref().filter(|p| *p != ":memory:") {
        server
            .configure_witness_group(std::path::Path::new(db), group_path.as_deref())
            .await?;
    }

    #[cfg(feature = "dag")]
    if db_path.is_none()
        && server
            .state()
            .graph
            .read()
            .await
            .witness_group_pin()?
            .is_some()
    {
        return Err(
            "This graph requires its enrolled witness group and an explicit --db path".into(),
        );
    }

    #[cfg(all(feature = "dag", feature = "sparql"))]
    if let Some((dir, digest)) = index {
        if cluster_config.enabled || mcp_mode {
            return Err("native indexes require a standalone REST node".into());
        }
        let token = std::env::var("AINGLE_INDEX_TOKEN")?;
        let db = aingle_cortex::sparql::native::Snapshot::open(std::path::Path::new(dir))?;
        aingle_cortex::sparql::native::mount(server.state_mut(), db, digest, &token).await?;
    }

    // MCP mode: serve over stdio instead of binding a TCP listener.
    #[cfg(feature = "mcp")]
    if server.config().mcp_mode {
        let state = server.state().clone();
        aingle_cortex::mcp::serve_stdio(state).await?;
        return Ok(());
    }

    // Spawn periodic flush task if enabled
    if flush_interval_secs > 0 {
        let flush_state = server.state().clone();
        let flush_dir = snapshot_dir.clone();
        let interval_secs = flush_interval_secs;
        tokio::spawn(async move {
            let mut interval = tokio::time::interval(std::time::Duration::from_secs(interval_secs));
            interval.tick().await; // skip immediate tick
            loop {
                interval.tick().await;
                if let Err(e) = flush_state.flush(flush_dir.as_deref()).await {
                    tracing::warn!("Periodic flush failed: {e}");
                } else {
                    tracing::debug!("Periodic flush completed");
                }
            }
        });
        tracing::info!(interval_secs = interval_secs, "Periodic auto-flush enabled");
    }

    // Keep a reference to the state for shutdown flush
    let state_for_shutdown = server.state().clone();
    let snapshot_dir_for_shutdown = snapshot_dir.clone();

    // Start P2P manager if enabled.
    #[cfg(feature = "p2p")]
    if p2p_config.enabled {
        match aingle_cortex::p2p::manager::P2pManager::start(
            p2p_config.clone(),
            server.state().clone(),
        )
        .await
        {
            Ok(manager) => {
                // SAFETY: we have exclusive access before serving.
                server.state_mut().p2p = Some(manager);
                tracing::info!("P2P manager started on port {}", p2p_config.port);
            }
            Err(e) => {
                return Err(format!("P2P manager failed to start: {e}").into());
            }
        }
    }

    // Set up graceful shutdown with data flush (handles both SIGINT and SIGTERM)
    let shutdown_signal = async move {
        let ctrl_c = tokio::signal::ctrl_c();

        #[cfg(unix)]
        let terminate = async {
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
                .expect("Failed to install SIGTERM handler")
                .recv()
                .await;
        };

        #[cfg(not(unix))]
        let terminate = std::future::pending::<()>();

        tokio::select! {
            _ = ctrl_c => {
                tracing::info!("SIGINT received — shutting down...");
            }
            _ = terminate => {
                tracing::info!("SIGTERM received — shutting down...");
            }
        }

        // Gracefully shut down Raft before flushing data
        #[cfg(feature = "cluster")]
        if let Some(ref raft) = state_for_shutdown.raft {
            tracing::info!("Shutting down Raft...");
            match tokio::time::timeout(std::time::Duration::from_secs(10), raft.shutdown()).await {
                Ok(Ok(())) => tracing::info!("Raft shut down gracefully"),
                Ok(Err(e)) => tracing::error!("Raft shutdown error: {e}"),
                Err(_) => tracing::error!("Raft shutdown timed out after 10s"),
            }
        }

        // Flush graph database and save Ineru snapshot
        if let Err(e) = state_for_shutdown
            .flush(snapshot_dir_for_shutdown.as_deref())
            .await
        {
            tracing::error!("Failed to flush data on shutdown: {}", e);
        } else {
            tracing::info!("Data flushed successfully");
        }
    };

    server.run_with_shutdown(shutdown_signal).await?;

    Ok(())
}

fn print_help() {
    println!("AIngle Córtex API Server");
    println!();
    println!("USAGE:");
    println!("    aingle-cortex [OPTIONS]");
    println!();
    println!("OPTIONS:");
    println!("    -h, --host <HOST>    Host to bind to (default: 127.0.0.1)");
    println!("    -p, --port <PORT>    Port to listen on (default: 19090)");
    println!("    --public             Bind to all interfaces (0.0.0.0)");
    println!(
        "    --db <PATH>          Path to graph database (default: ~/.aingle/cortex/graph.sled)"
    );
    #[cfg(feature = "dag")]
    println!("    --witness-group FILE   Discover approved nodes and witness each other's signed histories");
    println!("    --memory             Use volatile in-memory storage (no persistence)");
    println!("    --embed-model <DIR>  Directory with a neural embedding model (requires --features neural-embeddings; falls back to hash if absent)");
    #[cfg(all(feature = "dag", feature = "sparql"))]
    println!("    --verify-index-proof FILE DIGEST TRUSTED_PUBLIC_KEY [INDEX_DIR]");
    #[cfg(all(feature = "dag", feature = "sparql"))]
    println!("    --native-index DIR DIGEST  Signed read-only RDF projection (requires AINGLE_INDEX_TOKEN)");
    #[cfg(all(feature = "dag", feature = "sparql"))]
    println!("    --shard-revision CONFIG | --shard-coordinator CONFIG REVISION | --verify-shard-report CONFIG REVISION REPORT");
    #[cfg(all(feature = "dag", feature = "sparql"))]
    println!("    --verify-shard-lookup CONFIG REVISION QUERY REPORT");
    println!("    --rate-limit-rpm N   Per-client requests per minute (default: 100)");
    println!("    --flush-interval <S> Periodic flush interval in seconds (default: 300, 0=off)");
    println!("    --mcp                Serve MCP over stdio (requires --features mcp)");
    println!(
        "    --mcp-http-token <T> Bearer token for the /mcp HTTP endpoint (requires --features mcp-http)"
    );
    println!(
        "    --mcp-http-allow-anonymous  Serve /mcp without auth (test mode; requires --features mcp-http)"
    );
    println!(
        "    --mcp-oauth-issuer <U>   OAuth issuer URL; enables OAuth on /mcp (requires --features mcp-oauth)"
    );
    println!(
        "    --mcp-oauth-resource <R> OAuth protected-resource id = expected JWT audience (requires --features mcp-oauth)"
    );
    println!(
        "    --mcp-oauth-jwks-url <U> Explicit JWKS URL; derived from issuer if omitted (requires --features mcp-oauth)"
    );
    println!("    -V, --version        Print version and exit");
    println!("    --help               Print this help message");
    println!();
    #[cfg(feature = "dag")]
    println!("    AINGLE_WITNESS_DIR   Witness-only mTLS listener (source.pub, ca.pem, cert.pem, key.pem)");
    println!("P2P OPTIONS (requires --features p2p):");
    println!("    --p2p                Enable P2P triple synchronization");
    println!("                         Requires PEM paths AINGLE_QUIC_CA, AINGLE_QUIC_CERT and AINGLE_QUIC_KEY");
    println!("    --p2p-port <PORT>    QUIC listen port (default: 19091)");
    println!("    --p2p-seed <SEED>    Network isolation seed");
    println!("    --p2p-peer <ADDR>    Manual peer address (repeatable)");
    println!("    --p2p-mdns           Enable mDNS discovery");
    println!();
    println!("CLUSTER OPTIONS (requires --features cluster):");
    println!("    --cluster                       Enable Raft consensus");
    println!("    --cluster-node-id <ID>          Unique node ID (u64, required)");
    println!("    --cluster-peers <ADDRS>         Comma-separated peer REST addresses");
    println!("    --cluster-wal-dir <DIR>         WAL directory (default: wal/)");
    println!(
        "    --cluster-secret <SECRET>       Shared secret for internal RPC auth (min 16 bytes)"
    );
    println!("    --cluster-tls                   Require mutual TLS for Raft and HTTPS for REST");
    println!("    --cluster-tls-ca <PATH>         PEM trust bundle for cluster nodes");
    println!("    --cluster-tls-cert <PATH>       TLS certificate PEM file");
    println!("    --cluster-tls-key <PATH>        TLS private key PEM file");
    println!();
    println!("ENDPOINTS:");
    println!("    REST API:    http://<host>:<port>/api/v1/");
    println!("    GraphQL:     http://<host>:<port>/graphql");
    println!("    SPARQL:      http://<host>:<port>/sparql");
    println!("    Health:      http://<host>:<port>/api/v1/health");
    println!("    P2P Status:  http://<host>:<port>/api/v1/p2p/status");
}

#[test]
fn command_args_ignores_flags_in_program_name() {
    let raw = clap_lex::RawArgs::new(["--mcp", "--studio-raft", "config file.json"]);
    assert_eq!(
        command_args(raw),
        ["aingle-cortex", "--studio-raft", "config file.json"]
    );
}
