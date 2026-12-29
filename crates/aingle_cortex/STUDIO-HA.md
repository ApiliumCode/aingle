# Studio standby in Córtex 0.16

A Studio writer can maintain a second durable copy of its signed Semantic DAG
and live triples. Set `AINGLE_STUDIO_STANDBY` on the persistent loopback writer
to an absolute, dedicated, empty directory. Put it on a separate local volume
that supports exclusive locking and durable flushes. Keep the primary database
and its parent directory outside that directory. The standby contains the full
records and user proofs. Give it the same filesystem protection as the primary.

For example, the Studio host can launch its existing child with
`--host 127.0.0.1 --db /srv/studio/graph` and
`AINGLE_STUDIO_STANDBY=/mnt/second-volume/studio`. Keep the usual
`AINGLE_STUDIO_TOKEN`, account registry, policy and any enrolled witness group.
The writer owns both Sled handles. No second network listener is opened.
A writer without enrollment retains the original commit path.

## Enrollment and recovery

1. Stop other writers and preserve a verified backup and the existing node
   identity. Initial enrollment reads and verifies the primary history and
   materialized triples. It replays the original actions into the second
   volume in parent order. No action is regenerated or re-signed.
2. The secondary directory contains a public pairing record named `pair` and
   the Sled database `graph/`. Each database also pins the pair identifier
   and its own role outside the action namespace. Keep the original
   `node.key` exclusively with the writer. Never launch either database
   with an older binary that does not enforce pairing.
3. Every accepted revision must pass the existing account, authorization,
   base, actor proof and witness conflict checks. Under the primary write
   lock Córtex signs once, commits and flushes the standby, then commits and
   flushes the same action on the primary before returning the hash.
4. An uncertain write stops further writes. Restart with the same paths,
   identity and configuration. Córtex verifies both histories, including
   user proofs and live triple identities. If the primary is an exact prefix
   of the paired standby it replays the missing signed suffix before serving.
   A request whose response was lost may already be durable. Read the
   recovered tip before deciding whether a new edit is needed.
5. A missing, older, mismatched or divergent standby stops startup. Preserve
   both copies, restore the original storage or a verified matching backup,
   and compare the recovered history with independent witness evidence.
   Removing the environment variable cannot disable an enrolled primary.
   A completely lost primary needs a matching enrolled backup and the
   original key. There is no automatic promotion of the secondary.

## Health and verification

Send `GET /api/v1/studio/ha` with the usual `x-aingle-studio-token`. The
response contains `enabled`, `ready`, `tip`, `standbyTip`, `signer` and
`actions` (including genesis). Require both flags, equal tips and the expected
signer for an enrolled writer. An unenrolled writer reports both flags false
and a null standby tip. The status checks current heads and pairing metadata.
It does not perform a full disk audit or predict whether the next flush will
succeed. Use `GET /api/v1/studio/recovery` for full primary verification.

In a separate isolated archive restore with only `AINGLE_STUDIO_RESTORE_KEY`,
the authenticated `POST /api/v1/studio/temporal` endpoint accepts only
`{"op":"impact","base":"<restored tip>","target":"<revision>","subject":"<IRI>"}`.
The query validates the pinned public key and signed history. It cannot sign
or modify an action. Other temporal operations are forbidden.

## Failure boundaries

This mode protects against a process interruption and a stale primary with
an intact pairing. It adds a second synchronous commit and a second set of
indexes. It does not keep writes available during loss of either volume or
the host. Simultaneous rollback of both stores requires independent evidence
to detect. Keep backups and [witnesses](WITNESSES.md) for that purpose.

The generic cluster Raft log does not fence Studio's private signer. This
mode excludes cluster, P2P, MCP, native-index and restore processes. There is
no timeout election, shared signing seed or claim of cross-host failover.

Run the Studio tests with
`cargo test --locked -p aingle_cortex --lib rest::studio::`. They include
a subprocess that exits between flushed storage transactions, divergent
signed histories, rejected replacement and rollback, and impact replay
using a public key alone. Run
`cargo test --locked -p aingle_cortex --test studio_ha` to exercise the
actual loopback listener, forced termination, restart and startup refusals.
