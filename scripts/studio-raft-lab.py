#!/usr/bin/env python3
# Copyright 2019-2027 Apilium Technologies OÜ. All rights reserved.
# SPDX-License-Identifier: MPL-2.0
"""Exercise Studio Raft on three disposable Linux hosts or on local loopback.

See crates/aingle_raft/STUDIO_RECOVERY.md. No provisioning or cloud API calls.
An SSH alias and a separate Raft IPv4 address are required for each host.
"""

import argparse
import base64
import hashlib
import inspect
import ipaddress
import json
import os
from pathlib import Path
import queue
import re
import secrets
import shutil
import socket
import ssl
import subprocess
import sys
import tempfile
import threading
import time
from datetime import datetime, timezone


def worker():
    """Runs on each host over a private stdio channel. Own only our child and lab directory."""
    import hashlib
    import http.client
    import ipaddress
    import json
    import os
    from pathlib import Path
    import re
    import shutil
    import socket
    import ssl
    import subprocess
    import sys

    os.umask(0o077)
    child = None
    root = None
    armed = False

    def stop():
        if child is not None and child.poll() is None:
            child.kill()
            child.wait(timeout=10)

    def status():
        if child is None or child.poll() is not None:
            # Do not echo arbitrary logs or config values through the controller.
            if child is not None and b"matching authenticated responses from both live voters" in (root / "stderr").read_bytes():
                raise RuntimeError("voter exhausted authenticated catch-up attempts")
            raise RuntimeError("voter process exited")

    def snapshot(reply):
        log = root / "data/log"
        state, _ = json.loads((log / "raft_studio.json").read_bytes())
        slot = int(state["checkpoint"]["slot"])
        projection = (log / f"raft_studio_snapshot_{slot}.json").read_bytes()
        image = json.loads(projection)
        journal = image["journal"]
        if journal["applied"]["index"] != reply["index"]:
            raise RuntimeError("checkpoint index changed")
        return dict(reply, projection=hashlib.sha256(projection).hexdigest(),
                    projection_bytes=len(projection),
                    binding_sha256=hashlib.sha256(image["binding"].encode()).hexdigest(),
                    identity=hashlib.sha256((log / "identity").read_bytes()).hexdigest(),
                    generation=(state.get("base") or {}).get("generation", 0),
                    records=[r["hash"] for r in journal["records"]], live=len(journal["live"]),
                    reservation=journal["reservation"], epoch=journal["epoch"],
                    startup=[line for line in (root / "stderr").read_text(errors="replace").splitlines()
                             if re.fullmatch(r"Studio voter [123] (recovered|already current) at committed index [0-9]+", line)])

    def handle(op, msg):
        nonlocal root, armed, child
        if op == "setup":
            run = msg["run"]
            folder = Path.home() / (".aingle-raft-lab-" + run + "-" + str(msg["id"]))
            if msg["resume"]:
                if folder.is_symlink() or (folder / "owner").read_text() != msg["owner"]:
                    raise RuntimeError("lost lab directory")
            else:
                folder.mkdir(mode=0o700)
                (folder / "owner").write_text(msg["owner"])
            root = folder
            config = msg["config"]
            if not msg["resume"]:
                for name, value in msg["files"].items():
                    (root / name).write_text(value, encoding="ascii")
                    config[name] = str(root / name)
                config["wal_dir"] = str(root / "data")
                (root / "voter.json").write_text(json.dumps(config))
                (root / "binary").write_text(msg["binary"])
                # The operator may cut power immediately after the baseline.
                if os.name == "posix":
                    for path in [*root.iterdir(), root, root.parent]:
                        fd = os.open(path, os.O_RDONLY)
                        try:
                            os.fsync(fd)
                        finally:
                            os.close(fd)
            binary = Path((root / "binary").read_text())
            digest = hashlib.sha256()
            with binary.open("rb") as f:
                for chunk in iter(lambda: f.read(1024 * 1024), b""):
                    digest.update(chunk)
            def fingerprint(path):
                return hashlib.sha256(run.encode() + Path(path).read_bytes()).hexdigest()
            return dict(binary=digest.hexdigest(),
                        machine=None if msg["local"] else fingerprint("/etc/machine-id"),
                        boot=None if msg["local"] else fingerprint("/proc/sys/kernel/random/boot_id"))
        config = json.loads((root / "voter.json").read_text())
        if op == "start":
            if child is not None and child.poll() is None:
                raise RuntimeError("voter already running")
            config["online_catch_up"] = "auto" if msg["mode"] == "auto" else False
            (root / "start.json").write_text(json.dumps(config))
            flag = "--studio-raft-init" if msg["mode"] == "init" else "--studio-raft"
            with (root / "stderr").open("wb") as err:
                child = subprocess.Popen([(root / "binary").read_text(), flag, str(root / "start.json")],
                                         cwd=root, stdin=subprocess.DEVNULL,
                                         stderr=err, stdout=subprocess.DEVNULL)
            return True
        status()
        if op == "arm":
            armed = True
            return True
        if op == "kill":
            stop()
            return child.returncode
        if op == "unauthorized":
            host, port = config["members"][config["node_id"] - 1].split(":")
            host, port = str(ipaddress.IPv4Address(host)), int(port)
            ctx = ssl.create_default_context(cafile=config["tls_ca"])
            ctx.minimum_version = ssl.TLSVersion.TLSv1_3
            ctx.set_alpn_protocols(["http/1.1"])
            # Collect the peer evidence on the same verified TLS channel as the
            # deliberately unauthenticated request. Never follow a redirect.
            with socket.create_connection((host, port), timeout=5) as raw:
                with ctx.wrap_socket(raw, server_hostname=host) as rpc:
                    cert = hashlib.sha256(rpc.getpeercert(binary_form=True)).hexdigest()
                    version = rpc.version()
                    rpc.sendall(
                        b"POST /internal/raft/studio-image HTTP/1.1\r\n"
                        + f"Host: {host}:{port}\r\n".encode("ascii")
                        + b"Content-Length: 2\r\nConnection: close\r\n\r\n{}"
                    )
                    with http.client.HTTPResponse(rpc, method="POST") as response:
                        response.begin()
                        denied = response.status
            with socket_close(http.client.HTTPConnection("127.0.0.1", config["api_port"], timeout=5)) as api:
                api.request("GET", "/api/v1/studio/raft/head")
                return dict(tls=version, cert=cert, rpc=denied, api=api.getresponse().status)
        if op != "api":
            raise ValueError("unexpected operation")
        headers = {"x-aingle-studio-token": Path(config["token_file"]).read_text(),
                   "Content-Type": "application/json"}
        if msg.get("proof"):
            headers["x-aingle-reservation-proof"] = msg["proof"]
        path = msg["path"]
        method = "POST" if path in ("checkpoint", "command", "verify") else "GET"
        try:
            with socket_close(http.client.HTTPConnection("127.0.0.1", config["api_port"], timeout=15)) as api:
                api.request(method, "/api/v1/studio/raft/" + path,
                            json.dumps(msg["body"]) if "body" in msg else None, headers)
                result = api.getresponse()
                body = result.read()
                if result.status != 200:
                    return [result.status, None]
                value = json.loads(body)
                return [200, snapshot(value) if path == "checkpoint" else value]
        except (ConnectionError, http.client.HTTPException, TimeoutError):
            if path == "command":
                raise RuntimeError("ambiguous write, refusing to retry")
            return [0, None]

    from contextlib import closing as socket_close
    try:
        for line in sys.stdin:
            msg = json.loads(line)
            if msg["op"] == "close":
                armed = False
                break
            try:
                reply = {"ok": handle(msg["op"], msg)}
            except Exception as exc:
                reply = {"error": type(exc).__name__}
                if isinstance(exc, RuntimeError):
                    reply["reason"] = str(exc)
            print(json.dumps(reply), flush=True)
    finally:
        stop()
        if root is not None and not armed:
            shutil.rmtree(root)


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


