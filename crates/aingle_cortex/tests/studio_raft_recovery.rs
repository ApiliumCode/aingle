// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: MPL-2.0

//! Recover a returning or permanently fenced voter without releasing the writer.
#![cfg(feature = "dag")]

use aingle_graph::dag::{DagPayload, DagSigningKey, DagStore, TripleInsertPayload, UserProof};
use base64::{engine::general_purpose::STANDARD, Engine};
use reqwest::Client;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{fs, net::TcpListener, path::Path, process::Stdio, time::Duration};
use tokio::{
    process::Command,
    time::{sleep, timeout},
};

const BIN: &str = env!("CARGO_BIN_EXE_aingle-cortex");

fn private(path: &Path, data: &str) {
    fs::write(path, data).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }
}

async fn maintenance(op: &str, paths: [&Path; 3], success: bool) {
    let output = timeout(
        Duration::from_secs(20),
        Command::new(BIN)
            .arg(op)
            .args(paths)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(
        output.status.success(),
        success,
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn compact_replace_and_elect_with_pending_reservation() {
    recovery(None).await;
}

#[tokio::test]
async fn live_quorum_transfers_signed_history_then_replicates_and_fails_over() {
    recovery(Some(json!(true))).await;
}

#[tokio::test]
async fn live_quorum_auto_installs_once_then_preserves_the_current_wal() {
    recovery(Some(json!("auto"))).await;
}

async fn rejected_start(path: &Path, flag: &str, message: &str) {
    let output = timeout(
        Duration::from_secs(20),
        Command::new(BIN)
            .arg(flag)
            .arg(path)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .expect("startup should have failed closed")
    .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success() && stderr.contains(message),
        "{stderr}"
    );
}

async fn recovery(online: Option<Value>) {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    let token = "1".repeat(64);
    private(&dir.join("token"), &token);
    private(&dir.join("secret"), &"2".repeat(64));
    let sockets: Vec<_> = (0..6)
        .map(|_| TcpListener::bind("127.0.0.1:0").unwrap())
        .collect();
    let ports: Vec<_> = sockets.iter().map(|s| s.local_addr().unwrap()).collect();
    let node = DagSigningKey::from_seed(&[1; 32]);
    let signer = node.public_key_hex();
    let configs = [0,1,2].map(|i| {
        let path = dir.join(format!("v{i}.json"));
        private(&path, &json!({
            "project":"test", "signer":signer, "binding":"3".repeat(64), "node_id":i+1, "members":&ports[..3],
            "api_port":ports[i+3].port(), "token_file":dir.join("token"), "secret_file":dir.join("secret"),
            "wal_dir":dir.join(format!("data{i}"))
        }).to_string());
        path
    });
    drop(sockets);
    let launch = |i: usize, init: bool| {
        Command::new(BIN)
            .arg(if init {
                "--studio-raft-init"
            } else {
                "--studio-raft"
            })
            .arg(&configs[i])
            .stdout(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap()
    };
    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(4))
        .build()
        .unwrap();
    let leader = async |voters: Vec<usize>| {
        timeout(Duration::from_secs(30), async {
            loop {
                for &i in &voters {
                    let url = format!("http://{}/api/v1/studio/raft", ports[3 + i]);
                    if let Ok(resp) = client
                        .get(format!("{url}/head"))
                        .header("x-aingle-studio-token", &token)
                        .send()
                        .await
                    {
                        if resp.status().is_success() {
                            return (i, url, resp.json::<Value>().await.unwrap());
                        }
                    }
                }
                sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap()
    };
    let mut processes = [0, 1, 2].map(|i| launch(i, true));
    let (a, url, mut head) = leader(vec![0, 1, 2]).await;
    let b = (a + 1) % 3;
    let c = (a + 2) % 3;
    let checkpoint_status = async |i: usize| {
        client
            .post(format!(
                "http://{}/api/v1/studio/raft/checkpoint",
                ports[3 + i]
            ))
            .header("x-aingle-studio-token", &token)
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?
            .json::<Value>()
            .await
            .ok()
    };
    if online.is_some() {
        // Establish a real, committed local membership before going offline.
        timeout(Duration::from_secs(20), async {
            while checkpoint_status(c).await.is_none() {
                sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap();
        processes[c].kill().await.unwrap();
        assert_eq!(
            client
                .post(format!("http://{}/internal/raft/studio-image", ports[a]))
                .header("x-aingle-studio-token", &token)
                .body("{}")
                .send()
                .await
                .unwrap()
                .status(),
            reqwest::StatusCode::FORBIDDEN
        );
    }
    let dag = DagStore::new();
    let id = dag.init_or_migrate(0).unwrap();
    let record = json!({"format":"aingle-studio-action-v1","signer":signer,"hash":id.to_hex(),"action":dag.get(&id).unwrap().unwrap()});
    let user = DagSigningKey::from_seed(&[2; 32]);
    let mut proof = UserProof {
        account: "alice".into(),
        key: user.public_key_hex(),
        signature: vec![],
    };
    let ops = vec![DagPayload::TripleInsert {
        triples: vec![TripleInsertPayload {
            subject: "subject".into(),
            predicate: "predicate".into(),
            object: json!("value"),
            provenance: None,
        }],
    }];
    proof.signature = user.sign_hash(&proof.challenge(&node.verifying_key(), id, &ops).unwrap());
    let mut action = dag.get(&id).unwrap().unwrap();
    action.parents = vec![id];
    action.seq = 1;
    action.author = proof.author();
    action.payload = proof.attach(ops).unwrap();
    node.sign(&mut action);
    let revision = json!({"format":"aingle-studio-action-v1","signer":signer,"hash":action.compute_hash().to_hex(),"action":action});
    let proof = [77u8; 32];
    let reservation = format!("{:x}", Sha256::digest(proof));
    for mut body in [
        json!({"op":"init","record":record,"final_tip":revision["hash"],"final_actions":2}),
        json!({"op":"import","record":revision}),
        json!({"op":"claim","owner":"a".repeat(64)}),
        json!({"op":"reserve","owner":"a".repeat(64),"reservation":reservation}),
    ] {
        for k in ["project", "signer", "binding", "epoch", "tip", "actions"] {
            body[k] = head[k].clone();
        }
        head = client
            .post(format!("{url}/command"))
            .header("x-aingle-studio-token", &token)
            .json(&body)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
    }
    assert_eq!(head["reservation"], reservation);
    if let Some(mode) = online {
        let index = checkpoint_status(a).await.unwrap()["index"].clone();
        let original = fs::read_to_string(&configs[c]).unwrap();
        let mut settings: Value = serde_json::from_str(&original).unwrap();
        settings["online_catch_up"] = mode.clone();
        if mode == "auto" {
            let missing = dir.join("lost-voter");
            let mut lost = settings.clone();
            lost["wal_dir"] = json!(missing);
            private(&configs[c], &lost.to_string());
            rejected_start(
                &configs[c],
                "--studio-raft-init",
                "requires an existing Studio voter",
            )
            .await;
            rejected_start(&configs[c], "--studio-raft", "original data directory").await;
            assert!(!missing.exists());
            let mut other = settings.clone();
            other["binding"] = json!("4".repeat(64));
            private(&configs[c], &other.to_string());
            rejected_start(&configs[c], "--studio-raft", "mismatched voter state").await;
        }
        private(&configs[c], &settings.to_string());
        processes[c] = launch(c, false);
        assert_eq!(leader(vec![a]).await.2, head);
        let restored = timeout(Duration::from_secs(20), async {
            loop {
                assert!(processes[c].try_wait().unwrap().is_none());
                if let Some(result) = checkpoint_status(c).await {
                    break result;
                }
                sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(restored["restored_index"], index);
        let audit_url = format!("http://{}/api/v1/studio/raft/verify", ports[3 + c]);
        let header = "x-aingle-studio-token";
        for req in [
            client.post(&audit_url),
            client.post(&audit_url).header(header, "2".repeat(64)),
            client
                .post(&audit_url)
                .header(header, &token)
                .header(header, &token),
        ] {
            assert_eq!(
                req.send().await.unwrap().status(),
                reqwest::StatusCode::FORBIDDEN
            );
        }
        assert_eq!(
            client
                .post(&audit_url)
                .header(header, &token)
                .body("{}")
                .send()
                .await
                .unwrap()
                .status(),
            reqwest::StatusCode::PAYLOAD_TOO_LARGE
        );
        let verified = client
            .post(&audit_url)
            .header(header, &token)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(verified["tip"], head["tip"]);
        assert_eq!(verified["index"], index);
        assert_eq!(verified["signer"], signer);
        assert_eq!(verified["actions"], 2);
        assert_eq!(verified["live"], 1);
        if mode == "auto" {
            processes[c].kill().await.unwrap();
            let log = dir.join(format!("data{c}")).join("log");
            let manifest = log.join("raft_studio.json");
            let before = fs::read(&manifest).unwrap();
            assert!(log.join("raft-generation-1").is_dir());
            let mut strict = settings.clone();
            strict["online_catch_up"] = json!(true);
            private(&configs[c], &strict.to_string());
            rejected_start(
                &configs[c],
                "--studio-raft",
                "expected a newer Studio image",
            )
            .await;
            private(&configs[c], &settings.to_string());
            processes[c] = launch(c, false);
            timeout(Duration::from_secs(20), async {
                loop {
                    assert!(processes[c].try_wait().unwrap().is_none());
                    if let Some(result) = checkpoint_status(c).await {
                        assert_eq!(result, restored);
                        break;
                    }
                    sleep(Duration::from_millis(100)).await;
                }
            })
            .await
            .unwrap();
            assert_eq!(fs::read(manifest).unwrap(), before);
            assert!(!log.join("raft-generation-2").exists());
        }
        private(&configs[c], &original);
        // A rejected claim still appends a committed no-op. Check replication
        // from the original leader across the freshly installed boundary.
        let mut claim = json!({"op":"claim","owner":"c".repeat(64)});
        for key in ["project", "signer", "binding", "epoch", "tip", "actions"] {
            claim[key] = head[key].clone();
        }
        assert_eq!(
            client
                .post(format!("{url}/command"))
                .header("x-aingle-studio-token", &token)
                .json(&claim)
                .send()
                .await
                .unwrap()
                .status(),
            reqwest::StatusCode::CONFLICT
        );
        timeout(Duration::from_secs(15), async {
            while checkpoint_status(c).await.unwrap()["index"] == index {
                sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap();
        // The returning voter must protect the fence after losing the old
        // leader and take part in replicating the proof-authorized release.
        processes[a].kill().await.unwrap();
        let (_, new_url, recovered) = leader(vec![b, c]).await;
        assert_eq!(recovered, head);
        assert_eq!(
            client
                .get(format!("{new_url}/record/2"))
                .header("x-aingle-studio-token", &token)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json::<Value>()
                .await
                .unwrap(),
            revision
        );
        let mut release = json!({"op":"recover","record":null});
        for key in [
            "project",
            "signer",
            "binding",
            "epoch",
            "tip",
            "actions",
            "owner",
            "reservation",
        ] {
            release[key] = head[key].clone();
        }
        let request = || {
            client
                .post(format!("{new_url}/command"))
                .header("x-aingle-studio-token", &token)
                .json(&release)
        };
        assert_eq!(
            request().send().await.unwrap().status(),
            reqwest::StatusCode::FORBIDDEN
        );
        let released = request()
            .header("x-aingle-reservation-proof", STANDARD.encode(proof))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert!(released["reservation"].is_null());
        timeout(Duration::from_secs(15), async {
            loop {
                let i = checkpoint_status(b).await.unwrap()["index"]
                    .as_u64()
                    .unwrap();
                let j = checkpoint_status(c).await.unwrap()["index"]
                    .as_u64()
                    .unwrap();
                if i == j && i >= index.as_u64().unwrap() + 2 {
                    break;
                }
                sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap();
        // The old leader missed the release. Its default configuration
        // must still catch up automatically over the retained Raft WAL.
        let floor = checkpoint_status(c).await.unwrap()["index"]
            .as_u64()
            .unwrap();
        processes[a] = launch(a, false);
        timeout(Duration::from_secs(20), async {
            loop {
                if let Some(status) = checkpoint_status(a).await {
                    if status["index"].as_u64().unwrap() >= floor {
                        assert!(status["restored_index"].as_u64().unwrap() < floor);
                        break;
                    }
                }
                sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .unwrap();
        processes[c].kill().await.unwrap();
        processes[c] = launch(c, false);
        processes[b].kill().await.unwrap();
        assert_eq!(leader(vec![a, c]).await.2, released);
        for i in [a, c] {
            processes[i].kill().await.unwrap();
        }
        if mode == "auto" {
            // Even a previously current voter must not start alone without
            // fresh evidence from the live pair.
            private(&configs[c], &settings.to_string());
            rejected_start(&configs[c], "--studio-raft", "both live voters").await;
        }
        return;
    }
    let paths = [&*configs[c], &*configs[a], &*configs[b]];
    let compact = "--studio-raft-compact";
    let replace = "--studio-raft-replace-fenced";
    maintenance(compact, paths, false).await;
    // A leader response proves a majority. Compaction also needs the third
    // voter to have applied that exact prefix and flushed its checkpoint.
    let checkpoint = async |i: usize| {
        client
            .post(format!(
                "http://{}/api/v1/studio/raft/checkpoint",
                ports[3 + i]
            ))
            .header("x-aingle-studio-token", &token)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()["index"]
            .as_u64()
            .unwrap()
    };
    let committed = checkpoint(a).await;
    timeout(Duration::from_secs(15), async {
        while checkpoint(b).await != committed || checkpoint(c).await != committed {
            sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .unwrap();
    for child in &mut processes {
        child.kill().await.unwrap();
    }
    maintenance(compact, paths, true).await;
    maintenance(compact, [paths[1], paths[2], paths[0]], true).await;
    maintenance(compact, [paths[2], paths[0], paths[1]], true).await;
    maintenance(replace, paths, false).await;
    let lost = dir.join(format!("data{c}"));
    fs::rename(&lost, dir.join("fenced")).unwrap();
    maintenance(replace, [paths[0], paths[1], paths[1]], false).await;
    assert!(!lost.exists());
    maintenance(replace, paths, true).await;
    let mut members = [b, c].map(|i| launch(i, false));
    let (_, url, recovered) = leader(vec![b, c]).await;
    assert_eq!(head, recovered);
    assert_eq!(
        client
            .get(format!("{url}/record/1"))
            .header("x-aingle-studio-token", &token)
            .send()
            .await
            .unwrap()
            .json::<Value>()
            .await
            .unwrap(),
        record
    );
    assert_eq!(
        client
            .get(format!("{url}/record/2"))
            .header("x-aingle-studio-token", &token)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap(),
        revision
    );
    for child in &mut members {
        child.kill().await.unwrap();
    }
}
