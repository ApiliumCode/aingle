// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! OAuth 2.0 Resource Server support for the MCP HTTP endpoint:
//! RFC 9728 protected-resource metadata + Bearer JWT validation against a JWKS.

use std::collections::HashMap;
use std::sync::Arc;
use tokio::sync::RwLock;

use jsonwebtoken::{decode, decode_header, Algorithm, DecodingKey, Validation};
use serde::Deserialize;

#[derive(Clone, Debug)]
pub struct OAuthConfig {
    pub issuer: String,
    pub resource: String, // expected `aud`
    pub jwks_url: String,
}

#[derive(Debug, Deserialize)]
pub struct Claims {
    pub sub: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
}

/// RS256-only; `iss`/`aud`/`exp` enforced.
pub fn validate_jwt(
    token: &str,
    key: &DecodingKey,
    cfg: &OAuthConfig,
) -> Result<Claims, jsonwebtoken::errors::Error> {
    let mut v = Validation::new(Algorithm::RS256);
    v.set_required_spec_claims(&["exp", "iss", "aud"]);
    v.set_issuer(&[cfg.issuer.as_str()]);
    v.set_audience(&[cfg.resource.as_str()]);
    v.validate_exp = true;
    Ok(decode::<Claims>(token, key, &v)?.claims)
}

#[derive(Clone)]
pub struct JwksCache {
    endpoint: Option<(reqwest::Url, reqwest::Client)>,
    keys: Arc<RwLock<HashMap<String, DecodingKey>>>,
    last_refresh: Arc<RwLock<Option<std::time::Instant>>>,
}

#[derive(Deserialize)]
struct Jwk {
    kid: String,
    n: String,
    e: String,
    #[serde(default)]
    kty: String,
}
#[derive(Deserialize)]
struct JwkSet {
    keys: Vec<Jwk>,
}

pub(crate) fn parse_jwks_url(url: &str) -> crate::Result<reqwest::Url> {
    reqwest::Url::parse(url)
        .ok()
        .filter(|url| url.scheme() == "https" && url.has_host())
        .ok_or_else(|| crate::Error::InvalidInput("OAuth JWKS URL must use HTTPS".into()))
}

impl JwksCache {
    /// Invalid or non-HTTPS URLs disable network refreshes.
    pub fn new(jwks_url: impl Into<String>) -> Self {
        Self::from_keys(jwks_url.into(), HashMap::new(), reqwest::Client::builder())
    }

    /// Pre-seed a key so lookups for its ID need no network access.
    pub fn with_key(jwks_url: impl Into<String>, kid: impl Into<String>, key: DecodingKey) -> Self {
        Self::from_keys(
            jwks_url.into(),
            HashMap::from([(kid.into(), key)]),
            reqwest::Client::builder(),
        )
    }

    fn from_keys(
        jwks_url: String,
        keys: HashMap<String, DecodingKey>,
        builder: reqwest::ClientBuilder,
    ) -> Self {
        let endpoint = parse_jwks_url(&jwks_url).ok().and_then(|url| {
            // Enforce HTTPS on redirects, too. Never fall back to a default client.
            let client = builder.https_only(true).referer(false).build().ok()?;
            Some((url, client))
        });
        Self {
            endpoint,
            keys: Arc::new(RwLock::new(keys)),
            last_refresh: Arc::new(RwLock::new(None)),
        }
    }

    /// Decoding key for `kid`, refreshing from JWKS on a miss (handles key rotation).
    ///
    /// Refreshes are debounced to at most one per 30s so that an attacker spamming
    /// forged, unknown `kid` headers cannot trigger unbounded outbound JWKS fetches.
    pub async fn key_for(&self, kid: &str) -> Option<DecodingKey> {
        if let Some(k) = self.keys.read().await.get(kid).cloned() {
            return Some(k);
        }
        // Debounce: at most one JWKS refresh per 30s, regardless of unknown-kid spam.
        {
            let last = *self.last_refresh.read().await;
            if let Some(t) = last {
                if t.elapsed() < std::time::Duration::from_secs(30) {
                    return None;
                }
            }
        }
        *self.last_refresh.write().await = Some(std::time::Instant::now());
        let _ = self.refresh().await;
        self.keys.read().await.get(kid).cloned()
    }
    async fn refresh(&self) -> Result<(), &'static str> {
        let (url, client) = self
            .endpoint
            .as_ref()
            .ok_or("HTTPS JWKS endpoint unavailable")?;
        let response = client
            .get(url.clone())
            .send()
            .await
            .map_err(|_| "JWKS request failed")?;
        if !response.status().is_success() {
            return Err("JWKS endpoint returned a non-success status");
        }
        let set: JwkSet = response.json().await.map_err(|_| "Invalid JWKS response")?;
        let mut g = self.keys.write().await;
        for jwk in set.keys {
            if jwk.kty == "RSA" || jwk.kty.is_empty() {
                if let Ok(k) = DecodingKey::from_rsa_components(&jwk.n, &jwk.e) {
                    g.insert(jwk.kid, k);
                }
            }
        }
        Ok(())
    }
}

