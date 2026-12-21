// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Exercise the shared HTTPS listener and real Raft clients over loopback.
#![cfg(feature = "cluster")]

use aingle_cortex::cluster_init::{init_cluster, ClusterConfig};
use aingle_cortex::{CortexConfig, CortexServer};
use rcgen::{BasicConstraints, Certificate, CertificateParams, IsCa, KeyPair};
use reqwest::{Client, StatusCode};
use std::{fs, path::Path, time::Duration};

const SECRET: &str = "raft-test-secret-loopback";

fn config(args: &[&str]) -> ClusterConfig {
    let args: Vec<_> = ["cortex", "--cluster", "--cluster-node-id", "1"]
        .into_iter()
        .chain(args.iter().copied())
        .map(str::to_owned)
        .collect();
    ClusterConfig::from_args(&args)
}

#[test]
fn incomplete_tls_cannot_fall_back_to_a_generated_certificate_or_http() {
    assert!(config(&["--cluster-tls"]).validate().is_err());
    assert!(config(&[
        "--cluster-tls",
        "--cluster-tls-cert",
        "cert",
        "--cluster-tls-key",
        "key"
    ])
    .validate()
    .is_err());
    assert!(config(&["--cluster-tls-ca", "roots.pem"])
        .validate()
        .is_err());
    assert!(config(&[
        "--cluster-tls",
        "--cluster-tls-ca",
        "roots.pem",
        "--cluster-tls-key",
        "key"
    ])
    .validate()
    .is_err());
    assert!(config(&["--cluster-peers", "192.0.2.1:8081"])
        .validate()
        .is_err());
    assert!(config(&["--cluster-peers", "127.0.0.1:8081"])
        .validate()
        .is_ok());
}

struct Authority(Certificate, KeyPair);

impl Authority {
    fn new() -> Self {
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        Self(params.self_signed(&key).unwrap(), key)
    }

    fn issue(&self, ip: &str) -> (String, String) {
        let key = KeyPair::generate().unwrap();
        let cert = CertificateParams::new(vec![ip.into()])
            .unwrap()
            .signed_by(&key, &self.0, &self.1)
            .unwrap();
        (cert.pem(), key.serialize_pem())
    }

    fn node(&self, dir: &Path, id: u64, ip: &str) -> ClusterConfig {
        let dir = dir.join(id.to_string());
        fs::create_dir_all(&dir).unwrap();
        let (cert, key) = self.issue(ip);
        let write = |name: &str, data: String| {
            let path = dir.join(name);
            fs::write(&path, data).unwrap();
            path.to_str().unwrap().to_owned()
        };
        let mut node = config(&[
            "--cluster-tls",
            "--cluster-tls-ca",
            &write("ca.pem", self.0.pem()),
            "--cluster-tls-cert",
            &write("cert.pem", cert),
            "--cluster-tls-key",
            &write("key.pem", key),
            "--cluster-secret",
            SECRET,
        ]);
        node.node_id = id;
        node.wal_dir = Some(dir.join("wal").to_str().unwrap().to_owned());
        node
    }

    fn client(&self, issuer: Option<&Authority>) -> Client {
        let mut client = Client::builder()
            .use_rustls_tls()
            .no_proxy()
            .timeout(Duration::from_secs(3))
            .redirect(reqwest::redirect::Policy::none())
            .tls_built_in_root_certs(false)
            .add_root_certificate(reqwest::Certificate::from_pem(self.0.pem().as_bytes()).unwrap());
        if let Some(issuer) = issuer {
            let (cert, key) = issuer.issue("127.0.0.1");
            client = client
                .identity(reqwest::Identity::from_pem(format!("{cert}{key}").as_bytes()).unwrap());
        }
        client.build().unwrap()
    }
}

async fn start(node: &ClusterConfig) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mut config = CortexConfig::default()
        .with_host("127.0.0.1")
        .with_port(addr.port());
    config.db_path = Some(":memory:".into());
    let mut server = CortexServer::new(config).unwrap();
    init_cluster(&mut server, node, &addr.to_string(), "127.0.0.1:19091")
        .await
        .unwrap();
    drop(listener);
    let handle = tokio::spawn(async move {
        server
            .run_with_shutdown(std::future::pending())
            .await
            .unwrap();
    });
    (format!("https://{addr}"), handle)
}

