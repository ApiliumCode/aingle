# Restoring a lagging Studio voter with a live quorum

Use this procedure for **one previously enrolled voter** whose original data
directory, identity pin, membership and committed history are intact. The other
two voters must be running the transfer-capable build, in the same fixed group,
with a current-term commit and working Raft connectivity. They keep serving
reads and writes. The returning voter stays out of elections until it has
verified its local state or durably published a newer image.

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
  and while the image travels. Four attempts use separate challenges, a
  randomized 260–540 ms delay between attempts and a 60-second request
  timeout. Transport errors, HTTP 503 and a nonmatching witness can trigger
  retries. A bad witness cannot be distinguished from concurrent writes.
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

Run the real loopback drills with
`cargo test -j 2 -p aingle_cortex --test studio_raft_recovery live_quorum`.
Both stop one voter, write a signed revision and reservation on the surviving
quorum, restore the voter, check replication through the new boundary,
stop the former leader, release with a proof, rejoin the former leader
through ordinary WAL replication and restart the restored voter. The auto
drill also checks a repeated startup without replacing the WAL, strict mode
at equality, missing state, changed identity and unavailable peers.
