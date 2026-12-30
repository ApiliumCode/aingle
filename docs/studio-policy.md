# Studio writer policy

The private Córtex writer can limit which facts a registered signer may insert or retract through `POST /api/v1/studio/revision`. Set `AINGLE_STUDIO_POLICY` to an **absolute path** in the writer process environment before launch. The operator should control this file, its parent directory and the separate `AINGLE_STUDIO_ACCOUNTS` registry. Keep both files outside any directory served to clients.

With the variable unset, the existing [registered signer and signature checks](../crates/aingle_cortex/WITNESSES.md#local-guarantee) apply as before. With it set, the writer denies each revision unless every change is authorized. An empty path, relative path, missing or unreadable file, invalid policy or file larger than 1 MiB blocks writes. The writer returns HTTP 403 for policy failures. It never falls back to a previous policy or to registry-only access.

## Example

Save the following UTF-8 JSON after replacing each key with the corresponding lowercase Ed25519 public key from the registry. Never put private signing keys in this file.

```json
{
  "version": 1,
  "roles": [
    {
      "name": "catalog",
      "grants": [
        {
          "actions": ["insert", "remove"],
          "subject_prefix": "urn:books:",
          "predicate": "urn:title"
        },
        {
          "actions": ["insert"],
          "subject_prefix": "urn:books:",
          "predicate": "urn:author"
        }
      ]
    },
    {
      "name": "shapes",
      "grants": [
        {
          "actions": ["insert", "remove"],
          "subject_prefix": "*",
          "predicate": "urn:aingle:studio:shacl",
          "schema": true
        }
      ]
    }
  ],
  "bindings": [
    { "account": "alice", "key": "<alice-public-key>", "roles": ["catalog"] },
    { "account": "bob", "key": "<bob-public-key>", "roles": ["catalog", "shapes"] }
  ],
  "schema_prefixes": ["urn:books:rules:"]
}
```

Alice can add titles and authors to ordinary books and remove titles. A request to replace an author would need permission to remove the previous author as well. Bob additionally manages Studio shape definitions. Neither may edit titles on `urn:books:rules:` subjects.

## Matching and validation

- Version 1 requires `roles` and `bindings`. Role names must be unique and nonblank. Each account can occur in one binding and all referenced roles must exist. Unknown fields, unsupported versions, malformed signing keys and unknown actions invalidate the entire file. Empty roles or bindings grant no access.
- The account and public key must match both the registry and the binding. Rotating a registered key requires updating the binding. The signed digest still covers the precise ordered changes, parent and node key. A grant cannot substitute for a valid user signature.
- Each fact must match **one complete grant** from any of the signer's roles. Specify `insert`, `remove` or both once each in `actions`. Both filters are required. The subject uses a literal prefix and the predicate uses exact equality, both case-sensitive. Use the complete string `"*"` for all subjects or predicates. Empty filters, whitespace and partial wildcards are invalid. Include a delimiter such as the final colon in `urn:books:` to avoid matching unrelated names.
- With policy enabled, a grant also needs `"schema": true` for the Studio SHACL identifier `urn:aingle:studio:shacl` as subject or predicate, and for the RDFS predicates `domain`, `range`, `subClassOf` and `subPropertyOf` in the `http://www.w3.org/2000/01/rdf-schema#` namespace. The same grant is required for `owl:inverseOf`, `owl:equivalentClass` and `owl:equivalentProperty`, or for an `rdf:type` assertion whose named object is `owl:TransitiveProperty` or `owl:SymmetricProperty`. These declarations use the full IRIs described in [revision reasoning](studio-reasoning.md). The optional `schema_prefixes` list adds literal prefixes for subjects or predicates. It defaults to an empty list. Schema permission defaults to false and still requires the action and filters to match.
- For removals, the writer retrieves the original subject, predicate and named object by triple ID under the graph write lock. A denied insertion or retraction aborts the whole batch before the node signs or persists it. The graph and revision tip remain unchanged.

## Operations and scope

The writer reads both files for each revision and uses one policy snapshot throughout the batch. Publish edits by replacing the file atomically. An in-progress revision may already have read the preceding policy. A policy is local operator configuration, outside the signed history. It governs new writes through this transport only. It does not filter reads, inspect objects or provenance, retroactively authorize historical signatures, or change archive verification and recovery. Restoring a graph requires provisioning the desired registry and policy separately.
