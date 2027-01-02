# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased] - 0.18.0

- Pair Córtex 0.18.0 with aingle_graph 0.11.5, aingle_logic 0.11.2 and aingle_raft 0.13.1.

- Let private Studio standbys prefetch the local applied journal and verify signed increments before promotion. Authoritative Raft reads still require a majority.

- Route signed RDF subject lookups to their owning partitions and verify the full response offline with [separate read credentials](crates/aingle_cortex/examples/shard_build/README.md).
- Exercise voter recovery, writer failover and automatic rejoin over mutual TLS on three Linux hosts or an isolated container network.

- Let a returning enrolled Studio voter verify its state against both live peers and recover only when behind. See [recovery modes](crates/aingle_raft/STUDIO_RECOVERY.md).
- Rank inbound and outbound links, locate strongly connected groups and explain mutual class and property equivalence on a pinned revision.
- Restrict signed edits by destination, apply explicit denials across roles and log the policy digest for committed revisions. See [writer policy v2](docs/studio-policy.md).
- Retire the legacy 0.6 conductor, sandbox and Kitsune discovery stack. Keep the standalone Wasmer adapter, SAF and hApp packaging and signed DAG. Use WSS for remote WebRTC signaling.
- Run the node benchmark directly and distinguish failures from successful measurements in CI.

## [0.17.0] - 2026-12-30

Córtex 0.17.0 uses aingle_graph 0.11.4, aingle_logic 0.11.1, aingle_raft 0.13.0 and the published aingle_wal 0.9.0.

- License Community product sources under MPL 2.0. Independent Enterprise modules and services use separate commercial agreements. Earlier distributions keep their original terms.
- Stream single-predicate projections from the immutable PSO index. Use shard endpoints for grouped IRI bounds and retain string length statistics across language tags.
- Add a grouped HTTP benchmark mode with a new curl process per request and signed registration checks.
- Support up to ten million live facts in the Studio writer with compact revision indexes and sequential verification during recovery.
- Allow a returning enrolled Raft voter to request a verified checkpoint from both peers on startup. See [eligibility and limits](crates/aingle_raft/STUDIO_RECOVERY.md).
- Analyze a pinned revision with PageRank, weak components, community detection and directed shortest paths. Trace supported RDFS and OWL deductions to signed premises without asserting the result.
- Verify contributions from subject-partitioned native snapshots before combining distributed counts. Reject incomplete responses and invalid or ambiguous aggregate requests.

## [0.16.0] - 2026-12-30

Córtex 0.16.0 ships with aingle_graph 0.11.3, aingle_wal 0.9.0 and aingle_raft 0.12.0.

### Added

- Compact Raft segments offline and replace a permanently fenced voter from two agreeing survivors. Revalidate the complete signed history and keep unresolved reservations.
- Authenticate local Studio checkpoints against the voter identity and durable journal. Replay committed changes after the checkpoint while retaining the complete signed history and any unresolved signing reservation.
- Serve bounded pages of signed records after a quorum read to limit recovery response sizes.
- Run one dedicated Córtex voter per host for the Enterprise Studio journal. Three fixed voters replicate signed revisions and refuse promotion with an unresolved signing reservation. Requires aingle_raft 0.12.0 and aingle_wal 0.9.0.
- Pair the private Studio writer with a second Sled volume. Verify both histories and recover an interrupted commit from the signed suffix before serving requests.
- Expose authenticated standby health and reject missing, replaced, older or divergent paired histories. The standby never receives the signing seed.
- Replay a historical impact query on an isolated public-key restore. All other temporal operations remain unavailable there.

## [0.15.0] - 2026-12-29

Córtex 0.15.0 verifies producer events and cross-source approvals in the
signed Studio history. This release also includes aingle_minimal 0.11.1.

### Added

- Validate project signing roles at commit time, including revocation between preview and commit. Existing predicate policies remain in force.
- Require a separate signed approval before linking entities across producers and preserve that approval as immutable evidence.
- Reserve signed Connect events in the editable Studio projection. Verify the producer against configured keys and the exact RDF mapping before the existing signed commit.
- Add bounded native memory and dependency lookups at a verified revision. Corrections are separate events.
- Apply exact object filters before pagination in triple listings and accept returned named subjects and predicates as filters.

### Security

- Limit object filters to 64 KiB and accept only scalar values or a single named node as typed filters.
- Require tiny_http 0.12.2 for the optional minimal-node REST server (RUSTSEC-2026-0729 and RUSTSEC-2026-0730).