class Session:
    topology = "three-linux-hosts"

    @staticmethod
    def command(alias, ssh_config):
        if alias:
            cmd = ["ssh", "-T", "-oBatchMode=yes", "-oStrictHostKeyChecking=yes",
                   "-oUpdateHostKeys=no", "-oIdentitiesOnly=yes", "-oIdentityAgent=none",
                   "-oForwardAgent=no", "-oClearAllForwardings=yes", "-oConnectTimeout=10",
                   "-oServerAliveInterval=5", "-oServerAliveCountMax=3"]
            if ssh_config:
                cmd += ["-F", str(ssh_config)]
            cmd += [alias, "python3 -u -c 'import sys; exec(sys.stdin.readline())'"]
        else:
            cmd = [sys.executable, "-u", "-c", "import sys; exec(sys.stdin.readline())"]
        return cmd

    def __init__(self, alias, ssh_config):
        self.p = subprocess.Popen(self.command(alias, ssh_config), stdin=subprocess.PIPE, stdout=subprocess.PIPE)
        self.answers = queue.Queue()
        threading.Thread(target=self.read, daemon=True).start()
        source = inspect.getsource(worker) + "\nworker()"
        self.send("exec(" + ascii(source) + ")")

    def send(self, line):
        self.p.stdin.write((line + "\n").encode("utf-8"))
        self.p.stdin.flush()

    def read(self):
        for line in self.p.stdout:
            self.answers.put(line)
        self.answers.put(None)

    def ask(self, op, **args):
        self.send(json.dumps(dict(op=op, **args)))
        try:
            line = self.answers.get(timeout=45)
        except queue.Empty:
            raise RuntimeError(f"timeout during {op}") from None
        require(line, f"worker disconnected during {op}")
        answer = json.loads(line)
        require("ok" in answer, f"{op} failed: {answer.get('error')} {answer.get('reason', '')}")
        return answer["ok"]

    def close(self):
        if self.p.poll() is None:
            try:
                self.send('{"op":"close"}')
                self.p.stdin.close()
                require(self.p.wait(timeout=20) == 0, "worker cleanup failed")
            finally:
                if self.p.poll() is None:
                    self.p.kill()
                    self.p.wait()


