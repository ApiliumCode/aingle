# Explain an inference at a signed revision

Send an authenticated `POST /api/v1/studio/temporal` to the private Studio writer with the `x-aingle-studio-token` header. The head in `base` must still be current when the worker finishes. The writer verifies that `target` is the head or an ancestor. Restore mode disables this operation.

```json
{
  "op": "reason",
  "base": "<current head>",
  "target": "<revision>",
  "subject": "urn:ada",
  "depth": 6,
  "limit": 32
}
```

For example, assert that `urn:ada` has type `urn:engineer` and that `urn:engineer` is a subclass of `urn:person`. A query for `urn:ada` derives type `urn:person`. Retracting the subclass declaration removes this proof at the new head. The older revision still explains it. Reasserting the declaration gives the premise a new origin.

## Reading a proof

Verify `native`, `signer`, `base` and `target` against trusted state. Every entry in `rows` contains an asserted `id`, its signed revision `origin`, and the `subject`, `predicate` and `object`. A node object has the form `{"node":"urn:person"}`. A JSON string is a literal, even when it resembles an IRI.

Each entry in `inferences` describes a new conclusion for the requested subject. Its `id` uses the ordinary triple identity function. Its `support` lists the IDs of all required assertions in `rows`. Read `steps` in order. Each step names its `rule`, the derived triple and ID, and the IDs of its `premises` from the evidence or earlier steps. The conclusion also reports the final `rule`, the ordered list of `rules` and proof `depth`. A conclusion has one deterministic explanation even when several proofs exist.

Only assertions are signed. The worker keeps all derived triples in the current request and writes nothing to the graph, DAG or a cross-revision cache. Inferences confer no permissions.

## Supported declarations

Use full IRIs in the graph. The compact names below identify rule labels in explanations.

| Namespace | Supported semantics |
| --- | --- |
| `rdf:` = `http://www.w3.org/1999/02/22-rdf-syntax-ns#` | `type` assigns a class or declares the property characteristics below. |
| `rdfs:` = `http://www.w3.org/2000/01/rdf-schema#` | `subClassOf` and `subPropertyOf` chain and propagate types and assertions. `domain` types a subject. `range` types a named object. |
| `owl:` = `http://www.w3.org/2002/07/owl#` | `equivalentClass` and `equivalentProperty` give inclusions in both directions. `inverseOf`, `TransitiveProperty` and `SymmetricProperty` derive edges between named nodes. |

For distinct named classes, inclusions in both directions also prove `owl:equivalentClass`. The same rule for mutual subproperties proves `owl:equivalentProperty`. These are the [OWL 2 RL schema rules](https://www.w3.org/TR/owl2-profiles/#Reasoning_in_OWL_2_RL_and_RDF_Graphs) `scm-eqc2` and `scm-eqp2`. Query the class or property itself to see both premises in the explanation. Either direction can follow from a chain within the depth and work limits. A type assertion or a literal cannot supply the reverse inclusion.

This finite subset omits equality merging, existential witnesses and negation. The writer's [schema grants](studio-policy.md) apply to explicit declarations. An absent conclusion is no evidence of falsity.

## Bounds and coverage

The subject is a URN or HTTP(S) IRI of at most 4,096 bytes. Defaults are six levels of inference and 32 conclusions. Valid ranges are 1–8 and 1–64 respectively.

- For `scope: "revision"` the worker considers every live assertion at the target. It selects this path for at most 4,096 facts within a conservative 1 MiB estimate.
- For larger revisions the worker follows outgoing facts from the requested subject, then their predicates and named objects in breadth-first order. It visits at most 256 live rows per subject and 4,096 overall with a 1 MiB term budget. Incoming-only facts and remote schema declarations can be missed. Terms over 8,192 bytes also force a partial answer.
- `examined` counts assertions passed to the rule engine. Every `neighborhood` response has `truncated: true`. The engine also marks partial results on reaching a depth, output or work limit. A closure admits 8,192 total steps and up to 131,072 work units counting row visits and rule candidates. The response is bounded to 2 MiB. A proof with more than 64 combined premises and derived steps is omitted in full.

Run `cargo test --locked -p aingle_logic --lib engine::entailment` for rule tests and `cargo test --locked -p aingle_cortex --lib reasoning` for revision, policy and neighborhood tests.
