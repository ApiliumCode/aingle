# Legacy conductor runtime dependencies

The standalone conductor uses Rust 1.99 and Wasmer 7.6. Its workspace and
lockfile live in the parent directory. These patches are local to that
workspace. The product workspace and the guest fixture workspace keep their
own toolchains and lockfiles.

| Directory | Source | Local changes |
| --- | --- | --- |
| [aingle_wasmer_host](aingle_wasmer_host/README.md) | [AIngle Wasmer host, d1406b8](https://github.com/ApiliumCode/aingle-wasmer/tree/d1406b8fc6d8240722095b5223659bc330c2eb6b/crates/host) | AIngle guest ABI adapter and in-process module cache for Wasmer 7 |
| [wasmer](wasmer/LICENSE) | [wasmer 7.6.0](https://github.com/wasmerio/wasmer/tree/5684dea91d0d2d70d13ba667b77dcb2ff5ea123c/lib/api) | Switched identifier generation to `pastey` in the manifest and macro calls |
| [wasmer-derive](wasmer-derive/LICENSE) | [wasmer-derive 7.6.0](https://github.com/wasmerio/wasmer/tree/5684dea91d0d2d70d13ba667b77dcb2ff5ea123c/lib/derive) | Emit diagnostics with `syn::Error`, retaining the layout checks and generated padding logic, and test accepted and rejected layouts |
| [shared-buffer](shared-buffer/README.md) | [shared-buffer 0.1.4](https://github.com/wasmerio/shared-buffer/tree/65e72d29726a748b71f754846fef3dad7df64f61) | Updated the `memmap2` dependency to the 0.9 series |
| [linker-utils](linker-utils/README.md) | [linker-utils 0.11.0](https://github.com/wild-linker/wild/tree/e856d81f6683cad80b9fe0ebf1a0c3c403c6fe11/linker-utils) | Switched identifier generation to `pastey` in the manifest and ELF macro |

The four registry patches use the published crate sources and retain the
upstream licenses. Each manifest disables publishing. The Wasmer API patch
includes the original build script and V8 C header. The registry patches omit
crate-local locks, packaging metadata and external integration suites.
When updating Wasmer, keep the API, derive crate and middleware on the same
release. Remove each patch once its upstream dependency has been updated.

## Verification

Run the following from the repository root with Rust 1.99.0 and the
`wasm32-unknown-unknown` target installed. Linux uses Cranelift and requires
a native C compiler. Windows x86-64 uses V8 and requires the MSVC build tools,
libclang (set `LIBCLANG_PATH` if needed) and `llvm-objcopy` on `PATH`.
The upstream Wasmer build downloads the Wee8 11.9.7 archive on the first
Windows build. The guest fixture paths below use Cargo's default target
directory. For a custom build directory, set `AI_TEST_WASM_DIR` to the guest
target directory before building the conductor.

```sh
cargo +1.99.0 build --locked --manifest-path crates/test_utils/wasm/wasm_workspace/Cargo.toml --release --target wasm32-unknown-unknown -p test_wasm_zome_info -p test_wasm_adk_extern -p test_wasm_sign -p test_wasm_x_salsa20_poly1305
cargo +1.99.0 check --locked --manifest-path crates/aingle/Cargo.toml -p aingle
cargo +1.99.0 test --locked --manifest-path crates/aingle/Cargo.toml -p aingle_wasmer_host -p shared-buffer -p wasmer-derive --tests
cargo +1.99.0 test --locked --manifest-path crates/aingle/Cargo.toml -p aingle --lib -- --test-threads=1 core::ribosome::indirect_call_test cortex_abi_preserves_graph_filters_and_memory_results invoke_import_zome_info_test ribosome_extern_test proxy_tls_with_test_keystore x_25519_x_salsa20_poly1305_encrypt test_signing_error_during_genesis
cargo audit --file crates/aingle/Cargo.lock
```
