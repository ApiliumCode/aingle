#!/usr/bin/env python3
# Copyright 2019-2027 Apilium Technologies OÜ. All rights reserved.
# SPDX-License-Identifier: MPL-2.0
"""Create or verify two public Studio catalog revisions for the Raft lab.

Only catalog entries are replicated. The operator supplies independently
verified heads and counts. No private key files or partition data are read.
"""

import argparse
from datetime import datetime, timezone
import hashlib
import json
from pathlib import Path
import re

from blake3 import blake3
from cryptography.hazmat.primitives.asymmetric.ed25519 import Ed25519PrivateKey, Ed25519PublicKey
from cryptography.hazmat.primitives.serialization import Encoding, PublicFormat

FORMAT = "aingle-raft-catalog-v1"
GENESIS = "62cd75661097e291421d94694d7ba662c84d368f1f2342d20049fa6a04176b2c"
PREFIX = "urn:aingle:collection:v1:"
HEX = re.compile(r"[0-9a-f]{64}")
SPEC = dict(spec="aingle-dag-action-v1", hash_alg="blake3-256", signature_alg="ed25519",
            signed_message="action_hash_bytes")
MAX_BYTES = 2 * 1024**2


def check(ok, message):
    if not ok:
        raise ValueError(message)


def encode(value):
    return json.dumps(value, separators=(",", ":"), ensure_ascii=False, allow_nan=False)


def unique(items):
    result = dict(items)
    check(len(result) == len(items), "duplicate JSON field")
    return result


def read(path):
    with path.open("rb") as f:
        data = f.read(MAX_BYTES + 1)
    check(len(data) <= MAX_BYTES, "input exceeds 2 MiB")
    return json.loads(data, object_pairs_hook=unique), hashlib.sha256(data).hexdigest()


def normalize(value):
    entries = value["parts"] if isinstance(value, dict) else value
    check(isinstance(entries, list) and len(entries) == 100, "expected 100 ordered partitions")
    parts = []
    for i, p in enumerate(entries):
        slot = p.get("slot", i)
        check(type(slot) is int and slot == i, "misordered partition")
        check(HEX.fullmatch(p["signer"]) and HEX.fullmatch(p["tip"]), "bad partition key or tip")
        check(type(p["count"]) is int and 0 < p["count"] <= 10_000_000, "bad partition size")
        # Sorted keys match the content-addressed Studio collection format.
        parts.append(dict(count=p["count"], signer=p["signer"], tip=p["tip"]))
    check(len({p["signer"] for p in parts}) == len(parts), "duplicate partition signer")
    check(sum(p["count"] for p in parts) == 100_000_000, "expected 100 million catalogued facts")
    return parts


def rows(parts):
    digest = blake3(encode(parts).encode()).hexdigest()
    return [dict(subject=f"{PREFIX}{digest}:slot:{i}", predicate=PREFIX+"partition", object=encode(p))
            for i, p in enumerate(parts)]


def challenge(signer, parent, account, key, op):
    check(re.fullmatch(r"[a-zA-Z0-9._@-]{1,80}", account) and HEX.fullmatch(key) and key != signer,
          "invalid catalog author")
    ops = blake3(encode([op]).encode()).hexdigest()
    return blake3("\n".join(("aingle-user-v1", signer, parent, account, key, ops)).encode()).digest()


def canonical(parent, seq, stamp, op, actor):
    account = actor["account"]
    proof = dict(account=account, key=actor["key"], signature=actor["signature"])
    custom = dict(payload_type="aingle-user-v1", payload_summary=account, payload=proof, subject=None)
    payload = {"Batch": {"ops": [op, {"Custom": custom}]}}
    return dict(parents=[parent], author_json=encode({"Named": "user:"+account}), seq=seq,
                timestamp_rfc3339=stamp, payload_json=encode(payload))


def digest(c):
    def size(n):
        return n.to_bytes(8, "little")

    def field(s):
        raw = s.encode()
        return size(len(raw)) + raw

    return blake3(size(1) + bytes.fromhex(c["parents"][0]) + field(c["author_json"]) +
                  size(c["seq"]) + c["timestamp_rfc3339"].encode() + field(c["payload_json"])).digest()


def receipt(c, signer, signature):
    verification = dict(**SPEC, signature=signature, public_key=signer, key_id=signer,
                        public_key_source="local_node_key", canonical=c, procedure=[])
    return dict(hash=digest(c).hex(), parents=c["parents"], author="<"+json.loads(c["author_json"])["Named"]+">",
                seq=c["seq"], timestamp=c["timestamp_rfc3339"], payload_type="batch", payload_summary="2 ops",
                signed=True, signature_status="signed", content_hash=None, verification=verification)


def sign(before, after):
    # Short-lived, separate node and author credentials. Serialize only public evidence.
    node, user = Ed25519PrivateKey.generate(), Ed25519PrivateKey.generate()
    signer, key = [k.public_key().public_bytes(Encoding.Raw, PublicFormat.Raw).hex() for k in (node, user)]
    account = "catalog-lab"
    parent = GENESIS
    snapshots = []
    for seq, parts in enumerate((before, after), 1):
        op = {"TripleInsert": {"triples": rows(parts)}}
        proof = user.sign(challenge(signer, parent, account, key, op))
        actor = dict(account=account, key=key, signature=list(proof))
        c = canonical(parent, seq, datetime.now(timezone.utc).isoformat(timespec="seconds"), op, actor)
        entry = receipt(c, signer, node.sign(digest(c)).hex())
        snapshots.append(entry)
        parent = entry["hash"]
    return snapshots, signer, snapshots[0]["hash"], snapshots[1]["hash"]