pub fn token_kid(token: &str) -> Option<String> {
    decode_header(token).ok().and_then(|h| h.kid)
}

pub fn protected_resource_metadata(cfg: &OAuthConfig) -> serde_json::Value {
    serde_json::json!({ "resource": cfg.resource, "authorization_servers": [cfg.issuer] })
}

#[cfg(test)]
mod tests {
    use super::*;
    use jsonwebtoken::{encode, EncodingKey, Header};

    const PRIV: &str = include_str!("../../tests/fixtures/test_rsa_priv.pem");
    const PUB: &str = include_str!("../../tests/fixtures/test_rsa_pub.pem");
    fn cfg() -> OAuthConfig {
        OAuthConfig {
            issuer: "https://auth.test/realms/aingle".into(),
            resource: "https://mcp.test/mcp".into(),
            jwks_url: "https://auth.test/jwks".into(),
        }
    }
    fn dkey() -> DecodingKey {
        DecodingKey::from_rsa_pem(PUB.as_bytes()).unwrap()
    }

    #[tokio::test]
    async fn startup_rejects_insecure_or_invalid_jwks_without_echoing_secrets() {
        for (issuer, explicit) in [
            (
                "https://auth.test",
                Some("http://127.0.0.1/jwks?token=secret"),
            ),
            ("https://auth.test", Some("HTTP://localhost.example/jwks")),
            ("https://auth.test", Some("file:///jwks")),
            ("https://auth.test", Some("not a URL")),
            ("http://auth.test/realm", None),
        ] {
            let config = crate::CortexConfig {
                db_path: Some(":memory:".into()),
                mcp_oauth_issuer: Some(issuer.into()),
                mcp_oauth_resource: Some(cfg().resource),
                mcp_oauth_jwks_url: explicit.map(str::to_owned),
                ..Default::default()
            };
            let err = crate::CortexServer::new(config)
                .err()
                .expect("an insecure JWKS endpoint must prevent startup");
            assert!(err.to_string().contains("HTTPS"));
            assert!(!err.to_string().contains("secret"));
        }
    }

