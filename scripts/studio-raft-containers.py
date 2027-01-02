#!/usr/bin/env python3
"""Local-only Docker adapter for the Studio Raft lab. Never publishes a port."""
import argparse
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import subprocess
import sys

sys.dont_write_bytecode = True
ROOT = Path(__file__).resolve().parents[1]
spec = importlib.util.spec_from_file_location("lab", ROOT / "scripts/studio-raft-lab.py")
lab = importlib.util.module_from_spec(spec)
spec.loader.exec_module(lab)
LABEL = "org.apilium.local-raft-drill"
BIN = "/work/aingle-cortex"
START = """
import os,shutil,time
shutil.copyfile('/input-raft-elf','/work/aingle-cortex')
os.chmod('/work/aingle-cortex',0o500)
open('/work/lab-ready','x').close()
time.sleep(1800)
"""


def docker(*args):
    return subprocess.check_output(["docker", *args], text=True, timeout=60).strip()


class Container(lab.Session):
    topology = "three-linux-containers"

    @staticmethod
    def command(alias, ssh_config):
        return ["docker", "exec", "-i", alias, "python", "-u", "-c",
                "import sys; exec(sys.stdin.readline())"]


def run(args):
    # Refuse a non-local daemon, even if a remote context is selected.
    context = os.environ.get("DOCKER_CONTEXT")
    host = None if context else os.environ.get("DOCKER_HOST")
    endpoint = host or docker("context", "inspect",
                                                       "--format", "{{.Endpoints.docker.Host}}")
    lab.require(endpoint.startswith(("npipe:////./pipe/", "unix:///")), "expected a local Docker daemon")
    image = json.loads(docker("image", "inspect", args.image))[0]
    lab.require(image["Architecture"] == "amd64" and image["Os"] == "linux",
                "expected an existing local amd64 Linux image")
    lab.require(not image["Config"].get("Volumes"), "avoid persistent anonymous volumes")
    print("Local image:", image["Id"], flush=True)
    records = json.loads((ROOT / "crates/aingle_raft/lab-records.json").read_bytes())
    lab.require(len(records) == 3, "missing fixture")
    if args.check:
        return
    if not args.binary or not args.out:
        sys.exit("--binary and --out are required")
    src = args.binary.resolve(strict=True)
    with src.open("rb") as f:
        lab.require(f.read(4) == b"\x7fELF", "expected Linux ELF")
        f.seek(0)
        digest = hashlib.file_digest(f, "sha256").hexdigest()
    lab.require("," not in str(src), "unsupported comma in bind path")
    args.out.mkdir(mode=0o700, parents=True, exist_ok=False)
    tag = secrets.token_hex(12)
    name = "aingle-raft-" + tag
    label = LABEL + "=" + tag
    net = None
    ids = []
    addresses = []
    evidence = {"image": image["Id"], "binary": digest, "internal": True,
                "published_ports": [], "containers": [], "network": name}
    try:
        net = docker("network", "create", "--internal", "--driver", "bridge", "--label", label, name)
        lab.require(re.fullmatch("[0-9a-f]{64}", net), "invalid network ID")
        network = json.loads(docker("network", "inspect", net))[0]
        lab.require(network["Internal"] and network["Labels"].get(LABEL) == tag, "unexpected network")
        for i in range(1, 4):
            cid = docker("run", "-d", "--pull=never", "--platform=linux/amd64", "--network", name,
                         "--name", name + "-" + str(i), "--label", label,
                         "--user=10001:10001", "--read-only", "--cap-drop=ALL",
                         "--security-opt=no-new-privileges", "--no-healthcheck", "--pids-limit=256",
                         "--tmpfs", "/tmp:rw,noexec,nosuid,nodev,size=128m,mode=1777",
                         "--tmpfs", "/work:rw,exec,nosuid,nodev,size=192m,uid=10001,gid=10001,mode=0700",
                         "--env", "HOME=/tmp", "--env", "TOKIO_WORKER_THREADS=2",
                         "--mount", f"type=bind,src={src},dst=/input-raft-elf,readonly",
                         "--entrypoint", "python", image["Id"], "-c", START)
            lab.require(re.fullmatch("[0-9a-f]{64}", cid), "invalid container ID")
            ids.append(cid)
            info = json.loads(docker("container", "inspect", cid))[0]
            networks = info["NetworkSettings"]["Networks"]
            lab.require(info["Config"]["Labels"].get(LABEL) == tag and list(networks) == [name]
                        and networks[name]["NetworkID"] == net
                        and not info["HostConfig"].get("PortBindings")
                        and not any((info["NetworkSettings"].get("Ports") or {}).values()),
                        "unexpected network or published port")
            ready = ("import os,time\nfor _ in range(200):\n"
                     " if os.path.exists('/work/lab-ready'): break\n time.sleep(.1)\n"
                     "else: raise RuntimeError('copy timed out')\n")
            docker("exec", cid, "python", "-c", ready)
            version = docker("exec", cid, BIN, "--version")
            lab.require(version.startswith("AIngle Cortex v"), "unexpected Córtex version")
            addresses.append((cid, networks[name]["IPAddress"]))
            evidence["containers"].append({"id": cid, "voter": i, "version": version,
                                           "address": networks[name]["IPAddress"]})
        args.local, args.ssh_config, args.power_cycle = None, None, False
        args.raft_port, args.api_port = 17440, 17441
        result = lab.exercise(args, addresses, BIN, records, session_type=Container)
        lab.require(all(h["binary"] == digest for h in result["hosts"].values()), "ELF mismatch")
        result["isolation"] = evidence
    finally:
        failures = []
        for cid in reversed(ids):
            try:
                info = json.loads(docker("container", "inspect", cid))[0]
                lab.require(info["Id"] == cid and info["Config"]["Labels"].get(LABEL) == tag,
                            "refusing to remove unrelated container")
                docker("rm", "-f", cid)
            except Exception:
                failures.append(cid)
        if net:
            try:
                info = json.loads(docker("network", "inspect", net))[0]
                lab.require(info["Id"] == net and info["Labels"].get(LABEL) == tag,
                            "refusing to remove unrelated network")
                docker("network", "rm", net)
            except Exception:
                failures.append(net)
        lab.require(not failures, f"manual lab cleanup needed: {failures}")
    evidence["cleaned_up"] = True
    lab.save_report(args.out, result, records)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--image", required=True, help="Local Linux/amd64 image with Python and Córtex runtime libraries")
    parser.add_argument("--binary", type=Path)
    parser.add_argument("--out", type=Path)
    parser.add_argument("--openssl", default=shutil.which("openssl") or
                        (r"C:\Program Files\Git\usr\bin\openssl.exe" if os.name == "nt" else "openssl"))
    parser.add_argument("--check", action="store_true", help="inspect only, create nothing")
    run(parser.parse_args())