def verify_snapshot(entry, signer, pin, seq, parent):
    v = entry["verification"]
    c = v["canonical"]
    check(HEX.fullmatch(signer) and HEX.fullmatch(pin) and v["public_key"] == v["key_id"] == signer
          and all(v[k] == value for k, value in SPEC.items()) and entry["signed"] is True
          and entry["signature_status"] == "signed" and entry["hash"] == pin == digest(c).hex()
          and entry["parents"] == c["parents"] == [parent] and type(entry["seq"]) is int
          and entry["seq"] == c["seq"] == seq and entry["timestamp"] == c["timestamp_rfc3339"],
          "wrong catalog signer, parent, sequence or digest")
    check(re.fullmatch(r"[0-9a-f]{128}", v["signature"]), "invalid signature encoding")
    Ed25519PublicKey.from_public_bytes(bytes.fromhex(signer)).verify(
        bytes.fromhex(v["signature"]), bytes.fromhex(pin))
    stamp = entry["timestamp"]
    check(re.fullmatch(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(?:\.(?:\d{3}){1,3})?\+00:00", stamp),
          "expected canonical UTC timestamp")
    datetime.strptime(stamp[:19], "%Y-%m-%dT%H:%M:%S")
    op, custom = json.loads(c["payload_json"], object_pairs_hook=unique)["Batch"]["ops"]
    actor = custom["Custom"]["payload"]
    parts = normalize([json.loads(r["object"], object_pairs_hook=unique) for r in op["TripleInsert"]["triples"]])
    expected = {"TripleInsert": {"triples": rows(parts)}}
    check(c == canonical(parent, seq, stamp, expected, actor) and entry["author"] == "<user:"+actor["account"]+">",
          "noncanonical catalog rows or user proof")
    message = challenge(signer, parent, actor["account"], actor["key"], expected)
    check(len(actor["signature"]) == 64 and all(type(n) is int and 0 <= n < 256 for n in actor["signature"]),
          "invalid user signature encoding")
    Ed25519PublicKey.from_public_bytes(bytes.fromhex(actor["key"])).verify(bytes(actor["signature"]), message)
    action = dict(author=json.loads(c["author_json"]), parents=[list(bytes.fromhex(parent))],
                  payload=json.loads(c["payload_json"]), seq=seq, signature=list(bytes.fromhex(v["signature"])),
                  timestamp=stamp.removesuffix("+00:00")+"Z")
    record = dict(action=action, format="aingle-studio-action-v1", hash=pin, signer=signer)
    return parts, record, receipt(c, signer, v["signature"])


def prepare(snapshots, signer, first, last, slot):
    check(type(slot) is int and 0 <= slot < 100 and len(snapshots) == 2, "expected one changed slot")
    before, initial, a = verify_snapshot(snapshots[0], signer, first, 1, GENESIS)
    after, updated, b = verify_snapshot(snapshots[1], signer, last, 2, first)
    check([i for i in range(100) if before[i] != after[i]] == [slot]
          and before[slot]["count"] == after[slot]["count"]
          and before[slot]["signer"] == after[slot]["signer"], "expected a single replacement under the same writer")
    summary = dict(key=signer, pin=first, updated=last, total=100_000_000, parts=100,
                   slot=slot, old=before[slot]["tip"], new=after[slot]["tip"])
    genesis = dict(action=dict(author={"Named": "aingle:system"}, parents=[], seq=0, signature=None,
                               payload={"Genesis": {"description": "Migration from v0.5.0", "triple_count": 0}},
                               timestamp="1970-01-01T00:00:00Z"),
                   format="aingle-studio-action-v1", hash=GENESIS, signer=signer)
    return dict(format=FORMAT, catalog=summary, snapshots=[a, b]), [genesis, initial, updated]


def load_manifest(path):
    doc, sha = read(path)
    c = doc["catalog"]
    normalized, records = prepare(doc["snapshots"], c["key"], c["pin"], c["updated"], c["slot"])
    check(doc == normalized, "unexpected manifest fields or summary")
    return records, dict(**c, manifest_sha256=sha, replicated_entries=200)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    modes = parser.add_subparsers(dest="mode", required=True)
    for name in ("sign", "pack"):
        mode = modes.add_parser(name)
        for arg in ("before", "after", "out"):
            mode.add_argument("--"+arg, required=True, type=Path)
        mode.add_argument("--slot", type=int, default=99)
        if name == "pack":
            for arg in ("key", "pin", "updated"):
                mode.add_argument("--"+arg, required=True)
    args = parser.parse_args()
    before, after = read(args.before)[0], read(args.after)[0]
    if args.mode == "sign":
        inputs = sign(normalize(before), normalize(after))
    else:
        inputs = ([before, after], args.key, args.pin, args.updated)
    doc, _ = prepare(*inputs, args.slot)
    args.out.mkdir(mode=0o700, parents=True, exist_ok=False)
    for name, value in zip(("snapshot", "updated", "result", "manifest"),
                           [*doc["snapshots"], doc["catalog"], doc]):
        (args.out/(name+".json")).write_bytes((encode(value)+"\n").encode())
    print(encode(load_manifest(args.out/"manifest.json")[1]))


if __name__ == "__main__":
    main()
