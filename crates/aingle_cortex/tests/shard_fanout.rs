// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! One coordinator and one, two or three independent native index processes.
#![cfg(all(feature = "dag", feature = "sparql"))]

#[path = "../examples/shard_build/partition.rs"]
mod partition;
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    net::TcpListener,
    path::Path,
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::{
    process::{Child, Command},
    time::{sleep, timeout},
};

const BIN: &str = env!("CARGO_BIN_EXE_aingle-cortex");
const TOKEN: &str = "local-coordinator-0123456789abcdef0123456789";
const INDEX: &str = "local-worker-0123456789abcdef0123456789";

fn process() -> Command {
    let mut cmd = Command::new(BIN);
    cmd.kill_on_drop(true)
        .stdout(Stdio::null())
        .env("RAYON_NUM_THREADS", "2")
        .env("TOKIO_WORKER_THREADS", "2")
        .env("RUST_LOG", "error");
    cmd
}

fn fixture(path: &Path, n: usize, bits: usize) -> Value {
    let mut out = std::io::BufWriter::new(fs::File::create(path).unwrap());
    let mut count = [0u64; 2];
    let mut subjects = [0u64; 2];
    let (mut joined, mut solutions) = (0, 0);
    for s in 0..n {
        let edges = [1 + s % 3, s % 4];
        for (p, &num) in edges.iter().enumerate() {
            for o in 0..num {
                writeln!(out, "<urn:s{s}> <urn:p{p}> <urn:o{o}> .").unwrap();
            }
            count[p] += num as u64;
            subjects[p] += u64::from(num > 0);
        }
        // Vary the distribution of other properties independently of the join.
        for bit in 0..bits {
            if s.wrapping_mul(2654435761) & (1 << bit) != 0 {
                writeln!(out, "<urn:s{s}> <urn:tag{bit}> \"yes\" .").unwrap();
            }
        }
        joined += u64::from(edges[1] > 0);
        solutions += (edges[0] * edges[1]) as u64;
    }
    out.flush().unwrap();
    json!({"triples":count,"subjects":subjects,"matching_subjects":joined,"solutions":solutions})
}

