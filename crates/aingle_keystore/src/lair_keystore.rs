// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Authenticated IPC connections to an existing Lair 0.9 keystore.

use crate::{
    legacy_box::{LegacyBoxKeys, LEGACY_BOX_TAG},
    KeystoreApiResult, KeystoreSender,
};
use lair_keystore_api::{
    dependencies::{sodoken, url::Url},
    ipc_keystore_connect,
    prelude::{LairEntryInfo, LairServerConfigInner, SharedLockedArray},
    LairClient,
};
use std::path::Path;
use std::sync::{Arc, Mutex};
use zeroize::Zeroizing;

const CONFIG_FILE: &str = "lair-keystore-config.yaml";

struct Connection {
    url: Url,
    legacy: Option<LegacyBoxKeys>,
}

impl Connection {
    fn from_path(path: &Path) -> KeystoreApiResult<Self> {
        let config_path = if path.is_dir() {
            path.join(CONFIG_FILE)
        } else {
            path.to_owned()
        };
        let config = LairServerConfigInner::from_bytes(&std::fs::read(&config_path)?)
            .map_err(|_| "invalid Lair 0.9 configuration")?;
        config.get_server_pub_key()?;
        let dir = config_path
            .parent()
            .ok_or("missing configuration directory")?;
        Ok(Self {
            url: config.connection_url,
            legacy: LegacyBoxKeys::load(dir)?,
        })
    }

    async fn connect(self, passphrase: SharedLockedArray) -> KeystoreApiResult<KeystoreSender> {
        let client = ipc_keystore_connect(self.url, passphrase).await?;
        if let Some(keys) = self.legacy {
            return KeystoreSender::with_legacy_box_keys(client, keys).await;
        }
        check_native_store(&client).await?;
        Ok(client.into())
    }
}

// A migrated store without its authenticated sidecar must not appear complete.
async fn check_native_store(client: &LairClient) -> KeystoreApiResult<()> {
    for entry in client.list_entries().await? {
        match entry {
            LairEntryInfo::Seed { tag, .. } | LairEntryInfo::DeepLockedSeed { tag, .. }
                if tag.as_ref() == LEGACY_BOX_TAG =>
            {
                return Err(
                    "missing migrated X25519 collection; use the complete Lair directory".into(),
                );
            }
            _ => {}
        }
    }
    Ok(())
}

/// Connect to a native store using its authenticated IPC URL and a locked passphrase.
/// Use the configuration path entry point for stores with migrated X25519 keys.
pub async fn connect_lair_keystore(
    connection_url: Url,
    passphrase: SharedLockedArray,
) -> KeystoreApiResult<KeystoreSender> {
    Connection {
        url: connection_url,
        legacy: None,
    }
    .connect(passphrase)
    .await
}

/// Connect non-interactively to an existing Lair 0.9 configuration file or directory.
/// If present, the encrypted collection of migrated X25519 keys must verify.
pub async fn connect_lair_keystore_from_config(
    path: &Path,
    passphrase: SharedLockedArray,
) -> KeystoreApiResult<KeystoreSender> {
    Connection::from_path(path)?.connect(passphrase).await
}