    #[tokio::test]
    async fn cache_misses_never_connect_to_a_plaintext_endpoint() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/jwks", listener.local_addr().unwrap());
        let seeded = JwksCache::with_key(&url, "known", dkey());
        assert!(seeded.key_for("known").await.is_some());
        for cache in [JwksCache::new(&url), seeded] {
            tokio::select! {
                _ = listener.accept() => panic!("sent a plaintext JWKS request"),
                key = cache.key_for("unknown") => assert!(key.is_none()),
            }
        }
    }

    #[cfg(feature = "cluster")]
    #[tokio::test]
    async fn refresh_verifies_keys_over_tls_and_rejects_http_redirects() {
        use base64::Engine;
        use rsa::{pkcs8::DecodePublicKey, traits::PublicKeyParts};
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        use tokio::net::TcpListener;

        let http = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let https = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let cert = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
        let pem = cert.cert.pem();
        let (tls, _) = aingle_quic::Credentials::from_pem(
            pem.as_bytes(),
            pem.as_bytes(),
            cert.key_pair.serialize_pem().as_bytes(),
        )
        .unwrap()
        .raft_http_configs()
        .unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(tls));
        let builder = reqwest::Client::builder()
            .use_rustls_tls()
            .no_proxy()
            .add_root_certificate(reqwest::Certificate::from_der(cert.cert.der()).unwrap())
            .timeout(std::time::Duration::from_secs(5));
        let cache = JwksCache::from_keys(
            format!("https://{}/jwks", https.local_addr().unwrap()),
            HashMap::new(),
            builder,
        );

        let pk = rsa::PublicKey::from_public_key_pem(PUB).unwrap();
        let b64 = base64::engine::general_purpose::URL_SAFE_NO_PAD;
        let jwks = serde_json::json!({"keys": [{
            "kid": "test-kid", "kty": "RSA", "n": b64.encode(pk.n_bytes()), "e": b64.encode(pk.e_bytes())
        }]}).to_string();
        let target = http.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for response in [
                format!(
                    "200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{jwks}",
                    jwks.len()
                ),
                format!("302 Found\r\nLocation: http://{target}/jwks\r\nContent-Length: 0\r\n\r\n"),
            ] {
                let (stream, _) = https.accept().await.unwrap();
                let stream = acceptor.accept(stream).await.unwrap();
                let mut stream = BufReader::new(stream);
                let mut headers = String::new();
                while !headers.ends_with("\r\n\r\n") {
                    assert_ne!(stream.read_line(&mut headers).await.unwrap(), 0);
                }
                let reply = format!("HTTP/1.1 {response}");
                stream.write_all(reply.as_bytes()).await.unwrap();
                stream.shutdown().await.unwrap();
            }
        });

        let key = cache.key_for("test-kid").await.expect("HTTPS signing key");
        let c = cfg();
        let token = sign(&c.issuer, &c.resource, 4_000_000_000);
        assert!(validate_jwt(&token, &key, &c).is_ok());
        tokio::select! {
            _ = http.accept() => panic!("followed a JWKS redirect to HTTP"),
            result = cache.refresh() => assert!(result.is_err()),
        }
        tokio::time::timeout(std::time::Duration::from_secs(5), server)
            .await
            .expect("both HTTPS requests must reach the server")
            .unwrap();
    }

    fn ekey() -> EncodingKey {
        EncodingKey::from_rsa_pem(PRIV.as_bytes()).unwrap()
    }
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
            &ekey(),
        )
        .unwrap()
    }
    #[test]
    fn valid_accepted() {
        let c = cfg();
        assert!(validate_jwt(&sign(&c.issuer, &c.resource, 4_000_000_000), &dkey(), &c).is_ok());
    }
    #[test]
    fn wrong_aud_rejected() {
        let c = cfg();
        assert!(validate_jwt(
            &sign(&c.issuer, "https://evil/mcp", 4_000_000_000),
            &dkey(),
            &c
        )
        .is_err());
    }
    #[test]
    fn wrong_iss_rejected() {
        let c = cfg();
        assert!(validate_jwt(
            &sign("https://evil/realm", &c.resource, 4_000_000_000),
            &dkey(),
            &c
        )
        .is_err());
    }
    #[test]
    fn expired_rejected() {
        let c = cfg();
        assert!(validate_jwt(&sign(&c.issuer, &c.resource, 1_000_000_000), &dkey(), &c).is_err());
    }
    #[test]
    fn missing_aud_rejected() {
        let c = cfg();
        #[derive(serde::Serialize)]
        struct C<'a> {
            iss: &'a str,
            exp: i64,
            sub: &'a str,
        }
        let mut h = Header::new(Algorithm::RS256);
        h.kid = Some("test-kid".into());
        let tok = encode(
            &h,
            &C {
                iss: &c.issuer,
                exp: 4_000_000_000,
                sub: "u",
            },
            &EncodingKey::from_rsa_pem(PRIV.as_bytes()).unwrap(),
        )
        .unwrap();
        assert!(
            validate_jwt(&tok, &dkey(), &c).is_err(),
            "token without aud must be rejected"
        );
    }
    #[test]
    fn missing_iss_rejected() {
        let c = cfg();
        #[derive(serde::Serialize)]
        struct C<'a> {
            aud: &'a str,
            exp: i64,
            sub: &'a str,
        }
        let mut h = Header::new(Algorithm::RS256);
        h.kid = Some("test-kid".into());
        let tok = encode(
            &h,
            &C {
                aud: &c.resource,
                exp: 4_000_000_000,
                sub: "u",
            },
            &EncodingKey::from_rsa_pem(PRIV.as_bytes()).unwrap(),
        )
        .unwrap();
        assert!(
            validate_jwt(&tok, &dkey(), &c).is_err(),
            "token without iss must be rejected"
        );
    }
    #[test]
    fn metadata_shape() {
        let m = protected_resource_metadata(&cfg());
        assert_eq!(m["resource"], "https://mcp.test/mcp");
        assert_eq!(
            m["authorization_servers"][0],
            "https://auth.test/realms/aingle"
        );
    }
}
