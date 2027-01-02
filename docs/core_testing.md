# Core testing

Run these checks from the repository root with the supported Rust toolchain.
The tests use temporary workspaces and local peers.

```sh
cargo test --locked -p aingle_graph --features dag-sign,sled-backend --lib dag::
cargo test --locked -p aingle_cortex --lib rest::witness
cargo test --locked -p aingle_quic --test peers
cargo test --locked -p aingle_cortex --lib rest::studio
cargo test --locked -p aingle_cortex --test studio_ha
```

For the offline bundle tools and SQLite stores, run the independent tests.

```sh
cargo test --locked --manifest-path crates/ai/Cargo.toml --lib
cargo test --locked --manifest-path crates/aingle_sqlite/Cargo.toml --lib
python3 scripts/check_retired_runtime.py
```

The [Wasmer workspace](../crates/aingle/vendor/README.md) exercises the guest
ABI separately. The former 0.6 conductor and its sandbox are no longer built.
Use the [witness guide](../crates/aingle_cortex/WITNESSES.md) for multi-node
enrollment and recovery checks.
