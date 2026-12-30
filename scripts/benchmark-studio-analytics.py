#!/usr/bin/env python3
# Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
# SPDX-License-Identifier: Apache-2.0 OR Commercial

"""Time four authenticated Studio analytics reads on disposable signed RDF."""

import argparse
import hashlib
import json
import sys
import tempfile
from pathlib import Path
from time import perf_counter as clock


def run(api):
    from identity import digest, operations
    from test_identity import enroll
    from workspace import fact

    private, actor = enroll(api, "analyst")
    head = api.tip()

    def commit(rows, remove):
        nonlocal head
        message = digest(api.history.key, head, actor, operations(rows, remove))
        head = api.call(
            "studio/revision",
            {
                "actor": dict(actor, signature=list(private.sign(message))),
                "base": head,
                "insert": rows,
                "remove": [row["id"] for row in remove],
            },
        )
        assert api.tip() == head

    def query(analysis, target):
        start = clock()
        result = api.call(
            "studio/temporal",
            {
                "op": "analytics",
                "base": head,
                "target": target,
                "predicates": ["urn:link"],
                "analysis": analysis,
            },
        )
        ms = round(1000 * (clock() - start), 3)
        assert result["base"] == head and result["target"] == target
        assert result["native"] and result["signer"] == api.history.key
        assert result["predicates"] == ["urn:link"] and result["vertices"] == 10_000
        assert result["algorithm"] == analysis["algorithm"]
        return result, ms

    def name(i):
        return f"urn:n:{i:05d}"

    rows = [
        fact(name(i), "urn:link", {"node": name(i // 100 * 100 + (i + step) % 100)})
        for i in range(10_000)
        for step in (1, 7)
    ]
    commit(rows, [])
    before = head
    path = {"algorithm": "shortest_path", "source": name(0), "destination": name(14)}
    route, cold_ms = query(path, before)
    assert route["edges"] == route["assertions"] == 20_000
    assert route["distance"] == 2 and route["steps"][0]["object"] == {"node": name(7)}
    assert all(step["origin"] == before for step in route["steps"])
    print(
        json.dumps(
            {"kind": "cold_path", "ms": cold_ms, "vertices": 10000, "edges": 20000}
        )
    )
    for sample in range(5):
        times = {}
        for op in ("pagerank", "components", "communities", "shortest_path"):
            analysis = path if op == "shortest_path" else {"algorithm": op}
            result, times[op] = query(analysis, before)
            assert result["edges"] == 20_000
            if op == "pagerank":
                assert len(result["ranks"]) == 20 and result["truncated"]
                assert all(
                    abs(row["score"] - 0.0001) < 1e-12 for row in result["ranks"]
                )
            elif op == "components":
                assert result["total"] == 100
                assert all(part["vertices"] == 100 for part in result["components"])
            elif op == "communities":
                assert result["total"] >= 100 and result["iterations"] <= 20
                assert all(
                    part["members"][0] == part["representative"]
                    for part in result["communities"]
                )
            else:
                assert result == route
        print(json.dumps({"kind": "warm", "sample": sample, "ms": times}))
    commit([], [route["steps"][0]])
    current, _ = query(path, head)
    historical, _ = query(path, before)
    assert current["distance"] == 8 and current["edges"] == 19_999
    assert historical["steps"] == route["steps"]
    assert api.call("studio/verified-tip") == head
    print(json.dumps({"kind": "verified", "historical_hops": 2, "current_hops": 8}))


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("binary", type=Path)
    parser.add_argument("studio_tools", type=Path)
    args = parser.parse_args()
    if not __debug__:
        parser.error("Enable Python assertions")
    sys.path.insert(0, str(args.studio_tools.resolve(strict=True)))
    from test_revisions import port
    from workspace import editable_node

    binary = args.binary.resolve(strict=True)
    with binary.open("rb") as source:
        print(json.dumps({"sha256": hashlib.file_digest(source, "sha256").hexdigest()}))
    with (
        tempfile.TemporaryDirectory() as folder,
        editable_node(binary, Path(folder), port()) as api,
    ):
        run(api)


if __name__ == "__main__":
    main()
