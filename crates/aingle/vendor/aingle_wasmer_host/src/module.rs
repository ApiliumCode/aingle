// Copyright 2024-2025 Apilium Technologies
// SPDX-License-Identifier: Apache-2.0
// Modified for the AIngle conductor and Wasmer 7. See README.md.

//! Compiled zomes sharing the same engine as their execution stores.

use crate::HostError;
use parking_lot::RwLock;
use std::{collections::HashMap, sync::Arc};
use wasmer::{Engine, Module};

/// Compiled native code is kept in process. Disk artifacts are not trusted inputs.
#[derive(Default)]
pub struct ModuleCache {
    engine: Engine,
    modules: RwLock<HashMap<[u8; 32], Arc<Module>>>,
}

impl ModuleCache {
    /// Fetch or compile a module keyed by the conductor's Wasm hash.
    pub fn get(&self, key: [u8; 32], wasm: &[u8]) -> Result<Arc<Module>, HostError> {
        if let Some(module) = self.modules.read().get(&key) {
            return Ok(Arc::clone(module));
        }
        let module = Module::new(&self.engine, wasm)
            .map_err(|error| HostError::Compilation(error.to_string()))?;
        Ok(Arc::clone(
            self.modules
                .write()
                .entry(key)
                .or_insert_with(|| Arc::new(module)),
        ))
    }

    /// Use the compiling engine when instantiating a module in a fresh store.
    pub fn engine(&self) -> &Engine {
        &self.engine
    }
}

/// Compile one module with the native compiler's instruction budget.
///
/// A Wasmer metering middleware owns module-specific global indices. It must
/// never be shared between cache entries or combined with another engine.
#[cfg(not(windows))]
pub fn compile_metered(wasm: &[u8], limit: u64) -> Result<(Module, wasmer::Store), HostError> {
    use wasmer::sys::{CompilerConfig, Cranelift};
    use wasmer_middlewares::Metering;

    let mut compiler = Cranelift::default();
    compiler.canonicalize_nans(true);
    compiler.push_middleware(Arc::new(Metering::new(
        limit,
        |_: &wasmer::wasmparser::Operator<'_>| 1,
    )));
    let store = wasmer::Store::new(Engine::from(compiler));
    let module =
        Module::new(&store, wasm).map_err(|error| HostError::Compilation(error.to_string()))?;
    Ok((module, store))
}

#[cfg(all(test, not(windows)))]
#[test]
fn metered_modules_have_independent_instruction_budgets() {
    use wasmer::{imports, Instance};
    use wasmer_middlewares::metering::{get_remaining_points, MeteringPoints};

    let wasm = br#"(module (func (export "run") (result i32) i32.const 5))"#;
    for limit in [0, 100] {
        let (module, mut store) = compile_metered(wasm, limit).unwrap();
        let instance = Instance::new(&mut store, &module, &imports! {}).unwrap();
        let run = instance
            .exports
            .get_typed_function::<(), i32>(&store, "run")
            .unwrap();
        let result = run.call(&mut store);
        if limit == 0 {
            assert!(result.is_err());
            assert_eq!(
                get_remaining_points(&mut store, &instance),
                MeteringPoints::Exhausted
            );
        } else {
            assert_eq!(result.unwrap(), 5);
        }
    }
}
