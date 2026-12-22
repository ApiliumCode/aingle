// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Compatibility for pre-0.1 X25519 records. A raw private key is not a
//! Lair seed. Keep the original pairs in a single authenticated file sealed
//! by a non-exportable key in the destination store. New keys remain native.

use crate::KeystoreApiResult;
use lair_keystore_api::{dependencies::sodoken::SizedLockedArray, LairClient};
use std::io::{Error, ErrorKind, Read, Write};
use std::path::Path;
use std::sync::Arc;
use zeroize::{Zeroize, Zeroizing};

/// Reserved for the authenticated collection of imported key pairs.
pub const LEGACY_BOX_TAG: &str = "aingle-legacy-x25519-v1";
const FILE: &str = "aingle-legacy-x25519-v1.box";
const NONCE: usize = 24;
const MAC: usize = 16;
const RECORD: usize = 64;
const MAX_BYTES: usize = 1024 * 1024;

/// Only ciphertext is retained between operations.
pub struct LegacyBoxKeys {
    nonce: [u8; NONCE],
    ciphertext: Arc<[u8]>,
}

fn invalid() -> Error {
    Error::new(ErrorKind::InvalidData, "invalid migrated X25519 collection")
}

// Lair's secretbox API returns shared bytes. Clear the response as soon as
// the last local owner has finished reading it.
struct Plaintext(Arc<[u8]>);

impl Drop for Plaintext {
    fn drop(&mut self) {
        if let Some(bytes) = Arc::get_mut(&mut self.0) {
            bytes.zeroize();
        }
    }
}

impl LegacyBoxKeys {
    /// Load only from the explicitly selected Lair directory.
    pub fn load(dir: &Path) -> KeystoreApiResult<Option<Self>> {
        let file = match std::fs::File::open(dir.join(FILE)) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            other => other?,
        };
        let mut bytes = Vec::new();
        file.take((MAX_BYTES + NONCE + MAC + 1) as u64)
            .read_to_end(&mut bytes)?;
        let payload = bytes.len().checked_sub(NONCE + MAC).ok_or_else(invalid)?;
        if !(RECORD..=MAX_BYTES).contains(&payload) || !payload.is_multiple_of(RECORD) {
            return Err(invalid().into());
        }
        let (nonce, ciphertext) = bytes.split_first_chunk::<NONCE>().ok_or_else(invalid)?;
        Ok(Some(Self {
            nonce: *nonce,
            ciphertext: ciphertext.into(),
        }))
    }

    /// Called only by the offline migration tool with a fresh destination.
    pub async fn seal(
        dir: &Path,
        client: &LairClient,
        keys: &mut [([u8; 32], SizedLockedArray<32>)],
    ) -> KeystoreApiResult<()> {
        if keys.is_empty() {
            return Ok(());
        }
        if keys.len() > MAX_BYTES / RECORD {
            return Err(invalid().into());
        }
        let mut data = Zeroizing::new(Vec::with_capacity(keys.len() * RECORD));
        for (public, secret) in keys {
            data.extend_from_slice(public);
            data.extend_from_slice(&*secret.lock());
        }
        client.new_seed(LEGACY_BOX_TAG.into(), None, false).await?;
        let bytes = Plaintext(Arc::from(data.as_slice()));
        data.zeroize();
        let (nonce, ciphertext) = client
            .secretbox_xsalsa_by_tag(LEGACY_BOX_TAG.into(), None, bytes.0.clone())
            .await?;
        drop(bytes);
        let mut out = std::fs::File::create_new(dir.join(FILE))?;
        out.write_all(&nonce)?;
        out.write_all(&ciphertext)?;
        out.sync_all()?;
        Ok(())
    }

    async fn open(&self, client: &LairClient) -> KeystoreApiResult<Plaintext> {
        let bytes = client
            .secretbox_xsalsa_open_by_tag(
                LEGACY_BOX_TAG.into(),
                None,
                self.nonce,
                self.ciphertext.clone(),
            )
            .await?;
        let clear = Plaintext(bytes);
        if clear.0.len() + MAC != self.ciphertext.len() {
            return Err(invalid().into());
        }
        Ok(clear)
    }

    /// Authenticate the entire collection against the selected store.
    pub async fn verify(&self, client: &LairClient) -> KeystoreApiResult<()> {
        self.open(client).await.map(drop)
    }

    /// Only the requested private key leaves the response in locked memory.
    pub async fn unlock(
        &self,
        client: &LairClient,
        public_key: &[u8; 32],
    ) -> KeystoreApiResult<Option<SizedLockedArray<32>>> {
        let clear = self.open(client).await?;
        for entry in clear.0.chunks_exact(RECORD) {
            if &entry[..32] == public_key {
                let mut key = SizedLockedArray::new()?;
                key.lock().copy_from_slice(&entry[32..]);
                return Ok(Some(key));
            }
        }
        Ok(None)
    }
}