def credentials(ips, openssl):
    """The CA key stays on the controller. Only the matching leaf goes to each voter."""
    with tempfile.TemporaryDirectory(prefix="raft-ca-") as tmp:
        def issue(*args):
            subprocess.run([openssl, *args], cwd=tmp, stdout=subprocess.DEVNULL,
                           stderr=subprocess.PIPE, check=True, timeout=20)
        root = Path(tmp)
        ca = root / "ca.pem"
        (root / "req.cnf").write_text("[req]\ndistinguished_name=dn\n[dn]\n")
        req = ["req", "-config", "req.cnf", "-new", "-newkey", "ec",
               "-pkeyopt", "ec_paramgen_curve:prime256v1", "-nodes", "-sha256"]
        issue(*req, "-x509", "-days", "2", "-subj", "/CN=Disposable-Raft-CA",
              "-addext", "basicConstraints=critical,CA:TRUE", "-addext", "keyUsage=critical,keyCertSign",
              "-keyout", "ca.key", "-out", "ca.pem")
        secret = secrets.token_hex(32)
        files = []
        for i, ip in enumerate(ips, 1):
            issue(*req, "-subj", f"/CN=lab-voter-{i}", "-keyout", "leaf.key", "-out", "leaf.csr")
            (root / "leaf.ext").write_text(
                f"subjectAltName=IP:{ip}\nbasicConstraints=critical,CA:FALSE\n"
                "keyUsage=critical,digitalSignature\nextendedKeyUsage=clientAuth,serverAuth\n")
            issue("x509", "-req", "-in", "leaf.csr", "-CA", "ca.pem", "-CAkey", "ca.key",
                  "-set_serial", str(i), "-days", "1", "-extfile", "leaf.ext", "-out", "leaf.pem")
            files.append(dict(token_file=secrets.token_hex(32), secret_file=secret,
                              tls_ca=ca.read_text(), tls_key=(root / "leaf.key").read_text(),
                              tls_cert=(root / "leaf.pem").read_text()))
        return files


def wait_for(check, reason, seconds=45):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        value = check()
        if value:
            return value
        time.sleep(0.25)
    raise RuntimeError(f"timeout waiting for {reason}")


def now():
    return datetime.now(timezone.utc).isoformat()


def emit(path, value):
    tmp = path.with_suffix(".tmp")
    tmp.write_text(json.dumps(value, indent=2) + "\n", encoding="utf-8")
    tmp.replace(path)


