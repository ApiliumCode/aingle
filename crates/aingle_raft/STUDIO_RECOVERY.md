# Restoring a lagging Studio voter with a live quorum

Use this procedure for **one previously enrolled voter** whose original data
directory, identity pin, membership and committed history are intact. The other
two voters must be running the transfer-capable build, in the same fixed group,
with a current-term commit and working Raft connectivity. They keep serving
reads and writes. The returning voter stays out of elections until it has
verified its local state or durably published a newer image.

## Preparing a private partition standby

The token-protected loopback API exposes `GET /api/v1/studio/raft/mirror/head`
and `GET /api/v1/studio/raft/mirror/records/{first}/{last}` on all voters.
The head is wrapped in `applied`. The inclusive, one-based range returns up
to 128 applied actions per page. These local reads can lag a majority.
They provide input for a private projection only. Never serve a client,
sign an edit or decide the outcome of a reservation from these responses.

The Studio supervisor checks the project, signer, binding and signed parent
chain, then compares the projection with a fresh majority-confirmed claim.
The authenticated loopback child started with `AINGLE_STUDIO_WARM_PARTITION=1`
accepts signed increments until its one-way promotion. Keep the child token
private. Only the supervisor holds the authority to request promotion and
must keep checking its epoch for the lifetime of the listener.

## Choosing a startup mode

| `online_catch_up` | Behavior before participating in elections |
| --- | --- |
| omitted or `false` | Normal startup. Replay the original WAL and use standard Raft replication for any retained suffix. |
| `true` | Require an authenticated image strictly newer than the entire local log. An already-current voter stops. |
| `"auto"` | Require fresh evidence from both live peers. Keep an exactly current WAL or install a verified newer image. Any other state stops startup. |

Use either online setting **only on the returning voter**. Neither can be
combined with `--studio-raft-init`. For a full group restart, start the two
intact voters in normal mode first, wait for an elected leader and a
current-term commit, then start the returning voter. If all three start in
online mode, each waits for the others before serving Raft. No leader can
be elected and all three eventually fail closed.

## Procedure

1. Stop only the lagging voter. Keep its original configuration and credentials.
   In a private copy of that voter's JSON configuration set
   `"online_catch_up": "auto"`, or use `true` for a forced advance.
2. Run `aingle-cortex --studio-raft /private/returning-voter.json`. Use the same
   pinned peer addresses, project, signer, binding and private files as before.
   Public network transport still requires mutual TLS.
3. Check stderr for the voter ID, committed index and either `recovered` or
   `already current`. The local, token-protected
   `POST /api/v1/studio/raft/checkpoint` reports the checkpoint loaded at
   startup as `restored_index` and the current checkpoint as `index`. After
   normal replay, `restored_index` may be older or null. After installation
   it must match the recovery index. Verify that a later quorum write also
   advances the returning voter's index.
4. Restore the original configuration for regular restarts. Reusing `"auto"`
   requires a live pair on **every** start. Never retry enrollment after a
   failed transfer.

## What is verified

The returning voter holds its directory lock, restores its authenticated
checkpoint, then replays its committed WAL. It asks the two configured peers
in parallel for independently authenticated evidence of the same applied
state. Only the peer with the lower ID sends the full bytes. The other sends
a 32-byte authenticator. Each response binds the source, target, group,
fresh random challenge and exact serialized image. The leader must pass a
ReadIndex quorum barrier. The RPC bearer token alone cannot generate either
authenticator. These checks assume trusted voters with a shared group secret,
as in the existing Raft protocol. They do not tolerate a Byzantine voter with
the group secret.

The target checks the full signed DAG, deterministic genesis, author proofs,
live triples, pinned imports, project identity, membership, epoch and original
signed prefix. An outstanding reservation remains in the replicated state.
Releasing it still requires the existing marker proof and writer fencing
procedure. For an equal index, `"auto"` requires the exact same committed
log ID, committed vote and WAL tail, plus byte-for-byte equality of the
complete serialized projection, including the reservation. It preserves the
existing WAL and checkpoint. A higher local vote, any uncommitted suffix
or a divergent projection prevents this path.

Installation requires a non-regressing vote and an image strictly ahead of
the entire local log, including any uncommitted tail. The target stages a new
WAL generation, reads it back, publishes through the atomic manifest and
reopens the checkpoint before serving. Ordinary Raft replication carries
subsequent writes.
The source voters retain their WAL. The target's new generation contains
the fixed membership anchor, the authenticated full checkpoint and all
subsequent Raft entries as they arrive. Normal starts without the flag still
catch up automatically from a leader that retains the needed log suffix.

## Limits and failure handling

