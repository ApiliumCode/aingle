# DBLP through the Córtex server

The example builds the on-disk files and measures the live GraphDB on a
bounded prefix. All 105 timed queries go through the production Córtex
HTTP router. The default graph keeps receiving signed writes and retractions.
Unrestricted star counts use subject degree profiles maintained under the
same lock as the SPO index. Scoped MCP reads apply their policy to the
input triples before aggregating.

## Custom RDF routes

For any mounted snapshot with `data.rdf_routes`, send a read-only request to
the authenticated `/api/v1/indexes/{digest}/explore` endpoint. Fetch predicate
catalog pages with `{"op":"overview","offset":512}` until all predicates are
accounted for. The seed is a term from the mounted snapshot.

```json
{
  "op": "rdf_route",
  "rank": 1,
  "label": "<urn:name>",
  "steps": [
    {"from": 0, "predicate": "<urn:area>", "inverse": false},
    {"from": 0, "predicate": "<urn:sensor>", "inverse": false},
    {"from": 2, "predicate": "<urn:reads>", "inverse": false}
  ]
}
```

Source 0 is the root. Positive sources refer to the numbered result of an
earlier step. Inverse traversal binds subjects of triples ending at that
source. Each complete binding contributes once. Missing edges eliminate that
binding and multiple values can yield several paths for a single root.
The final display level identifies the root via the first edge, without
adding a triple. The label defaults to `rdfs:label` with term fallback.

One-based ranks follow snapshot dictionary order by step results and then
root. Each response includes up to seven siblings per level, eight root
previews, the digest and signed DAG action. A zero total denotes no matches.
The server retains one disposable directory per snapshot. Single steps read
up to 160 million indexed edges directly. Joins support up to five steps,
32 million initial edges and completed bindings, and 160 million binding
visits. Exceeding the work budget returns `data.error = "routeLimit"` and
never a truncated result. A new route can evict an existing directory.

## Exploring DBLP credits

On a mounted DBLP snapshot, the authenticated `/api/v1/indexes/{digest}/explore`
route advertises `data.dblp_signature_path` on the overview response. Send
`{"op":"dblp_signature_path","rank":29400871}` for the one-based rank of a
credit among the incoming `rdf:type` links to `dblp:Signature`. The rank
selects a credit. RDF values determine its groups.

The projection joins each credit to its publication and groups by
`bibtexType`, `yearOfPublication`, `publishedIn`, publication ID and credit ID.
Counts are credits. Missing facet values serialize as null. Each level gives
up to seven siblings, the selected index on that page, and ranks to fetch
adjacent pages. The first three levels order by decreasing count, then by
term ID. Works and credits follow their snapshot-local IDs.

The first request checks that every Signature maps to exactly one work and
builds the directory in memory. Multi-valued grouping predicates are unsupported.
This implementation accepts at most 40 million links and 12 million credited
works. The directory reuses the POS column for credits and is released on
unmount. Its derived counts use the same signed snapshot as the other reads.
No projection files or DAG actions are written by this operation.

## Inputs

