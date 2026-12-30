"""Generate the Rust distribution notices from the exact locked release inputs."""

import argparse
import hashlib
import json
from pathlib import Path
import subprocess

ROOT = Path(__file__).resolve().parents[1]
OUT = ROOT / "THIRD-PARTY-NOTICES.txt"
EXTRA = ROOT / "scripts" / "upstream-notices"
LIBP2P = "https://github.com/libp2p/rust-libp2p"
# These exact published packages and their source revisions declare MIT
# without a license file or copyright line. Do not invent a copyright owner.
MANIFEST_ONLY = {("base256emoji", "1.0.2"), ("base45", "3.2.0"), ("futures-bounded", "0.3.1")}
LABELS = ("LICENSE", "LICENCE", "COPYING", "COPYRIGHT", "NOTICE", "UNLICENSE",
          "PATENTS", "THIRD_PARTY", "THIRD-PARTY")


def read(path):
    return path.read_text(encoding="utf-8-sig").strip()


def documents(crate):
    directory = Path(crate["manifest_path"]).parent
    for path in sorted(directory.rglob("*"), key=lambda p: p.relative_to(directory).as_posix()):
        if not path.name.upper().startswith(LABELS) or not path.is_file():
            continue
        if path.suffix.lower() not in ("", ".md", ".txt", ".rst", ".httprouter"):
            continue
        if path.is_symlink() or not path.resolve().is_relative_to(directory.resolve()):
            raise ValueError(f"Unexpected license path in {crate['name']}")
        yield read(path)


def supplement(crate):
    directory = Path(crate["manifest_path"]).parent
    name = crate["name"]
    # Prefer the Apache option when the crate explicitly offers it.
    if "Apache-2.0" in crate["license"] and " AND " not in crate["license"]:
        return read(ROOT / "LICENSE-APACHE")
    if crate["license"] != "MIT":
        raise ValueError(f"Review missing license in {name}")
    if (name, crate["version"]) in MANIFEST_ONLY:
        terms = read(EXTRA / "libp2p.txt").split("Permission is hereby granted", 1)[1]
        return "MIT License\n\nPermission is hereby granted" + terms
    if crate["repository"] == LIBP2P:
        owners = set()
        for source in directory.rglob("*.rs"):
            for line in read(source).splitlines()[:9]:
                if line.startswith("// Copyright "):
                    owners.add(line[3:])
        return "\n".join(sorted(owners)) + "\n\n" + read(EXTRA / "libp2p.txt")
    return read(EXTRA / (name + ".txt"))


def render():
    data = json.loads(subprocess.check_output([
        "cargo", "metadata", "--locked", "--format-version", "1",
        "--features", "aingle_cortex/mcp-oauth,aingle_minimal/rest,aingle_minimal/quic",
    ], cwd=ROOT))
    packages = [p for p in data["packages"] if p["source"]]
    texts = {}
    lines = [
        "AIngle Community | Rust dependency notices",
        "",
        "This inventory covers the locked release workspace, including build tools,",
        "tests and platform-specific packages. Individual binaries use a subset.",
        "The bracketed numbers refer to the notices below. Each package retains",
        "its own terms. Source archives including the original manifests are at",
        "https://static.crates.io/crates/NAME/NAME-VERSION.crate",
        "Replace NAME and VERSION with the values in the first two columns.",
        "For packages declaring MIT without an attribution in the original",
        "archive or repository, the MIT terms are reproduced without inventing",
        "a copyright notice. Additional license sources are recorded in",
        "scripts/upstream-notices/README.md in the matching engine source.",
        "",
    ]
    for crate in sorted(packages, key=lambda p: (p["name"], p["version"])):
        if crate["source"] != "registry+https://github.com/rust-lang/crates.io-index":
            raise ValueError(f"Review source for {crate['name']}")
        refs = set()
        for text in list(documents(crate)) or [supplement(crate)]:
            if not text.strip():
                raise ValueError(f"Empty notice in {crate['name']}")
            text = "\n".join(line.rstrip() for line in text.strip().splitlines())
            # Equivalent whitespace layouts share a single original text.
            key = hashlib.sha256(" ".join(text.split()).encode()).digest()
            index, _ = texts.setdefault(key, (len(texts) + 1, text))
            refs.add(index)
        reference = ", ".join(str(i) for i in sorted(refs))
        lines.append(f"{crate['name']} {crate['version']}  {crate['license']}  [{reference}]")
    for number, text in texts.values():
        lines.extend(["", f"--- [{number}] ---", "", text])
    return "\n".join(lines) + "\n"


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--check", action="store_true")
    args = parser.parse_args()
    rendered = render()
    if args.check:
        if OUT.read_text(encoding="utf-8") != rendered:
            raise SystemExit("Run python3 scripts/package_notices.py and review the notice changes.")
    else:
        OUT.write_bytes(rendered.encode())
    print("Verified Rust notices" if args.check else f"Wrote {OUT.name}")
