"""Regression checks for the 0.17 publication set and packaged dependency floors."""
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts"))


class ReleasePackages(unittest.TestCase):
    def test_release_and_preflight_ship_the_same_dependency_closure(self):
        for workflow in ("release", "cortex-package"):
            source = (ROOT / ".github/workflows" / f"{workflow}.yml").read_text()
            self.assertIn('RELEASE_PACKAGES: "-p aingle_graph -p aingle_logic -p aingle_raft -p aingle_cortex"', source)
            self.assertIn("scripts/check_cortex_package.py", source)
            self.assertIn("cargo publish --locked $RELEASE_PACKAGES", source)
            self.assertNotIn("cargo publish --locked -p aingle_cortex", source)

    def test_archive_cannot_lower_or_override_a_dependency(self):
        from check_cortex_package import check_dependency
        locked = [{"name": "aingle_raft", "version": "0.13.0"}]
        correct = {"version": "0.13.0"}
        check_dependency("aingle_raft", "0.13.0", correct, locked)
        for dependency, packages in (
            ({"version": "0.11.0"}, locked),
            (dict(correct, path="../raft"), locked),
            (dict(correct, git="file:///tmp/raft"), locked),
            (correct, []),
            (correct, locked + [{"name": "aingle_raft", "version": "0.11.0"}]),
        ):
            with self.assertRaises(ValueError):
                check_dependency("aingle_raft", "0.13.0", dependency, packages)


if __name__ == "__main__":
    unittest.main()
