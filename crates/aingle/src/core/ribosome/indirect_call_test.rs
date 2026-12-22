// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Minimal test to debug indirect call type mismatch
//!
//! This test creates a minimal WASM module to verify if the issue
//! is with Function::new_typed_with_env or something else.

#[cfg(test)]
mod tests {
    use wasmer::{
        imports, wat2wasm, Function, FunctionEnv, FunctionEnvMut, Instance, Module, Store, Value,
    };

    /// Minimal WAT module that:
    /// 1. Imports a host function
    /// 2. Has a function table with the import
    /// 3. Calls the import via call_indirect
    const MINIMAL_WAT: &str = r#"
    (module
        ;; Import a host function with signature (i32, i32) -> i64
        (import "env" "__test_fn" (func $__test_fn (param i32 i32) (result i64)))

        ;; Function table with the imported function
        (table 2 funcref)
        (elem (i32.const 0) $__test_fn $call_test)

        ;; Type for (i32, i32) -> i64
        (type $sig_ii_l (func (param i32 i32) (result i64)))

        ;; Call the import directly
        (func (export "call_direct") (param i32 i32) (result i64)
            local.get 0
            local.get 1
            call $__test_fn
        )

        ;; Call the import via call_indirect
        (func (export "call_indirect") (param i32 i32) (result i64)
            local.get 0
            local.get 1
            i32.const 0  ;; table index of $__test_fn
            call_indirect (type $sig_ii_l)
        )

        ;; Wrapper to call via function pointer (like host_call does)
        (func $call_test (param i32 i32) (result i64)
            local.get 0
            local.get 1
            call $__test_fn
        )

        (memory (export "memory") 1)
    )
    "#;

    #[derive(Clone, Default)]
    struct TestEnv {
        call_count: std::sync::Arc<std::sync::atomic::AtomicU32>,
    }

    #[test]
    fn test_direct_call_works() {
        let wasm_bytes = wat2wasm(MINIMAL_WAT.as_bytes()).expect("Failed to compile WAT");

        let mut store = Store::default();
        let env = TestEnv::default();
        let func_env = FunctionEnv::new(&mut store, env);

        // Create host function with environment
        let test_fn = Function::new_typed_with_env(
            &mut store,
            &func_env,
            |mut _env: FunctionEnvMut<TestEnv>, a: i32, b: i32| -> i64 {
                println!("Host function called with a={}, b={}", a, b);
                (a as i64) + (b as i64) * 1000
            },
        );

        let import_object = imports! {
            "env" => {
                "__test_fn" => test_fn,
            }
        };

        let module = Module::new(&store, wasm_bytes).expect("Failed to create module");
        let instance =
            Instance::new(&mut store, &module, &import_object).expect("Failed to instantiate");

        // Test direct call
        let call_direct = instance
            .exports
            .get_function("call_direct")
            .expect("Failed to get call_direct");
        let result = call_direct
            .call(&mut store, &[Value::I32(10), Value::I32(20)])
            .expect("Direct call failed");

        println!("Direct call result: {:?}", result);
        assert_eq!(result[0].i64(), Some(20010)); // 10 + 20*1000
    }

    #[test]
    fn test_indirect_call_with_env() {
        let wasm_bytes = wat2wasm(MINIMAL_WAT.as_bytes()).expect("Failed to compile WAT");

        let mut store = Store::default();
        let env = TestEnv::default();
        let func_env = FunctionEnv::new(&mut store, env);

        // Create host function WITH environment - this is what aingle uses
        let test_fn = Function::new_typed_with_env(
            &mut store,
            &func_env,
            |mut _env: FunctionEnvMut<TestEnv>, a: i32, b: i32| -> i64 {
                println!("Host function called with a={}, b={}", a, b);
                (a as i64) + (b as i64) * 1000
            },
        );

        let import_object = imports! {
            "env" => {
                "__test_fn" => test_fn,
            }
        };

        let module = Module::new(&store, wasm_bytes).expect("Failed to create module");
        let instance =
            Instance::new(&mut store, &module, &import_object).expect("Failed to instantiate");

        // Test indirect call - this is what fails in aingle
        let call_indirect = instance
            .exports
            .get_function("call_indirect")
            .expect("Failed to get call_indirect");

        println!("About to call indirect...");
        let result = call_indirect
            .call(&mut store, &[Value::I32(10), Value::I32(20)])
            .expect("Indirect call with env failed - THIS IS THE BUG!");

        println!("Indirect call result: {:?}", result);
        assert_eq!(result[0].i64(), Some(20010));
    }

