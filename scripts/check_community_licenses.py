"""Check Community scope and the notices shipped to source recipients."""

import hashlib
import subprocess
from pathlib import Path
import tomllib

ROOT = Path(__file__).resolve().parents[1]
# Mozilla's plain-text MPL 2.0, with LF line endings.
MPL_SHA256 = "fab3dd6bdab226f1c08630b1dd917e11fcb4ec5e1e020e2c16f83a0a13863e85"


def read(path):
    return path.read_text(encoding="utf-8")


def check_package(directory):
    package = tomllib.loads(read(directory / "Cargo.toml"))["package"]
    if package.get("license") != "MPL-2.0":
        raise ValueError(f"{directory} must declare MPL-2.0")
    license_text = read(directory / "LICENSE")
    if hashlib.sha256(license_text.encode()).hexdigest() != MPL_SHA256:
        raise ValueError(f"{directory} must include the complete MPL 2.0")
    if read(directory / "NOTICE") != read(ROOT / "NOTICE"):
        raise ValueError(f"Stale Community notice in {directory}")


def main():
    workspace = tomllib.loads(read(ROOT / "Cargo.toml"))["workspace"]
    if hashlib.sha256(read(ROOT / "LICENSE").encode()).hexdigest() != MPL_SHA256:
        raise ValueError("Check the root MPL 2.0 against Mozilla's official text")
    tracked = subprocess.check_output(
        ["git", "ls-files", "-z", "--", "*.rs"], cwd=ROOT
    ).decode().split("\0")
    notices = read(ROOT / "NOTICE")
    for package in tomllib.loads(read(ROOT / "Cargo.lock"))["package"]:
        if package["name"] == "option-ext" and f'option-ext-{package["version"]}.crate' not in notices:
            raise ValueError("Update the option-ext MPL source link in the notices")
    for member in workspace["members"]:
        directory = ROOT / member
        if member.startswith("examples/"):
            if tomllib.loads(read(directory / "Cargo.toml"))["package"]["license"] != "Apache-2.0":
                raise ValueError(f"Examples retain Apache-2.0 in {directory}")
            continue
        check_package(directory)
        for name in tracked:
            if not name.startswith(member + "/"):
                continue
            source = ROOT / name
            relative = source.relative_to(directory)
            if "vendor" in relative.parts:
                continue
            if member == "crates/aingle_cortex" and relative.parts[:2] == ("src", "transport"):
                if relative.parts[2] in {"tcp", "quic", "if_watch"}:
                    text = read(source)
                    notice = ("SPDX-License-Identifier: Apache-2.0" if relative.parts[2] == "if_watch"
                              else "Permission is hereby granted, free of charge")
                    # Upstream hole_punching.rs uses the parent module's MIT notice.
                    if relative.as_posix() == "src/transport/quic/hole_punching.rs":
                        text += read(source.parent / "mod.rs")
                    if notice not in text or "SPDX-License-Identifier: MPL-2.0" in text:
                        raise ValueError(f"Check upstream notices in {source}")
                    continue
            if "// SPDX-License-Identifier: MPL-2.0" not in read(source).splitlines()[:5]:
                raise ValueError(f"Check license scope of {source}")
    print("Community manifests, source headers and distribution notices verified.")


if __name__ == "__main__":
    main()
