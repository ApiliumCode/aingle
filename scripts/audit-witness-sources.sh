#!/usr/bin/env bash
# Supplemental RustSec inventory for the adapted source modules in Córtex.
# Always audit the real workspace and generated package locks separately.
set -euo pipefail
cargo audit --no-fetch --deny warnings --file - <<'INVENTORY'
version = 4

[[package]]
name = "libp2p-tcp"
version = "0.45.0"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "libp2p-quic"
version = "0.14.0"
source = "registry+https://github.com/rust-lang/crates.io-index"

[[package]]
name = "if-watch"
version = "3.2.2"
source = "registry+https://github.com/rust-lang/crates.io-index"
INVENTORY
