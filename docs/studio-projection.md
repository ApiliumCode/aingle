# Native projections of a signed Studio workspace

One private Córtex node owns the writer DAG. A second process mounts a read-only PSO/POS snapshot at its trusted digest and signs its registration. Set `AINGLE_STUDIO_PROJECTION_KEY` on the index process to the independently pinned writer public key. Keep the two node keys and bearer tokens separate. Without a projection key the mount rejects projection requests.

## Read protocol

1. Read the verified writer archive from the private Studio interface. Send it as JSON to `POST /api/v1/indexes/{digest}/projection` using the index bearer header `x-aingle-index-token`.
2. Verify the returned base digest, registration action, workspace signer and revision against trusted state. The endpoint verifies the linear signed archive and its user proofs before replay. Within one running mount the next archive must contain the previously accepted head.
3. Include `x-aingle-revision: <head>` on native `explore` and `sparql` requests. Omission selects the original index. An unknown head returns HTTP 409. Discard a response if its revision differs from the requested one. Queries already in flight keep their own immutable view.

## Semantics and limits

The visible set is the union of the snapshot and the live facts at the requested DAG head. An edit appends a signed batch. Deleting a workspace assertion cannot erase a matching snapshot assertion. Duplicate facts contribute once. Named subjects and predicates, IRI objects and plain string literals are supported in the workspace.

Projection verifies and replays the archive on head changes. The implementation shares unmodified index maps, reuses equivalent derived columns, and merges sorted postings only for changed predicates. Base-only aggregate profiles are disabled on projected SELECTs. Semantic paths are scoped to a revision. The archive is limited to 32 MiB and the derived posting budget is 3 GiB per view. A frequently edited high-cardinality predicate can still require a large merge. A failed projection leaves the previous view intact.

The running mount has no persistent checkpoint of its own for the writer. Studio verifies its persisted signer and head before mounting. Keep independent witnesses for rollback detection after loss of local state. A registration proof covers the base. Verify the writer archive separately to reproduce the additional facts. [Writer grants](studio-policy.md) apply when committing new revisions.

## Historical reads and editable pages

The private writer endpoint `POST /api/v1/studio/temporal` requires the Studio token
and the current signed head as `base`. Only the linear Studio workspace uses
this index. On a cold read Córtex validates the genesis, parent links, action
hashes, sequence, node signatures and user proofs. Later reads check the
sole tip and extend the in-memory index under a graph read lock. A stale base
or inconsistent chain fails the read. The index is disposable and never
writes to the DAG.

- `frame` selects live facts at `target`, optionally filtered by outgoing
  `subject`. Omit `limit` for the original eight-row pages with aligned offsets.
  A response with `paged: true` supports an explicit `limit` from 1 to 512 and
  any zero-based `offset` in signed insertion order. Send the same `base`,
  `target` and subject with the returned `next` offset until it is null.
  Restart on a stale base. Each row carries its ID and insertion `origin`.
  The `total` counts matching live facts. The conservative `estimatedBytes`
  and `hasShapes` describe the entire target revision.
- `preview` takes the current `base`, an `insert` array of facts and a `remove`
  array of live IDs. It returns the current `total`, ordered `add` and `remove`
  rows, `duplicates`, projected `estimatedBytes`, `labelConflict` and `hasShapes`
  (current or proposed). Use `addIndices` to select original input rows in
  order, preserving provenance and field order when encoding the challenge.
  A preview never writes. Validate applicable shapes before signing and
  submit at most 50,000 combined changes to `studio/revision` at that base.
  Retrying an already applied import against the new head filters existing
  facts. Replaying a signed request against an old head is rejected.
- `compare` compares the live sets at `from` and `to`. Reasserting the same
  fact changes its history even when the net set difference is empty.
- `lineage` looks up a triple ID. `resolve` accepts its subject, predicate and
  object. Both report at most the latest 32 events up to the target, newest
  first, including retractions. Neither operation exposes later revisions.

The reader's `index_frame` and `index_fact` operations always address the
original registered RDF snapshot, even on a projected request. Membership
is checked by the running reader. The registration authenticates the
snapshot digest and does not provide an independent signature per row.
A signed workspace action and an optional witness receipt for its descendant
head are separate pieces of evidence. A historical view is never a restore.

### Persistent pages for the current writer head

A sealed Studio writer with a persistent database uses the same `frame` request
for direct pages and outgoing facts by subject. Pin both fields to the sole
current tip. The caller still checks the signer, revision and signed facts.

```json
{"op":"frame","base":"<head>","target":"<head>","offset":0,"limit":64,"subject":"urn:team:a"}
```

