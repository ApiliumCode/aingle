"""Regression tests for the one retired OAuth fixture in the repository history."""

import io
import json
import unittest
from unittest.mock import patch

import check_secret_history as scan


class SecretHistoryTests(unittest.TestCase):
    def setUp(self):
        self.git = {"commit": scan.COMMIT, "file": scan.PATH, "line": 1}
        self.row = {"DetectorName": "PrivateKey", "SourceMetadata": {"Data": {"Git": self.git}},
                    "Raw": "sample", "Verified": False}

    def check(self):
        with patch("sys.stderr", new_callable=io.StringIO) as errors:
            result = scan.check(io.StringIO(json.dumps(self.row) + "\n"))
            self.assertNotIn("sample", errors.getvalue())
            return result

    def test_strict_scope(self):
        self.assertFalse(self.check())
        with patch.object(scan, "DIGEST", scan.sha256(b"sample").hexdigest()):
            self.assertTrue(self.check())
            for key, value in (("commit", "new"), ("file", "other"), ("line", 2)):
                with patch.dict(self.git, {key: value}):
                    self.assertFalse(self.check())
            self.row["Verified"] = True
            self.assertFalse(self.check())

    def test_empty_or_invalid(self):
        self.assertTrue(scan.check(io.StringIO("")))
        with self.assertRaises(ValueError):
            scan.check(io.StringIO("{"))


if __name__ == "__main__":
    unittest.main()