/// Connect the conductor to a running Lair 0.9 service, prompting without echo.
/// Supply the configured directory or its lair-keystore-config.yaml file. This
/// never initializes a new store or attempts to open a pre-0.1 database.
pub async fn spawn_lair_keystore(lair_dir: Option<&Path>) -> KeystoreApiResult<KeystoreSender> {
    let path = lair_dir.ok_or("set keystore_path to an existing Lair 0.9 configuration")?;
    let connection = Connection::from_path(path)?;
    let passphrase = tokio::task::spawn_blocking(|| -> KeystoreApiResult<_> {
        let input = Zeroizing::new(rpassword::prompt_password("Lair passphrase: ")?);
        if input.is_empty() {
            return Err("empty Lair passphrase".into());
        }
        let mut locked = sodoken::LockedArray::new(input.len())?;
        locked.lock().copy_from_slice(input.as_bytes());
        Ok(Arc::new(Mutex::new(locked)))
    })
    .await
    .map_err(|_| "unable to prompt for Lair passphrase")??;
    connection.connect(passphrase).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{test_keystore::test_passphrase, AgentPubKeyExt, KeystoreSenderExt};
    use lair_keystore_api::{
        ipc_keystore::IpcKeystoreServer, mem_store::create_mem_store_factory, prelude::PwHashLimits,
    };

    #[tokio::test]
    async fn refuses_missing_or_legacy_configs_without_creating_a_store() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("legacy-store");
        std::fs::write(&marker, b"synthetic old store").unwrap();
        assert!(spawn_lair_keystore(None).await.is_err());
        assert!(spawn_lair_keystore(Some(dir.path())).await.is_err());
        assert!(spawn_lair_keystore(Some(&marker)).await.is_err());
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
        assert_eq!(std::fs::read(&marker).unwrap(), b"synthetic old store");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn authenticated_ipc_reopens_the_same_store_and_rejects_missing_sidecar() {
        let dir = tempfile::tempdir().unwrap();
        let pass = test_passphrase().unwrap();
        let config = PwHashLimits::Minimum
            .with_exec(|| LairServerConfigInner::new(dir.path(), pass.clone()))
            .await
            .unwrap();
        let path = dir.path().join(CONFIG_FILE);
        std::fs::write(&path, config.to_string()).unwrap();
        let url = config.connection_url.clone();
        let _server =
            IpcKeystoreServer::new(Arc::new(config), create_mem_store_factory(), pass.clone())
                .await
                .unwrap();
        let first = connect_lair_keystore(url.clone(), pass.clone())
            .await
            .unwrap();
        let key = first
            .generate_sign_keypair_from_pure_entropy()
            .await
            .unwrap();
        let second = connect_lair_keystore_from_config(&path, pass.clone())
            .await
            .unwrap();
        let signature = key.sign_raw(&second, b"verify client").await.unwrap();
        assert!(key
            .verify_signature_raw(&signature, b"verify client")
            .await
            .unwrap());
        assert!(connect_lair_keystore(url, test_passphrase().unwrap())
            .await
            .is_err());
        first
            .client()
            .unwrap()
            .new_seed(LEGACY_BOX_TAG.into(), None, false)
            .await
            .unwrap();
        assert!(connect_lair_keystore_from_config(dir.path(), pass)
            .await
            .is_err());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn migrated_boxes_open_legacy_ciphertext_and_interoperate_with_native_keys() {
        use crate::test_keystore::{spawn_test_keystore, X25519_SEC2};
        use aingle_zome_types::x_salsa20_poly1305::{
            encrypted_data::XSalsa20Poly1305EncryptedData, x25519::X25519PubKey,
            X25519XSalsa20Poly1305Decrypt as Open, X25519XSalsa20Poly1305Encrypt as Seal,
        };

        let dir = tempfile::tempdir().unwrap();
        let pass = test_passphrase().unwrap();
        let config = PwHashLimits::Minimum
            .with_exec(|| LairServerConfigInner::new(dir.path(), pass.clone()))
            .await
            .unwrap();
        std::fs::write(dir.path().join(CONFIG_FILE), config.to_string()).unwrap();
        let url = config.connection_url.clone();
        let _server =
            IpcKeystoreServer::new(Arc::new(config), create_mem_store_factory(), pass.clone())
                .await
                .unwrap();
        let first = connect_lair_keystore(url, pass.clone()).await.unwrap();

        // Generated with lair_keystore_api 0.0.11's crypto_box using the original
        // synthetic test fixtures. Its raw X25519 secret must not be used as a seed.
        let alice = X25519PubKey::from([
            65, 17, 71, 31, 48, 10, 48, 208, 3, 220, 71, 246, 83, 246, 74, 221, 3, 123, 54, 48,
            160, 192, 179, 207, 115, 6, 19, 53, 233, 231, 167, 75,
        ]);
        let bob_bytes = [
            139, 250, 5, 51, 172, 9, 244, 251, 44, 226, 178, 145, 1, 252, 128, 237, 27, 225, 11,
            171, 153, 205, 115, 228, 72, 211, 110, 41, 115, 48, 251, 98,
        ];
        let bob = X25519PubKey::from(bob_bytes);
        let wire = include_bytes!("../tests/fixtures/lair-0.0.11-box.msgpack");
        let old: XSalsa20Poly1305EncryptedData = aingle_middleware_bytes::decode(wire).unwrap();
        assert_eq!(aingle_middleware_bytes::encode(&old).unwrap(), wire);
        let mut secret = sodoken::SizedLockedArray::new().unwrap();
        secret.lock().copy_from_slice(&X25519_SEC2);
        LegacyBoxKeys::seal(
            dir.path(),
            first.client().unwrap(),
            &mut [(bob_bytes, secret)],
        )
        .await
        .unwrap();

        let migrated = connect_lair_keystore_from_config(dir.path(), pass.clone())
            .await
            .unwrap();
        let message = migrated
            .x_25519_x_salsa20_poly1305_decrypt(Open::new(alice, bob.clone(), old))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(message.as_ref(), b"legacy AIngle wire fixture");

        let native = migrated.create_x25519_keypair().await.unwrap();
        for (from, to) in [(bob.clone(), native.clone()), (native, bob)] {
            let cipher = migrated
                .x_25519_x_salsa20_poly1305_encrypt(Seal::new(
                    from.clone(),
                    to.clone(),
                    message.clone(),
                ))
                .await
                .unwrap();
            let repeated = migrated
                .x_25519_x_salsa20_poly1305_encrypt(Seal::new(
                    from.clone(),
                    to.clone(),
                    message.clone(),
                ))
                .await
                .unwrap();
            assert_ne!(cipher.as_nonce_ref(), repeated.as_nonce_ref());
            let result = migrated
                .x_25519_x_salsa20_poly1305_decrypt(Open::new(from, to, cipher))
                .await
                .unwrap();
            assert_eq!(result, Some(message.clone()));
        }

        let unrelated = spawn_test_keystore().await.unwrap();
        let sidecar = LegacyBoxKeys::load(dir.path()).unwrap().unwrap();
        assert!(
            KeystoreSender::with_legacy_box_keys(unrelated.client().unwrap().clone(), sidecar)
                .await
                .is_err()
        );
        let sealed = dir.path().join(format!("{LEGACY_BOX_TAG}.box"));
        let mut bytes = std::fs::read(&sealed).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        std::fs::write(sealed, &bytes).unwrap();
        assert!(connect_lair_keystore_from_config(dir.path(), pass)
            .await
            .is_err());
    }
}