- Even when already current, `"auto"` requests the full image and witness.
  The image including its tag is bounded at 256 MiB. Sources serialize the
  full projection in memory and the receiver checks its size while reading.
  Plan memory for the old and new state plus the serialized image.
  The mutable graph's 10 million fact limit is separate. At that size even
  the JSON array of live triple IDs exceeds the image cap. Use normal WAL
  catch-up where the required log suffix is retained. A snapshot of that
  size cannot be transferred using this procedure.
- A transfer needs a brief interval in which the sources capture the same
  committed index. Writes can proceed while the leader confirms its quorum
  and while the image travels. Each attempt uses a new challenge, a
  randomized 260–540 ms delay between attempts and a 60-second request
  timeout. Strict mode makes up to four attempts. In `"auto"` mode a
  supervisor can restart a failed leader immediately, while the two survivors
  are still electing its successor. After four attempts the voter may schedule
  retries for transport errors or HTTP 503 within a 9.6-second window measured
  from the first request, up to 32 attempts in total. The final delay and
  request can finish after the window. Four nonmatching witnesses stop either
  mode. A bad witness cannot be distinguished from concurrent writes.
  Every retry discards both responses. A malformed or unauthenticated image,
  an oversized response or a failed validation stops startup. Sustained writes
  or an election can prevent agreement. Retry when load subsides. There is
  no automatic bypass or fallback.
- Missing credentials, an unavailable peer, an invalid image, an unreadable
  WAL or a changed identity stop startup. If publication was interrupted,
  restart in normal mode to recover the last published generation before
  retrying. Never delete or reset the voter directory to force a transfer.
- A lost voter still requires permanent fencing and the existing stopped-group
  replacement procedure. Generic Raft snapshot upload remains disabled.

## Verify the published DAG of one voter

After `POST /api/v1/studio/raft/checkpoint`, send an empty
`POST /api/v1/studio/raft/verify` to that voter's **loopback API** with
exactly one `x-aingle-studio-token` header. The cluster secret is not an API
credential. Missing, duplicate or wrong tokens receive HTTP 403. A nonempty
body receives HTTP 413. The response is marked `Cache-Control: no-store`.

The verifier authenticates the checkpoint file with the local checkpoint key,
compares the BLAKE3 digest of its complete typed projection with the applied
state, replays the deterministic genesis, parent links, action hashes,
signatures, user proofs and live triples, and rechecks the local committed and
applied log IDs. It returns `index`, `tip`, `signer`, `actions`, `live` and
`projection_blake3`. Compare the expected signer and DAG head with trusted
state. Compare digests across voters at the same Raft index. A successful
response verifies a local checkpoint. It does not confirm a quorum, grant
leadership, attest to later commits or replace full WAL recovery at startup.
Use the leader's `GET /api/v1/studio/raft/head` for a linearizable head read.

Verification runs on a blocking worker, holding the single publication permit
until replay finishes, even if the client disconnects. It reads one full
checkpoint, clones the local projection and rebuilds the live set. Allow memory
for those structures. A busy voter, stale, missing or corrupt checkpoint, empty
DAG or concurrent commit gives HTTP 503. On a busy or advancing voter, wait for
a quiet interval, checkpoint and retry. Investigate persistent failures before
restarting. The verifier never repairs or replaces a file.

Run the real loopback drills with
`cargo test -j 2 -p aingle_cortex --test studio_raft_recovery live_quorum`.
Both stop one voter, write a signed revision and reservation on the surviving
quorum, restore the voter, check replication through the new boundary,
stop the former leader, release with a proof, rejoin the former leader
through ordinary WAL replication and restart the restored voter. The auto
drill also checks a repeated startup without replacing the WAL, strict mode
at equality, missing state, changed identity and unavailable peers.

## Reproducible three-host drill

Run `scripts/studio-raft-lab.py` from the repository root against **three
disposable Linux hosts**. It starts its own processes in new directories,
kills a follower, publishes a signed edit, recovers the follower, restarts
it in auto mode, kills the original leader and publishes a second edit with
the new quorum. It then recovers the former leader in auto mode from the
new majority's later-term checkpoint. The two signed
records in `crates/aingle_raft/lab-records.json` are public synthetic
fixtures. Each contains a node signature and a proof from a fictitious user.
Use these records only in a lab.

Install the same Linux `aingle-cortex` binary with the `dag` feature at
`/usr/local/bin/aingle-cortex` on all hosts, or pass `--remote-bin` with
another absolute path. Provide Python 3.10 or later, distinct machine IDs,
synchronized clocks and an unprivileged account with a writable persistent
home directory. Allow TCP 17440 between the three voter IPs. The client API
uses only 127.0.0.1:17441 on each host. Do not expose it or forward ports.
Use `--raft-port` and `--api-port` to change those defaults.

