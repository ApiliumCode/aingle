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

## Historical reads in 0.13

The private writer endpoint `POST /api/v1/studio/temporal` requires the Studio token
and the current signed head as `base`. Only the linear Studio workspace uses
this index. On a cold read Córtex validates the genesis, parent links, action
hashes, sequence, node signatures and user proofs. Later reads check the
sole tip and extend the in-memory index under a graph read lock. A stale base
or inconsistent chain fails the read. The index is disposable and never
writes to the DAG.

- `frame` selects up to eight live facts at `target`, optionally by subject.
  Offset is a zero-based rank in insertion order at that revision.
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
