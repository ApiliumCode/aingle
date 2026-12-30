// SPDX-License-Identifier: MPL-2.0

use aingle_quic::Credentials;
use quinn::Endpoint;
use rcgen::{BasicConstraints, Certificate, CertificateParams, IsCa, KeyPair};
use std::time::Duration;

fn authority() -> (Certificate, KeyPair) {
    let key = KeyPair::generate().unwrap();
    let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    (params.self_signed(&key).unwrap(), key)
}

fn node(issuer: &(Certificate, KeyPair), roots: &Certificate, ip: &str) -> Credentials {
    let key = KeyPair::generate().unwrap();
    let cert = CertificateParams::new(vec![ip.into()])
        .unwrap()
        .signed_by(&key, &issuer.0, &issuer.1)
        .unwrap();
    Credentials::from_pem(
        roots.pem().as_bytes(),
        cert.pem().as_bytes(),
        key.serialize_pem().as_bytes(),
    )
    .unwrap()
}

fn endpoint(credentials: Credentials, protocol: &[u8]) -> Endpoint {
    let (server, client) = credentials
        .configs(protocol, Duration::from_secs(1), Duration::from_secs(3), 10)
        .unwrap();
    let mut ep = Endpoint::server(server, "127.0.0.1:0".parse().unwrap()).unwrap();
    ep.set_default_client_config(client);
    ep
}

async fn accepted(server: &Endpoint, client: &Endpoint) -> bool {
    tokio::time::timeout(Duration::from_secs(5), async {
        let remote = server.local_addr().unwrap();
        let connect = client.connect(remote, &remote.ip().to_string()).unwrap();
        let (incoming, outgoing) =
            tokio::join!(async { server.accept().await.unwrap().await }, connect);
        incoming.is_ok() && outgoing.is_ok()
    })
    .await
    .expect("handshake must finish")
}

#[tokio::test]
async fn verifies_both_peers_destination_and_protocol() {
    let trusted = authority();
    let other = authority();
    let make = || node(&trusted, &trusted.0, "127.0.0.1");
    let server = endpoint(make(), b"cortex-p2p");
    let client = endpoint(make(), b"cortex-p2p");
    assert!(accepted(&server, &client).await);
    let outsider = || node(&other, &trusted.0, "127.0.0.1");
    assert!(!accepted(&server, &endpoint(outsider(), b"cortex-p2p")).await);
    assert!(!accepted(&endpoint(outsider(), b"cortex-p2p"), &client).await);
    let wrong = node(&trusted, &trusted.0, "127.0.0.2");
    assert!(!accepted(&endpoint(wrong, b"cortex-p2p"), &client).await);
    assert!(!accepted(&server, &endpoint(make(), b"aingle")).await);
}

#[test]
fn rejects_empty_trust_and_mismatched_private_key() {
    let ca = authority();
    let leaf = rcgen::generate_simple_self_signed(vec!["127.0.0.1".into()]).unwrap();
    let cert = leaf.cert.pem();
    let key = leaf.key_pair.serialize_pem();
    assert!(Credentials::from_pem(b"", cert.as_bytes(), key.as_bytes()).is_err());
    let wrong = Credentials::from_pem(
        ca.0.pem().as_bytes(),
        cert.as_bytes(),
        ca.1.serialize_pem().as_bytes(),
    );
    assert!(wrong
        .and_then(|creds| creds.configs(
            b"aingle",
            Duration::from_secs(1),
            Duration::from_secs(2),
            8
        ))
        .is_err());
}

#[tokio::test]
async fn refuses_anonymous_clients_even_with_matching_protocol() {
    let ca = authority();
    let server = endpoint(node(&ca, &ca.0, "127.0.0.1"), b"aingle");
    let mut roots = rustls::RootCertStore::empty();
    roots.add(ca.0.der().clone()).unwrap();
    #[allow(deprecated)]
    let provider = rustls::crypto::ring::default_provider();
    let mut tls = rustls::ClientConfig::builder_with_provider(provider.into())
        .with_protocol_versions(&[&rustls::version::TLS13])
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    tls.alpn_protocols = vec![b"aingle".to_vec()];
    let client = quinn::crypto::rustls::QuicClientConfig::try_from(tls).unwrap();
    let mut anonymous = Endpoint::client("127.0.0.1:0".parse().unwrap()).unwrap();
    anonymous.set_default_client_config(quinn::ClientConfig::new(std::sync::Arc::new(client)));
    assert!(!accepted(&server, &anonymous).await);
}