def exercise(args, addresses, binary, records, session_type=Session):
    out = args.out
    ids = [1, 2, 3]
    local = bool(args.local)
    ips = [ip for _, ip in addresses]
    files = credentials(ips, args.openssl)
    if local:
        sockets = [socket.socket() for _ in range(6)]
        for sock in sockets:
            sock.bind(("127.0.0.1", 0))
        ports = [s.getsockname()[1] for s in sockets]
        for sock in sockets:
            sock.close()
    else:
        ports = [args.raft_port] * 3 + [args.api_port] * 3
    members = [f"{ip}:{port}" for ip, port in zip(ips, ports)]
    run = secrets.token_hex(12)
    owners = {i: secrets.token_hex(32) for i in ids}
    fence = secrets.token_hex(32)
    catalog = getattr(args, "catalog", None)
    # Bind every authenticated voter and each reservation to the externally
    # pinned catalog artifact. Project ID and credentials remain per-run.
    binding = catalog["manifest_sha256"] if catalog else secrets.token_hex(32)
    nodes = {}
    rapid = getattr(args, "rapid_rejoin", False)
    report = dict(format="aingle-studio-raft-lab-v3" if rapid else "aingle-studio-raft-lab-v2",
                  run=run, started=now(),
                  topology="loopback" if local else session_type.topology,
                  outage="power-cycle" if args.power_cycle else "process-kill",
                  hosts={}, auth={}, records=records, phases=[])
    if catalog:
        require(rapid, "catalog runs require per-voter DAG verification")
        report.update(format="aingle-studio-raft-lab-v4", catalog=catalog)

    def connect(i, resume=False):
        alias = addresses[i-1][0]
        nodes[i] = session_type(alias, args.ssh_config)
        config = dict(node_id=i, project="lab-" + run, members=members, binding=binding,
                      signer=records[0]["signer"], api_port=ports[i+2])
        return nodes[i].ask("setup", id=i, run=run, owner=owners[i], binary=binary,
                            local=report["topology"] != "three-linux-hosts", resume=resume,
                            config=config, files={} if resume else files[i-1])

    def phase(stage, **data):
        item = dict(stage=stage, at=now(), **data)
        report["phases"].append(item)
        emit(out / "control.json", dict(run=run, **item))
        summary = {k: v for k, v in item.items() if k not in ("checkpoints", "audits")}
        if "checkpoints" in item:
            summary["index"] = {k: v["index"] for k, v in item["checkpoints"].items()}
        print(json.dumps(summary), flush=True)

    def api(i, path, **kwargs):
        return nodes[i].ask("api", path=path, **kwargs)

    def leader(group):
        def probe():
            for i in group:
                code, head = api(i, "head")
                if code == 200:
                    return i, head
                require(code in (0, 503), f"unexpected head status {code}")
        return wait_for(probe, "an elected leader")

    def commit(i, head, op, proof=None, **data):
        command = {k: head[k] for k in ("project", "signer", "binding", "epoch", "tip", "actions")}
        command.update(op=op, **data)
        code, updated = api(i, "command", body=command, proof=proof)
        require(code == 200, f"{op} rejected ({code})")
        return updated

    def converge(group, head):
        def check():
            images = {}
            for i in group:
                code, image = api(i, "checkpoint")
                if code in (0, 503):
                    return
                require(code == 200, f"checkpoint rejected ({code})")
                if image["records"] != [r["hash"] for r in records[:head["actions"]]]:
                    return
                if image["reservation"] != head["reservation"] or image["epoch"] != head["epoch"]:
                    return
                images[str(i)] = image
            if len({x["projection"] for x in images.values()}) == 1:
                return images
        return wait_for(check, "matching durable projections")

    def power_event(which, target):
        phase("await-" + which, voter=target, marker=which)
        wait_for(lambda: (out / which).is_file(), f"operator confirmation {which}", 900)

    def restart(i):
        start = time.monotonic()
        nodes[i].ask("start", mode="auto")
        images = converge(ids, head)
        return images, round((time.monotonic() - start) * 1000)

    def audit(group):
        def verify_voters():
            receipts = {}
            for i in group:
                status, result = api(i, "verify")
                if status in (0, 503):
                    return
                require(status == 200, f"voter {i} verification status {status}")
                receipts[str(i)] = result
            return receipts
        return wait_for(verify_voters, "native verification of every published checkpoint")

    try:
        for i in ids:
            report["hosts"][str(i)] = connect(i)
        machines = list(report["hosts"].values())
        require(len({x["binary"] for x in machines}) == 1, "binary digests differ")
        if report["topology"] == "three-linux-hosts":
            require(len({x["machine"] for x in machines}) == 3, "hosts are not distinct")
        for i in (2, 3, 1):
            nodes[i].ask("start", mode="init")
        a, head = leader(ids)
        b, c = [i for i in ids if i != a]
        head = commit(a, head, "init", record=records[0], final_tip=records[0]["hash"], final_actions=1)
        head = commit(a, head, "claim", owner=fence)
        baseline = converge(ids, head)
        for i in ids:
            report["auth"][str(i)] = nodes[i].ask("unauthorized")
            cert = ssl.PEM_cert_to_DER_cert(files[i-1]["tls_cert"])
            require(report["auth"][str(i)]["cert"] == hashlib.sha256(cert).hexdigest(),
                    "unexpected server certificate")
        check_auth(report)
        phase("baseline", leader=a, voter=c, checkpoints=baseline)
        if args.power_cycle:
            nodes[c].ask("arm")
            power_event("down", c)
            nodes[c].p.wait(timeout=45)
        else:
            report["kill_status"] = nodes[c].ask("kill")
        phase("voter-offline", voter=c)
        marker = secrets.token_bytes(32)
        reservation = hashlib.sha256(marker).hexdigest()
        head = commit(a, head, "reserve", owner=fence, reservation=reservation)
        head = commit(a, head, "publish", owner=fence, reservation=reservation, record=records[1],
                      proof=base64.b64encode(marker).decode())
        marker = secrets.token_bytes(32)
        reservation = hashlib.sha256(marker).hexdigest()
        head = commit(a, head, "reserve", owner=fence, reservation=reservation)
        offline = converge([a, b], head)
        phase("quorum-write", leader=a, voter=c, checkpoints=offline)
        if args.power_cycle:
            power_event("up", c)
            resumed = connect(c, resume=True)
            prior = report["hosts"][str(c)]
            require(resumed["boot"] != prior["boot"] and resumed["machine"] == prior["machine"]
                    and resumed["binary"] == prior["binary"], "expected the same voter after a reboot")
            report["resumed"] = resumed
        installed, ms = restart(c)
        phase("recovered", voter=c, elapsed_ms=ms, checkpoints=installed)
        nodes[c].ask("kill")
        current, ms = restart(c)
        phase("already-current", voter=c, elapsed_ms=ms, checkpoints=current)

        # The returned voter must now be essential to the majority.
        nodes[a].ask("kill")
        new_leader, recovered = leader([b, c])
        require(recovered == head, "fence or tip changed on failover")
        require(api(new_leader, "record/2") == [200, records[1]], "signed record changed")
        denied = dict(head, op="publish", record=records[2])
        for key in ("final_actions", "final_tip"):
            denied.pop(key)
        code, _ = api(new_leader, "command", body=denied)
        require(code == 403, "publication without reservation proof was not forbidden")
        head = commit(new_leader, recovered, "publish", owner=fence, reservation=reservation,
                      record=records[2], proof=base64.b64encode(marker).decode())
        require(api(new_leader, "records/1") == [200, records], "signed history changed")
        phase("failover-write", leader=new_leader, proof_denied=code,
              checkpoints=converge([b, c], head))
        # The former leader is stale in both term and index. It must observe
        # the new majority and its committed release before joining elections.
        final, ms = restart(a)
        phase("converged", leader=new_leader, former_leader=a, elapsed_ms=ms, checkpoints=final)
        if rapid:
            # Simulate a process supervisor: do not wait for an election, probe
            # another voter, write a marker, or retry a failed child startup.
            stopped = new_leader
            status = nodes[stopped].ask("kill")
            start = time.monotonic()
            nodes[stopped].ask("start", mode="auto")
            launch = round((time.monotonic() - start) * 1000)
            elected, elected_head = leader([i for i in ids if i != stopped])
            require(elected_head == head, "head changed during immediate restart")
            joined = converge(ids, head)
            phase("rapid-rejoined", leader=elected, former_leader=stopped, kill_status=status,
                  launch_ms=launch, elapsed_ms=round((time.monotonic()-start)*1000),
                  checkpoints=joined, audits=audit(ids))
            # Force every subsequent commit to involve the just-returned voter.
            third = next(i for i in ids if i not in (elected, stopped))
            status = nodes[third].ask("kill")
            marker = secrets.token_bytes(32)
            reservation = hashlib.sha256(marker).hexdigest()
            held = commit(elected, head, "reserve", owner=fence, reservation=reservation)
            released = commit(elected, held, "publish", owner=fence, reservation=reservation,
                              record=None, proof=base64.b64encode(marker).decode())
            require(released == head and api(elected, "records/1") == [200, records],
                    "fence or signed history changed after restart")
            phase("rapid-majority", leader=elected, offline=third, kill_status=status,
                  checkpoints=converge([elected, stopped], head), audits=audit([elected, stopped]))
            final, ms = restart(third)
            phase("rapid-converged", leader=elected, returned=third, elapsed_ms=ms,
                  checkpoints=final, audits=audit(ids))
    finally:
        failures = []
        for i, session in nodes.items():
            try:
                session.close()
            except Exception:
                failures.append(i)
        require(not failures, f"check worker cleanup on {failures}")
    report["finished"] = now()
    return report


