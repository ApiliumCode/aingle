// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! The binary must enforce enrollment before it opens a listener or creates a key.
#![cfg(feature = "dag")]

use reqwest::{Client, StatusCode};
use serde_json::Value;
use std::{net::TcpListener, path::Path, process::Stdio, time::Duration};
use tokio::{process::Command, time::timeout};

const TOKEN: &str = "test-studio-standby-private-token-1234";

fn launch(db: &Path, peer: Option<&Path>, port: u16) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_aingle-cortex"));
    cmd.args(["--host", "127.0.0.1", "--port"])
        .arg(port.to_string())
        .arg("--db")
        .arg(db)
        .env("AINGLE_STUDIO_TOKEN", TOKEN)
        .env_remove("AINGLE_WITNESS_DIR")
        .env_remove("AINGLE_STUDIO_RESTORE_KEY")
        .env_remove("AINGLE_STUDIO_STANDBY")
        .stdout(Stdio::null())
        .kill_on_drop(true);
    if let Some(path) = peer {
        cmd.env("AINGLE_STUDIO_STANDBY", path);
    }
    cmd
}

async fn start_then_kill(db: &Path, peer: &Path) -> Value {
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut child = launch(db, Some(peer), port).spawn().unwrap();
    let url = format!("http://127.0.0.1:{port}/api/v1/studio/ha");
    let client = Client::builder().no_proxy().build().unwrap();
    let result = timeout(Duration::from_secs(15), async {
        loop {
            assert!(
                child.try_wait().unwrap().is_none(),
                "writer exited during startup"
            );
            if let Ok(response) = client.get(&url).send().await {
                assert_eq!(response.status(), StatusCode::FORBIDDEN);
                break client
                    .get(&url)
                    .header("x-aingle-studio-token", TOKEN)
                    .send()
                    .await
                    .unwrap()
                    .error_for_status()
                    .unwrap()
                    .json::<Value>()
                    .await
                    .unwrap();
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    child.kill().await.unwrap();
    assert_eq!(result["ready"], true);
    assert_eq!(result["enabled"], true);
    assert_eq!(result["tip"], result["standbyTip"]);
    result
}

async fn refused(db: &Path, peer: Option<&Path>, reason: &str) {
    let output = timeout(Duration::from_secs(10), launch(db, peer, 0).output())
        .await
        .unwrap()
        .unwrap();
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(reason), "{stderr}");
}

#[tokio::test]
async fn mandatory_standby_survives_kill_and_cannot_be_promoted_or_swapped() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("live/graph");
    let peer = dir.path().join("peer");
    let first = start_then_kill(&db, &peer).await;
    assert_eq!(first, start_then_kill(&db, &peer).await);
    refused(&db, None, "requires its original writer and standby").await;
    refused(
        &peer.join("graph"),
        None,
        "requires its original writer and standby",
    )
    .await;
    assert!(!peer.join("node.key").exists());
    refused(
        &db,
        Some(&dir.path().join("other")),
        "standby verification or recovery failed",
    )
    .await;
    assert_eq!(first, start_then_kill(&db, &peer).await);
    let key = dir.path().join("live/node.key");
    std::fs::rename(&key, dir.path().join("held.key")).unwrap();
    refused(&db, Some(&peer), "needs its original signing key").await;
    assert!(!key.exists());
}