## [0.14.0] - 2026-12-28

Córtex 0.14.0 requires aingle_graph 0.11.2. The graph update checks each
signed revision in reverse order without retaining the entire history in memory.

### Added

- Export and restore signed Studio histories one action at a time and
  verify the live state on restart without creating a replacement signing key.
- Page signed Studio revisions by insertion order or subject in Córtex.
  Preview inserts and removals against the same revision before signing.
  See [native projection and benchmarks](docs/studio-projection.md).

## [0.13.1] - 2026-12-28

**Córtex registry package.** This patch applies to `aingle_cortex`.
The Studio image and the 0.13.0 release archives remain unchanged.

### Fixed

- Keep the default TCP, QUIC and relay transports available to registry
  consumers without a workspace override or the unmaintained paste macro.
- Audit the generated archive, a fresh resolution and the bundled transport
  sources before publishing. Exercise authenticated TCP and QUIC connections
  and signed witness receipts through an encrypted relay.

## [0.13.0] - 2026-12-27

**Signed history and federated queries.** Inspect the origin of a relationship
across revisions and query selected subjects shared by independent Córtex
nodes. Each owner controls which revision a peer can read and for how long.

### Added

- Plan connected federated joins over up to six triple patterns. Batch
  reads of selected subjects and return the source of each matched edge.
- Share one signed subject revision with an authorized libp2p peer for up
  to 15 minutes. Evaluate bounded SPARQL joins over independent revisions
  and keep the original DAGs unchanged.
- Read historical pages and compare signed Studio revisions in Córtex.
  Trace a fact through assertions and retractions, and check its membership
  in the original RDF snapshot independently of the workspace.

### Security and distribution

- Reject JWTs when the verifier has no configured key. Check both witness
  transports and audit generated registry archives independently.
- Keep the Córtex crate on hold while the registry dependency graph contains
  the unmaintained paste macro (RUSTSEC-2024-0436). The locked source and
  binary builds use the pinned if-watch revision.

## [0.12.0] - 2026-12-26

**Signed graph revisions and native RDF exploration.** Córtex can query a
read-only RDF index together with a verified workspace revision. Each edit
appends a signed action to the semantic DAG. The original index stays intact.

### Added
- Explore subjects, predicates and objects through bounded native queries,
  two-hop SELECT patterns and configurable RDF paths.
- Bind edits to user signatures, enforce writer grants and replay verified
  history. Pin the revision when reading a combined view.
- Collect signed checkpoints from optional Córtex witnesses. Operators
  control membership and discovery over local networks or libp2p.

