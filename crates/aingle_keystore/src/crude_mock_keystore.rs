// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! A test keystore that fails every request.

use crate::{KeystoreSender, LairError};

/// Construct a test sender that calls the error factory for every operation.
pub async fn spawn_crude_mock_keystore<F>(
    err_fn: F,
) -> lair_keystore_api::LairResult<KeystoreSender>
where
    F: Fn() -> LairError + Send + 'static,
{
    Ok(KeystoreSender::failing(err_fn))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{AgentPubKeyExt, KeystoreError, KeystoreSenderExt};

    #[tokio::test]
    async fn test_crude_mock_keystore() {
        let keystore = spawn_crude_mock_keystore(|| LairError::new("unavailable"))
            .await
            .unwrap();
        let error = || KeystoreError::LairError(LairError::new("unavailable"));
        assert_eq!(
            ai_hash::AgentPubKey::new_from_pure_entropy(&keystore).await,
            Err(error())
        );
        assert_eq!(keystore.create_x25519_keypair().await, Err(error()));
        assert!(matches!(
            keystore.get_or_create_first_tls_cert().await,
            Err(KeystoreError::LairError(_))
        ));
    }
}
