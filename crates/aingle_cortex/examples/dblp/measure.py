# Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
# SPDX-License-Identifier: Apache-2.0 OR Commercial

"""Time all 105 SPARQLoscope queries over the standalone Córtex REST API."""

import argparse
import csv
import hashlib
import math
import json
import re
import os
from pathlib import Path
import secrets
import socket
import statistics
import subprocess
import time


def quote(value):
    """Quote one curl config value without permitting new directives."""
    if any(ord(c) < 32 or ord(c) == 127 for c in value):
        raise ValueError("Invalid curl argument")
    return '"' + value.replace("\\", "\\\\").replace('"', '\\"') + '"'


def batch(url, token, files, output, mode, flags):
    # A new curl process per pass. The receipt primes a single connection.
    config = []
    standalone = mode == "grouped"
    requests = files if standalone else [None, *files]
    for i, path in enumerate(requests):
        if i:
            config.append("next")
        config.extend(["silent", "show-error", 'noproxy = "*"', "http1.1",
                       "max-time = 180", f'header = "x-aingle-index-token: {token}"'])
        if mode == "close":
            config.append('header = "Connection: close"')
        fields = "%{http_code} %{num_connects} %{time_connect} %{time_starttransfer} %{time_total} %{size_download}"
        if path is None:
            response = output / "proof.json"
            endpoint = "provenance"
        else:
            response = output / ("request.tsv" if standalone else f"{i-1}.tsv")
            endpoint = "sparql"
            fields += " %header{x-aingle-dag-action} %header{x-aingle-index-digest}"
            config.extend(['header = "Content-Type: application/sparql-query"',
                           'header = "Accept: text/tab-separated-values"',
                           "data-binary = " + quote("@" + path.as_posix())])
        config.extend(["output = " + quote(response.as_posix()),
                       f'write-out = "{fields}\\n"', f'url = "{url}/{endpoint}"'])
    # Disable ~/.curlrc. Secrets only travel through stdin and the child environment.
    result = subprocess.run(
        ["curl.exe" if os.name == "nt" else "curl", "-q", "--config", "-"],
        input=("\n".join(config) + "\n").encode(), capture_output=True, creationflags=flags,
    )
    lines = result.stdout.decode().splitlines()
    if result.returncode or len(lines) != len(requests):
        raise RuntimeError(f"Incomplete HTTP pass, curl status {result.returncode}")
    if standalone:
        return lines
    if lines[0].split()[:2] != ["200", "1"]:
        raise RuntimeError("Failed to fetch the signed index registration")
    return lines[1:]


def verify_pass(binary, output, digest, key, flags):
    verified = subprocess.run(
        [str(binary.resolve()), "--verify-index-proof", str(output / "proof.json"), digest, key],
        capture_output=True, creationflags=flags,
    )
    if verified.returncode:
        raise RuntimeError("Offline verification of the signed registration failed")
    receipt = json.loads(verified.stdout)
    if not receipt["valid"] or receipt["digest"] != digest:
        raise RuntimeError("Unexpected verification result")
    return receipt["action_hash"]


