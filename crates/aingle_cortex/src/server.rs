// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! The main Córtex API server.

use crate::error::Result;
use crate::rest;
use crate::state::AppState;

use axum::extract::DefaultBodyLimit;
use axum::Router;
use std::net::SocketAddr;
use std::path::PathBuf;
use tower_http::cors::CorsLayer;
use tower_http::trace::TraceLayer;
use tracing::info;

/// Configuration for the `CortexServer`.
#[derive(Debug, Clone)]
pub struct CortexConfig {
    /// The host address to bind the server to.
    pub host: String,
    /// The port to listen on.
    pub port: u16,
    /// Allowed CORS origins. Empty = CORS disabled. Use `["*"]` for development only.
    pub cors_allowed_origins: Vec<String>,
    /// If `true`, the GraphQL playground interface will be served at `/graphql`.
    /// **Must be false in production** (exposes schema to unauthenticated users).
    pub graphql_playground: bool,
    /// If `true`, HTTP request tracing will be enabled for debugging.
    pub tracing: bool,
    /// If `true`, IP-based rate limiting will be enabled.
    pub rate_limit_enabled: bool,
    /// The number of requests allowed per minute per IP address if rate limiting is enabled.
    pub rate_limit_rpm: u32,
    /// Optional file path for JSONL audit log persistence.
    pub audit_log_path: Option<PathBuf>,
    /// Maximum request body size in bytes (default: 1MB).
    pub max_body_size: usize,
    /// Periodic flush interval in seconds (0 = disabled, default: 300).
    pub flush_interval_secs: u64,
    /// Path to the graph database directory.
    ///
    /// - `Some(":memory:")` — volatile in-memory storage (no persistence).
    /// - `Some(path)` — persist to the given directory.
    /// - `None` — persist to the default `~/.aingle/cortex/graph.sled`.
    pub db_path: Option<String>,
    /// If `true`, serve MCP over stdio instead of binding a TCP listener.
    pub mcp_mode: bool,
    /// Bearer token required on the `/mcp` HTTP endpoint. None = not configured.
    pub mcp_http_token: Option<String>,
    /// Serve `/mcp` without auth (test mode, pre-OAuth). Default false.
    pub mcp_http_allow_anonymous: bool,
    /// OAuth issuer URL (e.g. https://auth.example/realms/aingle). Enables OAuth on /mcp when set.
    pub mcp_oauth_issuer: Option<String>,
    /// OAuth protected-resource id = expected JWT audience (e.g. https://mcp.example/mcp).
    pub mcp_oauth_resource: Option<String>,
    /// Optional HTTPS JWKS URL. Defaults to the issuer's Keycloak certs path.
    pub mcp_oauth_jwks_url: Option<String>,
    /// Optional directory containing a neural embedding model. Selects the neural
    /// embedder when set and cortex is built with `neural-embeddings`; otherwise
    /// the hash embedder is used.
    pub embed_model: Option<String>,
}

impl Default for CortexConfig {
    /// Returns a default configuration suitable for local development.
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port: 19090,
            cors_allowed_origins: vec![], // CORS disabled by default
            graphql_playground: false,    // Disabled by default for security
            tracing: true,
            rate_limit_enabled: true,
            rate_limit_rpm: 100,
            audit_log_path: None,
            max_body_size: 1024 * 1024, // 1MB
            flush_interval_secs: 300,
            db_path: None,
            mcp_mode: false,
            mcp_http_token: None,
            mcp_http_allow_anonymous: false,
            mcp_oauth_issuer: None,
            mcp_oauth_resource: None,
            mcp_oauth_jwks_url: None,
            embed_model: None,
        }
    }
}