The controller needs Python 3.10 or later, OpenSSL 3 and OpenSSH with the
three host keys already verified. Configure each SSH alias with its
`HostName`, `User`, `IdentityFile` and `UserKnownHostsFile` in a dedicated
SSH config. The controller disables agent use, forwarding and interactive
prompts. The Raft addresses can differ from the SSH management addresses.
The output directory must be new.

```sh
python3 scripts/studio-raft-lab.py --ssh-config ./lab.ssh \
  --node lab1=10.4.0.11 --node lab2=10.4.0.12 --node lab3=10.4.0.13 \
  --out ./raft-run
python3 scripts/studio-raft-lab.py --verify ./raft-run
```

By default the interruption kills only the lab process. For a real reboot
add `--power-cycle` and coordinate the following two pauses separately.
The script makes no cloud API calls. Each pause times out after 15 minutes.

1. When `raft-run/control.json` shows `"stage": "await-down"`, map `voter`
   to the one-based order of the three `--node` arguments. Power off only
   that machine. Once its stopped state is confirmed, create the empty file
   `raft-run/down`. The script waits for the SSH session to end before it
   issues the signed edit and leaves another reservation outstanding.
2. Wait for `"stage": "await-up"`. Power the same host back on with the
   original disk and addresses. Once SSH is ready, create `raft-run/up`.
   The controller checks that the machine fingerprint and executable match
   and that the boot ID changed. It starts the existing voter with
   `"online_catch_up": "auto"`.

The controller generates a temporary CA, separate leaf certificates and
fresh credentials. It sends each host its own configuration over SSH.
Normal completion stops the child processes and removes their private lab
directories. After a lost session during a power cycle, check the interrupted
host for `~/.aingle-raft-lab-<run>-<voter>` using the run ID in
`control.json`. Treat any residual lab credentials as private.

For a local rehearsal, use
`python3 scripts/studio-raft-lab.py --local /path/to/aingle-cortex --out ./raft-local`.
It uses three processes on loopback with mutual TLS and ephemeral ports.
The report labels this topology separately.

### Immediate supervisor restart

Add `--rapid-rejoin` to the local or three-host invocation to continue the
standard drill with a second leader failure. Use a binary with the verification
endpoint on all three voters. For example, from the repository root run

```sh
python3 scripts/studio-raft-lab.py --local /path/to/aingle-cortex --rapid-rejoin --out ./raft-rapid
python3 scripts/studio-raft-lab.py --verify ./raft-rapid --rapid-rejoin
```

The controller kills the current leader and starts it once in `"auto"` mode
before polling for a new leader. It checks full checkpoint agreement and
native DAG verification, then stops the third voter. The new leader and
recovered process must commit a reservation and a proof-authorized cancellation
without changing the signed history. The third voter then rejoins automatically.
Each of these three phases records verification on every participating voter.
Version 3 reports require all eight audit results, matching projection digests,
preserved voter identities, fresh WAL generations on the returning voters and a
later committed index. Version 2 reports from the original drill remain
verifiable without the additional flag. Timings include controller calls and
polling. Process supervision still belongs to the host.

### Reading the evidence

`report.json` records UTC phases, binary and certificate fingerprints,
negative authorization checks, per-voter committed checkpoint indices,
SHA-256 digests of the serialized projections, signed records and WAL
generations. Recovery durations include startup and polling through
checkpoint agreement. The drill requires matching projections from the live
pair while the follower is absent, exact recovery of the pending reservation,
no second generation on the equal restart, HTTP 403 for publication without
the marker and agreement across all three voters after the final write.

The offline `--verify` command checks `report.sha256`, the phase and quorum
invariants, the public fixtures and the node's Ed25519 signatures over the
record hashes. Córtex checks the action hashes and user proofs during the
live run. To independently recompute all three fixture hashes and check
the two node signatures, two user proofs and the unsigned deterministic
genesis with the Rust engine, run
`cargo test --locked -j 3 -p aingle_raft --features dag --lib lab_records`.
Keep the printed report digest in an independent log to detect
replacement of both files. The report relies on trusted hosts and controller.
It cannot independently attest to a provider power event or prove an SLA.

### Rehearse on an isolated Docker network

Use Python 3.11+, OpenSSL, a local Docker daemon, a Linux amd64 Córtex build
and a trusted local image with Python 3, libssl and libsodium. Set the image
and binary paths explicitly. The image provides the runtime libraries only.
The runner checks the hash of the supplied executable on each voter.

```sh
python scripts/studio-raft-containers.py --image "$STUDIO_IMAGE" \
  --binary "$LINUX_CORTEX" --out ./container-drill
python scripts/studio-raft-lab.py --verify ./container-drill
```

This adapter runs three unprivileged containers on a temporary internal
bridge with no published ports. It stops individual processes, keeps their
data on tmpfs across restarts and removes the labeled lab containers and
bridge at the end. The report identifies the shared host topology. Use the
three-host procedure for independent kernel, disk and power failure tests.