def check_auth(report):
    checks = list(report["auth"].values())
    require(len({x["cert"] for x in checks}) == 3, "expected three distinct certificates")
    require(all(x["tls"] == "TLSv1.3" and x["rpc"] == x["api"] == 403 for x in checks),
            "TLS or unauthorized request check failed")


def check_signatures(records, openssl):
    """Independently verify the node's Ed25519 signatures over the published hashes."""
    with tempfile.TemporaryDirectory(prefix="raft-check-") as tmp:
        root = Path(tmp)
        # RFC 8410 SubjectPublicKeyInfo header for a raw 32-byte Ed25519 key.
        public = bytes.fromhex("302a300506032b6570032100" + records[0]["signer"])
        (root / "public.der").write_bytes(public)
        for previous, record in zip(records, records[1:]):
            require(record["signer"] == records[0]["signer"] and
                    record["action"]["parents"] == [list(bytes.fromhex(previous["hash"]))],
                    "unexpected signed predecessor or signer")
            (root / "digest").write_bytes(bytes.fromhex(record["hash"]))
            (root / "signature").write_bytes(bytes(record["action"]["signature"]))
            subprocess.run([openssl, "pkeyutl", "-verify", "-rawin", "-pubin",
                            "-inkey", "public.der", "-keyform", "DER", "-in", "digest",
                            "-sigfile", "signature"], cwd=tmp, stdout=subprocess.DEVNULL,
                           check=True, timeout=20)


