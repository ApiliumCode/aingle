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

<p align="center">
  <a href="#enterprise-solutions">Solutions</a> •
  <a href="#key-capabilities">Capabilities</a> •
  <a href="#getting-started">Get Started</a> •
  <a href="https://apilium.com">Website</a>
</p>

---

# AIngle Keystore

This crate manages cryptographic keys and secure storage for agents and data within the AIngle network, ensuring robust security and identity management.

## Connecting to Lair

Run a Lair 0.9 service and set the conductor's `keystore_path` to its
`lair-keystore-config.yaml` or the containing directory. The interactive
connector reads the passphrase from the terminal with echo disabled and
authenticates the service using the public key in its IPC URL.

Non-interactive callers can pass a locked passphrase to
`lair_keystore::connect_lair_keystore_from_config`. For a native 0.9 store,
`lair_keystore::connect_lair_keystore` accepts its IPC URL, and
`KeystoreSender::from(client)` accepts an already authenticated Lair client.
Do not pass a passphrase in the URL or on the command line.

## Migrated stores

The connector never upgrades or initializes a database. Keep the original
store intact and use the [offline migration utility](../../tools/lair_migrate/README.md) before switching paths.
Keep the authenticated `aingle-legacy-x25519-v1.box` file with the migrated
configuration if the original store held raw X25519 keys. The configuration
connector verifies that file with the destination store and rejects a missing
or corrupted collection. Callers with an existing authenticated client can
load it explicitly using `LegacyBoxKeys::load` and
`KeystoreSender::with_legacy_box_keys`.

New keys are non-exportable native Lair seeds. Existing TLS identities use
the `aingle-network-tls` tag when present. The in-memory test keystore contains
public synthetic fixtures and must never be used for production.
