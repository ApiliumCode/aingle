// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

use std::process::Command;

#[test]
fn certificate_generation_keeps_private_paths_out_of_console_output() {
    for binary in [
        env!("CARGO_BIN_EXE_kitsune-p2p-proxy"),
        env!("CARGO_BIN_EXE_kitsune-p2p-tx2-proxy"),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let marker = "sensitive-proxy-destination";
        let path = dir.path().join(marker);
        let output = Command::new(binary)
            .arg("--danger-gen-unenc-cert")
            .arg(&path)
            .output()
            .unwrap();
        assert!(output.status.success(), "certificate generation failed");
        assert!(path.metadata().unwrap().len() > 0);
        for stream in [&output.stdout, &output.stderr] {
            assert!(!String::from_utf8_lossy(stream).contains(marker));
        }
    }
}
