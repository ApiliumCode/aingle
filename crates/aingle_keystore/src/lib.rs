// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

#![deny(missing_docs)]
#![allow(clippy::needless_doctest_main)]
//! A Keystore is a secure repository of private keys. KeystoreSender is a
//! reference to a Keystore. KeystoreSender allows async generation of keypairs,
//! and usage of those keypairs, reference by the public AgentPubKey.
//!
//! # Example
//!
//! ```
//! use ai_hash::AgentPubKey;
//! use aingle_keystore::*;
//! use aingle_middleware_bytes::prelude::*;
//!
//! #[tokio::main(flavor = "multi_thread")]
//! async fn main() {
//!     tokio::task::spawn(async move {
//!         let keystore = test_keystore::spawn_test_keystore().await.unwrap();
//!         let agent_pubkey = AgentPubKey::new_from_pure_entropy(&keystore).await.unwrap();
//!
//!         #[derive(Debug, serde::Serialize, serde::Deserialize, SerializedBytes)]
//!         struct MyData(Vec<u8>);
//!
//!         let my_data_1 = MyData(b"signature test data 1".to_vec());
//!
//!         let signature = agent_pubkey.sign(&keystore, &my_data_1).await.unwrap();
//!
//!         assert!(agent_pubkey.verify_signature(&signature, &my_data_1).await.unwrap());
//!     }).await.unwrap();
//! }
//! ```

use aingle_middleware_bytes::prelude::*;

mod error;
pub use error::*;

pub mod keystore_actor;
pub use keystore_actor::{KeystoreApiFuture, KeystoreApiResult, KeystoreSender, KeystoreSenderExt};

/// Error returned by Lair's client API.
pub use one_err::OneErr as LairError;

mod agent_pubkey_ext;
pub use agent_pubkey_ext::*;

pub mod crude_mock_keystore;
mod crypto_box;
pub mod lair_keystore;
pub mod legacy_box;
pub mod test_keystore;