Use the [DBLP N-Triples 2026-06-01 archive](https://drops.dagstuhl.de/storage/artifacts/dblp/rdf/2026/dblp-2026-06-01.nt.gz)
and the [105 SPARQLoscope queries](https://github.com/fluree/benchmark-db/tree/9a872c775dd1bd6696a6f6e80df98686ba034bce/benchmarks/sparqloscope/queries).
Keep the archive and benchmark outputs outside the repository. Check the
archive's SHA-256 against
`6a1edc1b7aebcd7a581bc4313243029952af4af0fbf900e4126a72d6deb92309`.
The original [Fluree metadata](https://github.com/fluree/benchmark-db/blob/9a872c775dd1bd6696a6f6e80df98686ba034bce/benchmarks/sparqloscope/reports/dblp-core/meta.json)
describes the reference machine, client and release.

## Run

Build from the workspace root with a release profile.

```sh
cargo build --release --locked -p aingle_cortex --bin aingle-cortex --example dblp
```

In a separate working directory, put the input at `dblp.nt.gz` and the
query files under `queries/`. Set `BIN` to the built example and `RUNNER`
to this directory's `measure.py`. Use a fresh snapshot name and results
directory. The example uses a little-endian 64-bit machine. Allow at least
45 GB of free disk space for input, sorted data, scratch and responses.

```sh
export RAYON_NUM_THREADS=6
"$BIN" baseline dblp.nt.gz 1000000
"$BIN" build full dblp.nt.gz
"$BIN" stats full
# Pin the digest printed by stats for this trusted build.
python "$RUNNER" "$SERVER" full "$DIGEST" results --node bench-node --connection persistent
python "$RUNNER" "$SERVER" full "$DIGEST" control --node bench-node --connection close \
  --reference results/checksums.json --trusted-key "$PUBLIC_KEY"
python "$RUNNER" "$SERVER" full "$DIGEST" grouped --node bench-node --connection grouped \
  --reference results/checksums.json --trusted-key "$PUBLIC_KEY"
```

The expected cardinality is 561,477,456 distinct triples and 90 predicates.
The builder partitions the dictionary by term type and hash, compares the
full lexical bytes within each shard, and deduplicates sorted pairs within
each predicate. The 32-bit IDs are local to this snapshot. Each predicate
has two orders, PSO and POS. The reader computes cardinalities, bounded
histograms and exact subject profiles at startup. A profile stores the
predicates and their multiplicities for subjects with the same distribution.
An aggregate can use profiles when only the subject is shared and the object
variables are independent. Shared objects require the actual edges. Simple
ASCII prefix filters use sorted dictionary ranges in the POS index, with a
separate check for escaped literals.

Keep the mapped files immutable while the server is
running. The manifest is written last. Once the build completes successfully
the scratch files in the snapshot's `tmp` directory are dispensable.

Use Python 3.11+ and curl 7.84+ with HTTP/1.1. Set `PUBLIC_KEY` from the
local node's trusted provisioning record. Without `--trusted-key` the runner
uses the signing key printed in the local child process log. This bootstrap
is intended only for a new local benchmark node.

In persistent and close modes each pass starts one curl process. An authenticated GET of the signed
registration primes its connection. The driver requires zero new connections
on every persistent SELECT and one on every control SELECT. The same 105
queries run in the same order in both modes. The driver checks the action
hash, index digest, byte count and response SHA-256 on every pass and runs
the offline verifier outside the timing window. The optional reference
maps query names to SHA-256 digests of the exact TSV bytes. Ordering changes
can change the checksum even when answers are semantically equivalent.

In grouped mode each query is warmed once and repeated immediately with
a fresh curl process for every request. The runner verifies the registration
before and after the entire run and checks each response against the
same action and digest. Only the last TSV body is retained. Compare results
using the same client, mode, hardware, corpus and cache policy.

`transport.tsv` records connection counts and time to first byte.
`proof.json` holds the signed receipt. Each request includes parsing, execution,
TSV serialization and transfer over loopback. Row zero for each query in
`results.tsv` is the warmup. Rows one through three are timed requests. The
columns are query ordinal, filename stem, run, HTTP status, milliseconds and
bytes received. The last response is saved as `<ordinal>.tsv`. The process
stops on an HTTP error or timeout. Only a complete run with three successful
timings per query is comparable with the all-success baseline.

## Serving a projection

The builder expects this dump's N-Triples layout with one space between
terms. It is an offline import utility. Serve only completed, immutable
directories from trusted storage. Never replace, truncate or edit a mapped
file. To refresh, build a new directory, verify its digest and restart the
node with the new directory and digest. An existing deployment should keep
the trusted digest separately from the directory.

```sh
# Set AINGLE_INDEX_TOKEN through the deployment secret manager.
"$SERVER" --db ./node/graph.sled --native-index full "$DIGEST"
```

POST a SELECT to `/api/v1/indexes/{digest}/sparql` with content type
`application/sparql-query` and the dedicated `x-aingle-index-token` header.
Use a high-entropy secret of at least 32 visible ASCII bytes and TLS for
remote access. The token grants access to the entire projection. Keep the
endpoint private. Queries are limited to 64 KiB with two concurrent workers.
The TSV response streams through a bounded queue. Unrecognized aggregate
plans use the general evaluator. No query results are cached.

At startup the standalone server validates dictionary terms, posting lists,
cardinality and the pinned BLAKE3 digest. A signed `rdf-index-v1` action
references the current tips and commits to the projection's digest, triple
count and predicate count. Remounting verifies the registration. The DAG
stores the commitment, not the external files or a separate signature for
each imported triple. Keep the files for replay. The mount is independent
of cluster replication, MCP and the mutable default graph.

## Checking a signed registration

GET `/api/v1/indexes/{digest}/provenance` with the same token. Keep the
trusted public key and digest independently of the downloaded receipt.
The optional directory argument also validates the on-disk files.

```sh
"$SERVER" --verify-index-proof results/proof.json "$DIGEST" "$PUBLIC_KEY" full
```

The verifier checks the signed action, including its parents, author,
sequence, timestamp, digest and cardinalities. It does not replay the full
DAG or attest to individual query results. SELECT responses include
`X-AIngle-Index-Digest`, `X-AIngle-DAG-Action` and a link to the receipt.

Rust callers can reuse a single `aingle_cortex::sparql::native::IndexClient`.
It pins the verified receipt, rejects redirects and accepts cleartext HTTP
only on numeric loopback addresses. Read each response to EOF to reuse the
connection. For large results consume chunks without accumulating the TSV.

```rust
let client = IndexClient::connect(origin, digest, token, trusted_key).await?;
for query in queries {
    let mut response = client.select(query).await?;
    while let Some(chunk) = response.chunk().await? {
        consume(chunk)?;
    }
}
```

Successful HTTP transfers alone do not establish semantic equivalence.
Check results independently, including unordered LIMIT, blank node labels,
tied groups and the values permitted by SAMPLE.
