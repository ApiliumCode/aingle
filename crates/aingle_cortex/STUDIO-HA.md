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

## Dedicated three-voter journal

The dedicated Studio Raft process is separate from the paired writer above.
It stores one project's immutable records, import progress, writer epoch,
owner and pending reservation. It has no project signing seed. Use a private
configuration for each fixed voter, a loopback client API and authenticated
Raft transport. Use mutual TLS off loopback. Keep the shared group secret
separate from the Studio API token and from any writer credentials.

Start each new voter **once** with `aingle-cortex --studio-raft-init CONFIG`.
Only voter 1 initializes membership. Restart an enrolled voter with
`aingle-cortex --studio-raft CONFIG`. Never initialize a lost voter again.
Local checkpoints run after 256 applied entries and can be requested with
`POST /api/v1/studio/raft/checkpoint` using the Studio token. They do not
remove WAL segments. The dedicated RPC listener accepts no snapshot uploads.

### Offline compaction and replacement

These commands require downtime. The three arguments are private JSON voter
configurations, with the target first. The maintenance process must be able
to open the **original** survivor volumes exclusively on one trusted host.
Use storage that honors file locks, flushes and atomic renames. Adjust local
paths for mounted volumes if needed. Keep project, signer, binding, secret,
member addresses in their original order and each node ID unchanged.

1. Pause the writer. Record the authenticated leader response from
   `GET /api/v1/studio/raft/head` and preserve verified backups and independent
   witness evidence. For replacement, permanently fence the failed instance
   and its storage before continuing. Ensure the two survivors have elected
   a leader and caught up. For compaction, all three must be caught up.
2. Stop the voters. Run one of the following commands. For replacement,
   configure a new, **nonexistent** target data directory. The flag attests
   that the former instance cannot return. The tool cannot fence a host.

```sh
aingle-cortex --studio-raft-compact voter3.json voter1.json voter2.json
aingle-cortex --studio-raft-replace-fenced voter3.json voter1.json voter2.json
```

3. Check the reported voter and committed index. Restart with
   `--studio-raft`, wait for a quorum and compare the entire leader head and
   signed records against the pre-maintenance evidence. A pending reservation
   still requires the original marker proof and the normal writer recovery
   procedure. Do not retry an uncertain edit until its status is known.

Each source restores its own authenticated checkpoint and replays its
committed suffix. The transfer occurs in memory. The tool verifies signatures,
user proofs, parent order and materialized triples and compares the complete
canonical projections, vote and committed log ID. An uncommitted tail,
different projection or ballot, missing current-term commit or insufficient
membership stops maintenance. An existing compaction target must agree too.
A replacement cannot use a vote naming the missing voter as leader.

The target re-seals the complete projection under its own checkpoint key.
A new WAL generation retains the original membership anchor. A manifest
rename publishes the verified snapshot, vote, commit and purged boundary
together before old segments are removed. A crash may leave unreachable
files. Preserve them for diagnosis. A replacement has no startable identity
until installation succeeds. If interrupted, inspect the target before
retrying and use a fresh path for an incomplete replacement. Keep the
survivors intact. Never edit manifests, mix generations or downgrade a
compacted voter. If the quorum disagrees, resume normal catch-up on the
original survivors before attempting maintenance again.

This procedure does not protect against coordinated rollback of both
survivor volumes or compromise of the shared secret. Keep independent
witnesses and backups. Plan memory for the complete signed histories and
temporary projections. Startup verifies the signed actions again. History
size still grows with the number of accepted actions.

Run `cargo test --locked -p aingle_cortex --test studio_raft_recovery` for the
three-process drill and `cargo test --locked -p aingle_raft --features dag --lib`
for damaged checkpoints, diverging reservations, interrupted publication
and recovery across a compacted prefix.
