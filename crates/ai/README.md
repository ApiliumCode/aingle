<p align="center">
  <img src="https://raw.githubusercontent.com/ApiliumCode/aingle/main/assets/aingle.svg" alt="AIngle" width="112" height="112"/>
</p>

<p align="center">
  <strong>The Semantic Infrastructure for Intelligent Applications</strong>
</p>

<p align="center">
  <em>Enabling enterprises to build secure, scalable, and intelligent distributed systems</em>
</p>

<p align="center">
  <a href="https://github.com/ApiliumCode/aingle/actions/workflows/ci.yml"><img src="https://github.com/ApiliumCode/aingle/actions/workflows/ci.yml/badge.svg" alt="Build Status"></a>
  <a href="../../LICENSE-APACHE"><img src="https://img.shields.io/badge/License-Apache--2.0-blue.svg" alt="Apache-2.0"></a>
  <a href="https://www.rust-lang.org/"><img src="https://img.shields.io/badge/rust-1.70%2B-orange.svg" alt="Rust"></a>
</p>

# AIngle bundle tools

Build the standalone CLI from the repository root. Both commands operate on
local files and preserve the existing bundle format.

```sh
cargo run --locked --manifest-path crates/ai/Cargo.toml --bin ai -- app --help
cargo run --locked --manifest-path crates/ai/Cargo.toml --bin ai -- saf --help
```

The 0.6 conductor and its sandbox have been retired. Use
[Córtex](../aingle_cortex/WITNESSES.md) for graph services and witness groups.
Bundle commands do not migrate or start a conductor.
