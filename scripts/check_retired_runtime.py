"""Check tracked Rust dependency graphs, including standalone tooling."""

from pathlib import Path
import subprocess
import sys
import tempfile
import tomllib

ROOT = Path(__file__).resolve().parents[1]
RETIRED = {
    "aingle", "aingle_cli_sandbox", "aingle_p2p", "aingle_conductor_api",
    "aingle_cascade", "aingle_state",
}


def check():
    tracked = subprocess.check_output(
        ["git", "ls-files", "-z", "--", "*Cargo.toml", "*Cargo.lock"], cwd=ROOT
    ).decode().split("\0")
    for name in filter(None, tracked):
        path = ROOT / name
        manifest = tomllib.loads(path.read_text(encoding="utf-8"))
        packages = manifest.get("package", [])
        if isinstance(packages, dict):
            packages = [packages]
        for package in packages:
            crate = package["name"]
            if crate in RETIRED or crate.startswith("kitsune_"):
                raise SystemExit(f"{name} reintroduces {crate}")
        if path.name == "Cargo.toml":
            for section in ("dependencies", "dev-dependencies", "build-dependencies"):
                for dep in manifest.get(section, {}).values():
                    if isinstance(dep, dict) and "path" in dep:
                        target = path.parent / dep["path"] / "Cargo.toml"
                        if not target.is_file():
                            raise SystemExit(f"Unresolved path in {name}: {target}")


def check_bundles(cli):
    """Exercise offline pack and unpack without launching a node."""
    with tempfile.TemporaryDirectory() as work:
        root = Path(work)
        for command, ext in (("saf", "saf"), ("app", "happ")):
            directory = root / command
            args = [cli, command]
            subprocess.run(args + ["init", directory], input=b"smoke\n\n", check=True, timeout=15)
            if command == "app":
                bundled = directory / "path/to/my/safbundle.saf"
                bundled.parent.mkdir(parents=True)
                bundled.write_bytes((root / "saf/smoke.saf").read_bytes())
            subprocess.run(args + ["pack", directory], check=True, timeout=15)
            subprocess.run(args + ["unpack", directory / f"smoke.{ext}"], check=True, timeout=15)
            original = directory / f"{ext}.yaml"
            if original.read_bytes() != (directory / "smoke" / original.name).read_bytes():
                raise SystemExit(f"Changed {command} manifest")
        if (root / "app/smoke/path/to/my/safbundle.saf").read_bytes() != bundled.read_bytes():
            raise SystemExit("Changed embedded SAF bundle")
        result = subprocess.run([cli, "saf", "init", root / "empty"], input=b"", timeout=5,
                                stdout=subprocess.DEVNULL, stderr=subprocess.PIPE)
        if result.returncode == 0 or b"input closed" not in result.stderr:
            raise SystemExit("Missing required manifest input was not rejected")


if __name__ == "__main__":
    check()
    if len(sys.argv) > 1:
        check_bundles(Path(sys.argv[1]).resolve(strict=True))
