# AIngle Wasmer host

This adapter is derived from the [Apache-2.0 AIngle Wasmer host](https://github.com/ApiliumCode/aingle-wasmer/tree/d1406b8fc6d8240722095b5223659bc330c2eb6b/crates/host)
at revision `d1406b8fc6d8240722095b5223659bc330c2eb6b`. The [license](LICENSE)
and upstream error and serialization conventions are retained.

The conductor and adapter use one Wasmer 7.6 API. A compiled module stays in
process, keyed by its Wasm hash. Fresh stores clone the engine that compiled
the module so indirect host calls use the same signature registry. The cache
never deserializes native code from disk.

The guest ABI accepts the pinned ADK's `__hc__` allocator pair and the older
`__ai__` pair. Calls use a typed pointer and length, the packed success or
error bit from `aingle_wasmer_common`, and the same MessagePack encoding as
the guest. Guest ranges are validated before allocating an output buffer.
The native compiler also exposes a separate metered compilation path, with
one middleware instance per module. The default cache uses the platform's
standard engine, as in the pinned conductor. The Windows V8 backend does
not offer Wasmer's native compiler middleware.

See [runtime dependencies](../README.md) for platform requirements and tests.
