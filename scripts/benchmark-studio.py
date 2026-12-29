#!/usr/bin/env python3
# Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
# SPDX-License-Identifier: Apache-2.0 OR Commercial

"""Exercise signed edits and revision-pinned pages on a disposable Córtex node."""

import argparse
import hashlib
import json
import statistics
import sys
import tempfile
from pathlib import Path
from time import perf_counter as clock

import psutil

BATCH = 50_000
SCALES = (BATCH, 250_000, 1_000_000)
PAGE = 128
SAMPLES = 100
PER_SUBJECT = 100


def emit(**values):
    print(json.dumps(values), flush=True)


def memory(process):
    info = process.memory_info()
    return {
        "rss_MiB": round(info.rss / 2**20, 2),
        "free_MiB": round(psutil.virtual_memory().available / 2**20, 2),
        **(
            {"peak_MiB": round(info.peak_wset / 2**20, 2)}
            if hasattr(info, "peak_wset")
            else {}
        ),
    }


def run(api, maximum):
    from identity import digest, operations
    from test_identity import enroll
    from workspace import fact

    process = psutil.Process(api.proc.pid)
    private, actor = enroll(api, "bench")
    tip = api.tip()

    def commit(rows, removed):
        nonlocal tip
        message = digest(api.history.key, tip, actor, operations(rows, removed))
        tip = api.call(
            "studio/revision",
            {
                "actor": dict(actor, signature=list(private.sign(message))),
                "base": tip,
                "insert": rows,
                "remove": [r["id"] for r in removed],
            },
        )
        assert tip == api.tip()

    def frame(offset, target=None):
        page = api.call(
            "studio/temporal",
            {
                "op": "frame",
                "base": tip,
                "target": target or tip,
                "offset": offset,
                "limit": PAGE,
            },
        )
        assert page["base"] == tip and page["target"] == (target or tip)
        assert page["signer"] == api.history.key and page["native"] and page["paged"]
        return page

    assert frame(0)["total"] == 0
    elapsed = 0
    for start in range(0, maximum, BATCH):
        stats = memory(process)
        if stats["free_MiB"] < 4096 or stats["rss_MiB"] > 6144:
            emit(stop="memory_guard", n=start, **stats)
            return 2
        t = clock()
        rows = [
            fact(f"urn:lab:{i // PER_SUBJECT}", "urn:row", str(i))
            for i in range(start, start + BATCH)
        ]
        plan = api.call(
            "studio/temporal",
            {
                "op": "preview",
                "base": tip,
                "insert": rows,
                "remove": [],
            },
        )
        assert plan["add"] == rows and plan["total"] == start and not plan["duplicates"]
        del plan
        commit(rows, [])
        del rows
        committed = clock()
        page = frame(start)
        end = clock()
        n = start + BATCH
        assert page["total"] == n and page["rows"][0]["object"] == str(start)
        elapsed += end - t
        emit(
            n=n,
            kind="load",
            load_s=round(elapsed, 3),
            batch_s=round(end - t, 3),
            refresh_s=round(end - committed, 3),
            **memory(process),
        )
        if n not in SCALES:
            continue

        samples = []
        for i in range(SAMPLES):
            offset = n - PAGE if i % 2 else 0
            t = clock()
            page = frame(offset)
            samples.append(1000 * (clock() - t))
            assert page["total"] == n and page["offset"] == offset
            assert page["next"] == (None if offset else PAGE)
            assert [r["object"] for r in page["rows"]] == [
                str(j) for j in range(offset, offset + PAGE)
            ]

        before = tip
        row = page["rows"][-1]
        replacement = fact(row["subject"], row["predicate"], "edited")
        t = clock()
        preview = api.call(
            "studio/temporal",
            {
                "op": "preview",
                "base": tip,
                "insert": [replacement],
                "remove": [row["id"]],
            },
        )
        assert (
            preview["add"] == [replacement] and preview["remove"][0]["id"] == row["id"]
        )
        commit([replacement], preview["remove"])
        latest = frame(n - PAGE)
        edit_ms = 1000 * (clock() - t)
        assert latest["total"] == n and latest["rows"][-1]["object"] == "edited"
        assert frame(n - PAGE, before)["rows"][-1] == row
        commit(
            [fact(row["subject"], row["predicate"], row["object"])],
            [latest["rows"][-1]],
        )
        assert frame(n - PAGE)["rows"][-1]["object"] == row["object"]
        emit(
            n=n,
            kind="measure",
            load_s=round(elapsed, 3),
            p50_ms=round(statistics.median(samples), 3),
            p95_ms=round(sorted(samples)[94], 3),
            edit_ms=round(edit_ms, 3),
            history=True,
            **memory(process),
        )
    return 0


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "binary", type=Path, help="Local aingle-cortex release executable"
    )
    parser.add_argument(
        "studio_tools", type=Path, help="Trusted aingle-studio/tools checkout"
    )
    parser.add_argument("--rows", type=int, choices=SCALES, default=BATCH)
    args = parser.parse_args()
    if not __debug__:
        parser.error("Run with Python assertions enabled")
    sys.path.insert(0, str(args.studio_tools.resolve(strict=True)))
    from test_revisions import port
    from workspace import editable_node

    with args.binary.open("rb") as binary:
        sha256 = hashlib.file_digest(binary, "sha256").hexdigest()
    emit(
        sha256=sha256, page=PAGE, samples=SAMPLES, batch=BATCH, per_subject=PER_SUBJECT
    )
    with (
        tempfile.TemporaryDirectory() as folder,
        editable_node(args.binary, Path(folder), port()) as api,
    ):
        return run(api, args.rows)


if __name__ == "__main__":
    sys.exit(main())
