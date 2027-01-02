<p align="center">
  <img src="assets/aingle.svg" alt="AIngle(TM)" width="112" height="112"/>
</p>

<p align="center">
  <strong>The Semantic Infrastructure for Intelligent Applications</strong>
</p>

<p align="center">
  <em>Enabling enterprises to build secure, scalable, and intelligent distributed systems</em>
</p>

<p align="center">
  <a href="https://github.com/ApiliumCode/aingle/actions/workflows/ci.yml"><img src="https://github.com/ApiliumCode/aingle/actions/workflows/ci.yml/badge.svg" alt="Build Status"></a>
  <a href="./LICENSE"><img src="https://img.shields.io/badge/License-MPL--2.0-blue.svg" alt="License"></a>
  <a href="https://www.rust-lang.org/"><img src="https://img.shields.io/badge/rust-1.91%2B-orange.svg" alt="Rust"></a>
</p>

<p align="center">
  <a href="#enterprise-solutions">Solutions</a> •
  <a href="#key-capabilities">Capabilities</a> •
  <a href="#getting-started">Get Started</a> •
  <a href="https://apilium.com">Website</a>
</p>

---

## Try your first graph

**What does Station 1 measure?** Open the seven-statement sample bundled with
AIngle Studio and Córtex. Use Docker with Linux containers. The command below uses the
published image once available. For a local build, check out the matching
Studio sources beside this repository and run `docker compose -p studio018 up
--build --pull never -d` from the Studio directory instead.

```sh
docker run -d --name aingle-studio --init --read-only --cap-drop ALL --security-opt no-new-privileges --tmpfs /tmp:mode=1777,size=64m -p 127.0.0.1:48188:48188 -v aingle-studio-data:/data apilium/aingle-studio:0.18.0
```

