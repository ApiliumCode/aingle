// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial
//! OAuth resource-server integration tests for /mcp.
#![cfg(feature = "mcp-oauth")]

use aingle_cortex::mcp::http::mcp_http_router;
use aingle_cortex::mcp::oauth::{JwksCache, OAuthConfig};
use aingle_cortex::{AppState, CortexConfig, CortexServer};
use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use jsonwebtoken::{encode, Algorithm, DecodingKey, EncodingKey, Header};
use tower::ServiceExt;

const PRIV: &str = include_str!("fixtures/test_rsa_priv.pem");
const PUB: &str = include_str!("fixtures/test_rsa_pub.pem");
const ISSUER: &str = "https://auth.test/realms/aingle";
const RESOURCE: &str = "https://mcp.test/mcp";

fn sign(iss: &str, aud: &str, exp: i64) -> String {
    #[derive(serde::Serialize)]
    struct C<'a> {
        iss: &'a str,
        aud: &'a str,
        exp: i64,
        sub: &'a str,
    }
    let mut h = Header::new(Algorithm::RS256);
    h.kid = Some("test-kid".into());
    encode(
        &h,
        &C {
            iss,
            aud,
            exp,
            sub: "u",
        },
        &EncodingKey::from_rsa_pem(PRIV.as_bytes()).unwrap(),
    )
    .unwrap()
}

#[tokio::test]
async fn oauth_resource_metadata_and_challenge() {
    // Use the issuer-derived HTTPS keys endpoint. Discovery needs no network access.
    let config = CortexConfig {
        db_path: Some(":memory:".into()),
        mcp_oauth_issuer: Some(ISSUER.into()),
        mcp_oauth_resource: Some(RESOURCE.into()),
        ..Default::default()
    };
    let router = CortexServer::new(config).unwrap().build_router();
    let metadata = Request::get("/.well-known/oauth-protected-resource")
        .body(Body::empty())
        .unwrap();
    let response = router.clone().oneshot(metadata).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = to_bytes(response.into_body(), 4096).await.unwrap();
    let meta: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(meta["resource"], RESOURCE);
    assert_eq!(meta["authorization_servers"][0], ISSUER);

    let request = Request::post("/mcp").body(Body::empty()).unwrap();
    let response = router.oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    let challenge = response.headers()["www-authenticate"].to_str().unwrap();
    assert!(challenge
        .contains("resource_metadata=\"https://mcp.test/.well-known/oauth-protected-resource\""));
}

#[tokio::test]
async fn oauth_bearer_authenticates_mcp_requests() {
    // Use a trusted key in memory. HTTPS refresh and downgrade handling have
    // separate loopback coverage in the OAuth module.
    let cfg = OAuthConfig {
        issuer: ISSUER.into(),
        resource: RESOURCE.into(),
        jwks_url: "https://auth.test/certs".into(),
    };
    let key = DecodingKey::from_rsa_pem(PUB.as_bytes()).unwrap();
    let cache = JwksCache::with_key(&cfg.jwks_url, "test-kid", key);
    let mcp = mcp_http_router(
        AppState::new().unwrap(),
        None,
        false,
        vec![],
        Some((cfg, cache)),
    )
    .unwrap();
    let router = axum::Router::new().nest("/mcp", mcp);
    let initialize = |aud: &str| {
        let jwt = sign(ISSUER, aud, 4_000_000_000);
        let init = serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"t","version":"0"}}});
        Request::post("/mcp")
            .header("Host", "localhost")
            .header("Authorization", format!("Bearer {jwt}"))
            .header("Accept", "application/json, text/event-stream")
            .header("Content-Type", "application/json")
            .body(Body::from(init.to_string()))
            .unwrap()
    };

    let response = router.clone().oneshot(initialize(RESOURCE)).await.unwrap();
    assert!(response.status().is_success());
    let bytes = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    let body: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert!(body["result"]["serverInfo"].is_object());

    let response = router
        .oneshot(initialize("https://evil/mcp"))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}
