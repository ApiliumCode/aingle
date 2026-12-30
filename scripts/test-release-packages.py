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

    def test_binaries_include_notices_and_an_exact_source_link(self):
        workflow = (ROOT / ".github/workflows/release.yml").read_text()
        self.assertIn("aingle/archive/${GITHUB_SHA}.tar.gz", workflow)
        commands = [line.strip() for line in workflow.splitlines()
                    if line.strip().startswith(("tar -czvf", "7z a -tzip"))]
        self.assertEqual(len(commands), 4)
        for command in commands:
            for name in ("LICENSE", "NOTICE", "LICENSE-APACHE", "PATENTS", "THIRD-PARTY-NOTICES.txt", "SOURCE.txt"):
                self.assertIn(name, command.split())

    def test_distribution_requires_intact_community_notices(self):
        from check_community_licenses import check_package
        from tempfile import TemporaryDirectory
        import shutil

        with TemporaryDirectory() as work:
            crate = Path(work)
            for name in ("LICENSE", "NOTICE", "Cargo.toml"):
                shutil.copyfile(ROOT / "crates/aingle_cortex" / name, crate / name)
            check_package(crate)
            for name in ("LICENSE", "NOTICE", "Cargo.toml"):
                file = crate / name
                original = file.read_bytes()
                text = ('[package]\nlicense = "Apache-2.0"\n' if name == "Cargo.toml" else "truncated")
                file.write_text(text, encoding="utf-8")
                with self.assertRaises(ValueError):
                    check_package(crate)
                file.write_bytes(original)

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
