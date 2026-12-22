// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

use std::{process::Stdio, time::Duration};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;

#[tokio::test]
async fn srv_cli_dump_test() {
    tokio::time::timeout(Duration::from_secs(30), async {
        const LOOPBACK: &str = "kitsune-quic://127.0.0.1:0";
        let mut srv = Command::new(env!("CARGO_BIN_EXE_kitsune-p2p-proxy"))
            .args(["--bind-to", LOOPBACK])
            .env("RUST_LOG", "error")
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let mut lines = BufReader::new(srv.stdout.take().unwrap()).lines();
        let proxy = lines
            .next_line()
            .await
            .unwrap()
            .expect("proxy exited before binding");
        assert!(proxy.starts_with("kitsune-proxy://"));
        let cli = Command::new(env!("CARGO_BIN_EXE_proxy-cli"))
            .args(["--bind-to", LOOPBACK, &proxy])
            .env("RUST_LOG", "error")
            .kill_on_drop(true)
            .output()
            .await
            .unwrap();
        srv.kill().await.unwrap();
        assert!(
            cli.status.success(),
            "{}",
            String::from_utf8_lossy(&cli.stderr)
        );
        let out = String::from_utf8(cli.stdout).unwrap();
        let (_, dump) = out
            .split_once("#DEBUG:START#")
            .expect("missing proxy response");
        let (dump, _) = dump
            .split_once("#DEBUG:END#")
            .expect("truncated proxy response");
        let dump: kitsune_p2p_types::dependencies::serde_json::Value =
            kitsune_p2p_types::dependencies::serde_json::from_str(dump).unwrap();
        assert!(dump.is_object());
    })
    .await
    .expect("proxy CLI did not receive a response");
}