async fn wait_for(client: &Client, url: &str, check: impl Fn(&serde_json::Value) -> bool) {
    tokio::time::timeout(Duration::from_secs(25), async {
        loop {
            if let Ok(resp) = client.get(url).send().await {
                if resp.status().is_success() && check(&resp.json().await.unwrap()) {
                    break;
                }
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("condition not reached at {url}"));
}

#[tokio::test]
async fn cluster_routes_require_client_identity_while_rest_stays_accessible() {
    let dir = tempfile::tempdir().unwrap();
    let ca = Authority::new();
    let node = ca.node(dir.path(), 1, "127.0.0.1");
    let (url, handle) = start(&node).await;
    let rest = ca.client(None);
    wait_for(&rest, &format!("{url}/api/v1/cluster/status"), |_| true).await;
    for path in [
        "internal/raft/vote",
        "internal/raft/append-entries",
        "internal/raft/snapshot",
        "internal/raft/snapshot-chunk",
        "api/v1/cluster/join",
        "api/v1/cluster/leave",
    ] {
        let response = rest
            .post(format!("{url}/{path}"))
            .header("x-cluster-secret", SECRET)
            .json(&serde_json::json!({}))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{path}");
    }
    let rpc = format!("{url}/internal/raft/vote");
    let peer = ca.client(Some(&ca));
    assert_eq!(
        peer.post(&rpc).send().await.unwrap().status(),
        StatusCode::UNAUTHORIZED
    );
    let outsider = ca.client(Some(&Authority::new()));
    assert!(outsider
        .post(&rpc)
        .header("x-cluster-secret", SECRET)
        .send()
        .await
        .is_err());
    handle.abort();
}

#[tokio::test]
async fn authenticated_join_and_replication_preserve_https_on_leader_redirects() {
    let dir = tempfile::tempdir().unwrap();
    let ca = Authority::new();
    let leader = ca.node(dir.path(), 1, "127.0.0.1");
    let (first, h1) = start(&leader).await;
    let rest = ca.client(None);
    wait_for(&rest, &format!("{first}/api/v1/cluster/status"), |v| {
        v["leader_id"] == 1
    })
    .await;
    let mut follower = ca.node(dir.path(), 2, "127.0.0.1");
    follower
        .peers
        .push(first.trim_start_matches("https://").to_owned());
    let (second, h2) = start(&follower).await;
    // A heartbeat can identify the leader before the follower has received
    // the membership entry containing its REST address. Both are required
    // to redirect a join or leave request without guessing the destination.
    let leader_addr = first.strip_prefix("https://").unwrap();
    wait_for(&rest, &format!("{second}/api/v1/cluster/status"), |v| {
        v["leader_id"] == 1 && v["leader_addr"] == leader_addr
    })
    .await;
    let peer = ca.client(Some(&ca));
    for action in ["join", "leave"] {
        let resp = peer.post(format!("{second}/api/v1/cluster/{action}"))
            .header("x-cluster-secret",SECRET)
            .json(&serde_json::json!({"node_id":3,"rest_addr":"127.0.0.1:8083","p2p_addr":"127.0.0.1:19093"}))
            .send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::TEMPORARY_REDIRECT);
        assert_eq!(
            resp.headers()["location"],
            format!("{first}/api/v1/cluster/{action}")
        );
    }
    let write = rest.post(format!("{first}/api/v1/triples"))
        .json(&serde_json::json!({"subject":"tls_cluster","predicate":"replicates","object":"securely"}))
        .send().await.unwrap();
    assert!(write.status().is_success(), "{}", write.status());
    wait_for(
        &rest,
        &format!("{second}/api/v1/triples?subject=tls_cluster"),
        |v| v["triples"].as_array().is_some_and(|t| !t.is_empty()),
    )
    .await;
    h2.abort();
    h1.abort();
}

#[tokio::test]
async fn invalid_tls_material_fails_before_opening_the_wal() {
    let dir = tempfile::tempdir().unwrap();
    let ca = Authority::new();
    let node = ca.node(dir.path(), 1, "127.0.0.1");
    let config = CortexConfig {
        db_path: Some(":memory:".into()),
        ..CortexConfig::default()
    };
    let mut server = CortexServer::new(config).unwrap();
    for (file, contents) in [
        (node.tls_key.as_ref().unwrap(), ca.1.serialize_pem()),
        (node.tls_ca.as_ref().unwrap(), String::new()),
        (node.tls_cert.as_ref().unwrap(), String::new()),
    ] {
        let original = fs::read(file).unwrap();
        fs::write(file, contents).unwrap();
        let result = init_cluster(&mut server, &node, "127.0.0.1:8081", "127.0.0.1:19091").await;
        assert!(result.is_err());
        assert!(!Path::new(node.wal_dir.as_ref().unwrap()).exists());
        fs::write(file, original).unwrap();
    }
}

#[tokio::test]
async fn rpc_checks_server_issuer_and_ip_before_sending_the_secret() {
    use aingle_cortex::cluster_init::HttpRaftRpcSender;
    use aingle_raft::network::{RaftMessage, RaftRpcSender};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let dir = tempfile::tempdir().unwrap();
    let ca = Authority::new();
    let caller = ca.node(dir.path(), 1, "127.0.0.1");
    let (sender, _) = HttpRaftRpcSender::from_config(&caller).unwrap();
    for (mut remote, trusted) in [
        (ca.node(dir.path(), 2, "127.0.0.1"), true),
        (ca.node(dir.path(), 3, "127.0.0.2"), false),
        (Authority::new().node(dir.path(), 4, "127.0.0.1"), false),
    ] {
        // The listener always trusts the caller. Only its own identity varies.
        remote.tls_ca.clone_from(&caller.tls_ca);
        let (_, inbound) = HttpRaftRpcSender::from_config(&remote).unwrap();
        let acceptor = tokio_rustls::TlsAcceptor::from(std::sync::Arc::new(inbound.unwrap()));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let received = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = received.clone();
        let task = tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                if let Ok(mut tls) = acceptor.accept(stream).await {
                    let mut buf = [0; 4096];
                    if tls.read(&mut buf).await.unwrap_or_default() > 0 {
                        flag.store(true, std::sync::atomic::Ordering::SeqCst);
                        tls.write_all(
                            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                        )
                        .await
                        .unwrap();
                        tls.shutdown().await.ok();
                    }
                }
            }
        });
        let result = sender
            .send_rpc(addr, RaftMessage::Vote { payload: vec![1] })
            .await;
        task.abort();
        assert_eq!(received.load(std::sync::atomic::Ordering::SeqCst), trusted);
        assert_eq!(result.is_ok(), trusted);
    }
}

