# aingle-observability 0.1.0

Source [ApiliumCode/observability](https://github.com/ApiliumCode/observability/tree/d2f21b872b7973ffcd479a8a83ffaabbb1415aee), MIT.
The crates.io archive has SHA-256 `a08c3edaef0d75240b73fb33d8509b01fa7dd5043424c6b07e550a2b26d39fa3`.

This copy uses time for local flamegraph timestamps, falling back to UTC if
the local offset is unavailable. Windows filenames use hyphens in place of
colons. The existing tracing-subscriber JSON output is unchanged.

Unused private formatters, visitor and wire types, their dependencies, examples
and the upstream lockfile are omitted. Channel tests use Tokio 1 and the
published crate's library name. Remove this copy once the published library
ships without chrono.
