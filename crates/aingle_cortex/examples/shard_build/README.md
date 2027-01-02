# Read-only RDF queries across independent Córtex workers

The coordinator fans out one bounded query to every pinned worker in parallel.
It returns exact per-predicate triple and distinct-subject counts, the number
of subjects with all requested predicates, and the number of matching bindings
for a same-subject star with an independent object variable on each edge.
For `urn:p` and `urn:q`, a subject with two p values and three q values adds
one matching subject and six solutions. Those totals are additive because
each subject has one owner. Objects may appear on many workers.

Only immutable, signed base indexes participate. The coordinator also offers
opt-in [subject lookups](#look-up-rdf-values-by-owner) with a separate token.
Neither operation supports distributed writes, Studio overlays, cross-subject
joins, global distinct-object counts or arbitrary SPARQL. A group revision
pins a set of independently registered indexes. It provides no shared
transaction boundary or guarantee that the sources refer to the same instant.

## Build and place the indexes

Build with default features on a 64-bit little-endian host.

```sh
cargo build --locked --release -p aingle_cortex --bin aingle-cortex --example shard_build
target/release/examples/shard_build graph.nt new-group 3
```

Supply one uncompressed UTF-8 N-Triples graph with IRI subjects. Use one
triple per line, up to 1 MiB per line, with no trailing comments. Empty lines
and whole-line comments are allowed. The builder canonicalizes RDF terms,
routes a subject by the first eight bytes of BLAKE3 of its canonical
angle-bracketed IRI interpreted as a little-endian integer modulo the width,
and uses the native PSO/POS builder to sort and deduplicate each partition.
Choose 1–16 nonempty partitions. On failure start with a new output directory.

Keep the completed `digests.json` in a trusted location. Copy each
`index-SLOT` directory to its own host and keep it immutable for the worker's
lifetime. Preserve each worker's independent persistent node directory and
signing key. Each worker verifies every subject's ownership before serving.
Set `AINGLE_INDEX_TOKEN` to that worker's private bearer token, using
32–512 visible ASCII characters. A three-worker deployment uses zero-based
slots `0/3`, `1/3` and `2/3`. Run each instance with its own address, database
and trusted digest. For example, on the host for slot zero use

```sh
export AINGLE_INDEX_PARTITION=0/3
target/release/aingle-cortex --host 127.0.0.1 --port 19200 --db node-0/graph.sled \
  --native-index new-group/index-0 "$DIGEST_0"
```

Workers must bind on loopback. For remote hosts put each worker behind a
trusted HTTPS proxy that forwards only the authenticated provenance GET
and shard-counts POST paths, plus shard-lookup POST if enabled below.
Plain HTTP is accepted only for loopback IPs.
The coordinator disables HTTP redirects and system proxies. Never expose
the general node API through the shard proxy.

## Pin the group

On each worker obtain `GET /api/v1/indexes/DIGEST/provenance` with
`x-aingle-index-token`. Verify the receipt against the build digest and
that node's independently trusted public key before recording the action hash.

```sh
target/release/aingle-cortex --verify-index-proof proof-0.json "$DIGEST_0" "$PUBLIC_KEY_0" new-group/index-0
```

Write a JSON configuration. This two-worker template assumes indexes built
with width two and needs real values in place of the uppercase placeholders.
Set `total_triples` to the sum of the deduplicated indexes' `count` files.

```json
{
  "listen": "127.0.0.1:19300",
  "width": 2,
  "total_triples": 1000000,
  "members": [
    {"slot":0,"origin":"https://worker-a.example","digest":"DIGEST_0","public_key":"PUBLIC_KEY_0","action_hash":"ACTION_0"},
    {"slot":1,"origin":"https://worker-b.example","digest":"DIGEST_1","public_key":"PUBLIC_KEY_1","action_hash":"ACTION_1"}
  ]
}
```

Use distinct worker origins, public keys and index digests. The coordinator
rejects missing slots or an unexpected total. The ordered members, width,
total and partition scheme determine the revision. Pin its value separately
from the configuration. Rebuild and approve a new revision to change the
graph or group. A digest reported by an unknown worker is insufficient.

```sh
target/release/aingle-cortex --shard-revision group.json
target/release/aingle-cortex --shard-coordinator group.json "$REVISION"
```

Supply worker tokens through `AINGLE_SHARD_TOKEN_0`, `AINGLE_SHARD_TOKEN_1`
and so on. Set the coordinator's independent `AINGLE_SHARD_TOKEN` for clients.
It also binds on loopback. Protect any remote client connection with an HTTPS
proxy. Keep credentials out of configuration files and command-line arguments.

## Query and verify

Send an authenticated JSON POST to
`/api/v1/shards/REVISION/aggregate` with an `x-aingle-shard-token` header
and a body such as `{"predicates":["urn:p","urn:q"]}`. The two arrays in
`summary` follow request order. An absent predicate contributes zero, and
the inner join then has no solutions. Save the complete JSON response.

```sh
target/release/aingle-cortex --verify-shard-report group.json "$REVISION" report.json
```

Verification rechecks the signed DAG registrations, each worker's strict
Ed25519 signature over the request, nonce, placement, revision, index digest,
action and counts, then recomputes all global totals. Compare the returned
predicate list with the intended query. A saved report attests to that
immutable revision. Signatures establish who reported the result. They
cannot prove that a compromised worker executed the algorithm correctly
or that the trusted input graph was complete.

The coordinator accepts up to two concurrent calls, 16 KiB per request,
1–8 distinct predicate IRIs of at most 512 bytes each, and 16 workers.
Startup allows 15 seconds to check the pinned registrations. Queries have
a ten-second deadline. Worker registrations are bounded at 64 KiB and each
signed contribution at 8 KiB. Invalid requests, overflow, replayed or
mismatched responses, timeouts and missing workers produce no partial totals.
A lost worker must be restored with the pinned index and key or replaced
under a newly approved group revision.

## Look up RDF values by owner

Set `AINGLE_INDEX_SHARD_LOOKUP=1` on each participating worker before mounting
the index. Enable `POST /api/v1/indexes/DIGEST/shard-lookup` on its private
proxy. Workers authenticate the same index credential they use for provenance.
Keep that credential private to the coordinator. Set
`AINGLE_SHARD_LOOKUP_TOKEN` on the coordinator to a new secret of 32–512
visible ASCII characters. Startup rejects reuse of an index or aggregate
token. The aggregate token alone cannot read rows.

Save this request as `query.json`. Send its contents to
`POST /api/v1/shards/REVISION/lookup` as `application/json` with the lookup
secret in `x-aingle-shard-token`. Save the response as `lookup.json`.

```json
{
  "subjects": ["urn:studio:plant", "urn:studio:station1"],
  "predicates": ["urn:studio:contains", "urn:studio:reads"]
}
```

The coordinator groups subjects by owner, sends one request per selected
slot, and returns `parts` in ascending slot order. Within a part, each
`rows` entry contains a requested `subject` and an array of `values` in
predicate order. Every value list holds lexically sorted N-Triples terms.
For example, `[[],["\"Temperature\""]]` means no containment link and one
literal reading. An absent subject still gets a row of empty lists.
Scope blank node labels to their partition. Treat saved reports as data
with the same confidentiality requirements as the source indexes.

```sh
target/release/aingle-cortex --verify-shard-lookup group.json "$REVISION" query.json lookup.json
```

Verification reconstructs the owner list from the expected query. Each
worker signs its local request and rows, a digest of the complete query,
the group revision, a fresh shared nonce, the index digest and the signed
registration hash. Verification checks the expected signer and registration
for every required slot. Mixing two batches, omitting a slot or changing
the query invalidates the report. Verification prints the checked response.
An archived response attests only to the pinned indexes and can be verified
again offline.

Supply 1–16 distinct subject IRIs and 1–8 distinct predicate IRIs of at most
512 UTF-8 bytes each, with a 16 KiB request limit. A batch uses up to four
parallel worker requests within a single ten-second deadline. It shares
the two-call coordinator limit with aggregates. Each owner may return up to
256 objects and 32 KiB of object text, with a 64 KiB signed response limit.
Overflow, invalid signatures and failures of required owners abort the
entire batch. All workers must register at startup. After that, an offline
worker has no effect on a lookup whose subjects all belong to other slots.

## Reproduce the local comparison

```sh
cargo test --locked -j 2 -p aingle_cortex --test shard_fanout -- --nocapture
cargo test --locked -j 2 --release -p aingle_cortex --test shard_fanout -- --ignored --nocapture
```

The timing run uses two deterministic graphs of 100,000 subjects each.
The first has 12 optional tag predicates and repeated subject profiles.
The second has 17 optional tags and a distinct profile per subject.
Each graph runs on one, two and three independent workers plus one coordinator.
It excludes startup and index construction, verifies each answer against an
independent count, and reports median, p95 and throughput for 40 sequential
requests and a second pass of 40 requests with concurrency two at each width.
One-host measurements include scheduling, network
and signature costs. Parallelism alone does not guarantee a speedup.
