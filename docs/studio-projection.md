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
