# Signed revisions and optional Córtex witnesses

A private workstation uses a single writer. A dedicated Córtex peer can retain signed links between successive revisions. Each operator chooses their own peers, signing keys and TLS trust roots. There is no discovery, public ledger, Apilium endpoint, global consensus or replication of triples in this protocol.

## Local guarantee

The Studio child calls `GraphDB::require_user_revisions` before serving the editable graph. This seals its Sled policy even at genesis. The signer pin, the user requirement, the current tip, the action and the materialized changes live in the same storage system. A new revision verifies its parent, increasing sequence, signatures and mutations before an atomic update. Direct triple writes, arbitrary action insertion, tip replacement and pruning are rejected on sealed stores, including after a plain reopen. This is a one-way change for that database. Keep a backup before enrolling an existing workspace. Ordinary unsealed graphs and other storage backends retain their own policies.

The private transport reads `AINGLE_STUDIO_ACCOUNTS` for every commit. The operator owns this JSON map from account to lowercase Ed25519 public key. An actor signs the raw 32-byte BLAKE3 digest of these LF-separated fields without a trailing newline.

```text
aingle-user-v1
node_public_key
parent_hash
account
actor_public_key
operations_digest
```

The last field is lowercase BLAKE3 hex over the compact UTF-8 JSON serialization of the ordered typed operations. Deletes come first. The proof is the last custom operation in the signed batch. Its author is `user:<account>`. Existing node-only history retains its original bytes. Once a user proof appears, a later node-only revision is invalid. The account binds a signing key to a local authorization decision. Verifying a historical signature alone cannot establish civil identity or the integrity of the operator's key directory.

## Start a witness

Use a separate private directory and a different node key for each witness. One journal tracks one source. Obtain the source's 64-character public key independently. Save it as `source.pub` alongside a dedicated PEM trust bundle `ca.pem`, a server certificate chain `cert.pem` with the correct DNS or IP subject alternative name, and its PEM private key `key.pem`. Use a private CA restricted to participating clients. The listener requires TLS 1.3 and a valid client certificate. TLS keys and Ed25519 node keys have different purposes.

```sh
export AINGLE_WITNESS_DIR=/private/witness-a
AINGLE_WITNESS_INIT=1 aingle-cortex --db "$AINGLE_WITNESS_DIR/graph.sled" --host 127.0.0.1 --port 49131
```

Supply the initialization flag once. Restart without it. A missing journal then stops startup. Protect `node.key` beside the database and `checkpoints.sled` in the witness directory. Pin the public key from the node's startup log on the client through an independent channel. For use across hosts, choose the intended private interface and certificate. Keep witnesses on independent machines and under independent administrative control for protection against local replacement.

## Wire protocol

The dedicated listener exposes only `POST /api/v1/witness` with a 2 KiB JSON limit. Send a random 32-byte nonce in lowercase hexadecimal. Omit `checkpoint` to request the current head. To advance, supply the object returned by the source's private `GET /api/v1/studio/checkpoint/{hash}` route. The object contains `signer`, `parent`, `tip`, integer `seq` and `signature`. All hashes, keys and signatures use lowercase hex. The witness starts at deterministic empty genesis, verifies the source signature, requires its current tip as parent and a strictly increasing sequence, and flushes the atomic journal update before returning a signed receipt. Repeating the current link is idempotent. A conflicting successor returns HTTP 409.

The source signs the BLAKE3 digest of these LF-separated fields in order, without a trailing newline.

```text
aingle-checkpoint-v1
signer
parent
tip
seq
```

The witness returns the following fields and a signature computed in the same manner over the listed domain and values.

```text
aingle-witness-v1
witness
signer
tip
seq
nonce
```

Check the pinned keys, nonce, sequence, tip and signature. Count each witness key once. A fresh query establishes the current report of that peer. An exported receipt only demonstrates what it previously signed. A witness sees revision frequency, sequence, identifiers and connection metadata. It cannot certify the graph's contents, recover deleted data or prevent colluding peers from lying. Keep independent backups.
