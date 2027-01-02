"""Fail a full TruffleHog scan on any new finding without printing secret data."""

import json
import sys
from hashlib import sha256

# Public OAuth test key, removed in favor of ephemeral keys. Match its original
# addition only. Copying the same bytes into a later commit must still fail.
COMMIT = "2db4f127709be1a06485054af1ade12219552d3b"
PATH = "crates/aingle_cortex/tests/fixtures/test_rsa_priv.pem"
DIGEST = "ec1b30b32489b4d209e1fa1fa056f5897091e87b67511d36918f5caf0cc80c1b"


def check(lines):
    clean = True
    for line in lines:
        result = json.loads(line)
        git = result["SourceMetadata"]["Data"]["Git"]
        if not (
            result["DetectorName"] == "PrivateKey"
            and result["Verified"] is False
            and git["commit"] == COMMIT
            and git["file"] == PATH
            and git["line"] == 1
            and sha256(result["Raw"].encode()).hexdigest() == DIGEST
        ):
            print(f"Review secret finding in commit {git['commit']}", file=sys.stderr)
            clean = False
    return clean


if __name__ == "__main__":
    sys.exit(0 if check(sys.stdin) else 1)
