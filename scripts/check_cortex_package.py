"""Validate the actual registry archives before applying local test overrides."""

import argparse
import shutil
import tarfile
import tomllib
from pathlib import Path, PureWindowsPath

from check_community_licenses import check_package

ROOT = Path(__file__).resolve().parents[1]
DEPS = ("aingle_graph", "aingle_wal", "aingle_logic", "aingle_raft")
CORTEX = "aingle_cortex"
LOCAL = ("aingle_graph", "aingle_logic", "aingle_raft")


def check_dependency(name, version, dependency, packages):
    resolved = [p["version"] for p in packages if p["name"] == name]
    if (dependency.get("version") != version or resolved != [version]
            or any(key in dependency for key in ("path", "git", "registry", "registry-index"))):
        raise ValueError(f"Expected published {name} {version}, resolved {resolved}")


def read(path):
    with path.open("rb") as stream:
        return tomllib.load(stream)


def unpack_crate(path, destination, stem):
    """Validate all names before creating the private, previously absent tree."""
    files, directories = {}, set()
    with tarfile.open(path, "r:gz") as archive:
        for member in archive:
            parts = member.name.split("/")
            if (not member.isfile() or len(parts) < 2 or parts[0] != stem
                    or any(part in {"", ".", ".."} or "\\" in part or ":" in part
                           or part.endswith((" ", "."))
                           or PureWindowsPath(part).is_reserved() for part in parts)):
                raise ValueError(f"Unexpected member in {stem}")
            key = tuple(part.casefold() for part in parts)
            parents = [key[:i] for i in range(1, len(key))]
            if key in files or key in directories or any(parent in files for parent in parents):
                raise ValueError(f"Conflicting member in {stem}")
            directories.update(parents)
            files[key] = (member, parts)
        if not files:
            raise ValueError(f"Empty archive for {stem}")
        (destination / stem).mkdir(mode=0o700)
        for member, parts in files.values():
            target = destination.joinpath(*parts)
            target.parent.mkdir(parents=True, exist_ok=True)
            with archive.extractfile(member) as source, target.open("xb") as output:
                shutil.copyfileobj(source, output)


def prepare(directory, destination):
    versions = {}
    for name in (*DEPS, CORTEX):
        version = read(ROOT / "crates" / name / "Cargo.toml")["package"]["version"]
        versions[name] = version
        if name == "aingle_wal":  # Already published. Validate registry resolution below.
            continue
        stem = f"{name}-{version}"
        paths = [root / f"{stem}.crate" for root in directory]
        found = [path for path in paths if path.is_file()]
        if not found or any(p.read_bytes() != found[0].read_bytes() for p in found[1:]):
            raise ValueError(f"Missing or conflicting archives for {stem}")
        unpack_crate(found[0], destination, stem)
        unpacked = destination / stem
        check_package(unpacked)
        manifest = read(unpacked / "Cargo.toml")
        packages = read(unpacked / "Cargo.lock")["package"]
        if (manifest["package"]["name"], manifest["package"]["version"]) != (name, version):
            raise ValueError(f"Incorrect package identity for {stem}")
        if any(p["name"] == "paste" for p in packages):
            raise ValueError(f"Unexpected paste dependency in {stem}")
        dependencies = {
            CORTEX: DEPS,
            "aingle_raft": ("aingle_graph", "aingle_wal"),
            "aingle_logic": ("aingle_graph",),
        }
        for required in dependencies.get(name, ()):
            check_dependency(required, versions[required], manifest["dependencies"][required], packages)
    # Patches apply only to the extracted test copy, never to shipping archives.
    config = destination / f"{CORTEX}-{versions[CORTEX]}" / ".cargo"
    config.mkdir(exist_ok=True)
    with (config / "config.toml").open("x", encoding="utf-8") as output:
        print("[patch.crates-io]", file=output)
        for name in LOCAL:
            print(f'{name} = {{ path = "../{name}-{versions[name]}" }}', file=output)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("destination", type=Path)
    parser.add_argument("archives", type=Path, nargs="+")
    args = parser.parse_args()
    args.destination.mkdir(parents=True, exist_ok=False)
    prepare(args.archives, args.destination)
