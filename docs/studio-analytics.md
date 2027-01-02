# Graph analytics on a signed revision

The private Studio writer accepts an authenticated `POST /api/v1/studio/temporal` with the `x-aingle-studio-token` header. Set `base` to the current signed head and `target` to the head or a verified ancestor. The operation has no write path and is unavailable in restore mode.

```json
{
  "op": "analytics",
  "base": "<current head>",
  "target": "<revision>",
  "predicates": ["urn:dependsOn", "urn:cites"],
  "analysis": {"algorithm": "shortest_path", "source": "urn:a", "destination": "urn:d", "max_hops": 16}
}
```

Only live node-valued assertions with a listed predicate participate. A string containing an IRI is still a literal. Vertices are exactly the endpoints of selected assertions. Multiple assertions with the same ordered endpoints contribute one directed arc. Path evidence uses the earliest still-live assertion in signed order. Self-links remain in directed edge counts and PageRank.

Check `native`, `signer`, `base`, `target` and `predicates` against trusted state. Every result includes `vertices`, distinct directed `edges` and pre-collapse `assertions`. The engine checks the head again before returning. If the head moves, refresh and retry with a verified base. Numeric results are derived from the signed graph. They have no separate signature.

## Choose an analysis

Replace the nested `analysis` object with one of these examples.

| Request | Interpretation |
| --- | --- |
| `{"algorithm":"pagerank","iterations":20,"limit":20}` | Uniform initial scores and teleportation, damping 0.85, and uniform redistribution of dangling mass. Returns the highest `ranks` by score with lexical ties. `residual` is the L1 distance between the last two iterates. |
| `{"algorithm":"components","limit":20}` | Weak connectivity ignores direction. Each entry in `components` gives the least lexical vertex as `representative`, vertex count and directed edge count. |
| `{"algorithm":"strong_components","limit":20}` | Within each strong component, every vertex can reach every other by a directed path. The response has `mode: "strong"`. Each entry in `components` gives its least lexical `representative`, `vertices`, internal directed `edges`, up to four lexical `members` and `membersTruncated`. Singleton components count even without a self-link. |
| `{"algorithm":"degree","direction":"in","limit":20}` | Select `in`, `out` or `total` (default). Each entry in `ranks` has `node`, `inDegree`, `outDegree`, `totalDegree` and the selected count as `score`. Results sort by descending score and then ascending node name, including zero scores when they fit. |
| `{"algorithm":"communities","iterations":20,"limit":20}` | Sequential label propagation on unique undirected neighbors. Self-links do not vote. Vertices update in lexical order, preferring the current label on a tie, then the least tied label. Returns `communities` with their least lexical member, size and internal directed edge count. Each entry samples up to four lexical `members` and reports `membersTruncated`. `iterations` reports actual passes. `converged` requires a pass without a change. |
| `{"algorithm":"shortest_path","source":"urn:a","destination":"urn:d","max_hops":16}` | Directed unweighted breadth-first search, with lexical vertex sequences breaking ties. `found` includes the hop `distance` and ordered `steps`. A known vertex reaches itself in zero hops. `depth_limit` means unvisited neighbors remained at the frontier. `unknown_vertex` and `unreachable` are distinct. |

Groups sort by decreasing size, then by representative. All group operations report `total`. Check `truncated` on rankings and group lists before interpreting the visible subset. Community assignments are heuristic and depend on graph structure and lexical order. The graph library also returns a representative per vertex.

For example, with arcs A → B, B → A and B → C, the weak component contains all three vertices. The strong components are {A, B} and {C}, with two and zero internal arcs. B still has an outgoing degree of two because the link to C counts for degree. A self-link contributes one to each direction and two to the total. Parallel assertions for the same ordered pair contribute only once per direction.

Each step contains the RDF subject, predicate and node object, the fact `id` and insertion `origin`. Verify its signed action and subsequent liveness using the [Studio archive and history protocol](studio-projection.md). To compare two revisions, keep the same verified base and predicate selection and change only the target.

## Work limits

