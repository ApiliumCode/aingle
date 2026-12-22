// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0

use aingle_wasmer_host::{guest, Env, ModuleCache};
use std::sync::Arc;
use wasmer::{imports, AsStoreMut, Function, Instance, Store};

// The pinned ADK uses __hc__ symbols. Older AIngle zomes used __ai__.
fn zome(prefix: &str) -> String {
    format!(
        r#"(module
            (import "env" "echo" (func $echo (param i32 i32) (result i64)))
            (type $callback (func (param i32 i32) (result i64)))
            (table 1 funcref)
            (elem (i32.const 0) $echo)
            (memory (export "memory") 1)
            (func (export "__{prefix}__allocate_1") (param i32) (result i32) i32.const 32)
            (func (export "__{prefix}__deallocate_1") (param i32 i32))
            (func (export "round_trip") (param i32 i32) (result i64)
                local.get 0 local.get 1 i32.const 0 call_indirect (type $callback))
            (func (export "fail") (param i32 i32) (result i64) i64.const -9223372036854775808)
            (func (export "bad_range") (param i32 i32) (result i64) i64.const 281470681743362))"#
    )
}

fn instantiate(cache: &ModuleCache, prefix: &str) -> (Store, Arc<Instance>) {
    let bytes = zome(prefix);
    let module = cache.get([1; 32], bytes.as_bytes()).unwrap();
    assert!(Arc::ptr_eq(
        &module,
        &cache.get([1; 32], bytes.as_bytes()).unwrap()
    ));
    let mut store = Store::new(cache.engine().clone());
    let echo = Function::new_typed(&mut store, |ptr: i32, len: i32| {
        ((ptr as i64) << 32) | i64::from(len)
    });
    let imports = imports! { "env" => { "echo" => echo }};
    let instance = Instance::new(&mut store, &module, &imports).unwrap();
    (store, Arc::new(instance))
}

#[test]
fn cached_modules_call_host_indirectly_in_fresh_stores() {
    for prefix in ["hc", "ai"] {
        let cache = ModuleCache::default();
        for value in [42_u32, 99] {
            let (mut store, instance) = instantiate(&cache, prefix);
            let mut store = store.as_store_mut();
            let env = Env::from_instance(&store, &instance).unwrap();
            assert!(env.is_initialized());
            let input = aingle_middleware_bytes::encode(&value).unwrap();
            let output = guest::call(&mut store, instance, "round_trip", &input).unwrap();
            assert_eq!(output, input);
            assert_eq!(
                env.consume_guest_input::<u32>(&mut store, 32, input.len() as u32)
                    .unwrap(),
                value
            );
        }
    }
}

#[test]
fn guest_error_and_invalid_result_range_are_not_successes() {
    let cache = ModuleCache::default();
    let (mut store, instance) = instantiate(&cache, "hc");
    for name in ["fail", "bad_range", "absent"] {
        assert!(guest::call(&mut store.as_store_mut(), instance.clone(), name, []).is_err());
    }
}
