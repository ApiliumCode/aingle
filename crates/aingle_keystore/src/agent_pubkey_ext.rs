// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

use crate::*;
use aingle_zome_types::prelude::*;
use lair_keystore_api::prelude::{Ed25519PubKey, Ed25519Signature};
use std::sync::Arc;

/// Extend ai_hash::AgentPubKey with additional signature functionality
/// from Keystore.
pub trait AgentPubKeyExt {
    /// create a new agent keypair in given keystore, returning the AgentPubKey
    fn new_from_pure_entropy(keystore: &KeystoreSender) -> KeystoreApiFuture<ai_hash::AgentPubKey>
    where
        Self: Sized;

    /// sign some arbitrary data
    fn sign<S>(&self, keystore: &KeystoreSender, data: S) -> KeystoreApiFuture<Signature>
    where
        S: Serialize + std::fmt::Debug;

    /// sign some arbitrary raw bytes
    fn sign_raw(&self, keystore: &KeystoreSender, data: &[u8]) -> KeystoreApiFuture<Signature>;

    /// verify a signature for given data with this agent public_key is valid
    fn verify_signature<D>(&self, signature: &Signature, data: D) -> KeystoreApiFuture<bool>
    where
        D: TryInto<SerializedBytes, Error = SerializedBytesError>;

    /// verify a signature for given raw bytes with this agent public_key is valid
    fn verify_signature_raw(&self, signature: &Signature, data: &[u8]) -> KeystoreApiFuture<bool>;
}

impl AgentPubKeyExt for ai_hash::AgentPubKey {
    fn new_from_pure_entropy(keystore: &KeystoreSender) -> KeystoreApiFuture<ai_hash::AgentPubKey> {
        keystore.generate_sign_keypair_from_pure_entropy()
    }

    fn sign<S>(&self, keystore: &KeystoreSender, input: S) -> KeystoreApiFuture<Signature>
    where
        S: Serialize + std::fmt::Debug,
    {
        match Sign::new(self.clone(), input) {
            Ok(sign) => keystore.sign(sign),
            Err(error) => KeystoreApiFuture::new(async move { Err(error.into()) }),
        }
    }

    fn sign_raw(&self, keystore: &KeystoreSender, data: &[u8]) -> KeystoreApiFuture<Signature> {
        keystore.sign(Sign::new_raw(self.clone(), data.to_vec()))
    }

    fn verify_signature<D>(&self, signature: &Signature, data: D) -> KeystoreApiFuture<bool>
    where
        D: TryInto<SerializedBytes, Error = SerializedBytesError>,
    {
        match data.try_into() {
            Ok(bytes) => self.verify_signature_raw(signature, bytes.bytes()),
            Err(error) => KeystoreApiFuture::new(async move { Err(error.into()) }),
        }
    }

    fn verify_signature_raw(&self, signature: &Signature, data: &[u8]) -> KeystoreApiFuture<bool> {
        let mut bytes = [0; 32];
        bytes.copy_from_slice(self.get_raw_32());
        let public_key = Ed25519PubKey::from(bytes);
        let signature = Ed25519Signature::from(signature.0);
        let message = Arc::from(data);
        KeystoreApiFuture::new(
            async move { Ok(public_key.verify_detached(signature, message).await) },
        )
    }
}
