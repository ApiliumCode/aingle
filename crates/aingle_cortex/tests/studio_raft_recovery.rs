// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! A stopped quorum can repair a fenced voter without releasing the writer.
#![cfg(feature = "dag")]

use aingle_graph::dag::{DagPayload, DagSigningKey, DagStore, TripleInsertPayload, UserProof};
use reqwest::Client;
use serde_json::{json, Value};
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
    for mut body in [
        json!({"op":"init","record":record,"final_tip":revision["hash"],"final_actions":2}),
        json!({"op":"import","record":revision}),
        json!({"op":"claim","owner":"a".repeat(64)}),
        json!({"op":"reserve","owner":"a".repeat(64),"reservation":"b".repeat(64)}),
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
    assert_eq!(head["reservation"], "b".repeat(64));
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
