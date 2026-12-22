// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! TLS utils for kitsune

use crate::config::KitsuneP2pTuningParams;
use crate::{CertDigest, KitsuneError, KitsuneResult};
pub use lair_keystore_api::prelude::BinData as Cert;
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use std::convert::TryFrom;
use std::sync::Arc;
use zeroize::Zeroizing;

/// DER-encoded private key. The last owner clears the key when it is dropped.
pub type CertPrivKey = Arc<Zeroizing<Vec<u8>>>;

/// Kitsune peer identity, shared by QUIC and proxy transports.
#[derive(Clone)]
pub struct TlsConfig {
    /// DER-encoded leaf certificate.
    pub cert: Cert,
    /// DER-encoded key matching the leaf certificate.
    pub cert_priv_key: CertPrivKey,
    /// Blake2b-256 digest of the complete leaf certificate.
    pub cert_digest: CertDigest,
}

/// Compute the peer ID in the same format as Lair and existing proxy URLs.
pub fn cert_digest(der: &[u8]) -> CertDigest {
    let digest = blake2b_simd::Params::new().hash_length(32).hash(der);
    let mut bytes = [0; 32];
    bytes.copy_from_slice(digest.as_bytes());
    bytes.into()
}

impl TlsConfig {
    /// Build a peer identity from a certificate and private key.
    pub fn from_der(cert: Cert, cert_priv_key: CertPrivKey) -> Self {
        let cert_digest = cert_digest(&cert);
        Self {
            cert,
            cert_priv_key,
            cert_digest,
        }
    }

    /// Generate a fresh Lair TLS identity without persisting it.
    pub async fn new_ephemeral() -> KitsuneResult<Self> {
        let tls = lair_keystore_api::internal::tls::tls_cert_self_signed_new()
            .await
            .map_err(KitsuneError::other)?;
        let mut key = tls
            .priv_key
            .lock()
            .map_err(|_| KitsuneError::from("Cannot access generated TLS key"))?;
        let key = Zeroizing::new(key.lock().to_vec());
        Ok(Self {
            cert: tls.cert.into(),
            cert_priv_key: Arc::new(key),
            cert_digest: tls.digest.into(),
        })
    }
}

/// Configure both sides of the TLS channel. Empty ALPN preserves legacy QUIC negotiation.
pub fn gen_tls_configs(
    alpn: &[u8],
    tls: &TlsConfig,
    tuning_params: KitsuneP2pTuningParams,
) -> KitsuneResult<(Arc<rustls::ServerConfig>, Arc<rustls::ClientConfig>)> {
    if cert_digest(&tls.cert) != tls.cert_digest {
        return Err("TLS certificate does not match the advertised peer identity".into());
    }
    let cert = CertificateDer::from(tls.cert.to_vec());
    let key = PrivateKeyDer::try_from(tls.cert_priv_key.as_slice()).map_err(KitsuneError::from)?;

    let provider = CryptoProvider::get_default()
        .cloned()
        .unwrap_or_else(|| Arc::new(rustls::crypto::ring::default_provider()));
    let verifier = Arc::new(PeerVerifier(provider.signature_verification_algorithms));
    let mut server = rustls::ServerConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(KitsuneError::other)?
        .with_client_cert_verifier(verifier.clone())
        .with_single_cert(vec![cert.clone()], key.clone_key())
        .map_err(KitsuneError::other)?;
    server.session_storage = rustls::server::ServerSessionMemoryCache::new(
        tuning_params.tls_in_mem_session_storage as usize,
    );
    server.ticketer = rustls::crypto::ring::Ticketer::new().map_err(KitsuneError::other)?;

    let mut client = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(KitsuneError::other)?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(vec![cert], key.clone_key())
        .map_err(KitsuneError::other)?;
    client.resumption = rustls::client::Resumption::default()
        .tls12_resumption(rustls::client::Tls12Resumption::SessionIdOnly);
    if !alpn.is_empty() {
        server.alpn_protocols.push(alpn.to_vec());
        client.alpn_protocols.push(alpn.to_vec());
    }
    Ok((Arc::new(server), Arc::new(client)))
}

// Kitsune identifies a peer by the leaf digest instead of a CA or DNS name.
// Require a parseable certificate and proof of possession in both directions.
// The proxy checks the negotiated peer ID against the requested URL.
#[derive(Debug)]
struct PeerVerifier(WebPkiSupportedAlgorithms);

impl rustls::server::danger::ClientCertVerifier for PeerVerifier {
    fn root_hint_subjects(&self) -> &[rustls::DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<rustls::server::danger::ClientCertVerified, rustls::Error> {
        rustls::server::ParsedCertificate::try_from(end_entity)?;
        Ok(rustls::server::danger::ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, signature, &self.0)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, signature, &self.0)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.supported_schemes()
    }
}

impl rustls::client::danger::ServerCertVerifier for PeerVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        rustls::server::ParsedCertificate::try_from(end_entity)?;
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, signature, &self.0)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        signature: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, signature, &self.0)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn existing_pkcs8_identity_algorithms_remain_usable() {
        for algorithm in [
            &rcgen::PKCS_ED25519,
            &rcgen::PKCS_ECDSA_P256_SHA256,
            &rcgen::PKCS_ECDSA_P384_SHA384,
        ] {
            let key = rcgen::KeyPair::generate_for(algorithm).unwrap();
            let params = rcgen::CertificateParams::new(vec!["localhost".to_owned()]).unwrap();
            let leaf = params.self_signed(&key).unwrap();
            let config = TlsConfig::from_der(
                leaf.der().to_vec().into_boxed_slice().into(),
                Arc::new(Zeroizing::new(key.serialize_der())),
            );
            gen_tls_configs(b"kitsune-test", &config, Default::default()).unwrap();
        }
    }

    #[tokio::test]
    async fn tls_rejects_an_unrelated_identity_or_key() {
        let tls = TlsConfig::new_ephemeral().await.unwrap();
        let other = TlsConfig::new_ephemeral().await.unwrap();
        let configs =
            |config: &TlsConfig| gen_tls_configs(b"kitsune-test", config, Default::default());
        configs(&tls).unwrap();
        let mut wrong = tls.clone();
        wrong.cert_digest = other.cert_digest;
        assert!(configs(&wrong).is_err());
        let mut wrong = tls;
        wrong.cert_priv_key = other.cert_priv_key;
        assert!(configs(&wrong).is_err());
    }
}