def verify(report, records, catalog=None):
    """Check observable invariants again without contacting any host."""
    if catalog:
        require(report["format"] == "aingle-studio-raft-lab-v4" and report["catalog"] == catalog,
                "wrong catalog evidence or manifest")
    else:
        require(report["format"] in ("aingle-studio-raft-lab-v2", "aingle-studio-raft-lab-v3")
                and "catalog" not in report, "unknown format or missing --catalog-manifest")
    rapid = report["format"] != "aingle-studio-raft-lab-v2"
    require(report["records"] == records, "fixture mismatch")
    check_auth(report)
    group = {"1", "2", "3"}
    hosts = report["hosts"]
    require(set(hosts) == group == set(report["auth"]), "incomplete host evidence")
    require(len({x["binary"] for x in hosts.values()}) == 1, "different executable hashes")
    if report["topology"] == "three-linux-hosts":
        for key in ("machine", "boot"):
            require(len({x[key] for x in hosts.values() if x[key]}) == 3, "duplicate machine or boot")
    elif report["topology"] == "three-linux-containers":
        isolation = report["isolation"]
        require(isolation["internal"] and not isolation["published_ports"] and isolation["cleaned_up"]
                and isolation["binary"] == hosts["1"]["binary"]
                and len({c["id"] for c in isolation["containers"]}) == 3
                and len({c["address"] for c in isolation["containers"]}) == 3,
                "incomplete container isolation evidence")
    else:
        require(report["topology"] == "loopback", "unknown topology")
    phases = {x["stage"]: x for x in report["phases"]}
    if catalog:
        binding = hashlib.sha256(catalog["manifest_sha256"].encode()).hexdigest()
        for phase in report["phases"]:
            for snap in phase.get("checkpoints", {}).values():
                require(snap["binding_sha256"] == binding and 0 < snap["projection_bytes"] <= 256*1024**2-32,
                        "wrong manifest binding or oversized transfer")
    base = phases["baseline"]
    a, c = str(base["leader"]), str(base["voter"])
    require(a != c and c == str(phases["voter-offline"]["voter"]), "wrong failed voter")
    expected = ["baseline", "voter-offline", "quorum-write", "recovered",
                "already-current", "failover-write", "converged"]
    if rapid:
        expected.extend(["rapid-rejoined", "rapid-majority", "rapid-converged"])
    if report["outage"] == "power-cycle":
        expected.insert(1, "await-down")
        expected.insert(4, "await-up")
        old, new = hosts[c], report["resumed"]
        require(report["topology"] == "three-linux-hosts" and old["boot"] != new["boot"]
                and old["machine"] == new["machine"] and old["binary"] == new["binary"],
                "missing reboot evidence")
    else:
        require(report["outage"] == "process-kill" and report["kill_status"] != 0,
                "missing process termination")
    require([p["stage"] for p in report["phases"]] == expected, "wrong phase order")
    require(all(str(p["voter"]) == c for p in report["phases"] if "voter" in p),
            "returning voter ID changed")
    require(len({x["identity"] for x in base["checkpoints"].values()}) == 3,
            "expected three distinct pinned identities")
    checks = [("baseline", group, 1), ("quorum-write", group - {c}, 2),
              ("recovered", group, 2), ("already-current", group, 2),
              ("failover-write", group - {a}, 3), ("converged", group, 3)]
    before = base["checkpoints"]
    pending = phases["quorum-write"]["checkpoints"][a]
    require(pending["index"] >= before[c]["index"] + 3 and pending["reservation"],
            "missing commits during outage")
    for stage, members, count in checks:
        snapshots = phases[stage]["checkpoints"]
        require(set(snapshots) == members, f"wrong quorum at {stage}")
        require(len({(v["index"], v["projection"]) for v in snapshots.values()}) == 1,
                f"inconsistent projections at {stage}")
        if stage == "converged":
            require(snapshots[c]["projection"] == phases["failover-write"]["checkpoints"][c]["projection"],
                    "returning old leader changed the final projection")
        for i, snap in snapshots.items():
            installed = (i == c and stage != "baseline") or (i == a and stage == "converged")
            require(snap["generation"] == int(installed),
                    f"unexpected generation at {stage}")
            require(snap["identity"] == before[i]["identity"] and snap["epoch"] == 1,
                    f"identity or epoch changed at {stage}")
            require(snap["records"] == [r["hash"] for r in records[:count]]
                    and snap["live"] == (count - 1) * (catalog["parts"] if catalog else 1),
                    f"wrong graph at {stage}")
            require(snap["reservation"] == (pending["reservation"] if count == 2 else None),
                    f"reservation changed at {stage}")
            if count == 2:
                require(snap["projection"] == pending["projection"] and snap["index"] == pending["index"],
                        "restored projection differs from quorum")
            if count == 3:
                require(snap["index"] > pending["index"], "no post-recovery write")
    for stage, label in [("recovered", "recovered"), ("already-current", "already current")]:
        snap = phases[stage]["checkpoints"][c]
        require(snap["restored_index"] == pending["index"] and snap["generation"] == 1
                and snap["startup"] == [f"Studio voter {c} {label} at committed index {pending['index']}"],
                f"wrong recovery path at {stage}")
    failover = phases["failover-write"]
    require(str(failover["leader"]) in group - {a} and failover["proof_denied"] == 403,
            "missing failover or proof check")
    last = phases["converged"]
    original = last["checkpoints"][a]
    index = failover["checkpoints"][c]["index"]
    require(str(last["former_leader"]) == a and last["leader"] == failover["leader"]
            and original["restored_index"] == index == original["index"]
            and original["startup"] == [f"Studio voter {a} recovered at committed index {index}"],
            "former leader failed to recover the new majority's checkpoint")
    if rapid:
        verify_rapid(phases, records, catalog["replicated_entries"] if catalog else 2)


