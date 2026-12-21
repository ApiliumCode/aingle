# aingle_time

UTC timestamps for AIngle 0.11. The graph re-exports this type as
`aingle_graph::Timestamp`. Use `aingle_time::Duration` for arithmetic.

```rust
use aingle_time::{Duration, Timestamp};

let t: Timestamp = "2024-03-01T01:15:00.120+02:30".parse()?;
assert_eq!(t.to_rfc3339_z(), "2024-02-29T22:45:00.120Z");
assert_eq!(t.to_rfc3339(), "2024-02-29T22:45:00.120+00:00");
let next = t.checked_add(Duration::minutes(15)).unwrap();
assert_eq!(next.as_hms(), (23, 0, 0));
# Ok::<(), aingle_time::ParseError>(())
```

Serde uses the UTC `Z` suffix for JSON and binary records. DAG v1 actions and
WAL entries hash the `+00:00` form. Both encodings keep fractional seconds in
groups of three digits, up to nanoseconds. Rewriting either representation
can invalidate existing history. Preserve stored records during migration.

`Timestamp::from_timestamp(seconds, nanos)` returns `None` outside the supported
calendar. Leap seconds retain their original representation, with a fraction
of at least one billion nanoseconds on the preceding second. The optional
`graphql` feature exposes the original `DateTime` scalar.
