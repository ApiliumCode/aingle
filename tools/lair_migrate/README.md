# Migrating the standalone conductor keystore

This tool is for the historical conductor using a **Lair 0.0.11**
directory with `db_key` and `store.sqlite`. The 13 published AIngle packages
do not need this step. Leave graph files, WALs and existing signatures alone.

## Before running

1. Stop the old conductor and Lair cleanly. Keep a complete backup of the
   original directory. A nonempty WAL or rollback journal must be checkpointed
   by the old service before copying. The tool refuses an incomplete snapshot.
2. Choose a **new**, private directory under an existing, trusted parent.
   On Windows restrict the parent ACL to the service account. On Unix the
   tool creates the destination with mode 0700. Use a short local path for
   Unix sockets. Do not move the destination after migration. The Lair
   configuration contains absolute paths.
3. Build from the repository root with Rust 1.97, a C compiler and Perl for
   vendored OpenSSL. On Windows use MSVC and native Perl.

```sh
cargo build --locked --release --manifest-path tools/lair_migrate/Cargo.toml --workspace --bins
tools/lair_migrate/target/release/aingle-lair-migrate OLD_DIR NEW_DIR
```

The program prompts for the old passphrase and twice for the new one, with
echo disabled. Use a terminal. No passphrase belongs on the command line.
The source is opened in immutable read-only mode. The default expects SQLCipher.
The original 0.0.11 Windows build linked plain SQLite. Only for such a trusted
backup, put `--windows-plaintext` before `OLD_DIR`. The passphrase must still
authenticate the original `db_key`. It cannot authenticate the contents of an
unencrypted database. Restrict access to all old copies accordingly.
The destination always uses SQLCipher. Its first 32 header bytes remain
readable by design, while schema and data require the store key. Unknown records, invalid key pairs, duplicate
identities and unrecognized formats stop the import.

## Verify and switch over

The importer reopens the destination and checks signatures, X25519 key pairs,
certificate digests and private key matches. It writes
`lair-keystore-config.yaml` last and never overwrites an existing destination.
If interrupted, preserve the old directory and retry into another new path.
A partial directory without a config is unusable.

Start the matching Lair 0.9 service from this workspace.

```sh
tools/lair_migrate/target/release/lair-keystore --lair-root NEW_DIR server
```

Set `keystore_path` in the conductor configuration to that directory or its
configuration file. Keep `use_dangerous_test_keystore` disabled. Use the
interactive prompt or inject a client authenticated through
`connect_lair_keystore_from_config` in an embedding application. Legacy
password-in-YAML and Unix socket prompt settings are rejected by the
interactive conductor. Confirm that existing identities work before
retiring the old service.

- Ed25519 keys become non-exportable native seeds identified by their original
  public keys. The first TLS entry keeps the network identity and later
  certificates retain distinct tags.
- Raw X25519 secrets cannot be reinterpreted as Lair seeds. If present they
  are stored in `aingle-legacy-x25519-v1.box`, authenticated and encrypted by
  a dedicated non-exportable key in Lair. The limit is 16,384 key pairs.
  **Back up the whole new directory together**. A missing, altered or
  unrelated collection prevents connection. New keys are native.
- To roll back, stop the new conductor and service and restore the old
  binaries and original directory. New keys created since cutover are
  confined to the new store. Preserve both directories.

## Tests

```sh
cargo test --locked --manifest-path tools/lair_migrate/Cargo.toml -p aingle-lair-migrate
cargo audit --deny warnings --file tools/lair_migrate/Cargo.lock
```
