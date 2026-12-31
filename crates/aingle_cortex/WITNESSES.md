# Signed revisions and optional Córtex witnesses

Each graph has one writer. Córtex nodes in a private group automatically discover each other and keep separate journals for their peers. A dedicated witness for one source is also available. The operator owns membership, signing keys and TLS trust roots. Neither mode requires an Apilium endpoint. Witnesses attest links between revisions. They cannot replicate, read or recover the graph.

## Local guarantee

The Studio child calls `GraphDB::require_user_revisions` before serving the editable graph. This seals its Sled policy even at genesis. The signer pin, the user requirement, the current tip, the action and the materialized changes live in the same storage system. A new revision verifies its parent, increasing sequence, signatures and mutations before an atomic update. Direct triple writes, arbitrary action insertion, tip replacement and pruning are rejected on sealed stores, including after a plain reopen. This is a one-way change for that database. Keep a backup before enrolling an existing workspace. Ordinary unsealed graphs and other storage backends retain their own policies.

The private transport reads `AINGLE_STUDIO_ACCOUNTS` for every commit. The operator owns this JSON map from account to lowercase Ed25519 public key. An actor signs the raw 32-byte BLAKE3 digest of these LF-separated fields without a trailing newline.

```text
aingle-user-v1
node_public_key
parent_hash
account
actor_public_key
operations_digest
```

The last field is lowercase BLAKE3 hex over the compact UTF-8 JSON serialization of the ordered typed operations. Deletes come first. The proof is the last custom operation in the signed batch. Its author is `user:<account>`. Existing node-only history retains its original bytes. Once a user proof appears, a later node-only revision is invalid. The account binds a signing key to a local authorization decision. Verifying a historical signature alone cannot establish civil identity or the integrity of the operator's key directory.

## Reciprocal groups

Use the default DAG-enabled binary and a separate working directory per member. Back up the graph before enrollment. Discovery is off until the group file is supplied. Group membership is fixed for this version. The operator selects two to nine Córtex signing keys and the number of **other** signatures required per revision. A three-node group with a threshold of two needs both peers to confirm each writer's tip.

### Enroll once

New groups use P-384 for the offline CA and new TLS keys. Existing P-256 TLS keys can be renewed without replacing node identities. Upgrade the issuing helper before enrolling new members. DAG signing keys and libp2p identities are independent of this TLS change.

The offline helper in `crates/aingle_cortex/tools/witness_group.py` needs Python 3.11+ and `cryptography` (tested with 51.0.1). Run these examples from the engine repository. On each host use the private directory that contains its existing `node.key` and `graph.sled`. The helper uses the public signing key from Studio's local checkpoint. On a headless Córtex installation add `--public-key` with that node's independently verified 64-character public key from its startup log. The helper never reads the signing seed.

```sh
python crates/aingle_cortex/tools/witness_group.py request --workspace /private/node-a
```

Collect only the public `.csr` files through an authenticated channel. Check each node identity and the request fingerprint with its owner. A CSR proves possession of a TLS key. The operator approves its association with the intended Córtex signing key. Run this once on a trusted offline machine.

```sh
python crates/aingle_cortex/tools/witness_group.py issue --threshold 2 --output public-group a.csr b.csr c.csr
```

Distribute the resulting public directory over an authenticated channel. The one-time CA signing key is discarded. Each member keeps its own TLS private key. Choose the member's local private IPv4 interface. Port zero selects a free HTTPS port. Use a fixed port if required by the local firewall.

```sh
python crates/aingle_cortex/tools/witness_group.py join --workspace /private/node-a --bundle public-group --listen 192.168.10.11:0
aingle-cortex --db /private/node-a/graph.sled --host 127.0.0.1 --port 49130 --witness-group /private/node-a/group/group.json
```

Use the same group flag on Studio's `serve.py --editable` command to run an interactive writer instead. Run one process per graph. Without a bridge token, a headless member serves just the witness protocol on the network. The local data router is empty. The network listener never exposes the graph API. Dedicated witness mode, native index mounts, general P2P replication, Raft and MCP cannot share this process.

### Discovery and continuity

