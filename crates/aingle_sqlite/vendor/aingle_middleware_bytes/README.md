# AIngle middleware bytes

Source [aingle_middleware_bytes 0.0.3](https://crates.io/crates/aingle_middleware_bytes/0.0.3), MIT, AIngle Dev Team.
The standalone SQLite and Wasm builds use rmp-serde 1.3 with named struct
fields. The streaming adapter writes externally tagged unit variants as
single-entry maps with a nil value so older guests can still read them.
Decoding accepts both the original map and the newer string representation.
Keep this patch until the published codec preserves that wire format.