def verify_rapid(phases, records, live_entries):
    previous = phases["converged"]
    joined, pair, final = (phases[k] for k in ("rapid-rejoined", "rapid-majority", "rapid-converged"))
    group = {"1", "2", "3"}
    old, leader, third = str(previous["leader"]), str(joined["leader"]), str(pair["offline"])
    require({old, leader, third} == group and joined["former_leader"] == previous["leader"]
            and pair["leader"] == final["leader"] == joined["leader"] and str(final["returned"]) == third
            and joined["kill_status"] != 0 and pair["kill_status"] != 0
            and 0 <= joined["launch_ms"] <= joined["elapsed_ms"], "missing immediate restart")
    before = previous["checkpoints"]
    first = joined["checkpoints"][old]
    live = pair["checkpoints"][leader]
    require(first["index"] > before[old]["index"] and live["index"] >= first["index"]+2,
            "missing new term or reservation round trip")
    require(pair["audits"][leader] == final["audits"][leader],
            "verified checkpoint changed during the last rejoin")
    for phase, members, target in [(joined, group, first), (pair, group-{third}, live), (final, group, live)]:
        require(set(phase["checkpoints"]) == set(phase["audits"]) == members, "wrong rapid-rejoin quorum")
        fingerprints = {receipt["projection_blake3"] for receipt in phase["audits"].values()}
        require(len(fingerprints) == 1 and re.fullmatch(r"[a-f0-9]{64}", next(iter(fingerprints))),
                "mismatched verified project digests")
        for i, snap in phase["checkpoints"].items():
            receipt = phase["audits"][i]
            require(receipt["index"] == snap["index"] and receipt["live"] == snap["live"]
                    and receipt["actions"] == len(records) and receipt["tip"] == records[-1]["hash"]
                    and receipt["signer"] == records[0]["signer"], "invalid verified DAG receipt")
            installed = i == old or (i == third and phase is final)
            require(snap["index"] == target["index"] and snap["projection"] == target["projection"]
                    and snap["identity"] == before[i]["identity"] and snap["epoch"] == 1
                    and snap["generation"] == before[i]["generation"] + int(installed)
                    and snap["records"] == [r["hash"] for r in records] and snap["live"] == live_entries
                    and snap["reservation"] is None, "rapid-rejoin projection or identity changed")
            if installed:
                index = first["index"] if i == old else live["index"]
                require(snap["restored_index"] == index
                        and snap["startup"] == [f"Studio voter {i} recovered at committed index {index}"],
                        "wrong rapid-rejoin checkpoint")