- Each member sends a signed UDP announcement every three seconds to `239.255.42.17` on port 49137 by default. Change the group port with `issue --discovery-port`. The multicast TTL is one on a private interface and zero for loopback. Keep clocks synchronized. Announcements expire after 12 seconds. Observers on the link can see the group identifier, public signing key, advertised endpoint, timestamp and signature.
- Each recipient checks membership, group, sender IP, signed port and freshness. A signed announcement only locates a node. A fresh nonce, a valid signed receipt and mutual TLS 1.3 are required before counting a peer. The TLS name is derived from its signing key and resolved directly to the configured or announced socket inside Córtex. No DNS server, proxy or redirect is used.
- Between private subnets without multicast, configure the optional `contacts` map in each local group file. Each entry maps an enrolled public key to a private IPv4 address and fixed HTTPS port. Direct reachability is required. Internet-wide discovery and NAT traversal are outside this mode.
- On `POST /api/v1/witness/group`, a signed request identifies the group, source, intended witness and fresh nonce. It may carry a signed checkpoint. Each node stores one journal per other signer in `graph.sled.witness-group`. The client checks every available signed head before sending missing links. It retries in bounded batches, independently of the browser. The private `GET /api/v1/studio/witnesses` reports the latest round for the current tip. Old receipts cannot count for a new tip.
- An unavailable peer leaves local writes possible. An incompatible signed history freezes new writes and saves the evidence in `conflict.json`. Preserve the workspace and evidence, compare independently held receipts and recover the last consistent backup before resuming. A witness threshold is an attestation policy. It provides neither global consensus nor synchronous commit finality.
- The graph pins membership and the threshold separately from the journal directory. Missing journals, an omitted group file or an unexpected signing key stop normal startup. Back up the entire private directory, including peer journals. An operator who can replace every node and all independent receipts remains outside this trust model.
- Certificates last 365 days. Before expiry, issue a new public directory from the same authorized requests and threshold. Stop the members and repeat `join` with `--renew` on each. Keep the existing journals. The transport group identifier changes with the CA, so members with different certificates will stay pending during rotation.

## Internet groups with libp2p

The default build includes the `witness-internet` feature. Networking stays off unless explicitly enrolled. The transport carries only the signed witness protocol. The graph API, account registry, signing seeds and Studio port stay private. The group still has 2–9 writers and the same threshold of distinct other signers. Members can run without Studio.

### Moving off the legacy HTTP directory

Córtex does not contact the historical Cloudflare Worker. For a new group, exchange
a verified public bundle and at least one reachable invitation as described below.
Keep a second independent contact for recovery. A fresh node with no addresses
cannot discover an isolated private network. Keep the existing DAG and signing
keys when upgrading a member.

Kitsune clients use a separate signed MessagePack protocol. An HTTP directory URL
cannot be replaced with a libp2p address. Preserve an explicitly configured,
compatible service for those clients until they migrate. Do not remove signed
fields or rewrite stored history. General Córtex QUIC peers use their own peer
addresses and optional LAN mDNS. Raft cluster initialization is independent.

### Provision and bootstrap

1. On each host run the enrollment request with `--internet`. This creates a separate random libp2p identity in `group/network.key` and includes its public key in the signed TLS request. Use a private working directory and restrict its ACL. Back up the entire directory. Never share the signing or transport secrets.

   ```sh
   python crates/aingle_cortex/tools/witness_group.py request --workspace /private/node-a --internet
   ```

2. Verify each request and fingerprint out of band. Issue the public bundle offline as above. All requests must include the transport key. Authenticate the entire bundle, including the mapping in `network.json`. The operator controls the trust decision. There is no online issuer or preconfigured bootstrap server.

3. At least one approved member must initially be reachable. For example, on a host with a public IPv4 address, use the following commands with its actual address in `PUBLIC_IP`. Permit the chosen **UDP and TCP** port on that host. Keep HTTP on loopback. Add `--relay` only if volunteering bandwidth for the enrolled peers. Prefer two independently reachable members.

   ```sh
   python crates/aingle_cortex/tools/witness_group.py join --workspace /private/node-a --bundle public-group --listen 127.0.0.1:0 --internet-listen 0.0.0.0:49320 --advertise "$PUBLIC_IP:49320" --relay
   aingle-cortex --db /private/node-a/graph.sled --host 127.0.0.1 --port 49130 --witness-group /private/node-a/group/group.json
   ```

4. Copy the `aingle://connect/…` link from the startup log or Studio. It contains an IP address, port and libp2p PeerId. It grants no membership or graph permissions. Give it only to an authorized operator. An incoming-only public endpoint is unnecessary on the other members. Repeat `--seed` for independent contacts, or enter a link in Studio after starting a node.

   ```sh
   python crates/aingle_cortex/tools/witness_group.py join --workspace /private/node-b --bundle public-group --listen 127.0.0.1:0 --internet-listen 0.0.0.0:49320 --seed "$CONTACT"
   aingle-cortex --db /private/node-b/graph.sled --host 127.0.0.1 --port 49130 --witness-group /private/node-b/group/group.json
   ```