Open [Studio on this computer](http://127.0.0.1:48188/) when the container is
healthy. Select **Station 1** under **AIngle Lab**, then **Center and explore**.
Follow `reads` to **Temperature**. Reload and try **Station 2** for **Pressure**.

[Walkthrough and troubleshooting](docs/tutorials/getting-started.md) ·
[Primera prueba en español](docs/tutorials/es/getting-started.md) ·
[Docker Hub](https://hub.docker.com/r/apilium/aingle-studio)

## Why AIngle?

Modern enterprises face a critical challenge: **legacy systems can't keep pace with the demands of IoT, real-time compliance, and intelligent automation**. Traditional databases are too slow. Blockchains are too heavy. Point solutions create silos.

**AIngle is different.**

Built from the ground up as a **Semantic DAG (Directed Acyclic Graph)**, AIngle combines the best of distributed ledgers, graph databases, and edge computing into a single, unified platform.

### The Result?

| Traditional Approach | With AIngle |
|---------------------|-------------|
| Weeks to detect compliance violations | **Real-time detection** |
| Knowledge lost when employees leave | **Captured and searchable forever** |
| IoT devices can't run complex logic | **Full intelligence at the edge** |
| Separate systems for data, logic, privacy | **One unified platform** |

---

## Enterprise Solutions

### 🔍 Deep Context — Preserve Institutional Knowledge

**The Problem:** When senior developers leave, they take critical knowledge with them. New team members see *what* the code does, but not *why* decisions were made. This creates technical debt and repeated mistakes.

**The Solution:** Deep Context captures architectural decisions, design rationale, and semantic relationships directly in your development workflow.

**Business Impact:**
- ✅ **50% faster onboarding** for new developers
- ✅ **Reduce technical debt** from uninformed decisions
- ✅ **Audit-ready** decision history
- ✅ **Searchable knowledge base** that grows with your codebase

```
"Why did we choose microservices for the payment system?"
→ Deep Context returns the original decision, alternatives considered,
  and the business context from 2 years ago.
```

[Explore Deep Context →](examples/deep_context/)

---

### 🏦 Semantic Compliance — Real-Time AML/KYC

**The Problem:** Financial institutions review customers annually. If an entity appears on a sanctions list today, it can take weeks to detect. Manual processes create compliance gaps and regulatory risk.

**The Solution:** AIngle's Semantic Compliance monitors sanctions lists in real-time, using graph analysis to detect hidden relationships and fuzzy matching to catch name variations.

**Business Impact:**
- ✅ **Instant detection** when sanctions lists change
- ✅ **Uncover hidden networks** through graph analysis
- ✅ **Reduce false positives** with semantic matching
- ✅ **Immutable audit trail** for regulatory proof

```
Traditional: Annual review → 365-day exposure window
AIngle:      Real-time sync → Minutes to detection
```

[Explore Semantic Compliance →](examples/semantic_compliance/)

---

### 📡 Edge Intelligence — IoT Without Compromise

**The Problem:** IoT devices have limited resources but need to make intelligent decisions. Cloud round-trips add latency. Connectivity isn't guaranteed. Yet you need security, coordination, and smart behavior.

**The Solution:** AIngle Minimal runs on devices with less than 1MB RAM, providing full DAG capabilities, peer-to-peer gossip, and embedded intelligence at the edge.

**Business Impact:**
- ✅ **Sub-second decisions** without cloud dependency
- ✅ **Automatic anomaly detection** on-device
- ✅ **Mesh networking** between devices
- ✅ **Zero infrastructure costs** for device-to-device communication

**Supported Protocols:** CoAP • mDNS • Gossip • DTLS

[Explore IoT Capabilities →](docs/tutorials/iot-sensor-network.md)

---

## Key Capabilities

<table>
<tr>
<td width="50%">

### 🧠 Semantic Graph Engine
Native graph database with SPARQL queries. Model complex relationships, run pattern matching, and traverse connections—all without external dependencies.

</td>
<td width="50%">

### 🔐 Zero-Knowledge Privacy
Prove facts without revealing data. Schnorr signatures, Pedersen commitments, and Bulletproofs built-in. Perfect for identity verification and confidential transactions.

</td>
</tr>
<tr>
<td width="50%">

### ⚡ Kaneru
Unified Multi-Agent Execution System. Reinforcement learning (Q-Learning, SARSA, TD) for autonomous decision-making. From anomaly detection to resource optimization.

</td>
<td width="50%">

### 🌐 Unified API Layer
One interface, three protocols. REST for simplicity, GraphQL for flexibility, SPARQL for semantic queries. The Cortex API adapts to your needs.

</td>
</tr>
<tr>
<td width="50%">

### 📜 Smart Contracts
Rust-based DSL compiled to WASM. Type-safe, sandboxed execution with deterministic results. Deploy business logic that runs anywhere.

</td>
<td width="50%">

### 📊 Real-Time Visualization
Interactive D3.js dashboard. Watch your DAG evolve in real-time. Filter, search, export, and analyze system behavior visually.

</td>
</tr>
</table>

---

## Grounded Retrieval & Provenance

AIngle includes a retrieval layer that turns a corpus of documents into
**cited, provenance-backed context** for question answering, with an explicit
signal for how well an answer is supported by the underlying sources. The intent
is *grounded* generation: a downstream language model is given only material that
can be traced back to verifiable records, rather than being trusted to recall
facts on its own.

The pipeline has three stages:

1. **Ingestion (`aingle_ingest`).** A pure, deterministic extractor maps a
   document `(path, content)` to an `Extraction` of **provenanced triples** and
   **text chunks**. Structure (headings, sections, links) is preserved as
   semantic triples in the graph, while chunks become the unit of retrieval.
   Because ingestion is deterministic, the same input always yields the same
   triples and chunks — a prerequisite for reproducible provenance.

2. **Provenance anchoring.** Each ingested unit is tied to the append-only DAG
   action that recorded it via a `provenance_anchor` — the signed hash of that
   action (see the `dag-sign` feature). This makes a retrieved chunk not just
   *findable* but *attestable*: you can point at the exact, tamper-evident record
   it came from.

3. **Grounded retrieval (`service::ground`).** A question is embedded and matched
   against the ingested chunks; the service returns a `GroundedContext`
   containing the cited chunks (with their `provenance_anchor`) and a
   **groundedness** classification:

   | groundedness | meaning |
   |--------------|---------|
   | `grounded`   | strong similarity **and** enough corroborating chunks — the answer is well supported by the sources. |
   | `weak`       | some relevant material, but below the corroboration threshold — answer with caution. |
   | `ungrounded` | no sufficiently similar source — the sources do not support an answer. |

   The groundedness signal is derived from the best match plus a minimum number
   of corroborating chunks, so a caller (or an LLM prompted with the context) can
   explicitly say when the sources *don't* support an answer instead of
   hallucinating one.

These capabilities are exposed to Model-Context-Protocol clients through three
tools (see the [MCP server](#mcp-server) section):

| Tool | Purpose |
|------|---------|
| `aingle_ingest`  | Ingest a document `(path, content)` → provenanced triples + chunks. |
| `aingle_ground`  | Answer a question with cited, provenance-backed context + a groundedness signal. |
| `aingle_sources` | List the sources that have been ingested. |

Because retrieval results carry provenance anchors into the signed DAG history,
grounded answers are **auditable**: every cited passage resolves to a verifiable
action in the ledger.

---

## Signed RDF projections

Córtex can register an immutable PSO/POS index as one signed action in the
semantic DAG. Its SELECT endpoint streams TSV and identifies the registration
on every response. The [DBLP guide](crates/aingle_cortex/examples/dblp/README.md)
covers the 105-query run, HTTP connection reuse and offline proof verification.

## QUIC in 0.10.0

For Córtex `--p2p` and Minimal with the `quic` feature, provision a separate
identity for each node. Set `AINGLE_QUIC_CA` to a PEM trust bundle for the
private network, `AINGLE_QUIC_CERT` to a leaf-first PEM certificate chain
and `AINGLE_QUIC_KEY` to the matching unencrypted PEM key. Restrict key file
permissions to the service account. Certificates must allow TLS client and
server authentication. Include the IP used by dialing peers as an IP SAN.
Use a dedicated CA for each trust domain. A trusted peer can supply its own
application node ID. The seed remains a network selector.

Roll out certificates to every peer before upgrading. Restart nodes after
rotating credentials. Both transports reject missing credentials, anonymous
clients and untrusted issuers. Córtex and Minimal use separate application
protocols. Standalone REST and the Raft HTTP transport are independent of
these QUIC settings.

## Clustering

AIngle supports multi-node clustering via Raft consensus for high availability and horizontal scalability. Writes are replicated to all nodes; reads can be served from any node with optional quorum consistency.

### Local development (three loopback nodes)

```bash
# Node 1 — bootstrap leader
aingle-cortex --port 8081 \
  --cluster --cluster-node-id 1 \
  --cluster-secret "your-secret-at-least-16-chars" \
  --cluster-wal-dir ./data/node1/wal \
  --db ./data/node1/graph.sled

# Node 2 — joins via node 1
aingle-cortex --port 8082 \
  --cluster --cluster-node-id 2 \
  --cluster-peers 127.0.0.1:8081 \
  --cluster-secret "your-secret-at-least-16-chars" \
  --cluster-wal-dir ./data/node2/wal \
  --db ./data/node2/graph.sled

# Node 3 — joins via node 1
aingle-cortex --port 8083 \
  --cluster --cluster-node-id 3 \
  --cluster-peers 127.0.0.1:8081 \
  --cluster-secret "your-secret-at-least-16-chars" \
  --cluster-wal-dir ./data/node3/wal \
  --db ./data/node3/graph.sled
```

### Raft over HTTPS

Raft requires TLS outside loopback. Provision each node with its own
unencrypted PEM key, leaf-first certificate chain and the private cluster CA
bundle. Allow both client and server authentication in the leaf certificate.
Include the advertised IP in its subject alternative names. Use a dedicated
CA because any valid client identity under it can act as a peer. If a
cluster secret is configured, peers must also present that secret.

```bash
# Bootstrap on the first host.
aingle-cortex --host 10.0.0.1 --port 8081 --cluster --cluster-node-id 1 \
  --cluster-tls --cluster-tls-ca /etc/aingle/cluster-ca.pem \
  --cluster-tls-cert /etc/aingle/node1-chain.pem \
  --cluster-tls-key /etc/aingle/node1.key \
  --cluster-wal-dir ./data/wal --db ./data/graph.sled

# Join from the second host with its own identity.
aingle-cortex --host 10.0.0.2 --port 8081 --cluster --cluster-node-id 2 \
  --cluster-peers 10.0.0.1:8081 --cluster-tls \
  --cluster-tls-ca /etc/aingle/cluster-ca.pem \
  --cluster-tls-cert /etc/aingle/node2-chain.pem \
  --cluster-tls-key /etc/aingle/node2.key \
  --cluster-wal-dir ./data/wal --db ./data/graph.sled
```

All nodes must use the same transport mode. Use concrete IP addresses in
`--host` and `--cluster-peers`. Restrict access to private keys and restart
after rotation. The REST listener also switches to HTTPS. Ordinary REST
clients need to trust the server CA. Raft RPCs, joins and departures also
require a verified client certificate. The join client accepts a single
HTTPS leader redirect to the join endpoint and verifies the new peer.
Provision every member before upgrading a cluster that used generated
certificates. QUIC identities are configured separately.

### Cluster endpoints

| Endpoint | Method | Description |
|----------|--------|-------------|
| `/api/v1/cluster/status` | GET | Node role, leader ID, current term |
| `/api/v1/cluster/members` | GET | All cluster members and their state |
| `/api/v1/cluster/join` | POST | Add a new node to the cluster |
| `/api/v1/cluster/leave` | POST | Gracefully remove a node |
| `/api/v1/cluster/wal/stats` | GET | WAL segment count and disk usage |
| `/api/v1/cluster/wal/verify` | POST | Verify WAL integrity (checksums) |

### Features

- **Raft consensus** — automatic leader election, log replication, and membership changes
- **Streaming snapshots** — 512KB chunked transfer with per-chunk ACK for large datasets
- **Write-Ahead Log** — crash-safe durability with segment rotation and integrity verification
- **Mutual TLS** — authenticated Raft RPCs and membership changes outside loopback
- **Constant-time auth** — cluster secret verified with timing-safe comparison
- **Quorum reads** — optional strong consistency for read operations

---

## Architecture

```
┌────────────────────────────────────────────────────────────────────────┐
│                         APPLICATION LAYER                               │
│   ┌──────────────┐  ┌──────────────┐  ┌──────────────┐  ┌───────────┐ │
│   │    Zomes     │  │   Contracts  │  │   Kaneru     │  │  DAG Viz  │ │
│   │   (WASM)     │  │  (Rust DSL)  │  │    (RL)      │  │  (D3.js)  │ │
│   └──────────────┘  └──────────────┘  └──────────────┘  └───────────┘ │
├────────────────────────────────────────────────────────────────────────┤
│                            API LAYER                                    │
│   ┌────────────────────────────────────────────────────────────────┐  │
│   │              Cortex API (REST • GraphQL • SPARQL)               │  │
│   └────────────────────────────────────────────────────────────────┘  │
├────────────────────────────────────────────────────────────────────────┤
│                          CORE SERVICES                                  │
│   ┌──────────────┐  ┌──────────────┐  ┌──────────────┐  ┌───────────┐ │
│   │  Semantic    │  │    Logic     │  │  ZK Proofs   │  │ Contracts │ │
│   │   Graph      │  │   Engine     │  │  (Privacy)   │  │  Runtime  │ │
│   └──────────────┘  └──────────────┘  └──────────────┘  └───────────┘ │
├────────────────────────────────────────────────────────────────────────┤
│                        CONSENSUS LAYER                                  │
│   ┌──────────────┐  ┌──────────────┐  ┌──────────────┐  ┌───────────┐ │
│   │    Raft      │  │     WAL      │  │  Streaming   │  │   TLS     │ │
│   │ (openraft)   │  │ (Durability) │  │  Snapshots   │  │  (mTLS)   │ │
│   └──────────────┘  └──────────────┘  └──────────────┘  └───────────┘ │
├────────────────────────────────────────────────────────────────────────┤
│                         NETWORK LAYER                                   │
│   ┌──────────────┐  ┌──────────────┐  ┌──────────────┐  ┌───────────┐ │
│   │    libp2p    │  │    CoAP      │  │   Gossip     │  │   mDNS    │ │
│   │  (witnesses) │  │   (IoT)      │  │ (Optimized)  │  │ Discovery │ │
│   └──────────────┘  └──────────────┘  └──────────────┘  └───────────┘ │
└────────────────────────────────────────────────────────────────────────┘
```

---

## Getting Started

### Build Córtex from source

For the visual walkthrough, [run Studio](#try-your-first-graph). For a native
Córtex binary, build from the locked workspace or use the
[release archives](https://github.com/ApiliumCode/aingle/releases).
Córtex 0.18.0 supports signed Connect records and [revision-scoped agent memory and impact analysis](docs/studio-projection.md) with Studio 0.18.0.

Once the standalone Córtex 0.18.0 package is published, run
`cargo install aingle_cortex --version 0.18.0 --locked`. The package
includes the same default Internet witness transports as the source build.
See the [transport inventory](crates/aingle_cortex/src/transport/UPSTREAM.md).

```bash
# Clone
git clone https://github.com/ApiliumCode/aingle.git
cd aingle

# Build the API server with its default features
cargo build --locked --release -p aingle_cortex --bin aingle-cortex
./target/release/aingle-cortex --version

# Build with clustering support
cargo build --locked -p aingle_cortex --features cluster --release

# Test
cargo test --workspace

# Documentation
cargo doc --workspace --no-deps --open
```

### Prerequisites

- **Rust** 1.91 minimum. This checkout and CI use 1.97.0.
- **libsodium-dev** (cryptography)
- **libssl-dev** (TLS)
- **pkg-config**, **clang**, **cmake** and **protoc** for native builds

### Run Examples

```bash
# Deep Context - Semantic Git
cargo run --manifest-path examples/deep_context/Cargo.toml --release -- --help

# Semantic Compliance - AML/KYC
cargo run --manifest-path examples/semantic_compliance/Cargo.toml --release -- --help
```

---

## Documentation

| Guide | Description |
|-------|-------------|
| [Getting Started](docs/tutorials/getting-started.md) | Follow a relationship in Studio and verify the result |
| [IoT Networks](docs/tutorials/iot-sensor-network.md) | Deploy sensors with edge intelligence |
| [Kaneru](docs/tutorials/ai-powered-app.md) | Add autonomous decision-making |
| [Semantic Queries](docs/tutorials/semantic-queries.md) | Master GraphQL and SPARQL |
| [Privacy (ZK)](docs/tutorials/privacy-with-zk.md) | Implement zero-knowledge proofs |
| [Visualization](docs/tutorials/dag-visualization.md) | Monitor your system in real-time |

**Full API Reference:**
```bash
cargo doc --workspace --no-deps --open
```

---

## Platform Components

Córtex runs independently of the retired 0.6 conductor, sandbox and HTTP
peer directory. Use [witness enrollment](crates/aingle_cortex/WITNESSES.md)
for signed receipts over libp2p. Direct QUIC peers and Raft initialization
have their own settings. The [bundle CLI](crates/ai/README.md) retains
local `app` and `saf` operations. No graph migration is needed for Córtex.

### Core

| Component | Purpose |
|-----------|---------|
| `aingle_cortex` | Graph API and [libp2p witness groups](crates/aingle_cortex/WITNESSES.md#internet-groups-with-libp2p) |
| `crates/aingle` | Standalone Wasmer adapter for guest ABI tests |
| `aingle_minimal` | Ultra-light IoT node (<1MB) |
| `aingle_quic` | Mutual TLS for direct QUIC peers |
| `aingle_sqlite` | Persistent storage |

### Intelligence

| Component | Purpose |
|-----------|---------|
| `kaneru` | Kaneru multi-agent execution framework |
| `aingle_logic` | Prolog-style reasoning engine |
| `aingle_graph` | Semantic graph database |

### Clustering & Consensus

| Component | Purpose |
|-----------|---------|
| `aingle_raft` | Raft consensus (leader election, log replication, streaming snapshots) |
| `aingle_wal` | Write-Ahead Log for crash-safe durability |

### Security & Privacy

| Component | Purpose |
|-----------|---------|
| `aingle_zk` | Zero-knowledge proofs |
| `aingle_contracts` | Smart contract runtime |
| `aingle_cortex` | API gateway with auth |

---

## SDKs

Official SDKs for integrating AIngle into your applications:

| Language | Package | Repository |
|----------|---------|------------|
| **JavaScript/TypeScript** | `@apilium/aingle-sdk` | [aingle-sdk-js](https://github.com/ApiliumCode/aingle-sdk-js) |
| **Python** | `aingle-sdk` | [aingle-sdk-python](https://github.com/ApiliumCode/aingle-sdk-python) |
| **Go** | `github.com/ApiliumCode/aingle-sdk-go` | [aingle-sdk-go](https://github.com/ApiliumCode/aingle-sdk-go) |
| **Swift** | `AIngleSDK` | [aingle-sdk-swift](https://github.com/ApiliumCode/aingle-sdk-swift) |
| **Kotlin** | `com.apilium:aingle-sdk` | [aingle-sdk-kotlin](https://github.com/ApiliumCode/aingle-sdk-kotlin) |

### Quick Example (JavaScript)

```javascript
import { AIngleClient } from '@apilium/aingle-sdk';

const client = new AIngleClient('http://localhost:19090');

// Create an entry
const hash = await client.createEntry({ sensor: 'temp', value: 23.5 });

// Subscribe to real-time updates
client.subscribe((entry) => {
  console.log('New entry:', entry.hash);
});
```

### Running with SDK Support

```bash
# Start node with REST API enabled
aingle-minimal run --rest-port 19080
```

---

## MCP Server

The Cortex exposes the AIngle semantic graph to MCP clients like Claude Code and Claude Desktop over the Model Context Protocol (stdio), letting agents query, write, and verify graph data through tool calls.

### Build

```bash
cargo build -p aingle_cortex --features "mcp dag" --release
```

### Client configuration

Add to `claude_desktop_config.json` (Claude Desktop) or `.mcp.json` (Claude Code):

```json
{
  "mcpServers": {
    "aingle": {
      "command": "aingle-cortex",
      "args": ["--mcp", "--db", "./data/graph.sled"]
    }
  }
}
```

Replace `--db <path>` with `--memory` for an ephemeral, in-memory graph.

### Available tools

- `aingle_ping` — liveness check
- `aingle_query_pattern` — query the semantic graph by triple pattern
- `aingle_graph_stats` — graph statistics
- `aingle_create_triple` — insert a triple (write)
- `aingle_verify_proof` — verify a zero-knowledge proof (returns `valid: false` for invalid proofs)
- `aingle_dag_history` — signed DAG provenance history of a subject (requires the `dag` feature)

> stdout is reserved for the JSON-RPC stream; logs are written to stderr.

### Remote (HTTP) connector

Build with the HTTP transport and run cortex normally; the MCP endpoint is served at `/mcp`:

```bash
cargo build -p aingle_cortex --features "mcp dag mcp-http" --release

AINGLE_MCP_HTTP_TOKEN=your-secret AINGLE_PUBLIC_HOST=your.domain \
  aingle-cortex --db ./data/graph.sled
# MCP available at http://localhost:19090/mcp
# Clients send:  Authorization: Bearer your-secret
```

- The `/mcp` route is **only mounted** when a bearer token is set (`--mcp-http-token` / `AINGLE_MCP_HTTP_TOKEN`) or `--mcp-http-allow-anonymous` is passed — it is never exposed unintentionally.
- `AINGLE_PUBLIC_HOST` (comma-separated) must list the public hostname(s) for a remote deployment (rmcp rejects non-loopback `Host` headers otherwise).
- `--mcp-http-allow-anonymous` serves `/mcp` without auth (test only).

> Note: claude.ai's connector UI cannot attach a static bearer header; secured remote use from claude.ai needs OAuth (planned). Verify the deployed endpoint with `curl`/MCP Inspector using the bearer token.

#### OAuth (secured remote access)

Build with `--features "mcp dag mcp-http mcp-oauth"` and set an issuer; cortex then acts as an OAuth 2.0
Resource Server for `/mcp` (e.g. for claude.ai remote connectors):

```bash
AINGLE_OAUTH_ISSUER=https://auth.example/realms/aingle \
AINGLE_OAUTH_RESOURCE=https://mcp.example/mcp \
  aingle-cortex --db ./data/graph.sled
```

- Serves `GET /.well-known/oauth-protected-resource` (RFC 9728); a request to `/mcp` without a valid token
  gets `401` + `WWW-Authenticate: Bearer resource_metadata="…"` so clients can discover the authorization server.
- `/mcp` accepts a Bearer **JWT** signed by the issuer — validated via its JWKS, algorithm pinned to RS256,
  with `iss`, `aud` (must equal the resource), and `exp` all required.
- The Phase-1 static bearer (`AINGLE_MCP_HTTP_TOKEN`) is still accepted alongside OAuth (handy for `curl`).
  This dual-credential behavior is intentional; a leaked static token bypasses the JWT checks, so use it only
  where appropriate.
- For non-Keycloak issuers, set `AINGLE_OAUTH_JWKS_URL` explicitly (the default derives the Keycloak certs path).
  The Authorization Server (login, PKCE, client registration) is external — see the private deploy repo.

---

## Contributing

We welcome contributions from the community.

1. Fork the repository
2. Create your feature branch
3. Write tests for new functionality
4. Ensure all tests pass: `cargo test --workspace`
5. Format code: `cargo fmt --all`
6. Submit a pull request

---

## License

Copyright © 2019-2026 Apilium Technologies OÜ

AIngle Community 0.18.0 uses the [Mozilla Public License 2.0](LICENSE).
You can run it in production, embed it in a commercial application or offer a hosted service at any revenue level.
When distributing executables, tell recipients how to obtain the covered source files and your changes under the MPL.
Independent files in a larger application can keep their own terms.

[Enterprise](LICENSE-COMMERCIAL) covers separately identified commercial modules and contracted services.
Community code, including its Raft implementation, remains under the MPL.
The standalone examples, excluded legacy crates and Lair migration tool retain the [Apache 2.0](LICENSE-APACHE) option.
The standalone SDKs use Apache 2.0. Third-party code and earlier releases retain their own licenses.
See [NOTICE](NOTICE) for scope, trademarks and source access.
Official binary archives also include [Rust dependency notices](THIRD-PARTY-NOTICES.txt).
After changing a release dependency, run `python3 scripts/package_notices.py` and review any new terms before distributing binaries.

---

<p align="center">
  <strong>Ready to transform your enterprise?</strong>
</p>

<p align="center">
  <a href="https://apilium.com"><strong>Visit apilium.com</strong></a>
  &nbsp;•&nbsp;
  <a href="mailto:hello@apilium.com">Contact Us</a>
  &nbsp;•&nbsp;
  <a href="https://github.com/ApiliumCode/aingle">GitHub</a>
</p>

<p align="center">
  <sub>Apilium Technologies OÜ • Tallinn, Estonia</sub>
</p>

---

<sub>

**Trademarks**: AIngle, AIngle Cortex, Ineru, and Kaneru are trademarks of Apilium Technologies OÜ. See [NOTICE](./NOTICE) for details.

[Community license](LICENSE) · [Enterprise terms](LICENSE-COMMERCIAL) · [Patent notice](PATENTS)

</sub>