def save_report(directory, report, records, catalog=None):
    verify(report, records, catalog)
    target = directory / "report.json"
    emit(target, report)
    digest = hashlib.sha256(target.read_bytes()).hexdigest()
    (directory / "report.sha256").write_text(digest + "  report.json\n")
    print(f"Verified {digest} ({report['topology']}, {report['outage']})")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--node", action="append", metavar="SSH_ALIAS=RAFT_IPV4")
    mode.add_argument("--local", type=Path, metavar="BINARY")
    mode.add_argument("--verify", type=Path, metavar="REPORT_DIRECTORY")
    parser.add_argument("--out", type=Path, help="new directory for evidence")
    parser.add_argument("--ssh-config", type=Path)
    parser.add_argument("--remote-bin", default="/usr/local/bin/aingle-cortex")
    parser.add_argument("--openssl", default=shutil.which("openssl") or
                        (r"C:\Program Files\Git\usr\bin\openssl.exe" if os.name == "nt" else "openssl"))
    parser.add_argument("--raft-port", type=int, default=17440)
    parser.add_argument("--api-port", type=int, default=17441)
    parser.add_argument("--power-cycle", action="store_true", help="wait for external power-off/on marks")
    parser.add_argument("--rapid-rejoin", action="store_true",
                        help="also restart a killed leader immediately, before the next election")
    parser.add_argument("--catalog-manifest", type=Path,
                        help="public catalog manifest from raft_catalog.py (implies --rapid-rejoin)")
    parser.add_argument("--catalog-sha256", help="expected SHA-256 of that exact manifest file")
    args = parser.parse_args()
    args.catalog = None
    if args.catalog_manifest:
        from raft_catalog import load_manifest
        records, args.catalog = load_manifest(args.catalog_manifest)
        if args.catalog_sha256 is not None:
            require(args.catalog_sha256 == args.catalog["manifest_sha256"], "unexpected catalog digest")
        args.rapid_rejoin = True
    else:
        if args.catalog_sha256 is not None:
            parser.error("--catalog-sha256 requires --catalog-manifest")
        fixture = Path(__file__).resolve().parents[1] / "crates/aingle_raft/lab-records.json"
        records = json.loads(fixture.read_bytes())
    if args.verify:
        payload = (args.verify / "report.json").read_bytes()
        digest = hashlib.sha256(payload).hexdigest()
        require((args.verify / "report.sha256").read_text().strip() == digest + "  report.json",
                "report checksum mismatch")
        report = json.loads(payload)
        if args.rapid_rejoin:
            require(report["format"] in ("aingle-studio-raft-lab-v3", "aingle-studio-raft-lab-v4"),
                    "missing rapid-rejoin evidence")
        verify(report, records, args.catalog)
        check_signatures(report["records"], args.openssl)
        print(f"Verified {digest} ({report['topology']}, {report['outage']})")
        return
    if not args.out or (args.power_cycle and args.local):
        parser.error("provide --out and use --power-cycle only with three Linux hosts")
    if args.local:
        binary = str(args.local.resolve(strict=True))
        addresses = [(None, "127.0.0.1")] * 3
    else:
        binary = args.remote_bin
        require(binary.startswith("/") and len(args.node) == 3, "need an absolute binary path and three nodes")
        require(1024 <= args.raft_port <= 65535 and 1024 <= args.api_port <= 65535
                and args.raft_port != args.api_port, "invalid ports")
        addresses = []
        for value in args.node:
            alias, ip = value.split("=", 1)
            require(re.fullmatch(r"[a-zA-Z0-9_][a-zA-Z0-9_.@-]*", alias), "invalid SSH alias")
            addr = ipaddress.IPv4Address(ip)
            require(not (addr.is_loopback or addr.is_multicast or addr.is_unspecified), "invalid IP")
            addresses.append((alias, str(addr)))
        require(all(len(set(col)) == 3 for col in zip(*addresses)), "need distinct hosts and addresses")
    args.out.mkdir(mode=0o700, parents=True, exist_ok=False)
    report = exercise(args, addresses, binary, records)
    save_report(args.out, report, records, args.catalog)


if __name__ == "__main__":
    main()
