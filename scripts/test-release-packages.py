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


    def test_extract_only_regular_files_in_fresh_package(self):
        import io
        import tarfile
        from tempfile import TemporaryDirectory
        from check_cortex_package import unpack_crate

        def archive(folder, names):
            path = folder / "test.crate"
            with tarfile.open(path, "w:gz") as tar:
                for name in names:
                    info = tarfile.TarInfo(name)
                    if name.endswith("/link"):
                        info.type = tarfile.SYMTYPE
                        info.linkname = "../outside"
                    else:
                        info.size = 4
                    tar.addfile(info, io.BytesIO(b"data"))
            return path

        with TemporaryDirectory() as work:
            folder = Path(work)
            first = "pkg/src/lib.rs"
            for bad in ["elsewhere/file", "pkg/../outside", "pkg/link",
                        "pkg/C:/outside", r"pkg/..\outside", "pkg//file", "/pkg/file",
                        first, "pkg/SRC/lib.rs", "pkg/src", "pkg/aux.txt"]:
                with self.subTest(bad=bad), self.assertRaises(ValueError):
                    unpack_crate(archive(folder, [first, bad]), folder, "pkg")
                self.assertFalse((folder / "pkg").exists())
            valid = archive(folder, [first])
            unpack_crate(valid, folder, "pkg")
            self.assertEqual((folder / first).read_bytes(), b"data")
            with self.assertRaises(FileExistsError):
                unpack_crate(valid, folder, "pkg")


if __name__ == "__main__":
    unittest.main()
