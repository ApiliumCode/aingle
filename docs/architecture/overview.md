# AIngle Architecture Overview

## System Architecture

```
┌─────────────────────────────────────────────────────────────────────────────┐
│                              AIngle Network                                  │
├─────────────────────────────────────────────────────────────────────────────┤
│                                                                             │
│  ┌─────────────────┐  ┌─────────────────┐  ┌─────────────────┐             │
│  │   Full Node     │  │  Minimal Node   │  │   Smart Node    │             │
│  │   (Server)      │  │   (IoT Device)  │  │   (AI Agent)    │             │
│  ├─────────────────┤  ├─────────────────┤  ├─────────────────┤             │
│  │ • Full DAG      │  │ • Pruned DAG    │  │ • MinimalNode   │             │
│  │ • Validation    │  │ • CoAP Transport│  │ • Kaneru Agent  │             │
│  │ • Websocket API │  │ • Gossip Sync   │  │ • Policy Engine │             │
│  │ • Signed DAG    │  │ • <1MB RAM      │  │ • Learning      │             │
│  └────────┬────────┘  └────────┬────────┘  └────────┬────────┘             │
│           │                    │                    │                       │
│           └────────────────────┼────────────────────┘                       │
│                                │                                            │
│                    ┌───────────▼───────────┐                                │
│                    │    P2P Network        │                                │
│                    │  ┌─────────────────┐  │                                │
│                    │  │ libp2p witnesses │  │                                │
│                    │  │ Direct QUIC     │  │                                │
│                    │  └─────────────────┘  │                                │
│                    │  ┌─────────────────┐  │                                │
│                    │  │ CoAP Protocol   │  │                                │
│                    │  │ (UDP/Multicast) │  │                                │
│                    │  └─────────────────┘  │                                │
│                    └───────────────────────┘                                │
│                                                                             │
└─────────────────────────────────────────────────────────────────────────────┘
```

## DAG Structure

AIngle uses a Directed Acyclic Graph (DAG) instead of a blockchain for data storage.

```
                     Genesis
                        │
            ┌───────────┼───────────┐
            │           │           │
         Agent A     Agent B     Agent C
            │           │           │
         ┌──┴──┐     ┌──┴──┐     ┌──┴──┐
         │     │     │     │     │     │
        A1    A2    B1    B2    C1    C2
         │     │     │     │     │     │
         └──┬──┘     │     │     └──┬──┘
            │        │     │        │
           A3 ───────┴─────┴─────── C3
            │                       │
            └───────────┬───────────┘
                        │
                      Merge
```

### Key Concepts

1. **Entries**: Data units stored in the DAG
   - App entries: Application data
   - Agent entries: Identity/capability data
   - Links: References between entries

2. **Actions**: Operations on entries
   - Create: Add new entry
   - Update: Modify existing entry
   - Delete: Mark entry as deleted

3. **Records**: Entry + Action pairs with signatures

## Crate Hierarchy

```
aingle_cortex                  # Graph API, native indexes and federation
├── aingle_graph               # Semantic graph and signed revisions
├── aingle_quic                # Direct peer transport with mutual TLS
├── libp2p                     # Enrolled Internet witnesses
└── aingle_raft                # Optional replication

aingle_minimal                 # IoT nodes, CoAP and local gossip
```

## Data flow

A local edit creates a signed revision linked to its parent. The query index
reflects the current revision. Earlier revisions remain available for historical
queries. A withdrawal changes the current view and preserves prior evidence.

An enrolled witness checks the proposed successor before signing its receipt.
If the local database and its checkpoint are both restored from an old backup,
detection requires a newer reference held outside the restored machine.
See [witness groups and recovery](../../crates/aingle_cortex/WITNESSES.md).

Remote reads require a grant for the requested scope. Peer discovery alone
does not authorize reads or writes. A new private group needs an approved
contact. Neither the old HTTP directory nor the 0.6 conductor is required.

## IoT Node Architecture (aingle_minimal)

```
┌─────────────────────────────────────────────────────────────┐
│                    Minimal Node                              │
├─────────────────────────────────────────────────────────────┤
│                                                              │
│  ┌──────────────┐  Memory Budget: 512KB                     │
│  │   Sensors    │  ┌─────────────────────────────────────┐  │
│  │  ────────────┤  │ Runtime:    128KB                   │  │
│  │ • Temperature│  │ Crypto:      64KB                   │  │
│  │ • Humidity   │  │ Network:    128KB                   │  │
│  │ • Motion     │  │ Storage:    128KB                   │  │
│  │ • GPS        │  │ App:         64KB                   │  │
│  └──────┬───────┘  └─────────────────────────────────────┘  │
│         │                                                    │
│         ▼                                                    │
│  ┌──────────────┐     ┌──────────────┐                      │
│  │  Observation │────▶│  SmartNode   │                      │
│  │   Buffer     │     │  (Optional)  │                      │
│  └──────────────┘     └──────┬───────┘                      │
│                              │                               │
│         ┌────────────────────┼────────────────────┐         │
│         │                    │                    │         │
│         ▼                    ▼                    ▼         │
│  ┌──────────────┐     ┌──────────────┐     ┌──────────────┐ │
│  │   Storage    │     │   Network    │     │   Actions    │ │
│  │   (SQLite)   │     │   (CoAP)     │     │  (Actuators) │ │
│  └──────────────┘     └──────────────┘     └──────────────┘ │
│                                                              │
└─────────────────────────────────────────────────────────────┘
```

## Gossip Protocol

### Standard Gossip Flow

```
Node A                    Node B
  │                         │
  │──── Ping ──────────────▶│
  │                         │
  │◀─── Pong + Seq ─────────│
  │                         │
  │──── GossipRequest ─────▶│
  │     (from_seq, limit)   │
  │                         │
  │◀─── GossipResponse ─────│
  │     (records)           │
  │                         │
```

### Optimized Gossip (with Bloom Filters)

```
Node A                    Node B
  │                         │
  │──── BloomFilter ───────▶│
  │     (known hashes)      │
  │                         │
  │◀─── Missing Hashes ─────│
  │                         │
  │──── Records ───────────▶│
  │                         │
```

## Security Model

1. **Cryptographic Signing**
   - Ed25519 signatures for all actions
   - BLAKE3 hashing for content addressing

2. **Capability-Based Access**
   - Grants for delegating permissions
   - Revocation through the DAG

3. **Validation Rules**
   - System validation (structural integrity)
   - Application validation (business logic)

## Consensus

AIngle uses **eventual consistency** with **adaptive thresholds**:

1. **AI-Enhanced Thresholds**: The AI layer can adjust consensus thresholds based on network conditions
2. **Validation Receipts**: Peers send receipts when they validate data
3. **Confidence Scoring**: Entries gain confidence as more validations accumulate

```
Entry Created ──▶ Local Validation ──▶ Gossip ──▶ Remote Validations
                                                          │
                                                          ▼
                                              Confidence Threshold
                                                          │
                                                          ▼
                                                    Considered Valid
```
