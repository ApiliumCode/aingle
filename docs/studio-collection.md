# Planning reads and edits across Studio projects

A collection orders independent, editable Studio projects by slot. The private
writer accepts `POST /api/v1/studio/collection/plan` with
`Content-Type: application/json` and the local `x-aingle-studio-token`. Restore
mode omits this route. The reply is a routing plan and confers no permission
to read another project or commit an edit.

## Inputs and trust

The bridge supplies these fields with every operation.

| Field | Source |
| --- | --- |
| `catalog` | Complete JSON response from `GET /api/v1/dag/action/{hash}` for the individually signed Studio catalog import |
| `signer` | Catalog node public key pinned independently of that response |
| `pin` | Catalog action hash pinned independently of that response |
| `advances` | Optional list of `{"slot": 0, "actions": [...]}` objects with complete signed action responses in parent-to-child order |

The caller must protect its pinned values and retain the latest accepted
partition heads. An older valid catalog and suffix can still describe a
historical view. A planner cannot discover a newer remote head from a signed
receipt alone. No path, URL or process address comes from the signed rows.

The catalog follows the Studio `partitioned.py` v1 format. Its signed batch
contains a single insertion followed by the user proof. There are 1–128
ordered rows, one per project. Each literal is compact JSON with keys
`count`, `signer` and `tip` in that order. Each signer is unique and the
initial counts are 1–10,000,000 per project. Every predicate is
`urn:aingle:collection:v1:partition`. Each subject is
`urn:aingle:collection:v1:SNAPSHOT:slot:N`, where N starts at zero and
SNAPSHOT is the lowercase BLAKE3 hex digest of the compact JSON array of
those ordered project records. Keys and heads use 64 lowercase hex characters.

A slot can have one nonempty suffix. Its first parent must be the catalog
tip. Subsequent actions must extend the preceding hash with consecutive
sequence numbers. The planner verifies both the node signature and user
countersignature for every action, including those outside the requested
page. It derives counts from deletions and insertions, rejecting negative
counts, duplicate changes and counts over the project capacity. A project
may become empty. The planner cannot independently reconstruct a remote
project's original live set from counts. The bridge checks each selected
writer's verified signer, tip and actual count before using its data.

The request limit is 32 MiB. The compact catalog receipt is limited to 2 MiB.
Supply at most 1,024 suffix actions across the collection, each with at most
50,000 changes. Sign and pin a fresh catalog before exceeding these limits.
One verified view is cached per private router, keyed by the catalog, both
pins and all suffix receipts. The cache holds the resulting project records,
without the signed payloads. Changing one signature forces verification.

## Operations

Merge one of these objects into the input above.

| Request fields | Routing |
| --- | --- |
| `{"op":"read","position":3,"limit":64}` | Start at one-based global position 3. Read 1–512 rows across consecutive slots, stopping at the end. In an empty collection only position 1 is valid and returns an empty list. |
| `{"op":"insert","subject":"urn:site:a"}` | Select one slot by hashing the exact UTF-8 subject with BLAKE3. Interpret its first eight bytes as a little-endian unsigned integer modulo the number of slots. Use a Studio IRI without angle brackets. If its slot is full, the planner rejects the request. |
| `{"op":"replace","slot":1,"id":"FACT_ID","origin":"INSERTION_HASH"}` | Call the owning writer. It rechecks its signer, live head, count and the latest insertion of the currently live fact, even on a cache hit. |
| `{"op":"delete","slot":1,"id":"FACT_ID","origin":"INSERTION_HASH"}` | Same live checks as replacement. A reasserted fact has a new origin even when the triple ID is unchanged. |

Read and insert plans can be computed by any available private writer.
Replacements and deletions stay at the original slot, irrespective of how
a new subject would be routed. An insert subject must start with `urn:`,
`http://` or `https://` and fit the Studio limit of 1,024 characters.

## Consuming a plan

The reply includes `signer`, `pin`, `revision`, `total`, `slots` and `parts`.
The view revision is the lowercase BLAKE3 hex digest of the compact JSON
array `["aingle.collection.view.v1",pin,[[tip0,count0],[tip1,count1],...]]`.
All slots, including empty ones, contribute. Check this value on every
page. It identifies a vector of independently signed project heads, with
no globally atomic transaction or shared clock.

Each selected part includes `slot`, `signer`, `tip`, `count`, `start`,
`offset` and `limit`. The start is the number of live rows before the slot.
The offset is zero-based within it. For example, counts 3, 1 and 2 make
position 3 with limit 64 return three spans.

| Slot | Start | Offset | Limit |
| ---: | ---: | ---: | ---: |
| 0 | 0 | 2 | 1 |
| 1 | 3 | 0 | 1 |
| 2 | 4 | 0 | 2 |

Read each span using the private temporal `frame` operation with both
`base` and `target` equal to the expected tip. Combine complete replies in
slot order. Reject the page if any selected writer fails or disagrees.

For an edit, the one selected part has zero offset and limit. Use its tip
as the base for the normal preview, user signature and revision commit.
The existing policy and stale-head checks remain in force. Planning does
not reserve capacity or write an action. After a successful commit preserve
its signed action as the next advance for that slot.

Run `cargo test --locked -p aingle_cortex --lib rest::studio::policy_tests::collection`
to exercise routing, catalog verification, advances and live origins.
