// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0

//! DANGER! This is a mock keystore for testing, DO NOT USE THIS IN PRODUCTION!

use crate::*;

use lair_keystore_api::{
    dependencies::sodoken,
    in_proc_keystore::InProcKeystore,
    mem_store::create_mem_store_factory,
    prelude::{LairServerConfigInner, LairStore, PwHashLimits, SeedInfo, SharedLockedArray},
};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc, Mutex,
};

// Public synthetic test seeds only. The first two signing identities are shared
// with ai_hash fixtures. X25519 fixtures use Lair's seed derivation.
const SEC1: [u8; 32] = [
    207, 84, 35, 155, 191, 10, 211, 240, 254, 92, 222, 153, 125, 241, 80, 102, 189, 217, 201, 140,
    112, 159, 21, 148, 138, 41, 85, 90, 169, 56, 174, 72,
];
const SEC2: [u8; 32] = [
    59, 31, 135, 117, 115, 107, 84, 52, 95, 216, 51, 180, 79, 81, 14, 169, 163, 149, 166, 174, 167,
    143, 3, 211, 123, 224, 24, 25, 201, 40, 81, 188,
];
const X25519_SEC1: [u8; 32] = [
    253, 12, 117, 61, 12, 47, 207, 107, 110, 116, 6, 194, 214, 88, 61, 161, 220, 6, 53, 190, 225,
    254, 230, 143, 130, 70, 25, 160, 15, 168, 42, 37,
];
pub(crate) const X25519_SEC2: [u8; 32] = [
    19, 195, 209, 22, 152, 172, 136, 179, 66, 40, 251, 5, 43, 170, 48, 164, 199, 79, 46, 241, 70,
    51, 70, 218, 21, 43, 220, 65, 117, 102, 224, 133,
];
const X25519_SEC3: [u8; 32] = [
    229, 85, 118, 86, 0, 47, 249, 160, 87, 152, 212, 133, 41, 244, 102, 240, 175, 147, 71, 212,
    107, 100, 148, 173, 27, 189, 83, 63, 162, 97, 248, 133,
];

pub(crate) struct FixtureSeeds {
    store: LairStore,
    signing: AtomicUsize,
    encryption: AtomicUsize,
}

impl FixtureSeeds {
    pub(crate) async fn next(&self, signing: bool) -> KeystoreApiResult<Option<SeedInfo>> {
        let (index, seeds): (_, &[[u8; 32]]) = if signing {
            (self.signing.fetch_add(1, Ordering::Relaxed), &[SEC1, SEC2])
        } else {
            (
                self.encryption.fetch_add(1, Ordering::Relaxed),
                &[X25519_SEC1, X25519_SEC2, X25519_SEC3],
            )
        };
        let Some(bytes) = seeds.get(index) else {
            return Ok(None);
        };
        let mut seed = sodoken::SizedLockedArray::new()?;
        seed.lock().copy_from_slice(bytes);
        let tag = format!("fixture-{signing}-{index}").into();
        Ok(Some(
            self.store
                .insert_seed(Arc::new(Mutex::new(seed)), tag, false)
                .await?,
        ))
    }
}

pub(crate) fn test_passphrase() -> KeystoreApiResult<SharedLockedArray> {
    let mut secret = sodoken::LockedArray::new(32)?;
    sodoken::random::randombytes_buf(&mut secret.lock())?;
    Ok(Arc::new(Mutex::new(secret)))
}

/// Create a fresh in-memory Lair service with deterministic fixture identities.
/// Its keys are public test data and must never be used for production.
pub async fn spawn_test_keystore() -> KeystoreApiResult<KeystoreSender> {
    let passphrase = test_passphrase()?;
    // In-memory Lair never opens the configured store file or binds an IPC socket.
    let dir = tempfile::tempdir()?;
    let config = PwHashLimits::Minimum
        .with_exec(|| LairServerConfigInner::new(dir.path(), passphrase.clone()))
        .await?;
    let service =
        InProcKeystore::new(Arc::new(config), create_mem_store_factory(), passphrase).await?;
    let fixtures = FixtureSeeds {
        store: service.store().await?,
        signing: AtomicUsize::new(0),
        encryption: AtomicUsize::new(0),
    };
    Ok(KeystoreSender::with_fixtures(
        service.new_client().await?,
        fixtures,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "multi_thread")]
    async fn test_test_keystore() {
        tokio::task::spawn(async move {
            let keystore = spawn_test_keystore().await.unwrap();
            let agent_pubkey1 = ai_hash::AgentPubKey::new_from_pure_entropy(&keystore)
                .await
                .unwrap();
            assert_eq!(
                "uhCAkmrkoAHPVf_eufG7eC5fm6QKrW5pPMoktvG5LOC0SnJ4vV1Uv",
                &agent_pubkey1.to_string()
            );
            let agent_pubkey2 = ai_hash::AgentPubKey::new_from_pure_entropy(&keystore)
                .await
                .unwrap();
            assert_eq!(
                "uhCAke1j8Z2a-_min0h0pGuEMcYlo_V1l1mt9OtBuywKmHlg4L_R-",
                &agent_pubkey2.to_string()
            );

            #[derive(Debug, serde::Serialize, serde::Deserialize, SerializedBytes)]
            struct MyData(Vec<u8>);

            let my_data_1 = MyData(b"signature test data 1".to_vec());

            let signature = agent_pubkey1.sign(&keystore, &my_data_1).await.unwrap();

            assert!(agent_pubkey1
                .verify_signature(&signature, &my_data_1)
                .await
                .unwrap());
            assert!(!agent_pubkey2
                .verify_signature(&signature, &my_data_1)
                .await
                .unwrap());
            assert!(!agent_pubkey1
                .verify_signature_raw(&signature, b"different")
                .await
                .unwrap());
            let fresh = ai_hash::AgentPubKey::new_from_pure_entropy(&keystore)
                .await
                .unwrap();
            assert_ne!(fresh, agent_pubkey1);
            assert_ne!(fresh, agent_pubkey2);
            let signature = fresh.sign_raw(&keystore, b"fresh").await.unwrap();
            assert!(fresh
                .verify_signature_raw(&signature, b"fresh")
                .await
                .unwrap());
        })
        .await
        .unwrap();
    }
}
