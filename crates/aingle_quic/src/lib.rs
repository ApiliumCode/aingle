// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Shared mutual TLS for private AIngle networks.

use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use rustls::pki_types::{pem::PemObject, CertificateDer, PrivateKeyDer};
use std::{sync::Arc, time::Duration};

/// One node identity and the trust anchors used in both directions.
pub struct Credentials {
    roots: rustls::RootCertStore,
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
}

impl Credentials {
    /// Read PEM file paths from AINGLE_QUIC_CA, AINGLE_QUIC_CERT and AINGLE_QUIC_KEY.
    pub fn from_env() -> Result<Self, String> {
        fn read(name: &str) -> Result<Vec<u8>, String> {
            let path =
                std::env::var_os(name).ok_or_else(|| format!("{name} is required for QUIC"))?;
            std::fs::read(path).map_err(|e| format!("cannot read {name}: {e}"))
        }
        Self::from_pem(
            &read("AINGLE_QUIC_CA")?,
            &read("AINGLE_QUIC_CERT")?,
            &read("AINGLE_QUIC_KEY")?,
        )
    }

    /// Load a CA bundle, leaf-first certificate chain and unencrypted private key.
    pub fn from_pem(ca: &[u8], cert: &[u8], key: &[u8]) -> Result<Self, String> {
        let mut roots = rustls::RootCertStore::empty();
        for root in CertificateDer::pem_slice_iter(ca) {
            roots
                .add(root.map_err(|e| format!("invalid TLS CA: {e}"))?)
                .map_err(|e| format!("invalid TLS CA: {e}"))?;
        }
        if roots.is_empty() {
            return Err("empty TLS CA bundle".into());
        }
        let chain = CertificateDer::pem_slice_iter(cert)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("invalid TLS certificate: {e}"))?;
        if chain.is_empty() {
            return Err("empty TLS certificate chain".into());
        }
        let key = PrivateKeyDer::from_pem_slice(key).map_err(|_| "invalid TLS private key")?;
        Ok(Self { roots, chain, key })
    }

    /// A dedicated witness listener requires a trusted client certificate on every request.
    pub fn witness_http_config(self) -> Result<rustls::ServerConfig, String> {
        self.tls_configs(b"http/1.1", false).map(|pair| pair.0)
    }

    /// A reciprocal witness uses its own certificate for both sides of mutual TLS.
    pub fn witness_http_configs(
        self,
    ) -> Result<(rustls::ServerConfig, rustls::ClientConfig), String> {
        self.tls_configs(b"http/1.1", false)
    }

    /// Configure the shared Córtex listener. REST callers may omit a certificate.
    /// The HTTP layer must require a verified client for every Raft operation.
    pub fn raft_http_configs(self) -> Result<(rustls::ServerConfig, rustls::ClientConfig), String> {
        self.tls_configs(b"http/1.1", true)
    }

    fn tls_configs(
        self,
        alpn: &[u8],
        shared_http: bool,
    ) -> Result<(rustls::ServerConfig, rustls::ClientConfig), String> {
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(
            Arc::new(self.roots.clone()),
            provider.clone(),
        );
        let verifier = if shared_http {
            verifier.allow_unauthenticated()
        } else {
            verifier
        }
        .build()
        .map_err(|e| e.to_string())?;
        let versions = &[&rustls::version::TLS13];
        let mut inbound = rustls::ServerConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(versions)
            .map_err(|e| e.to_string())?
            .with_client_cert_verifier(verifier)
            .with_single_cert(self.chain.clone(), self.key.clone_key())
            .map_err(|e| e.to_string())?;
        let mut outbound = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(versions)
            .map_err(|e| e.to_string())?
            .with_root_certificates(self.roots)
            .with_client_auth_cert(self.chain, self.key)
            .map_err(|e| e.to_string())?;
        inbound.alpn_protocols = vec![alpn.to_vec()];
        outbound.alpn_protocols = inbound.alpn_protocols.clone();
        Ok((inbound, outbound))
    }

    /// Enforce TLS 1.3, client certificates and a single application protocol.
    /// Connect with the destination IP as the server name to check its IP SAN.
    pub fn configs(
        self,
        alpn: &[u8],
        keep_alive: Duration,
        idle: Duration,
        streams: u32,
    ) -> Result<(quinn::ServerConfig, quinn::ClientConfig), String> {
        let (inbound, outbound) = self.tls_configs(alpn, false)?;
        let mut server = quinn::ServerConfig::with_crypto(Arc::new(
            QuicServerConfig::try_from(inbound).map_err(|e| e.to_string())?,
        ));
        let mut client = quinn::ClientConfig::new(Arc::new(
            QuicClientConfig::try_from(outbound).map_err(|e| e.to_string())?,
        ));
        let mut transport = quinn::TransportConfig::default();
        transport.keep_alive_interval(Some(keep_alive));
        transport.max_idle_timeout(Some(
            idle.try_into().map_err(|_| "invalid QUIC idle timeout")?,
        ));
        transport.max_concurrent_uni_streams(streams.into());
        transport.max_concurrent_bidi_streams(streams.into());
        let transport = Arc::new(transport);
        server.transport_config(transport.clone());
        client.transport_config(transport);
        Ok((server, client))
    }
}
