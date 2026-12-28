# Federated reads in Córtex 0.13

The private Studio writer exposes `POST /api/v1/studio/federation` to its
loopback host with the Studio token. The underlying group uses the configured
mapping of libp2p identities to node signing keys. Discovery and witness
membership alone grant no access to graph data.

## Sharing

The operator selects one enrolled recipient, one exact subject IRI, an
existing revision, the current verified head and a lifetime of 1–900 seconds.
Córtex reads all outgoing facts for that subject through the temporal index.
An empty, stale or oversized request fails. At most 64 facts and 96 KiB
of signed data fit in a grant. Each node holds at most 32 live grants in
memory. No share is restored after restart.

Each signed response binds a fresh identifier, signer, reader, subject,
revision hash, base hash, revision ordinal, expiry and rows including their
origin actions. The signing domain is `aingle-federated-slice-v1`. This is a
node attestation about a slice. It does not replace an independent audit of
the source archive or constitute a signature by the original author.

The isolated `/aingle/federation/1` request/response protocol lists offers for
the authenticated recipient and fetches one grant by its ID. It cannot
evaluate arbitrary queries, accept addresses, or mutate the graph. The
recipient verifies the signed response against the pinned node identity.
Revocation and expiry prevent subsequent reads. A recipient can retain
previously delivered data. A detected local witness conflict clears outgoing
grants and blocks new remote reads.

## Query execution

Studio gathers explicitly selected subject slices in parallel. The local
Córtex evaluator builds a transient RDF dataset, one named graph per source
and a deduplicated default union. Blank nodes are scoped to a source. The
query text stays on the coordinator. Named graphs are `urn:aingle:local`,
`urn:aingle:index` and `urn:aingle:peer:<node public key in hex>`.

The coordinator validates SELECT before fetching remote slices. LIMIT 1–100
is required and DISTINCT is optional. One or two triple patterns can use
GRAPH and variable predicates. For three to six patterns, use one connected
basic graph pattern in the default union with fixed predicates and shared
variables. SERVICE, dataset clauses, unbounded expressions and updates are
disabled. A query can use at most 4096 bytes, six source graphs and 512
input triples. Versions are independently pinned, without a shared clock.

The operator selects up to eight subject IRIs, four remote peers and
16 individual grants. All selected grants from a given peer must refer to
the same revision. The local temporal index reads up to 64 outgoing facts
per subject at one revision. The registered index returns up to 192 facts
in a single read, filtering on fixed predicates for longer patterns.
Studio can reuse the verified bytes of an immutable grant for up to 60
seconds within the same workspace, keyed by reader, peer and grant ID.
The host checks grants again with every owner after evaluation, including
when all the bytes were already present. No decision to authorize a
read is cached. Missing or expired grants,
inconsistent revisions and limit violations invalidate the whole result.

For longer patterns Córtex builds transient forward and reverse lookup
tables. At each step it chooses the smallest candidate list connected to
the current bindings. After 250,000 candidate checks it rejects further
work. Each result includes one supporting sequence of graph names and
zero-based source row positions in pattern order, even if the join ran in
reverse. Duplicate facts in the union need only one supporting source.
These reads do not append actions or change the DAG head.

A view over two different workspaces can use the following query.

```sparql
SELECT ?reviewer ?topic WHERE {
  ?s <urn:lab:reviewer> ?reviewer .
  ?s <urn:lab:topic> ?topic .
} LIMIT 50
```

To inspect which sources contain an assertion use
`SELECT ?g ?p ?o WHERE { GRAPH ?g { ?s ?p ?o } } LIMIT 100`.