    #[test]
    fn test_indirect_call_without_env() {
        let wasm_bytes = wat2wasm(MINIMAL_WAT.as_bytes()).expect("Failed to compile WAT");

        let mut store = Store::default();

        // Create host function WITHOUT environment
        let test_fn = Function::new_typed(&mut store, |a: i32, b: i32| -> i64 {
            println!("Host function (no env) called with a={}, b={}", a, b);
            (a as i64) + (b as i64) * 1000
        });

        let import_object = imports! {
            "env" => {
                "__test_fn" => test_fn,
            }
        };

        let module = Module::new(&store, wasm_bytes).expect("Failed to create module");
        let instance =
            Instance::new(&mut store, &module, &import_object).expect("Failed to instantiate");

        // Test indirect call without env
        let call_indirect = instance
            .exports
            .get_function("call_indirect")
            .expect("Failed to get call_indirect");

        println!("About to call indirect (no env)...");
        let result = call_indirect
            .call(&mut store, &[Value::I32(10), Value::I32(20)])
            .expect("Indirect call without env should work");

        println!("Indirect call (no env) result: {:?}", result);
        assert_eq!(result[0].i64(), Some(20010));
    }

    /// Exercise a compiled ADK guest, including an indirect host call and its reply.
    #[test]
    fn test_real_wasm_zome_info() {
        use ::ai_fixt::prelude::*;
        use aingle_types::prelude::SafWasm;
        use aingle_wasm_test_utils::TestWasm;
        use aingle_wasmer_host::{guest, Env, ModuleCache};
        use aingle_zome_types::prelude::*;
        use std::sync::Arc;
        use wasmer::{AsStoreMut, Imports, RuntimeError};

        let wasm: SafWasm = TestWasm::ZomeInfo.into();
        let cache = ModuleCache::default();
        let module = cache.get([0; 32], &wasm.code()).unwrap();
        let mut store = Store::new(cache.engine().clone());
        let env = FunctionEnv::new(&mut store, Env::default());
        let expected = fixt!(ZomeInfo);
        let mut imports = Imports::new();
        for import in module.imports() {
            let function = if import.name() == "__zome_info" {
                let info = expected.clone();
                Function::new_typed_with_env(
                    &mut store,
                    &env,
                    move |mut env: FunctionEnvMut<Env>, ptr: i32, len: i32| {
                        let (data, mut store) = env.data_and_store_mut();
                        data.consume_guest_input::<()>(&mut store, ptr as u32, len as u32)
                            .map_err(|error| RuntimeError::new(error.to_string()))?;
                        data.move_data_to_guest(&mut store, &info)
                            .map(|packed| packed as i64)
                            .map_err(|error| RuntimeError::new(error.to_string()))
                    },
                )
            } else {
                Function::new_typed(&mut store, |_: i32, _: i32| -> Result<i64, RuntimeError> {
                    Err(RuntimeError::new("unexpected host call"))
                })
            };
            imports.define(import.module(), import.name(), function);
        }

        let instance = Arc::new(Instance::new(&mut store, &module, &imports).unwrap());
        let guest_env = Env::from_instance(&store, &instance).unwrap();
        *env.as_mut(&mut store) = guest_env;
        let input = aingle_middleware_bytes::encode(&()).unwrap();
        let bytes = guest::call(&mut store.as_store_mut(), instance, "zome_info", input).unwrap();
        let actual: ZomeInfo = aingle_middleware_bytes::decode(&bytes).unwrap();
        assert_eq!(actual, expected);
    }