#[tokio::test]
async fn authenticated_rpc_rejects_malformed_input_before_changing_cluster_state() {
    let dir = tempfile::tempdir().unwrap();
    let ca = Authority::new();
    let node = ca.node(dir.path(), 1, "127.0.0.1");
    let (url, handle) = start(&node).await;
    let peer = ca.client(Some(&ca));
    let status = format!("{url}/api/v1/cluster/status");
    wait_for(&peer, &status, |s| s["leader_id"] == 1).await;

    let read = || async {
        peer.get(&status)
            .send()
            .await
            .unwrap()
            .json::<serde_json::Value>()
            .await
            .unwrap()
    };
    let before = read().await;
    for path in ["vote", "append-entries", "snapshot", "snapshot-chunk"] {
        let response = peer
            .post(format!("{url}/internal/raft/{path}"))
            .header("x-cluster-secret", SECRET)
            .header("content-type", "application/octet-stream")
            .body(b"{".to_vec())
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{path}");
        assert!(!response.text().await.unwrap().contains("Deserialize"));
    }
    let after = read().await;
    assert_eq!(before["leader_id"], after["leader_id"]);
    assert_eq!(before["term"], after["term"]);
    assert_eq!(before["last_applied"], after["last_applied"]);
    handle.abort();
}

#[tokio::test]
async fn snapshot_chunks_require_contiguous_offsets_and_stable_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let ca = Authority::new();
    let node = ca.node(dir.path(), 1, "127.0.0.1");
    let (url, handle) = start(&node).await;
    let peer = ca.client(Some(&ca));
    wait_for(&peer, &format!("{url}/api/v1/cluster/status"), |s| {
        s["leader_id"] == 1
    })
    .await;
    let endpoint = format!("{url}/internal/raft/snapshot-chunk");
    let post = |offset: u64, total: u64, last: bool, data: &[u8]| {
        let message = aingle_raft::network::RaftMessage::SnapshotChunk {
            snapshot_id: "snap-test-1".into(),
            offset,
            total_size: total,
            is_final: last,
            data: data.to_vec(),
        };
        peer.post(&endpoint)
            .header("x-cluster-secret", SECRET)
            .header("content-type", "application/octet-stream")
            .body(serde_json::to_vec(&message).unwrap())
            .send()
    };
    let first = post(0, 6, false, b"ab").await.unwrap();
    assert_eq!(first.status(), StatusCode::OK);
    let retry = post(0, 6, false, b"ab").await.unwrap();
    assert_eq!(retry.status(), StatusCode::OK);
    assert_eq!(
        retry.json::<serde_json::Value>().await.unwrap()["SnapshotChunkAck"]["next_offset"],
        2
    );
    for (offset, total, last, data) in [
        (3, 6, false, &b"d"[..]),
        (0, 6, false, b"xy"),
        (2, 9, false, b"c"),
        (2, 6, true, b"c"),
        (2, 6, false, b"cdef"),
        (2, 6, false, b""),
        (2, 6, true, b"cdefg"),
    ] {
        let response = post(offset, total, last, data).await.unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
    let valid = post(2, 6, false, b"cd").await.unwrap();
    assert_eq!(valid.status(), StatusCode::OK);
    let invalid_envelope = post(4, 6, true, b"ef").await.unwrap();
    assert_eq!(invalid_envelope.status(), StatusCode::BAD_REQUEST);
    handle.abort();
}