Use 1–16 distinct predicates. Node and predicate names must fit 1–1,024 UTF-8 bytes. Defaults are 20 results, 20 iterations and 16 hops. The accepted ranges are 1–128 results, 1–100 iterations and 1–64 hops. Invalid input or an unverified target fails the request.

A projection accepts at most 20 million historical insertions through the selected revision, 10 million selected assertions, 2 million distinct vertices and 128 MiB of distinct vertex names. Iterative jobs require `(vertices + edges) × requested iterations ≤ 256,000,000`. An over-budget projection returns HTTP 422 without a partial answer. The writer serializes analytics with other temporal reads. Numerical work runs on a blocking worker, allowing ordinary signed edits to proceed.

Strong components use an iterative Tarjan traversal. Both strong components and degree counts take linear time in the projected vertices and arcs, with auxiliary space linear in the vertices. Neither accepts `iterations`. Their `limit` bounds the returned rows, while the calculation uses the whole selected projection.

## Reproduce the graph benchmark

```sh
cargo run --release --locked -p aingle_graph --example analytics -- 100000 5
cargo run --release --locked -p aingle_graph --example analytics -- 1000000 5
```

The example accepts a multiple of 1,000 vertices from 1,000 to 1,000,000 and 1–50 samples. It generates a ring, eight directed jumps and a shared hub in every 1,000-vertex block. A million input assertions yield 999,100 distinct directed arcs. It checks edge and component cardinality, PageRank mass, community membership boundaries and 100 directed routes in each sample. JSON lines report graph construction separately from the four algorithms.

These are single-process kernel timings on synthetic data. They exclude HTTP, authentication, signed replay and RDF term projection. For authenticated and historical behavior run `cargo test --locked -p aingle_cortex --lib rest::studio::policy_tests::analytics`.

## Local measurements

Measured on 30 December 2026 on Windows x86-64, Intel Core i7-11700, Rust 1.97.0 release profile, while other builds were running. The linked JSON lines contain the raw samples. Times are milliseconds. Construction ran once per graph, followed by five samples per algorithm. Each algorithm column shows its median.

| Vertices | Directed arcs | Build | PageRank, 20 iterations | Weak components | Communities | 100 paths |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| [100,000](benchmarks/analytics-1m.jsonl) | 999,100 | 41.07 | 31.31 | 3.16 | 59.12 | 2.67 |
| [1,000,000](benchmarks/analytics-10m.jsonl) | 9,991,000 | 524.83 | 173.65 | 32.10 | 738.88 | 183.53 |

Both runs found one component and one converged community per block. Each set of 100 paths had 430 hops in total. The largest graph has one million vertices across 1,000 disconnected blocks. These timings do not predict performance on a single densely connected component or establish a comparison with another database.

The benchmark executable had SHA-256 `cee70836ee64b580352fb174e97d3c0ee21c506eea47859ddcaa97477755e493`.

## Reproduce the authenticated benchmark

Use Python 3.11 or later in a virtual environment and the matching 0.17 Studio checkout. Supply the executable and Studio tools directory as arguments. On Windows the binary name ends in `.exe`.

```sh
cargo build --release --locked -p aingle_cortex --bin aingle-cortex
python -m pip install -r ../aingle-studio/tools/requirements.txt
python -B scripts/benchmark-studio-analytics.py target/release/aingle-cortex ../aingle-studio/tools
```

The script starts a disposable private writer on loopback, enrolls an editor and commits 20,000 signed links over 10,000 vertices. Each block contains 100 vertices with directed steps of one and seven, wrapping within the block. The first path request includes the initial temporal index update. The five subsequent samples per operation include loopback HTTP, authentication, projection of the selected links, computation and JSON decoding. Node startup, enrollment and signed writes are outside the timed requests.

On the same machine the first path took 107.813 ms. The [raw HTTP samples](benchmarks/analytics-http.jsonl) include the Córtex binary digest and five warm samples. Median times were 10.257 ms for PageRank, 9.910 ms for weak components, 10.615 ms for communities and 9.370 ms for a two-hop directed path. Retracting the first link changed the current distance to eight hops. The benchmark checked the exact original path and evidence at the previous revision, then verified the writer head.
