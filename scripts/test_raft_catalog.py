# Copyright 2019-2027 Apilium Technologies OÜ. All rights reserved.
# SPDX-License-Identifier: MPL-2.0
"""Offline tests for the disposable catalog lab. Run with Python's unittest."""

from copy import deepcopy
import json
from pathlib import Path
import tempfile
import unittest

from cryptography.exceptions import InvalidSignature

import raft_catalog as catalog


class CatalogTests(unittest.TestCase):
    def setUp(self):
        self.before = [dict(count=1_000_000, signer=f"{i+1:064x}", tip=f"{i+201:064x}")
                       for i in range(100)]
        self.after = deepcopy(self.before)
        self.after[99]["tip"] = "f"*64
        self.entries, self.key, self.old, self.new = catalog.sign(self.before, self.after)

    def prepare(self):
        return catalog.prepare(self.entries, self.key, self.old, self.new, 99)

    def test_round_trip_preserves_two_receipts_and_explicit_scope(self):
        doc, records = self.prepare()
        self.assertEqual([r["hash"] for r in records], [catalog.GENESIS, self.old, self.new])
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp)/"manifest.json"
            path.write_text(catalog.encode(doc))
            replay, summary = catalog.load_manifest(path)
            self.assertEqual(replay, records)
            self.assertEqual(summary["replicated_entries"], 200)
            self.assertEqual(summary["total"], 100_000_000)
            self.assertEqual(summary["new"], "f"*64)
            doc["catalog"]["old"] = "b"*64
            path.write_text(catalog.encode(doc))
            with self.assertRaises(ValueError):
                catalog.load_manifest(path)

    def test_pins_signature_and_canonical_payload(self):
        for field in ("key", "old", "new"):
            with self.subTest(field=field):
                original = getattr(self, field)
                setattr(self, field, "0"*64)
                with self.assertRaises(ValueError):
                    self.prepare()
                setattr(self, field, original)
        proof = self.entries[1]["verification"]
        canonical = proof["canonical"]
        canonical["payload_json"] += " "
        with self.assertRaises(ValueError):
            self.prepare()
        canonical["payload_json"] = canonical["payload_json"][:-1]
        proof["signature"] = "0"*128
        with self.assertRaises(InvalidSignature):
            self.prepare()

    def test_independent_author_check_even_for_a_valid_node_signature(self):
        node = catalog.Ed25519PrivateKey.generate()
        signer = node.public_key().public_bytes(catalog.Encoding.Raw, catalog.PublicFormat.Raw).hex()
        # The original user signed under a different node key.
        c = self.entries[0]["verification"]["canonical"]
        value = catalog.receipt(c, signer, node.sign(catalog.digest(c)).hex())
        with self.assertRaises(InvalidSignature):
            catalog.verify_snapshot(value, signer, value["hash"], 1, catalog.GENESIS)

    def test_only_one_head_changes_under_the_same_writer(self):
        for slot, field in [(1, "tip"), (99, "signer")]:
            parts = deepcopy(self.after)
            parts[slot][field] = "d"*64
            with self.assertRaises(ValueError):
                catalog.prepare(*catalog.sign(self.before, parts), 99)
        with self.assertRaises(ValueError):
            catalog.prepare(*catalog.sign(self.before, self.before), 99)

    def test_input_order_counts_and_distinct_signers(self):
        for change in [dict(slot=1), dict(count=True), dict(count=999_999),
                       dict(signer=self.before[1]["signer"])]:
            parts = deepcopy(self.before)
            parts[0].update(change)
            with self.assertRaises(ValueError):
                catalog.normalize(dict(parts=parts))


if __name__ == "__main__":
    unittest.main()
