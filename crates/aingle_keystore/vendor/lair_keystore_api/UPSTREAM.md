# lair_keystore_api-0.9.0

Source [holochain/lair](https://github.com/holochain/lair/tree/8f3f46c43cdf5bb559cd3b6ffe03946dd49b3212/crates/lair_keystore_api) at 8f3f46c43cdf5bb559cd3b6ffe03946dd49b3212, distributed under MIT OR Apache-2.0.

Taken from the crates.io 0.9.0 archive. Omitted test targets, examples, fixture binaries and development dependencies. The local manifests use lru 0.18.2 or newer and rusqlite 0.44 to address RUSTSEC-2026-0253, RUSTSEC-2026-0459 and RUSTSEC-2026-0502. Both components use the same local API. Remove these copies once upstream ships the dependency updates.

The version generator reads Cargo’s package version directly because the surrounding workspace belongs to AIngle.

New TLS identities are self-signed. AIngle authenticates the peer leaf digest and the handshake signature. The upstream shared pseudo-CA and its public signing material are omitted. Imported certificates retain their original bytes.

The IPC test checks the certificate, private key and entry list without printing them or the server configuration.