def run_passes(args, url, token, files, flags):
    output = args.output
    trusted = args.trusted_key
    if trusted is None:
        # Only for a locally launched benchmark. Never trust a key from the HTTP response.
        log = (output / "log.txt").read_text(encoding="utf-8", errors="replace")
        match = re.search(r"DAG signing key loaded.*?public_key=([0-9a-f]{64})", log)
        if not match:
            raise RuntimeError("Missing local DAG public key. Supply --trusted-key")
        trusted = match.group(1)
        print("Using the local benchmark node's public key", flush=True)
    reference = json.loads(args.reference.read_text()) if args.reference else None
    if reference is not None and set(reference) != {p.stem for p in files}:
        raise ValueError("Reference must contain exactly the 105 query names")
    hashes = {}
    timings = [[] for _ in files]
    pinned = None
    with (output / "results.tsv").open("w", newline="", encoding="utf-8") as tab, \
            (output / "transport.tsv").open("w", newline="", encoding="utf-8") as transport:
        writer = csv.writer(tab, delimiter="\t")
        network = csv.writer(transport, delimiter="\t")
        network.writerow(["query", "pass", "connections", "connect_ms", "ttfb_ms", "action_hash"])
        def requests():
            if args.connection == "grouped":
                # One fresh curl process per request. Warm each query immediately
                # before its measurements. Pin the proof on both sides of the run.
                batch(url, token, [], output, "close", flags)
                action = verify_pass(args.binary, output, args.digest, trusted, flags)
                for i, path in enumerate(files):
                    for run in range(args.repetitions + 1):
                        line, = batch(url, token, [path], output, "grouped", flags)
                        yield i, path, run, line, action, output / "request.tsv"
                    if (i + 1) % 15 == 0:
                        print(f"Verified {i + 1} queries (grouped)", flush=True)
                batch(url, token, [], output, "close", flags)
                if verify_pass(args.binary, output, args.digest, trusted, flags) != action:
                    raise RuntimeError("Registration changed during grouped run")
            else:
                for run in range(args.repetitions + 1):
                    lines = batch(url, token, files, output, args.connection, flags)
                    action = verify_pass(args.binary, output, args.digest, trusted, flags)
                    for i, (path, line) in enumerate(zip(files, lines, strict=True)):
                        yield i, path, run, line, action, output / f"{i}.tsv"
                    print(f"Pass {run} verified {len(files)} responses ({args.connection})", flush=True)

        for i, path, run, line, action, response in requests():
            if pinned is not None and pinned != action:
                raise RuntimeError("Registration changed between passes")
            pinned = action
            fields = line.split()
            if len(fields) != 8 or fields[0] != "200" or fields[6:] != [action, args.digest]:
                raise RuntimeError(f"Unverified response for {path.name}, HTTP {fields[:1]}")
            code, connects, connect, first, seconds, size = fields[:6]
            if int(connects) != int(args.connection != "persistent"):
                raise RuntimeError(f"Unexpected connection count for {path.name}")
            ms = float(seconds) * 1000
            if int(size) < 2 or response.stat().st_size != int(size):
                raise RuntimeError(f"Truncated response for {path.name}")
            with response.open("rb") as stream:
                checksum = hashlib.file_digest(stream, "sha256").hexdigest()
            if hashes.setdefault(path.stem, checksum) != checksum or (
                    reference is not None and reference[path.stem] != checksum):
                raise RuntimeError(f"Response checksum changed for {path.name}")
            writer.writerow([i, path.stem, run, code, round(ms, 3), size])
            network.writerow([path.stem, run, connects, round(float(connect) * 1000, 3),
                              round(float(first) * 1000, 3), action])
            if run:
                timings[i].append(ms)
            tab.flush()
            transport.flush()
    (output / "checksums.json").write_text(json.dumps(hashes, indent=2) + "\n")
    medians = [statistics.median(times) for times in timings]
    mean = statistics.geometric_mean(medians)
    (output / "summary.json").write_text(json.dumps({
        "queries": len(medians), "passes": args.repetitions + 1, "connection": args.connection,
        "digest": args.digest, "action": pinned, "geometric_mean_ms": mean,
        "reference_checked": reference is not None,
    }, indent=2) + "\n")
    print(f"Geometric mean {mean:.3f} ms", flush=True)
    if args.max_geomean_ms is not None and mean > args.max_geomean_ms:
        raise RuntimeError(f"Exceeded latency budget of {args.max_geomean_ms} ms")


def measure(args):
    binary, snapshot, digest, output = args.binary, args.snapshot, args.digest, args.output
    if not re.fullmatch("[0-9a-f]{64}", digest):
        raise ValueError("Expected lowercase BLAKE3 digest")
    files = sorted(Path("queries").glob("*.sparql"))
    if len(files) != 105:
        raise ValueError("Expected 105 SPARQLoscope queries in ./queries")
    output.mkdir()
    node = args.node or output / "node"
    node.mkdir(exist_ok=True)
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        port = sock.getsockname()[1]
    url = f"http://127.0.0.1:{port}/api/v1/indexes/{digest}"
    token = secrets.token_hex(32)
    flags = getattr(subprocess, "CREATE_NO_WINDOW", 0)
    with (output / "log.txt").open("w") as log:
        start = time.perf_counter()
        server = subprocess.Popen(
            [str(binary.resolve()), "--host", "127.0.0.1", "--port", str(port),
             "--db", str(node.resolve() / "graph.sled"), "--flush-interval", "0",
             "--rate-limit-rpm", "1200", "--native-index", str(snapshot.resolve()), digest],
            stdout=log, stderr=log, creationflags=flags,
            env={**os.environ, "RAYON_NUM_THREADS": "6", "AINGLE_INDEX_TOKEN": token,
                 "NO_COLOR": "1", "RUST_LOG": "aingle_cortex=info"},
        )
        try:
            while True:
                if server.poll() is not None or time.perf_counter() - start > 300:
                    raise RuntimeError(f"Node failed to start, see {output / 'log.txt'}")
                try:
                    with socket.create_connection(("127.0.0.1", port), timeout=0.25):
                        break
                except OSError:
                    time.sleep(0.1)
            print(f"Ready in {time.perf_counter() - start:.2f} s", flush=True)
            run_passes(args, url, token, files, flags)
        finally:
            if server.poll() is None:
                server.terminate()
            server.wait()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("snapshot", type=Path)
    parser.add_argument("digest")
    parser.add_argument("output", type=Path)
    parser.add_argument("--node", type=Path, help="Reuse a dedicated benchmark node")
    parser.add_argument("--repetitions", type=int, default=3, choices=range(1, 10))
    parser.add_argument("--connection", choices=("persistent", "close", "grouped"), default="persistent")
    parser.add_argument("--trusted-key", help="Ed25519 public key in hex, pinned independently")
    parser.add_argument("--reference", type=Path, help="Expected response SHA-256 by query name")
    parser.add_argument("--max-geomean-ms", type=float, help="Fail above the calibrated latency budget")
    args = parser.parse_args()
    if args.max_geomean_ms is not None and (
            not math.isfinite(args.max_geomean_ms) or args.max_geomean_ms <= 0):
        parser.error("Latency budget must be positive and finite")
    measure(args)