    /// Test with multiple imports and a larger table - mirrors real aingle scenario
    #[test]
    fn test_multiple_imports_and_large_table() {
        // Create a WAT module that mirrors the real aingle scenario:
        // - Multiple imports (all with same signature)
        // - Large table with many functions
        // - Import at a high table index
        let wat = r#"
        (module
            ;; Import many host functions (like aingle does)
            (import "env" "__fn0" (func $__fn0 (param i32 i32) (result i64)))
            (import "env" "__fn1" (func $__fn1 (param i32 i32) (result i64)))
            (import "env" "__fn2" (func $__fn2 (param i32 i32) (result i64)))
            (import "env" "__fn3" (func $__fn3 (param i32 i32) (result i64)))
            (import "env" "__fn4" (func $__fn4 (param i32 i32) (result i64)))
            (import "env" "__zome_info" (func $__zome_info (param i32 i32) (result i64)))
            (import "env" "__fn6" (func $__fn6 (param i32 i32) (result i64)))
            (import "env" "__fn7" (func $__fn7 (param i32 i32) (result i64)))
            (import "env" "__fn8" (func $__fn8 (param i32 i32) (result i64)))
            (import "env" "__fn9" (func $__fn9 (param i32 i32) (result i64)))

            ;; Large table starting at offset 100
            (table 150 150 funcref)
            ;; Put dummy functions and then our imports at indices 100+
            (elem (i32.const 100)
                $__fn0 $__fn1 $__fn2 $__fn3 $__fn4
                $__zome_info $__fn6 $__fn7 $__fn8 $__fn9
                $caller $helper1 $helper2 $helper3
            )

            ;; Type for (i32, i32) -> i64
            (type $sig_ii_l (func (param i32 i32) (result i64)))

            ;; Call __zome_info via call_indirect with index 105 (100 + 5)
            (func (export "call_zome_info") (param i32 i32) (result i64)
                local.get 0
                local.get 1
                i32.const 105  ;; table index of $__zome_info
                call_indirect (type $sig_ii_l)
            )

            ;; Some helper functions to fill the table
            (func $caller (param i32 i32) (result i64)
                local.get 0
                local.get 1
                call $__zome_info
            )
            (func $helper1 (param i32 i32) (result i64) i64.const 0)
            (func $helper2 (param i32 i32) (result i64) i64.const 0)
            (func $helper3 (param i32 i32) (result i64) i64.const 0)

            (memory (export "memory") 1)
        )
        "#;

        let wasm_bytes = wat2wasm(wat.as_bytes()).expect("Failed to compile WAT");

        let mut store = Store::default();
        let env = TestEnv::default();
        let func_env = FunctionEnv::new(&mut store, env);

        // Create all host functions with environment and Result return type
        macro_rules! create_fn {
            ($name:expr) => {
                Function::new_typed_with_env(
                    &mut store,
                    &func_env,
                    |mut _env: FunctionEnvMut<TestEnv>,
                     a: i32,
                     b: i32|
                     -> Result<i64, wasmer::RuntimeError> {
                        println!("{} called with a={}, b={}", $name, a, b);
                        Ok((a as i64) + (b as i64) * 1000)
                    },
                )
            };
        }

        let import_object = imports! {
            "env" => {
                "__fn0" => create_fn!("__fn0"),
                "__fn1" => create_fn!("__fn1"),
                "__fn2" => create_fn!("__fn2"),
                "__fn3" => create_fn!("__fn3"),
                "__fn4" => create_fn!("__fn4"),
                "__zome_info" => create_fn!("__zome_info"),
                "__fn6" => create_fn!("__fn6"),
                "__fn7" => create_fn!("__fn7"),
                "__fn8" => create_fn!("__fn8"),
                "__fn9" => create_fn!("__fn9"),
            }
        };

        let module = Module::new(&store, wasm_bytes).expect("Failed to create module");
        let instance =
            Instance::new(&mut store, &module, &import_object).expect("Failed to instantiate");

        // Test call_indirect to __zome_info at index 105
        let call_zome_info = instance
            .exports
            .get_function("call_zome_info")
            .expect("Failed to get call_zome_info");

        println!("About to call zome_info via call_indirect at index 105...");
        let result = call_zome_info
            .call(&mut store, &[Value::I32(10), Value::I32(20)])
            .expect("call_indirect to __zome_info failed - THIS MIRRORS THE REAL BUG!");

        println!("call_zome_info result: {:?}", result);
        assert_eq!(result[0].i64(), Some(20010));
    }

    // Test with Result return type - this is what aingle's real_ribosome.rs uses
    #[test]
    fn test_indirect_call_with_result_return() {
        let wasm_bytes = wat2wasm(MINIMAL_WAT.as_bytes()).expect("Failed to compile WAT");

        let mut store = Store::default();
        let env = TestEnv::default();
        let func_env = FunctionEnv::new(&mut store, env);

        // Create host function WITH environment AND Result return type
        // This matches exactly what aingle's host_fn! macro does
        let test_fn = Function::new_typed_with_env(
            &mut store,
            &func_env,
            |mut _env: FunctionEnvMut<TestEnv>,
             a: i32,
             b: i32|
             -> Result<i64, wasmer::RuntimeError> {
                println!("Host function (Result return) called with a={}, b={}", a, b);
                Ok((a as i64) + (b as i64) * 1000)
            },
        );

        let import_object = imports! {
            "env" => {
                "__test_fn" => test_fn,
            }
        };

        let module = Module::new(&store, wasm_bytes).expect("Failed to create module");
        let instance =
            Instance::new(&mut store, &module, &import_object).expect("Failed to instantiate");

        // Test indirect call with Result return type
        let call_indirect = instance
            .exports
            .get_function("call_indirect")
            .expect("Failed to get call_indirect");

        println!("About to call indirect (Result return)...");
        let result = call_indirect
            .call(&mut store, &[Value::I32(10), Value::I32(20)])
            .expect("Indirect call with Result return failed - THIS IS LIKELY THE BUG!");

        println!("Indirect call (Result return) result: {:?}", result);
        assert_eq!(result[0].i64(), Some(20010));
    }
}