async fn ready(child: &mut Child, port: u16) {
    timeout(Duration::from_secs(60), async {
        loop {
            assert!(
                child.try_wait().unwrap().is_none(),
                "child exited at startup"
            );
            if tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .is_ok()
            {
                break;
            }
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap()
}

async fn exercise(n: usize, iterations: usize, bits: usize) {
    let root = tempfile::tempdir().unwrap();
    let input = root.path().join("input.nt");
    let expected = fixture(&input, n, bits);
    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(20))
        .build()
        .unwrap();
    for width in 1..=3 {
        let dir = root.path().join(format!("width-{width}"));
        let indexes = partition::build(&input, &dir, width).unwrap();
        let sockets: Vec<_> = (0..=width)
            .map(|_| TcpListener::bind("127.0.0.1:0").unwrap())
            .collect();
        let ports: Vec<_> = sockets
            .iter()
            .map(|s| s.local_addr().unwrap().port())
            .collect();
        drop(sockets);
        let mut members = Vec::new();
        let mut workers = Vec::new();
        let mut total = 0;
        for (slot, digest) in indexes.iter().enumerate() {
            let origin = format!("http://127.0.0.1:{}", ports[slot]);
            let mut worker = process()
                .args([
                    "--host",
                    "127.0.0.1",
                    "--port",
                    &ports[slot].to_string(),
                    "--rate-limit-rpm",
                    "6000",
                    "--db",
                ])
                .arg(dir.join(format!("node-{slot}/graph.sled")))
                .arg("--native-index")
                .arg(dir.join(format!("index-{slot}")))
                .arg(digest)
                .env("AINGLE_INDEX_TOKEN", INDEX)
                .env("AINGLE_INDEX_PARTITION", format!("{slot}/{width}"))
                .spawn()
                .unwrap();
            ready(&mut worker, ports[slot]).await;
            let proof: Value = client
                .get(format!("{origin}/api/v1/indexes/{digest}/provenance"))
                .header("x-aingle-index-token", INDEX)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap();
            total += proof["triples"].as_u64().unwrap();
            members.push(json!({"slot":slot,"origin":origin,"digest":digest,"public_key":proof["public_key"],"action_hash":proof["action_hash"]}));
            workers.push(worker);
        }
        let config = dir.join("group.json");
        let manifest = json!({"width":width,"listen":format!("127.0.0.1:{}",ports[width]),"total_triples":total,"members":members});
        if width == 2 {
            for case in 0..3 {
                let mut invalid = manifest.clone();
                match case {
                    0 => {
                        invalid["members"].as_array_mut().unwrap().pop();
                    }
                    1 => invalid["members"][1]["digest"] = manifest["members"][0]["digest"].clone(),
                    _ => invalid["members"][0]["origin"] = json!("http://192.0.2.1:8000"),
                }
                fs::write(&config, invalid.to_string()).unwrap();
                assert!(!process()
                    .arg("--shard-revision")
                    .arg(&config)
                    .stderr(Stdio::null())
                    .status()
                    .await
                    .unwrap()
                    .success());
            }
            // A worker cannot sign data for a different slot even when
            // the index digest and local credentials are genuine.
            let wrong = timeout(
                Duration::from_secs(15),
                process()
                    .args([
                        "--host",
                        "127.0.0.1",
                        "--port",
                        &ports[width].to_string(),
                        "--db",
                    ])
                    .arg(dir.join("wrong/graph.sled"))
                    .arg("--native-index")
                    .arg(dir.join("index-0"))
                    .arg(&indexes[0])
                    .env("AINGLE_INDEX_TOKEN", INDEX)
                    .env("AINGLE_INDEX_PARTITION", "1/2")
                    .stderr(Stdio::piped())
                    .output(),
            )
            .await
            .unwrap()
            .unwrap();
            assert!(!wrong.status.success());
            assert!(String::from_utf8_lossy(&wrong.stderr).contains("owned by another shard"));
        }
        fs::write(&config, manifest.to_string()).unwrap();
        let revision = process()
            .arg("--shard-revision")
            .arg(&config)
            .stdout(Stdio::piped())
            .output()
            .await
            .unwrap();
        assert!(revision.status.success());
        let revision = String::from_utf8(revision.stdout)
            .unwrap()
            .trim()
            .to_owned();
        assert_eq!(revision.len(), 64);
        let mut cmd = process();
        for slot in 0..width {
            cmd.env(format!("AINGLE_SHARD_TOKEN_{slot}"), INDEX);
        }
        let mut coordinator = cmd
            .arg("--shard-coordinator")
            .arg(&config)
            .arg(&revision)
            .env("AINGLE_SHARD_TOKEN", TOKEN)
            .spawn()
            .unwrap();
        ready(&mut coordinator, ports[width]).await;
        let endpoint = format!(
            "http://127.0.0.1:{}/api/v1/shards/{revision}/aggregate",
            ports[width]
        );
        let query = json!({"predicates":["urn:p0","urn:p1"]});
        let request = || {
            client
                .post(&endpoint)
                .header("x-aingle-shard-token", TOKEN)
                .json(&query)
        };
        assert_eq!(
            client
                .post(&endpoint)
                .json(&query)
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::UNAUTHORIZED
        );
        let report: Value = request()
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(report["summary"], expected);
        assert_eq!(report["parts"].as_array().unwrap().len(), width);
        assert_eq!(
            request()
                .header("x-aingle-revision", "stale")
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::CONFLICT
        );
        assert_eq!(
            client
                .post(&endpoint)
                .header("x-aingle-shard-token", TOKEN)
                .json(&json!({"predicates":["urn:p0","urn:p0"]}))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::BAD_REQUEST
        );
        let absent: Value = client
            .post(&endpoint)
            .header("x-aingle-shard-token", TOKEN)
            .json(&json!({"predicates":["urn:p0","urn:missing"]}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(absent["summary"]["solutions"], 0);
        assert_eq!(absent["summary"]["triples"][0], expected["triples"][0]);
        let saved = dir.join("report.json");
        let verify = async |report: &Value| {
            fs::write(&saved, report.to_string()).unwrap();
            process()
                .arg("--verify-shard-report")
                .arg(&config)
                .arg(&revision)
                .arg(&saved)
                .stderr(Stdio::null())
                .status()
                .await
                .unwrap()
                .success()
        };
        assert!(verify(&report).await);
        let mut missing = report.clone();
        missing["parts"].as_array_mut().unwrap().pop();
        assert!(!verify(&missing).await);
        for pointer in [
            "/summary/solutions",
            "/parts/0/summary/solutions",
            "/parts/0/proof/action_hash",
            "/nonce",
            "/predicates/0",
        ] {
            let mut bad = report.clone();
            *bad.pointer_mut(pointer).unwrap() = match pointer {
                "/nonce" | "/parts/0/proof/action_hash" => json!("a".repeat(64)),
                "/predicates/0" => json!("urn:other"),
                _ => json!(0),
            };
            assert!(!verify(&bad).await, "accepted {pointer}");
        }
        let mut latency = Vec::new();
        let start = Instant::now();
        for _ in 0..iterations {
            let t = Instant::now();
            let reply: Value = request()
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap();
            latency.push(t.elapsed().as_secs_f64() * 1000.);
            assert_eq!(reply["summary"], expected);
        }
        let rate = iterations as f64 / start.elapsed().as_secs_f64();
        latency.sort_by(f64::total_cmp);
        let timed = async || {
            let reply: Value = request()
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(reply["summary"], expected);
        };
        let start = Instant::now();
        for _ in 0..iterations / 2 {
            tokio::join!(timed(), timed());
        }
        let paired = iterations as f64 / start.elapsed().as_secs_f64();
        eprintln!("workers={width} subjects={n} triples={total} requests_per_pass={iterations} median_ms={:.3} p95_ms={:.3} sequential_qps={:.2} paired_qps={:.2} solutions={}", latency[iterations/2],latency[(iterations*95).div_ceil(100)-1],rate,paired,expected["solutions"]);
        workers[0].kill().await.unwrap();
        let failed = request().send().await.unwrap();
        assert_eq!(failed.status(), StatusCode::BAD_GATEWAY);
        assert!(failed.bytes().await.unwrap().is_empty());
        coordinator.kill().await.unwrap();
        for child in &mut workers[1..] {
            child.kill().await.unwrap();
        }
    }
}

#[tokio::test]
async fn global_counts_require_every_pinned_partition() {
    exercise(80, 2, 12).await;
}

#[tokio::test]
#[ignore = "local multi-process timing run"]
async fn measure_one_two_three_workers() {
    // Both families use the same join, with repeated or unique profiles.
    for bits in [12, 17] {
        exercise(100_000, 40, bits).await;
    }
}