Omit `subject` to page through all live facts. When this is the first temporal
operation, Córtex looks for `studio-pages-v1` inside the writer database
directory. A missing file or an authenticated header for an older tip triggers
normal temporal replay and atomic replacement of the file. The writer keeps
the full index after a rebuild so later edits can use incremental replay.
It does not rewrite the entire file on each edit. A historical query, write
preview or authorization lookup uses the full temporal index, which releases
any loaded page snapshot. Restore processes never open this cache.

The writer signs a domain-separated digest of the signer and header. The
header binds the tip, ordinal, count, size estimate and shape count to BLAKE3
digests of both the page data and the stored action log. On a hit Córtex
checks the signature before allocating the body, checks the persisted signer,
seal and tip, scans the serialized journal and verifies the entire page data
before serving any row. Each page checks the current tip and counts under the
graph read lock. The writer retrieves each requested triple from Sled, checks
its content ID and predicate length and returns the signed insertion origin.
The startup history and materialized-set checks and the independent
`studio/verified-tip` and `studio/recovery` checks still run in full.

The file uses 192 bytes plus 104 bytes per live fact, up to 10 million facts.
It contains IDs, insertion hashes, predicate lengths, hashed subjects and
positions. Keep it private alongside the database. A hit holds the verified
body in memory and finds subject ranges by binary search. Reopening still
reads the entire file and journal once. The loaded bytes remain immutable
until the head changes or a full replay takes over. A corrupt file fails the
cold page read. Stop the writer, remove only `studio-pages-v1`, then reopen
to regenerate it from the verified DAG. A failure to verify the DAG or the
materialized graph requires investigation of the underlying storage.

## Agent memory and decision impact

Send either request to the same private `POST /api/v1/studio/temporal` endpoint.
Replace `base` with the current signed head and `target` with that head or a
verified ancestor. Both operations are read-only. They use the live assertions
at `target`, including their original signers, even after later retractions or
reassertions. The declared occurrence time never moves a fact into an earlier
revision. After initial replay, the reader only indexes newly signed actions.

```json
{"op":"memory","base":"<head>","target":"<revision>","subject":"urn:agent:finance","limit":32}
```

`memory` accepts an agent or event IRI. The response includes `records` with
`subject`, `kind` and `depth`. A direct record appears first at depth 0.
Records naming the agent appear at depth 1, newest live agent assertion first.
Self-references appear once.

```json
{"op":"impact","base":"<head>","target":"<revision>","subject":"urn:policy:42","depth":4,"limit":32}
```

`impact` walks incoming `dependsOn` node links in breadth-first order, even
when the starting document has no local metadata. It ignores literal strings,
`supersedes` and unrelated RDF links. Each reachable decision, action or outcome
appears once in `decisions` with its `subject`, `kind`, `depth` and one shortest
`path`. The path lists evidence row IDs from the starting document outwards.
Signed insertion order breaks ties. For example, if a decision depends on
a policy and an action depends on the decision, the action's path contains
the decision's dependency row ID followed by the action's dependency row ID.
These paths describe declared dependencies. They do not establish causation.

Check `native`, `signer`, `base`, `target` and `subject` against trusted request
state. Both replies include `rows` for the projected records and intermediates.
Each row contains the RDF subject, predicate and object, `id`, insertion
`origin` hash, `depth`, optional source provenance in `source` and the verified
workspace `actor` with `account` and `key`. A null actor means that only the node
signed the revision. The declared agent and the workspace signer are separate
identities. Use the signed archive at `origin` to check a row independently.
Only `kind`, `agent`, `occurredAt`, `dependsOn`, `supersedes`, `summary` and
`digest` in the `urn:aingle:decision:v1:` namespace appear in this projection.
Hidden fields do not count toward the row limits.

- `missing` lists subjects with no record or no unambiguous supported kind.
  An unclassified record has kind `unknown`. Missing metadata does not rule
  out incoming references.
- `limit` defaults to 32 and accepts 1–128 records. Impact counts all visited
  dependents, including intermediates, excluding the starting subject. Its
  `depth` defaults to 4 and accepts 1–8 hops. The subject is 1–1024 Unicode characters.
- `truncated` flags incomplete results. The reader bounds work at 4,096 incoming
  links, 64 public rows per record, 1,024 public rows in total and 2 MiB of
  projected RDF and provenance text before JSON encoding. Records are included
  whole. Every path ID resolves to a returned row, including in partial results.

## Recover a signed workspace one action at a time

The private writer advertises `archiveByAction: true` and
`maxEditableFacts: 1000000` on `frame`. These fields let Studio select
the larger workspace protocol. The 50,000-operation bound per signed
revision and 32 MiB JSON request limit still apply. The original
`aingle-studio-v1` archive/check/restore endpoints remain available for
small archives. The mounted reader's 32 MiB projection limit also remains.

