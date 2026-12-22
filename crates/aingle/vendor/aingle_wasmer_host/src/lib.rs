// Copyright 2024-2025 Apilium Technologies
// SPDX-License-Identifier: Apache-2.0
// Modified for the AIngle conductor and Wasmer 7. See README.md.

//! Host-side ABI for AIngle zomes.

mod env;
mod error;
pub mod guest;
pub mod module;

pub use aingle_wasmer_common::{WasmError, WasmResult, WasmSlice};
pub use env::{Env, GuestPtr, Len};
pub use error::HostError;
pub use module::ModuleCache;

/// Types used by conductor host functions.
pub mod prelude {
    pub use crate::{Env, GuestPtr, HostError, Len, ModuleCache, WasmError, WasmResult, WasmSlice};
}