### Operations
- [Mount a verified projection](https://github.com/ApiliumCode/aingle/blob/v0.12.0/docs/studio-projection.md)
  and [configure writer grants](https://github.com/ApiliumCode/aingle/blob/v0.12.0/docs/studio-policy.md).
- [Witness receipts](https://github.com/ApiliumCode/aingle/blob/v0.12.0/crates/aingle_cortex/WITNESSES.md)
  attest to revision history. Keep separate backups of graph data and keys.
- Use the Córtex binaries below or build from the signed tag with `--locked`.
  The registry release covers `aingle_graph 0.11.1` and `aingle_quic 0.10.1`.
  Publication of `aingle_cortex 0.12.0` on crates.io is deferred until the
  registry dependency graph clears RUSTSEC-2024-0436 without a workspace patch.

## [0.11.0] - 2026-12-22

**Compatible DAG timestamps and authenticated runtimes.** AIngle now uses
`aingle_time::Timestamp` across the semantic DAG. Existing signatures,
timestamps and graph records remain readable without rewriting data.
The standalone conductor moves to Lair 0.9 and Wasmer 7.6. Operators can
migrate legacy identities offline before switching services.

### Breaking changes
- The standalone legacy conductor now connects to Lair 0.9 over IPC.
  [Migrate a Lair 0.0.11 store](https://github.com/ApiliumCode/aingle/blob/v0.11.0/tools/lair_migrate/README.md)
  into a separate directory before starting the new service. Existing
  signing, TLS and raw X25519 identities are preserved. This migration
  does not apply to the graph storage used by the 13 release packages.
- Replace `chrono::DateTime<Utc>` with `aingle_time::Timestamp` across the
  graph, WAL, proofs and Córtex. Use `Timestamp::now()`, parse RFC 3339 with
  `str::parse` and use `aingle_time::Duration` for arithmetic.
  Stored timestamps still use `Z`. The DAG v1 and WAL hash inputs retain
  `+00:00` and the original fractional precision. Existing data needs no
  timestamp rewrite. GraphQL keeps the `DateTime` scalar.
- Update the cluster implementation to OpenRaft 0.10.2. The HTTP transport
  keeps the existing snapshot identifiers and append response format.
  A write with an uncertain outcome now returns HTTP 409. Verify the
  committed state before retrying.

### Changed
- Run the [standalone conductor](https://github.com/ApiliumCode/aingle/blob/v0.11.0/crates/aingle/vendor/README.md) with Wasmer
  7.6 and Rust 1.99. The release workspace still supports Rust 1.91.
  Windows uses V8. The native backend supports metering on Linux.
- Require a fresh per-connection proof before registering a Kitsune Direct
  control socket. Use `bind_control_handle()` on the running instance.
- Build and verify ESP32, ESP32-C3 and ESP32-S3 application images against
  the large single-app layout. On Xtensa, match bindgen to the GCC ABI.
- Move the standalone conductor tools to Clap 4 and maintained YAML parsing.
  Use `-H` or `--hash` with `register-saf`. The `-h` flag displays help.
- Run WebRTC signaling on smol. ESP32 BLE uses esp32-nimble 0.13 and
  heapless 0.9.4. The BLE firmware uses a volatile, bounded store without
  SQLite and selects the large single-app layout on 4 MiB boards.
  Firmware workspaces need the temporary build-time patch
  shown in the ESP32 example until the upstream macro drops Chrono.
- Preserve existing graph records with grovedb-bincode and the pinned
  hydra-sled fork. The public storage feature remains `sled-backend`.
- Run local E5 embeddings directly with Morpheme and ONNX Runtime. Keep
  the existing model layout, prefixes, batching and normalized mean pooling.
  A failed ONNX Runtime load is reported once per process. Correct the
  shared library path and restart before retrying.
  The unused Candle feature names remain available for compatibility.
- Standalone Wasm guests and SQLite write MessagePack unit variants in
  the 0.14 map format and read both map and string representations.
- Audit all tracked lockfiles in CI and before release without
  advisory exceptions. Standalone QUIC and proxy manifests now select
  the Rustls ring provider without inheriting a parent workspace. The
  legacy proxy waits for peer verification before writing application data.
- Upgrade Git bindings in the Deep Context example and include its
  standalone lockfile in the dependency audit.
- Build the historical conductor, sandbox, state and Kitsune tools
  separately from the 13 crates published with this release.

### Security
- Keep private certificate paths and local chat usernames out of proxy
  console output. Check Lair credentials without logging them.
- Generate fresh nonces for messages sent with migrated keys. Read the
  original nonce from each stored message when opening it.
- Córtex validates Raft votes, log continuity and snapshot metadata before
  handing requests to OpenRaft. Malformed RPCs return a generic client error.
  Snapshot transfers share a bounded pool per server and accept identical
  retries without overwriting previously received bytes.
- MCP OAuth requires HTTPS for signing key discovery, including redirects.
  Configure an HTTPS JWKS endpoint before upgrading an OAuth-enabled server.
- CI and security workflows request read-only repository contents.
- The visualization client logs event names as data. Ingestion tests keep
  excluded paths out of failure messages. The compliance example keeps
  account counts in the report and omits them from console output.
- Authentication, DTLS and commitment tests generate fresh inputs per test
  while retaining deterministic comparisons within each test.

## [0.10.0] - 2026-12-21

**Signed RDF indexes and authenticated replication.** Córtex can serve
an immutable RDF projection and record its identity in a single signed
action in the semantic DAG. Readers can verify that receipt offline and
reuse one HTTP connection across queries. Raft and QUIC peers now verify
each other's certificates.

### Upgrade notes
- Raft over HTTP now requires TLS outside loopback. Provide `--cluster-tls`,
  `--cluster-tls-ca`, `--cluster-tls-cert` and `--cluster-tls-key` on every
  node. Use a private CA and a dual-purpose certificate with the advertised
  IP in its SAN. The shared REST listener uses HTTPS. Only cluster RPCs
  and membership changes require client certificates. Library callers
  should set `ClusterConfig::tls_ca` and use `HttpRaftRpcSender::from_config`.
- QUIC peers now require mutual TLS. Provision each node with PEM paths in
  `AINGLE_QUIC_CA`, `AINGLE_QUIC_CERT` and `AINGLE_QUIC_KEY`. Use a private CA
  and a leaf certificate valid for client and server authentication, with an
  IP subject alternative name matching the destination. Upgrade all peers
  together. Standalone REST deployments need no QUIC credentials.
- The optional `bulletproofs` feature now uses Bulletproofs+ with AIngle's
  Pedersen commitments. The prover must reissue legacy range proofs from
  the original value and opening. Preserve historical DAG records and link
  replacement proofs as new actions. The format marker is `AIBP+` version 1.
- Keep previously exported range proofs private if they contain an opening.
  Public proof verification works without it. Applications that need to
  verify a specific value must keep the opening separately on the prover.

### Added
- A folder ending in `-archived` or named `_out-of-scope` takes its whole
  subtree out of search and retrieval. The files and signed history remain
  intact. Rename the folder back to include its notes again.
- Córtex can mount a read-only RDF projection by digest, record a signed
  registration in the semantic DAG and stream SELECT results over HTTP.
- The graph index maintains subject multiplicities for unrestricted star
  counts. Scoped queries retain input filtering before aggregation.
- The native `IndexClient` verifies the signed DAG receipt and reuses pooled
  HTTP connections. Each SELECT identifies the projection and DAG action.
  The server exposes the receipt under `/api/v1/indexes/{digest}/provenance`.
  Use `--verify-index-proof` to check it offline against a trusted public key.
- The DBLP driver measures all 105 queries with persistent HTTP or a
  connection-close control, checking headers, transfer counts and SHA-256.

### Fixed
- SPARQL evaluates joins, aggregates, ordering and graph construction against
  the native graph. Unsupported dataset overrides fail explicitly.

### Security
- Raft and cluster joins validate server certificates and IPs against the
  configured CA. Internal routes require a trusted client certificate in
  TLS mode. Redirects to the leader preserve HTTPS. The server no longer
  generates fallback identities.
- Córtex P2P and Minimal QUIC require authenticated peers, a valid certificate
  chain and a matching application protocol. Missing credentials fail startup.
- Updated the MCP, JWT, TLS, QUIC and SQLite dependencies and the optional
  machine learning stack. The standalone SQLite crate now imports storage
  types without linking the networking stack. Removed the RSA audit exception.
- WebRTC uses the smol driver and the ring provider. The range proof
  library and the node use curve25519-dalek 5.1 (RUSTSEC-2026-0620).
- Dropped the unused Wasmer compiler and its transitive ruzstd dependency
  (RUSTSEC-2026-0344). Native contract execution and the runtime feature
  remain available. Attached WASM bytes are stored as metadata.
- Mounted projections use separate credentials and bounded streaming. The
  node verifies the expected digest before registering or serving an index.
- Range proofs keep the private opening local. Public JSON, binary records
  and debug output omit the secret. Readers discard embedded openings.

## [0.9.1] - 2026-08-01

### Changed
- **A grounded verdict now corroborates itself with the question's own words.**
  `groundedness` tells a caller how much confidence a retrieval deserves, and it
  earned that from semantic similarity alone. Similarity is a strong signal for
  what a passage is *about* — it finds the note that answers a question phrased
  in words the note never uses, which is most of the value of a semantic index —
  but with sentence embedders the scores of same-corpus text sit in a narrow
  band, so it ranks candidates well and separates populations poorly. A result is
  now `grounded` when the passages are semantically close **and** at least 60% of
  the question's content words are present in them. On a 24-question labelled
  set the verdict goes from agreeing with retrieval quality about two thirds of
  the time to agreeing nearly always. What no longer clears the higher bar
  becomes `weak`: the same passages are returned and the evidence is reported as
  thin, so nothing is withheld — only the confidence attached to it changes.
  Terms split on Unicode alphanumerics, so accented and non-Latin questions keep
  their words whole; matching is by substring, so an inflected form corroborates
  without a per-language stemmer; a question made only of function words abstains
  and leaves the decision to similarity alone.

  A cross-encoder that scores whether a passage *answers* a question is the
  stronger form of the same idea. This is the part of it that needs no model, no
  download and no added latency.

## [0.8.0] - 2026-07-28

### Added
- **Tasks and an agenda, read out of the notes themselves.** Checkbox tasks are
  extracted as graph facts with their dates, recurring tasks are recognized as
  recurring, and `aingle_tasks` / `aingle_agenda` expose both over MCP. Re-ingest
  reconciles task nodes by diff rather than replacing them, so a task keeps its
  identity across edits.
- **Flashcards as signed graph facts**, with sticky card identifiers that
  survive a rewrite of the surrounding note.
- **Signed note editing over MCP.** `aingle_edit_note`, tag and folder tools, and
  `aingle_propose_note`, which stages external content into a review inbox
  instead of writing it straight into a vault.
- **Client-side signature verification.** A caller can verify a DAG action's
  signature itself rather than taking the server's word for it.
- **Provenance on every verdict.** A proof publishes what it rests on, and says
  so explicitly when it rests on nothing.
- **One access table for every MCP tool call**, so what a connected client may
  reach is declared in a single place rather than per tool.

### Changed
- **Path-targeted ingest.** Saving one file re-reads that file instead of the
  whole vault, and ingestion is confined to the configured root with bounded
  memory. `.trash` is skipped.
- **Extracted prose is neutralized without flattening its structure**, so an
  indexed document keeps its shape while carrying no markup into the graph.
- The engine is described in its own terms throughout its documentation.

## [0.7.5] - 2026-07-13

### Added
- **Multiple named MCP credentials.** The MCP-over-HTTP auth middleware now
  accepts a live SET of bearer tokens (`AppState::set_mcp_tokens` /
  `mcp_tokens_snapshot`), so a host can hand each connected client its own
  credential and revoke one without severing the others. The single-token API
  remains as a convenience wrapper; an empty set fails closed.

## [0.7.4] - 2026-07-13

### Fixed
- **Windows: dynamic ONNX runtime paths are normalized before loading.** An
  extended-length (`\\?\`-prefixed) `ORT_DYLIB_PATH` — the form produced by path
  canonicalization on Windows — made the runtime's initialization block
  indefinitely instead of loading or failing. The path is now normalized before
  the loader sees it, so hosts that resolve resources via canonicalized paths
  get a working semantic engine instead of a silent hang.

### Added
- **`HashEmbedder::with_dimensions(n)`** — the lexical embedder can now be built
  at any dimension (identity `hash-lexical-<n>`), so a host can keep serving
  lexical retrieval at the same index shape when a neural model is unavailable,
  and the identity-based migration re-embeds automatically once it returns. The
  64-dimension scheme is byte-compatible with every existing index.

### Changed
- **Bounded embedding sub-batches.** Batch embedding now runs in fixed-size
  sub-batches instead of one model invocation sized by the whole input. An
  unbounded batch made peak memory and lock latency proportional to the largest
  document ever indexed (a multi-megabyte document produced multi-gigabyte
  runtime arenas and blocked interactive queries for minutes). Sub-batching
  keeps memory flat, reduces padding waste, and lets queries interleave with a
  long-running index; results are identical.
- **Neural inference leaves CPU headroom.** ONNX intra-op threads are capped at
  half the logical cores (min 2, max 8) instead of saturating every core, so a
  bulk index no longer freezes an average machine; throughput stays close to
  peak (≈ the physical-core count).
- **Smallest-files-first indexing.** A full (re-)index embeds files in
  ascending size order, so the bulk of a corpus becomes searchable within the
  first minutes and multi-megabyte outliers grind at the end, instead of one
  giant file early in walk order stalling visible progress near 0%.

## [0.7.3] - 2026-07-13

### Changed
- **Embedding survives a transient model fault without bricking the session.** A
  neural embedding call that failed (an ONNX runtime fault, a pathological input)
  used to panic and poison the model lock, so every later embedding — queries and
  ingest alike — panicked too, taking the whole session's semantic layer down and,
  during startup, silently aborting the boot task. A failed single embedding now
  degrades softly to a neutral vector and the model lock recovers from poisoning,
  so one bad call can no longer disable retrieval for the rest of the run. The
  index-integrity guarantees from 0.7.2 are unchanged.

## [0.7.2] - 2026-07-11

### Changed
- **Cortex index integrity keyed on embedder identity, not just dimension.** A
  persisted semantic index is now reused only when the active embedder shares the
  exact model fingerprint (`Embedder::identity`) that produced it, not merely the
  same vector dimension. Previously an index could be reused after a
  same-dimension model change (a model swap, a version bump, or a placeholder
  captured before the real model finished loading), silently degrading retrieval
  relevance until a manual rebuild. The index now migrates (re-embeds) exactly
  when the model provenance changes, at any vault size.

### Added
- `Embedder::identity()` — a stable model fingerprint (default derived from the
  dimension) that Cortex persists as an `embedder.id` sidecar and uses to decide
  index reuse. `HashEmbedder` and `NeuralEmbedder` report distinct identities.
- `AppState::reconcile_embedder_identity()` — reconciles a persisted index against
  the real embedder once a deferred/placeholder embedder is replaced by the loaded
  model, re-embedding only when the provenance differs (or is unverifiable).
- `AppState::force_reindex_reset()` — an explicit, unconditional rebuild trigger.
- An `index_stale` signal on grounded retrieval and note-context, so a placeholder
  index reports honestly instead of looking like an empty vault.

### Fixed
- The Ineru snapshot and identity sidecar are never persisted while the embedder
  is a not-yet-loaded placeholder, so a launch can no longer load a placeholder
  index as if it were valid.

## [0.4.0] - 2026-03-09

### Changed
- Rename `titans_memory` crate to `ineru` — Ineru neural-inspired memory system
- Rename `hope_agents` crate to `kaneru` — Kaneru multi-agent execution system
- Rename `TitansMemory` → `IneruMemory`, `TitansConfig` → `IneruConfig`
- Rename `HopeAgent` → `KaneruAgent`, `HopeConfig` → `KaneruConfig`
- Move `crate::titans` module to `crate::ineru` in `aingle_ai`
- Move `crate::hope` module to `crate::kaneru` in `aingle_ai`
- Bump all main crate versions to 0.4.0 (unified version scheme)
- Update all internal dependency version specs to match
- Standardize copyright headers and license metadata across all crates

## [0.1.0] - 2024-12-17

### Technical Requirements
- Rust Edition: 2021
- MSRV (Minimum Supported Rust Version): 1.89
- License: Apache-2.0

### Added

#### Core Infrastructure
- `aingle` - Main conductor and runtime based on distributed P2P architecture
- `aingle_minimal` - Ultra-light IoT node (<1MB RAM) with CoAP transport
- `aingle_p2p` - P2P networking via Kitsune protocol (QUIC/WebRTC)
- `aingle_sqlite` - SQLite storage backend
- `aingle_state` - State management for conductors

#### Semantic Graph & Logic
- `aingle_graph` - Native semantic triple store with SPO/POS/OSP indexes
  - RDF import/export (Turtle, N-Triples)
  - Multiple backends (Sled, RocksDB, SQLite, Memory)
  - Pattern matching queries
- `aingle_logic` - Prolog-style rule engine for Proof-of-Logic validation
  - Forward and backward chaining
  - Contradiction detection
  - Temporal rules support

#### Smart Contracts & Privacy
- `aingle_contracts` - Smart contracts DSL with WASM runtime
  - Builder pattern for contract definitions
  - Gas metering and execution context
  - Event emission and state change tracking
- `aingle_zk` - Zero-knowledge proofs
  - Pedersen commitments
  - Range proofs (Bulletproofs)
  - Merkle proofs for set membership
  - Anonymous credentials

#### AI & Machine Learning
- `aingle_ai` - AI integration layer (Ineru architecture)
- `ineru` - Ineru neural-inspired memory system (STM/LTM)
- `kaneru` - Kaneru agent framework
  - Q-Learning
  - DQN (Deep Q-Network)
  - PPO (Proximal Policy Optimization)
  - Memory-augmented agents

#### APIs & Visualization
- `aingle_cortex` - Unified API layer
  - REST endpoints for CRUD operations
  - GraphQL with subscriptions
  - SPARQL query engine
  - JWT authentication
- `aingle_viz` - DAG visualization server
  - D3.js force-directed graph
  - Real-time WebSocket updates
  - Export to SVG/PNG

#### IoT Features
- CoAP transport protocol (UDP-based, IoT-friendly)
- Optimized gossip protocol with Bloom filters
- Token bucket rate limiting
- Priority message queues
- mDNS/DNS-SD peer discovery
- SmartNode: IoT + AI integration

#### Development Tools
- `adk` - Application Development Kit
- `adk_derive` - Procedural macros
- `ai_hash` - Hash utilities

### Security
- Cryptographic Autonomy License (CAL-1.0)
- Agent-centric data sovereignty
- Local-first architecture with selective sharing

### Project
- Developed by Apilium Technologies (Tallinn, Estonia)
- Website: https://apilium.com

### Documentation
- Comprehensive README with architecture diagrams
- API documentation via rustdoc
- Tutorial for IoT sensor applications
- DAG visualization guide

## [Unreleased]

### Planned
- BLE transport for IoT
- LoRa transport for long-range IoT
- WiFi Direct mesh networking
- Additional storage backends
- Enhanced ZK proof types
