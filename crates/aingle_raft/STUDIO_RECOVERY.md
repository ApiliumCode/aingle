# Restoring a lagging Studio voter with a live quorum

Use this procedure for **one previously enrolled voter** whose original data
directory, identity pin, membership and committed history are intact. The other
two voters must be running the transfer-capable build, in the same fixed group,
with a current-term commit and working Raft connectivity. They keep serving
reads and writes. The returning voter stays out of elections until it has
verified and durably published the image.

1. Stop only the lagging voter. Keep its original configuration and credentials.
   In a private copy of that voter's JSON configuration set
   `"online_catch_up": true`. The setting defaults to false. It is incompatible
   with `--studio-raft-init`.
2. Run `aingle-cortex --studio-raft /private/returning-voter.json`. Use the same
   pinned peer addresses, project, signer, binding and private files as before.
   Public network transport still requires mutual TLS.
3. Check stderr for the recovered voter ID and committed index. The local,
   token-protected `POST /api/v1/studio/raft/checkpoint` reports that index as
   `restored_index` and the current checkpoint as `index`. Check that a later
   quorum write advances the returning voter's index too.
4. Use the original configuration for subsequent restarts. The opt-in requests
   a strictly newer image on **every** start. A voter already caught up should
   start in normal mode. Do not retry enrollment after a failed transfer.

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
procedure. The target rejects a regressing vote or an image at or behind its
local log tail, including an uncommitted tail. It stages a new WAL generation,
reads it back, publishes through the atomic manifest and reopens the checkpoint
before serving. Ordinary Raft replication carries subsequent writes.
The source voters retain their WAL. The target's new generation contains
the fixed membership anchor, the authenticated full checkpoint and all
subsequent Raft entries as they arrive. Normal starts without the flag still
catch up automatically from a leader that retains the needed log suffix.

## Limits and failure handling

- The image including its tag is bounded at 256 MiB. Sources serialize the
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
  timeout. Sustained writes or an election can prevent agreement.
  Retry when load subsides. There is no automatic bypass or fallback.
- Missing credentials, an unavailable peer, an invalid image, an unreadable
  WAL or a changed identity stop startup. If publication was interrupted,
  restart in normal mode to recover the last published generation before
  retrying. Never delete or reset the voter directory to force a transfer.
- A lost voter still requires permanent fencing and the existing stopped-group
  replacement procedure. Generic Raft snapshot upload remains disabled.

Run the real loopback drill with
`cargo test -j 2 -p aingle_cortex --test studio_raft_recovery live_quorum`.
It stops one voter, writes a signed revision and reservation on the surviving
quorum, restores the voter, checks replication through the new boundary,
stops the former leader, releases with a proof, rejoins the former leader
through ordinary WAL replication and restarts the restored voter.