impl CortexConfig {
    #[cfg(feature = "mcp-oauth")]
    fn oauth_config(&self) -> Option<crate::mcp::oauth::OAuthConfig> {
        let issuer = self.mcp_oauth_issuer.as_ref()?;
        let resource = self.mcp_oauth_resource.as_ref()?;
        let jwks_url = self.mcp_oauth_jwks_url.clone().unwrap_or_else(|| {
            format!(
                "{}/protocol/openid-connect/certs",
                issuer.trim_end_matches('/')
            )
        });
        Some(crate::mcp::oauth::OAuthConfig {
            issuer: issuer.clone(),
            resource: resource.clone(),
            jwks_url,
        })
    }

    #[cfg(feature = "mcp-oauth")]
    fn validate_oauth(&self) -> Result<()> {
        if let Some(cfg) = self.oauth_config() {
            crate::mcp::oauth::parse_jwks_url(&cfg.jwks_url)?;
        }
        Ok(())
    }

    /// Returns a configuration that binds to all network interfaces.
    pub fn public() -> Self {
        Self {
            host: "0.0.0.0".to_string(),
            ..Default::default()
        }
    }

    /// Sets the port for the server to listen on.
    pub fn with_port(mut self, port: u16) -> Self {
        self.port = port;
        self
    }

    /// Sets the host address for the server.
    pub fn with_host(mut self, host: impl Into<String>) -> Self {
        self.host = host.into();
        self
    }
}

/// The Córtex API Server.
///
/// This struct encapsulates the server's configuration and shared state,
/// and provides methods to build the router and run the server.
pub struct CortexServer {
    config: CortexConfig,
    state: AppState,
}

impl CortexServer {
    /// Creates a new `CortexServer` with a given configuration.
    ///
    /// The graph database backend is selected based on `config.db_path`:
    /// - `Some(":memory:")` — volatile in-memory storage.
    /// - `Some(path)` — Sled-backed persistent storage at the given path.
    /// - `None` — Sled-backed persistent storage at `~/.aingle/cortex/graph.sled`.
    pub fn new(config: CortexConfig) -> Result<Self> {
        #[cfg(feature = "mcp-oauth")]
        config.validate_oauth()?;
        let db_path = resolve_db_path(&config.db_path);
        let embedder = crate::embedder::build_embedder(config.embed_model.as_deref());
        let state =
            AppState::with_db_path_and_embedder(&db_path, config.audit_log_path.clone(), embedder)?;
        info!("Graph database: {}", db_path);
        Ok(Self { config, state })
    }

    /// Creates a new `CortexServer` with a given configuration and a pre-existing `AppState`.
    pub fn with_state(config: CortexConfig, state: AppState) -> Self {
        Self { config, state }
    }

    /// Returns a reference to the shared `AppState`.
    pub fn state(&self) -> &AppState {
        &self.state
    }

    /// Returns a mutable reference to the shared `AppState`.
    pub fn state_mut(&mut self) -> &mut AppState {
        &mut self.state
    }

    /// Returns a reference to the server configuration.
    pub fn config(&self) -> &CortexConfig {
        &self.config
    }

    /// Start an optional reciprocal witness listener, isolated from the local data API.
    #[cfg(feature = "dag")]
    pub async fn configure_witness_group(
        &mut self,
        db: &std::path::Path,
        group: Option<&std::path::Path>,
    ) -> std::result::Result<(), String> {
        let mut path = db.as_os_str().to_os_string();
        path.push(".witness-group");
        let directory = PathBuf::from(path);
        if let Some(path) = group {
            if self.config.host != "127.0.0.1"
                || self.state.raft.is_some()
                || self.state.witness_group.is_some()
            {
                return Err("Incompatible witness group configuration".into());
            }
            self.state.witness_group =
                Some(rest::witness::group::start(&self.state, path, &directory).await?);
        } else if directory.try_exists().map_err(|e| e.to_string())?
            || self
                .state
                .graph
                .read()
                .await
                .witness_group_pin()
                .map_err(|e| e.to_string())?
                .is_some()
        {
            return Err("This graph requires its enrolled witness group".into());
        }
        Ok(())
    }

