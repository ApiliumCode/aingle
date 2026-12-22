// Copyright 2024-2025 Apilium Technologies
// SPDX-License-Identifier: Apache-2.0
// Modified for the AIngle conductor and Wasmer 7. See README.md.

//! Guest interaction utilities
//!
//! Functions for calling guest WASM functions and transferring data.

use crate::HostError;
use aingle_wasmer_common::{WasmResult, WasmSlice};
use serde::{de::DeserializeOwned, Serialize};
use std::sync::Arc;

use wasmer::{Instance, StoreMut};

/// ExternIO compatible type for host-guest communication
///
/// This wraps serialized bytes and provides encode/decode methods
/// compatible with aingle's ExternIO.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(transparent)]
#[repr(transparent)]
pub struct ExternIO(#[serde(with = "serde_bytes")] pub Vec<u8>);

impl ExternIO {
    /// Create a new ExternIO from bytes
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(bytes)
    }

    /// Encode a value to ExternIO
    pub fn encode<T: Serialize>(value: T) -> Result<Self, HostError> {
        let bytes = rmp_serde::to_vec_named(&value)
            .map_err(|e| HostError::Serialization(format!("Failed to encode: {}", e)))?;
        Ok(Self(bytes))
    }

    /// Decode from ExternIO
    pub fn decode<T: DeserializeOwned>(&self) -> Result<T, HostError> {
        rmp_serde::from_slice(&self.0)
            .map_err(|e| HostError::Serialization(format!("Failed to decode: {}", e)))
    }

    /// Get inner bytes
    pub fn into_vec(self) -> Vec<u8> {
        self.0
    }

    /// Get bytes as slice
    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

impl AsRef<[u8]> for ExternIO {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

impl From<Vec<u8>> for ExternIO {
    fn from(v: Vec<u8>) -> Self {
        Self(v)
    }
}

impl From<ExternIO> for Vec<u8> {
    fn from(io: ExternIO) -> Self {
        io.0
    }
}

/// Call a guest function
///
/// This function:
/// 1. Allocates memory in the guest for the input
/// 2. Copies the input bytes to guest memory
/// 3. Calls the guest function
/// 4. Reads the result from guest memory
///
/// # Arguments
/// * `store` - Mutable reference to the Wasmer store
/// * `instance` - Arc reference to the WASM instance
/// * `name` - Name of the function to call
/// * `input` - Input data as anything that can be referenced as bytes
///
/// # Returns
/// * `Ok(Vec<u8>)` - The result bytes from the guest function
/// * `Err(wasmer::RuntimeError)` - If the call fails
///
/// # Example
/// ```ignore
/// // With ExternIO
/// let result_bytes = call(&mut store, instance, "my_fn", &extern_io.0)?;
/// let result = ExternIO(result_bytes);
///
/// // With raw bytes
/// let result_bytes = call(&mut store, instance, "my_fn", &input_bytes)?;
/// ```
pub fn call(
    store: &mut StoreMut<'_>,
    instance: Arc<Instance>,
    name: &str,
    input: impl AsRef<[u8]>,
) -> Result<Vec<u8>, wasmer::RuntimeError> {
    let runtime_error = |error: HostError| wasmer::RuntimeError::new(error.to_string());
    let function = instance
        .exports
        .get_typed_function::<(i32, i32), i64>(store, name)
        .map_err(|error| wasmer::RuntimeError::new(format!("{name}: {error}")))?;
    let env = crate::Env::from_instance(store, &instance).map_err(runtime_error)?;
    let input = WasmSlice::unpack(
        env.move_bytes_to_guest(store, input.as_ref())
            .map_err(runtime_error)?,
    );
    let result =
        WasmResult::from_raw(function.call(store, input.ptr as i32, input.len as i32)? as u64);
    let output = result.slice();
    // Validate the guest range before allocating any host-side output buffer.
    let bytes = env
        .consume_bytes_from_guest(store, output.ptr, output.len)
        .map_err(runtime_error)?;
    if result.is_err() {
        #[derive(serde::Deserialize)]
        struct GuestFailure {
            message: String,
        }

        let message = rmp_serde::from_slice::<GuestFailure>(&bytes)
            .map(|error| error.message)
            .unwrap_or_else(|_| "Guest returned an error".into());
        return Err(wasmer::RuntimeError::new(message));
    }
    Ok(bytes)
}

/// Call a guest function with raw bytes (legacy alias for call)
///
/// This is now an alias for `call` since `call` already accepts `&[u8]`.
#[deprecated(since = "0.0.2", note = "Use call() directly, it now accepts &[u8]")]
pub fn call_raw(
    store: &mut StoreMut<'_>,
    instance: Arc<Instance>,
    name: &str,
    input: &[u8],
) -> Result<Vec<u8>, wasmer::RuntimeError> {
    call(store, instance, name, input)
}

/// Consume bytes from guest memory
///
/// This is a helper function that reads bytes directly from guest memory.
pub fn consume_bytes_from_guest(memory: &[u8], ptr: u32, len: u32) -> Result<Vec<u8>, HostError> {
    let start = ptr as usize;
    let end = start
        .checked_add(len as usize)
        .ok_or_else(|| HostError::MemoryAccess("Guest range overflow".into()))?;

    if end > memory.len() {
        return Err(HostError::MemoryAccess(format!(
            "out of bounds: {}..{} > {}",
            start,
            end,
            memory.len()
        )));
    }

    Ok(memory[start..end].to_vec())
}

/// Move data to guest memory
///
/// This is a helper function that writes bytes to a memory buffer.
pub fn move_data_to_guest(
    memory: &mut [u8],
    ptr: u32,
    data: &[u8],
) -> Result<WasmSlice, HostError> {
    let start = ptr as usize;
    let len = u32::try_from(data.len())
        .map_err(|_| HostError::MemoryAccess("Guest data exceeds 32 bits".into()))?;
    let end = start
        .checked_add(data.len())
        .ok_or_else(|| HostError::MemoryAccess("Guest range overflow".into()))?;

    if end > memory.len() {
        return Err(HostError::MemoryAccess(format!(
            "out of bounds: {}..{} > {}",
            start,
            end,
            memory.len()
        )));
    }

    memory[start..end].copy_from_slice(data);
    Ok(WasmSlice::new(ptr, len))
}

/// Build a result for returning to guest
pub fn build_guest_result(data: &[u8], is_error: bool) -> Result<Vec<u8>, HostError> {
    use aingle_wasmer_codec::encode_with_envelope;
    use aingle_wasmer_common::EnvelopeFlags;

    let flags = if is_error {
        EnvelopeFlags::IsError as u8
    } else {
        0
    };

    let mut buffer = vec![0u8; data.len() + 64];
    let len = encode_with_envelope(data, flags, &mut buffer)
        .map_err(|e| HostError::Serialization(format!("{:?}", e)))?;

    buffer.truncate(len);
    Ok(buffer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_extern_io_roundtrip() {
        #[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
        struct TestData {
            value: i32,
            name: String,
        }

        let original = TestData {
            value: 42,
            name: "test".to_string(),
        };

        let io = ExternIO::encode(&original).unwrap();
        let decoded: TestData = io.decode().unwrap();

        assert_eq!(original, decoded);
    }

    #[test]
    fn test_consume_bytes() {
        let memory = vec![0, 1, 2, 3, 4, 5, 6, 7, 8, 9];
        let bytes = consume_bytes_from_guest(&memory, 2, 4).unwrap();
        assert_eq!(bytes, vec![2, 3, 4, 5]);
    }

    #[test]
    fn test_move_data() {
        let mut memory = vec![0u8; 100];
        let data = b"hello";

        let slice = move_data_to_guest(&mut memory, 10, data).unwrap();
        assert_eq!(slice.ptr, 10);
        assert_eq!(slice.len, 5);
        assert_eq!(&memory[10..15], data);
    }
}
