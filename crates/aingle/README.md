# Wasmer 7 guest ABI

This independent Cargo workspace keeps the [host adapter](vendor/aingle_wasmer_host/)
and its guest compatibility tests. There is no conductor executable or network
service here. The product workspace has a separate lockfile and toolchain.

The [ABI tests](vendor/aingle_wasmer_host/tests/guest_abi.rs) use inline Wasm
fixtures to check both allocator prefixes, indirect host calls, fresh stores,
MessagePack round trips and invalid guest results. Linux also checks instruction
budgets through the native compiler. The Windows V8 backend lacks this middleware.
The default module cache keeps compiled code in memory and does not apply an
instruction budget.

See [dependencies and verification](vendor/README.md) for the pinned versions,
licenses and commands. The [Wasmer 6 host](https://github.com/ApiliumCode/aingle-wasmer)
is maintained separately.
