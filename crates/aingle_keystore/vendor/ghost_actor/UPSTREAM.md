# ghost_actor 0.3.0-alpha.6

Source [holochain/ghost_actor](https://github.com/holochain/ghost_actor/tree/8f4ae95b04a7a0bcaba5e01dfe78f26378deddb8/crates/ghost_actor), Apache-2.0.
The crates.io archive has SHA-256 `8a34addaffa7d2c80637807444f171c646cad7549fcdac8019544034678f76d5`.

The local manifest uses pastey under the original macro path and the adjacent
must_future source. The unused macro re-export and unused response trace field
were removed. The configuration propagation test uses the always-false
`cfg(any())` condition accepted by current Rust. The upstream examples and
lockfile are omitted.

Remove this copy once the legacy actor clients can use an upstream version
without paste and pin-utils.