For a loopback-only simulation, use a unique fixed `127.0.0.1:port` per Internet listener and omit `--advertise`. Use bracketed IPv6 addresses with a port. Use `--renew` with the same keys and threshold when adding Internet transport to an existing LAN group. Reissue from the new public requests and stop all nodes before installing the bundle. Renewing a previously configured Internet group retains its settings by default.

### Routing and guarantees

- This mode replaces LAN multicast with private Kademlia routing and rendezvous among approved transport identities. No public DHT, DNS resolver, fixed vendor seed or infrastructure operated by Apilium is required at runtime. Córtex keeps at most four literal endpoints per other member in `group/routes.json`. If all addresses become stale, supply a fresh link through an authenticated channel.
- QUIC and TCP with Noise/Yamux support direct routes. AutoNAT attempts reachability checks. Configured volunteers provide Circuit Relay v2 reservations. DCUtR attempts to upgrade relay paths. A public mapping, firewall policy or carrier NAT can prevent direct paths. When all members are unreachable the group needs a reachable participant to reconnect. This is a closed network. Members may learn each other's addresses, public identifiers, activity and connection timing.
- The transport allowlist maps each PeerId to one authorized DAG signer. Receipt verification still checks the group request, intended witness, writer, nonce, signature and current revision. The relay cannot supply another member's signature. Membership and threshold stay pinned to the graph independently of the address book. A route or reservation alone never counts as a receipt. A conflict freezes new writes as in LAN mode.
- Studio's token-protected child exposes `GET /api/v1/studio/network` for diagnostics and `POST /api/v1/studio/network` with a single `link` field to add a contact. The network view and QR code contain address information. Share signed receipts separately. A test on loopback does not establish reachability through a particular ISP.
- Córtex 0.13.1 includes private Tokio transport modules so registry and workspace builds use the same interface watcher. See the [source inventory](src/transport/UPSTREAM.md) and audit both the published dependency graph and the adapted source versions.

## Start a dedicated witness

Use a separate private directory and a different node key for each witness. One journal tracks one source. Obtain the source's 64-character public key independently. Save it as `source.pub` alongside a dedicated PEM trust bundle `ca.pem`, a server certificate chain `cert.pem` with the correct DNS or IP subject alternative name, and its PEM private key `key.pem`. Use a private CA restricted to participating clients. The listener requires TLS 1.3 and a valid client certificate. TLS keys and Ed25519 node keys have different purposes.

```sh
export AINGLE_WITNESS_DIR=/private/witness-a
AINGLE_WITNESS_INIT=1 aingle-cortex --db "$AINGLE_WITNESS_DIR/graph.sled" --host 127.0.0.1 --port 49131
```

Supply the initialization flag once. Restart without it. A missing journal then stops startup. Protect `node.key` beside the database and `checkpoints.sled` in the witness directory. Pin the public key from the node's startup log on the client through an independent channel. For use across hosts, choose the intended private interface and certificate. Keep witnesses on independent machines and under independent administrative control for protection against local replacement.

## Wire protocol

The dedicated listener exposes only `POST /api/v1/witness` with a 2 KiB JSON limit. Send a random 32-byte nonce in lowercase hexadecimal. Omit `checkpoint` to request the current head. To advance, supply the object returned by the source's private `GET /api/v1/studio/checkpoint/{hash}` route. The object contains `signer`, `parent`, `tip`, integer `seq` and `signature`. All hashes, keys and signatures use lowercase hex. The witness starts at deterministic empty genesis, verifies the source signature, requires its current tip as parent and a strictly increasing sequence, and flushes the atomic journal update before returning a signed receipt. Repeating the current link is idempotent. A conflicting successor returns HTTP 409.

The source signs the BLAKE3 digest of these LF-separated fields in order, without a trailing newline.

```text
aingle-checkpoint-v1
signer
parent
tip
seq
```

The witness returns the following fields and a signature computed in the same manner over the listed domain and values.

```text
aingle-witness-v1
witness
signer
tip
seq
nonce
```

Check the pinned keys, nonce, sequence, tip and signature. Count each witness key once. A fresh query establishes the current report of that peer. An exported receipt only demonstrates what it previously signed. A witness sees revision frequency, sequence, identifiers and connection metadata. It cannot certify the graph's contents, recover deleted data or prevent colluding peers from lying. Keep independent backups.
