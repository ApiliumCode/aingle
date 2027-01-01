# Replicating two signed catalog revisions in the Studio Raft lab

This drill records **200 catalog entries** in three Raft records. They are the
deterministic genesis and two signed versions of a 100-partition catalog. Each
version describes 100 million live facts. The partition stores remain separate.
The drill checks catalog signatures, counts, ownership and the change of one
partition head. Verify the partition contents and the replacement action at the
source before exporting their heads. A signed catalog alone cannot establish
that the source data exist or prove how a writer moved between two tips.

Use Python 3.10+, `blake3`, `cryptography` and OpenSSL 3 on the controller.
Use the [three-voter setup](../crates/aingle_raft/STUDIO_RECOVERY.md) with
a Córtex binary supporting `POST /api/v1/studio/raft/verify`. The two Python
libraries are only needed on the controller. No partition private keys are
passed to the lab. Keep the two original source lists and the resulting public
manifest digest with the experiment evidence.

## Generate a new pair

Make `before.json` and `after.json` each an ordered JSON array of 100 objects,
or an object with the array in `parts`. Each object has `signer` and `tip` as
64 lowercase hex characters and an integer `count` between 1 and 10,000,000.
If `slot` is present it must equal the zero-based array position. Use only
public data as input. Each signer must be unique within a version. The count
and signer of every partition must remain unchanged. Exactly the tip of
slot 99 must change, or pass `--slot N` to select a different slot.

```sh
python3 scripts/raft_catalog.py sign --before before.json --after after.json --out catalog-pair
```

The generator creates two distinct ephemeral Ed25519 keys in memory. It signs
both revisions with the same catalog key and countersigns the ordered inserts
with the same lab user. It never writes either private key. Use this mode for a
disposable experiment. Keep a separate persistent writer for future revisions.

## Package an existing pair

Use the first two consecutive signed Studio catalog receipts exported through
`GET /api/v1/dag/action/<hash>`, starting at genesis. Pin the catalog signer
and both action hashes independently. Existing signatures are verified and
preserved. Unsigned display and procedure fields are normalized.

```sh
python3 scripts/raft_catalog.py pack --before first.json --after second.json \
  --key "$CATALOG_KEY" --pin "$FIRST_HASH" --updated "$SECOND_HASH" --out catalog-pair
```

Both modes require a new output directory. They write `snapshot.json` and
`updated.json` as Studio action receipts, `result.json` with public fields
`key`, `pin`, `updated`, `parts`, `total`, `slot`, `old` and `new`, and the
self-contained `manifest.json`. To load the second version in Studio, use
`updated.json`, the catalog signer from `key` and the action hash from
`updated`. The CLI also prints the SHA-256 of the exact manifest bytes as
`manifest_sha256`. Record this digest independently as `MANIFEST_SHA`.

## Run and verify

```sh
python3 scripts/studio-raft-lab.py --local /path/to/aingle-cortex \
  --catalog-manifest catalog-pair/manifest.json --catalog-sha256 "$MANIFEST_SHA" --out raft-run
python3 scripts/studio-raft-lab.py --verify raft-run \
  --catalog-manifest catalog-pair/manifest.json --catalog-sha256 "$MANIFEST_SHA"
```

For three disposable hosts replace `--local /path/to/aingle-cortex` with
`--ssh-config ./lab.ssh --node lab1=10.4.0.11 --node lab2=10.4.0.12 --node lab3=10.4.0.13`.
Use the correct private addresses, pinned SSH host keys and remote binary path.
The manifest mode includes the immediate restart drill. The optional
`--power-cycle` procedure remains operator-controlled.

The controller verifies both node signatures and both embedded user signatures,
checks the canonical catalog rows and pins the group's binding to the manifest
digest. With a follower offline the majority publishes the first catalog and
reserves the next revision. The follower must recover that reservation. After
the leader stops, the new quorum must reject publication without the proof,
publish the second signed catalog with the proof and recover the old leader.
The immediate restart drill then checks a second election, a reservation and
cancellation by the smaller quorum, and native DAG verification on every
participating voter. Version 4 reports include the public catalog summary,
per-checkpoint byte lengths and binding digests, and eight native verification
results. The report depends on trusted voters and a trusted controller.

Native limits are 32 MiB for a command, 64 MiB plus 65,536 bytes for an append
request, and 256 MiB including the authenticator for online transfer. Each
manifest or source file is limited to 2 MiB. Run the offline regression tests
with `python3 scripts/test_raft_catalog.py -v`.