1. Pin the original signing public key and a trusted head independently.
   On the writer, `GET /api/v1/studio/recovery` returns `signer`, `tip`,
   `actions` (including genesis) and live fact `count`. Check the first two
   against the trusted state. The summary itself is unsigned.
2. For each hash in the verified chain, request
   `GET /api/v1/studio/archive/{hash}?base={tip}` with the same head.
   Discard the partial export on a stale base. Each response contains
   `format` (`aingle-studio-action-v1`), `signer`, `hash` and the original
   native `action`. Its single parent is a 32-byte array in `action.parents`.
   Genesis has no parent. Store the summary and exactly the declared records
   in genesis-first order. Protect the archive like the original data.
3. Optional preflight uses `POST /api/v1/studio/check/action` on the writer.
   Send one record and compare the returned hash. This checks the pinned
   signer, hash, node signature and any individual signature. A record
   alone cannot prove completeness, ordering or freshness.
4. Start a dedicated loopback process in a fresh temporary directory with
   its own Studio token and `AINGLE_STUDIO_RESTORE_KEY` set to the trusted
   public key. Send each record to `POST /api/v1/studio/restore/action`
   and compare the returned hash. Each revision must extend the previous
   acknowledgement. On failure discard the staged copy and restart from
   genesis. A new process cannot append to an existing nonempty copy.
5. Compare all four recovery fields to the trusted summary before and
   after restarting the staged node in restore mode. Reject missing or
   additional records. Publish a separate restored directory only after
   both checks. A valid signed prefix can still represent an older head.

Recovery verifies the sole parent chain, increasing sequence numbers,
signature continuity, live content IDs and cardinality. It scans one action
at a time and keeps a set of distinct IDs. The storage and temporal indexes
also consume memory proportional to the data. Startup rebuilds the indexes.
The verification route does not create another graph or serialize the
entire history. No private signing key, account registry, grant policy or
witness journal is exported. Restore mode only needs the original public
key. Resuming writes requires separately secured original credentials and
operator configuration.

## Reproduce the signed writer benchmark

Use Python 3.11 or later in a fresh virtual environment. Check out
[AIngle Studio](https://github.com/ApiliumCode/aingle-studio) alongside
this repository. The script imports its local transport, enrollment and
signature helpers. Use a trusted checkout and record both Git revisions.
Playwright is imported by the Studio test helpers. No browser is launched.

From the engine repository root, run the following commands. On Windows,
append `.exe` to the binary path.

```sh
cargo build --locked --release -p aingle_cortex --bin aingle-cortex
python -m pip install -r ../aingle-studio/tools/requirements.txt playwright==1.62.0 psutil==7.2.2
python -B scripts/benchmark-studio.py target/release/aingle-cortex ../aingle-studio/tools --rows 1000000 > studio-scale.jsonl
```

The default stop is 50,000 facts. Pass `--rows 250000` or `--rows 1000000`
for larger experimental runs. Each run starts a private loopback writer
in a temporary directory with fresh keys. The script checks available RAM
between batches and exits with status 2 and a `memory_guard` record if
less than 4 GiB remains or writer RSS exceeds 6 GiB. Allow additional room
for transient allocations. Run without other benchmarks or builds.

The first JSON line identifies the binary by SHA-256. Each `load` line
records a batch of 50,000 synthetic facts with 100 facts per subject.
Cumulative `load_s` includes generation, preview, signing, durable commit
and reading the first page of each new batch. It excludes the separate
navigation and replacement checks. Each `measure` line reports writer RSS,
the median and nearest-rank p95 of 100 warm HTTP reads alternating the first
and last 128 rows, and one replacement latency including the refreshed page.
The client also checks the previous revision and restores the original fact
in a new signed revision. These figures cover the native writer and Python
loopback client. Measure browser rendering, archival replay and projection
separately. The Studio editing limits remain in force.

## Project signing roles

A version 2 registry binds each account to a unique public key and role.
For example, the operator can grant an editor the ability to sign ordinary edits
while reserving cross-producer approvals for a second account.

```json
{"version":2,"accounts":{"alice":{"key":"<64 lowercase hex characters>","role":"editor"}}}
```

Córtex reads the registry again while holding the writer lock. A stale preview
does not retain a revoked permission. A reader cannot commit, an editor cannot
approve, and an approver can only insert a single approval. A maintainer can
edit and approve. A connect account can only append verified producer events
and must also be the configured service account. These roles never widen a
subject or predicate policy. They govern writes, not access to read endpoints.

Legacy account-to-key maps keep their original permissions until migrated
by Studio. Migrate with the existing Connect service configured so its key can
be identified. Protect the registry and keep its location outside the graph.
Role changes affect future commits and leave historical signatures intact.