    /// Builds the `axum` router, combining all API routes and middleware.
    pub fn build_router(&self) -> Router {
        if let Some(dir) = std::env::var_os("AINGLE_WITNESS_DIR") {
            #[cfg(feature = "dag")]
            if self.state.tls_server_config.is_some() && self.state.raft.is_none() {
                return rest::witness::router(&std::path::PathBuf::from(dir), &self.state);
            }
            let _ = dir;
            return Router::new();
        }
        #[cfg(feature = "dag")]
        if let Some(secret) = std::env::var_os("AINGLE_STUDIO_TOKEN") {
            let token = secret.into_string().unwrap_or_default();
            if token.len() < 32 || self.config.host != "127.0.0.1" || self.state.raft.is_some() {
                return Router::new();
            }
            return rest::studio::router(
                self.state.clone(),
                token,
                std::env::var_os("AINGLE_STUDIO_RESTORE_KEY").is_some(),
            );
        }
        #[cfg(feature = "dag")]
        if self.state.witness_group.is_some() {
            // A headless member only exposes the dedicated mutual TLS listener.
            return Router::new();
        }
        let mut app: Router<AppState> = Router::new();

        // Add REST API routes.
        app = app.merge(rest::router());

        // Add SPARQL routes if the feature is enabled.
        #[cfg(feature = "sparql")]
        {
            app = app.merge(crate::sparql::router());
        }

        // Add Auth routes if the feature is enabled.
        #[cfg(feature = "auth")]
        {
            app = app.merge(crate::auth::router());
        }

        // Add namespace extraction middleware (requires auth feature for JWT parsing).
        #[cfg(feature = "auth")]
        let app = {
            use crate::middleware::namespace_extractor;
            app.layer(axum::middleware::from_fn(namespace_extractor))
        };

        // Add the shared state to the router.
        let app = app.with_state(self.state.clone());

        // Mount the MCP-over-HTTP endpoint at `/mcp` (self-contained sub-router).
        // Only mounted when a bearer token or anonymous mode is configured.
        #[cfg(feature = "mcp-http")]
        let app = {
            #[allow(unused_mut)]
            let mut app = app;
            let public_hosts = std::env::var("AINGLE_PUBLIC_HOST")
                .ok()
                .map(|s| {
                    s.split(',')
                        .map(|x| x.trim().to_string())
                        .filter(|x| !x.is_empty())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();

            // Build the OAuth resource-server validator when issuer + resource are set.
            #[cfg(feature = "mcp-oauth")]
            let oauth_validator = self.config.oauth_config().map(|cfg| {
                let cache = crate::mcp::oauth::JwksCache::new(&cfg.jwks_url);
                (cfg, cache)
            });

            // RFC 9728 protected-resource metadata.
            #[cfg(feature = "mcp-oauth")]
            if let Some((ref cfg, _)) = oauth_validator {
                let meta = crate::mcp::oauth::protected_resource_metadata(cfg);
                app = app.route(
                    "/.well-known/oauth-protected-resource",
                    axum::routing::get(move || {
                        let meta = meta.clone();
                        async move { axum::Json(meta) }
                    }),
                );
            }

            #[cfg(feature = "mcp-oauth")]
            let mcp_router = crate::mcp::http::mcp_http_router(
                self.state.clone(),
                self.config.mcp_http_token.clone(),
                self.config.mcp_http_allow_anonymous,
                public_hosts,
                oauth_validator,
            );
            #[cfg(not(feature = "mcp-oauth"))]
            let mcp_router = crate::mcp::http::mcp_http_router(
                self.state.clone(),
                self.config.mcp_http_token.clone(),
                self.config.mcp_http_allow_anonymous,
                public_hosts,
            );

            if let Some(mcp_router) = mcp_router {
                tracing::info!("MCP HTTP endpoint mounted at /mcp");
                app = app.nest("/mcp", mcp_router);
            }
            app
        };

        // Add middleware layers (note: layers are applied in reverse order of definition).

        // Rate limiting layer.
        let app = if self.config.rate_limit_enabled {
            use crate::middleware::RateLimiter;

            let rate_limiter = RateLimiter::new(self.config.rate_limit_rpm)
                .with_burst_capacity(self.config.rate_limit_rpm);

            app.layer(rate_limiter.into_layer())
        } else {
            app
        };

        // Request body size limit (prevents DoS via huge payloads).
        let app = app.layer(DefaultBodyLimit::max(self.config.max_body_size));

        // CORS layer — only enabled with explicit origin whitelist.
        let app = if !self.config.cors_allowed_origins.is_empty() {
            use tower_http::cors::{AllowOrigin, Any};

            let cors = if self.config.cors_allowed_origins == ["*"] {
                // Development-only wildcard
                CorsLayer::new()
                    .allow_origin(Any)
                    .allow_methods(Any)
                    .allow_headers(Any)
            } else {
                let origins: Vec<_> = self
                    .config
                    .cors_allowed_origins
                    .iter()
                    .filter_map(|o| o.parse().ok())
                    .collect();
                CorsLayer::new()
                    .allow_origin(AllowOrigin::list(origins))
                    .allow_methods(Any)
                    .allow_headers(Any)
            };
            app.layer(cors)
        } else {
            app
        };

        // Tracing layer.

        if self.config.tracing {
            app.layer(TraceLayer::new_for_http())
        } else {
            app
        }
    }

    /// Runs the server indefinitely.
    pub async fn run(self) -> Result<()> {
        #[cfg(feature = "mcp-oauth")]
        self.config.validate_oauth()?;
        let addr: SocketAddr = format!("{}:{}", self.config.host, self.config.port)
            .parse()
            .map_err(|e| crate::error::Error::Internal(format!("Invalid address: {}", e)))?;

        let router = self.build_router();

        #[cfg(feature = "cluster")]
        if let Some(ref tls_config) = self.state.tls_server_config {
            info!("Starting Córtex API server on https://{}", addr);

            let tls_acceptor = tokio_rustls::TlsAcceptor::from(tls_config.clone());
            let tcp_listener = tokio::net::TcpListener::bind(addr).await?;
            let tls_listener = TlsListener {
                inner: tcp_listener,
                acceptor: tls_acceptor,
            };
            axum::serve(
                tls_listener,
                router.into_make_service_with_connect_info::<ClusterPeer>(),
            )
            .await?;
            return Ok(());
        }

        info!("Starting Córtex API server on http://{}", addr);
        info!("REST API: http://{}/api/v1", addr);
        #[cfg(feature = "graphql")]
        info!("GraphQL: http://{}/graphql", addr);
        #[cfg(feature = "sparql")]
        info!("SPARQL: http://{}/sparql", addr);

        let listener = tokio::net::TcpListener::bind(addr).await?;
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await?;

        Ok(())
    }

    /// Runs the server with a graceful shutdown signal.
    ///
    /// The server will run until the `shutdown_signal` future completes.
    /// If cluster TLS is configured, the server will accept HTTPS connections.
    pub async fn run_with_shutdown<F>(self, shutdown_signal: F) -> Result<()>
    where
        F: std::future::Future<Output = ()> + Send + 'static,
    {
        #[cfg(feature = "mcp-oauth")]
        self.config.validate_oauth()?;
        let addr: SocketAddr = format!("{}:{}", self.config.host, self.config.port)
            .parse()
            .map_err(|e| crate::error::Error::Internal(format!("Invalid address: {}", e)))?;

        let router = self.build_router();

        #[cfg(feature = "cluster")]
        if let Some(ref tls_config) = self.state.tls_server_config {
            info!("Starting Córtex API server on https://{}", addr);

            let tls_acceptor = tokio_rustls::TlsAcceptor::from(tls_config.clone());
            let tcp_listener = tokio::net::TcpListener::bind(addr).await?;
            let tls_listener = TlsListener {
                inner: tcp_listener,
                acceptor: tls_acceptor,
            };
            axum::serve(
                tls_listener,
                router.into_make_service_with_connect_info::<ClusterPeer>(),
            )
            .with_graceful_shutdown(shutdown_signal)
            .await?;

            info!("Córtex API server stopped");
            return Ok(());
        }

        info!("Starting Córtex API server on http://{}", addr);

        let listener = tokio::net::TcpListener::bind(addr).await?;
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(shutdown_signal)
        .await?;

        info!("Córtex API server stopped");
        Ok(())
    }
}

/// Resolves the graph database path from the configuration.
///
/// - `":memory:"` → returns `":memory:"` (volatile in-memory storage).
/// - An explicit path → returns it as-is.
/// - `None` → returns the default `~/.aingle/cortex/graph.sled`.
fn resolve_db_path(db_path: &Option<String>) -> String {
    match db_path {
        Some(p) if p == ":memory:" => ":memory:".to_string(),
        Some(p) => p.clone(),
        None => {
            let home = dirs::home_dir().unwrap_or_else(|| PathBuf::from("."));
            let default_dir = home.join(".aingle").join("cortex");
            std::fs::create_dir_all(&default_dir).ok();
            default_dir.join("graph.sled").to_string_lossy().to_string()
        }
    }
}

// ---------------------------------------------------------------------------
// TLS Listener for cluster mode
// ---------------------------------------------------------------------------

/// Set only by the TLS listener after rustls has verified the presented chain.
/// Ordinary REST clients can connect without a cluster certificate.
#[cfg(feature = "cluster")]
#[derive(Clone, Copy)]
pub(crate) struct ClusterPeer {
    pub(crate) verified: bool,
}

#[cfg(feature = "cluster")]
impl axum::extract::connect_info::Connected<axum::serve::IncomingStream<'_, TlsListener>>
    for ClusterPeer
{
    fn connect_info(stream: axum::serve::IncomingStream<'_, TlsListener>) -> Self {
        Self {
            verified: stream
                .io()
                .get_ref()
                .1
                .peer_certificates()
                .is_some_and(|certs| !certs.is_empty()),
        }
    }
}

/// A TLS-wrapping listener that implements `axum::serve::Listener`.
///
/// Accepts TCP connections, performs the TLS handshake, and yields
/// `TlsStream<TcpStream>` to axum for request handling. Failed
/// handshakes are logged and retried automatically.
#[cfg(feature = "cluster")]
pub(crate) struct TlsListener {
    pub(crate) inner: tokio::net::TcpListener,
    pub(crate) acceptor: tokio_rustls::TlsAcceptor,
}

#[cfg(feature = "cluster")]
impl axum::serve::Listener for TlsListener {
    type Io = tokio_rustls::server::TlsStream<tokio::net::TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            match self.inner.accept().await {
                Ok((stream, addr)) => match tokio::time::timeout(
                    std::time::Duration::from_secs(5),
                    self.acceptor.accept(stream),
                )
                .await
                {
                    Ok(Ok(tls_stream)) => return (tls_stream, addr),
                    Err(_) => tracing::debug!("TLS handshake timeout from {addr}"),
                    Ok(Err(e)) => {
                        tracing::debug!("TLS handshake failed from {addr}: {e}");
                    }
                },
                Err(e) => {
                    tracing::debug!("TCP accept failed: {e}");
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
            }
        }
    }

    fn local_addr(&self) -> std::io::Result<Self::Addr> {
        self.inner.local_addr()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_config_default() {
        let config = CortexConfig::default();
        assert_eq!(config.host, "127.0.0.1");
        assert_eq!(config.port, 19090);
        assert!(config.cors_allowed_origins.is_empty());
    }

    #[test]
    fn test_config_public() {
        let config = CortexConfig::public();
        assert_eq!(config.host, "0.0.0.0");
    }

    #[test]
    fn test_config_builder() {
        let config = CortexConfig::default()
            .with_host("localhost")
            .with_port(9090);
        assert_eq!(config.host, "localhost");
        assert_eq!(config.port, 9090);
    }
}
