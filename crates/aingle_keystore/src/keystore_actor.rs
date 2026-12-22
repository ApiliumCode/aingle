// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! AIngle's asynchronous keystore interface backed by a Lair client.

use crate::legacy_box::LegacyBoxKeys;
use crate::test_keystore::FixtureSeeds;
use crate::{KeystoreError, LairError};
use aingle_zome_types::signature::{Sign, Signature};
use aingle_zome_types::x_salsa20_poly1305::{
    data::XSalsa20Poly1305Data, encrypted_data::XSalsa20Poly1305EncryptedData,
    x25519::X25519PubKey, X25519XSalsa20Poly1305Decrypt, X25519XSalsa20Poly1305Encrypt,
};
use lair_keystore_api::dependencies::{nanoid, sodoken};
use lair_keystore_api::prelude::{LairClient, LairEntryInfo, SeedInfo};
use std::sync::{Arc, Mutex};
use zeroize::Zeroizing;

pub use lair_keystore_api::prelude::{BinData as Cert, CertDigest};

/// PKCS#8 private key bytes, wiped when the last shared handle drops.
pub type CertPrivKey = Arc<Zeroizing<Vec<u8>>>;

/// Tag reserved for the node's network identity, including migrated certificates.
pub const NETWORK_TLS_TAG: &str = "aingle-network-tls";

/// Result type for keystore calls.
pub type KeystoreApiResult<T> = Result<T, KeystoreError>;

/// Future type for keystore calls.
pub type KeystoreApiFuture<T> =
    ghost_actor::dependencies::must_future::MustBoxFuture<'static, KeystoreApiResult<T>>;

type ErrorFactory = Arc<Mutex<dyn Fn() -> LairError + Send>>;

/// A cloneable handle to an authenticated Lair client.
#[derive(Clone)]
pub struct KeystoreSender {
    client: Result<LairClient, ErrorFactory>,
    legacy: Option<Arc<LegacyBoxKeys>>,
    fixtures: Option<Arc<FixtureSeeds>>,
}

impl From<LairClient> for KeystoreSender {
    fn from(client: LairClient) -> Self {
        Self {
            client: Ok(client),
            legacy: None,
            fixtures: None,
        }
    }
}

impl KeystoreSender {
    /// Close the underlying Lair connection for all clones of this client.
    pub async fn shutdown(&self) -> KeystoreApiResult<()> {
        self.client()?.shutdown().await?;
        Ok(())
    }

    /// Attach migrated raw X25519 keys after checking their association with this store.
    pub async fn with_legacy_box_keys(
        client: LairClient,
        keys: LegacyBoxKeys,
    ) -> KeystoreApiResult<Self> {
        keys.verify(&client).await?;
        Ok(Self {
            legacy: Some(Arc::new(keys)),
            ..Self::from(client)
        })
    }

    pub(crate) fn with_fixtures(client: LairClient, fixtures: FixtureSeeds) -> Self {
        Self {
            fixtures: Some(Arc::new(fixtures)),
            ..Self::from(client)
        }
    }

    pub(crate) fn failing(f: impl Fn() -> LairError + Send + 'static) -> Self {
        Self {
            client: Err(Arc::new(Mutex::new(f))),
            legacy: None,
            fixtures: None,
        }
    }

    pub(crate) fn client(&self) -> KeystoreApiResult<&LairClient> {
        match &self.client {
            Ok(client) => Ok(client),
            Err(factory) => {
                let error = factory.lock().map_err(|_| "mock keystore poisoned")?;
                Err(error().into())
            }
        }
    }

    pub(crate) async fn legacy_key(
        &self,
        public_key: &[u8; 32],
    ) -> KeystoreApiResult<Option<sodoken::SizedLockedArray<32>>> {
        match &self.legacy {
            Some(keys) => keys.unlock(self.client()?, public_key).await,
            None => Ok(None),
        }
    }

    async fn new_seed(&self, signing: bool) -> KeystoreApiResult<SeedInfo> {
        if let Some(fixtures) = &self.fixtures {
            if let Some(seed) = fixtures.next(signing).await? {
                return Ok(seed);
            }
        }
        let tag = nanoid::nanoid!();
        Ok(self.client()?.new_seed(tag.into(), None, false).await?)
    }

    async fn tls_cert(&self, create: bool) -> KeystoreApiResult<(CertDigest, Cert, CertPrivKey)> {
        let client = self.client()?;
        let existing = client
            .list_entries()
            .await?
            .into_iter()
            .filter_map(|entry| match entry {
                LairEntryInfo::WkaTlsCert { tag, cert_info } => Some((tag, cert_info)),
                _ => None,
            })
            .min_by_key(|(tag, _)| tag.as_ref() != NETWORK_TLS_TAG);
        let (tag, info) = match existing {
            Some(pair) => pair,
            None if !create => return Err("no tls cert registered".into()),
            None => {
                let tag: Arc<str> = NETWORK_TLS_TAG.into();
                let info = match client.new_wka_tls_cert(tag.clone()).await {
                    Ok(info) => info,
                    // Another handle may have created the same certificate concurrently.
                    Err(error) => match client.get_entry(tag.clone()).await {
                        Ok(LairEntryInfo::WkaTlsCert { cert_info, .. }) => cert_info,
                        _ => return Err(error.into()),
                    },
                };
                (tag, info)
            }
        };
        let mut locked = client.get_wka_tls_cert_priv_key(tag).await?;
        let key = Arc::new(Zeroizing::new(locked.lock().to_vec()));
        Ok((info.digest, info.cert, key))
    }
}

/// AIngle operations on a local or remote Lair keystore.
pub trait KeystoreSenderExt {
    /// Generate a signing keypair and return its public agent identifier.
    fn generate_sign_keypair_from_pure_entropy(&self) -> KeystoreApiFuture<ai_hash::AgentPubKey>;

    /// Sign a blob with the specified agent key.
    fn sign(&self, input: Sign) -> KeystoreApiFuture<Signature>;

    /// Return the network TLS certificate or an error if no certificate exists.
    fn get_first_tls_cert(&self) -> KeystoreApiFuture<(CertDigest, Cert, CertPrivKey)>;

    /// Return the network TLS certificate, creating it only if none is present.
    fn get_or_create_first_tls_cert(&self) -> KeystoreApiFuture<(CertDigest, Cert, CertPrivKey)>;

    /// Create a new X25519 keypair and return its public key.
    fn create_x25519_keypair(&self) -> KeystoreApiFuture<X25519PubKey>;

    /// Encrypt with the sender's private key and the recipient's public key.
    fn x_25519_x_salsa20_poly1305_encrypt(
        &self,
        input: X25519XSalsa20Poly1305Encrypt,
    ) -> KeystoreApiFuture<XSalsa20Poly1305EncryptedData>;

    /// Decrypt with the recipient's private key. Authentication failures return None.
    fn x_25519_x_salsa20_poly1305_decrypt(
        &self,
        input: X25519XSalsa20Poly1305Decrypt,
    ) -> KeystoreApiFuture<Option<XSalsa20Poly1305Data>>;
}

impl KeystoreSenderExt for KeystoreSender {
    fn generate_sign_keypair_from_pure_entropy(&self) -> KeystoreApiFuture<ai_hash::AgentPubKey> {
        let this = self.clone();
        KeystoreApiFuture::new(async move {
            let seed = this.new_seed(true).await?;
            Ok(ai_hash::AgentPubKey::from_raw_32(
                seed.ed25519_pub_key.to_vec(),
            ))
        })
    }

    fn sign(&self, input: Sign) -> KeystoreApiFuture<Signature> {
        let this = self.clone();
        KeystoreApiFuture::new(async move {
            let mut public = [0; 32];
            public.copy_from_slice(input.key.get_raw_32());
            let signature = this
                .client()?
                .sign_by_pub_key(public.into(), None, input.data.into_vec().into())
                .await?;
            Ok(Signature::from(*signature))
        })
    }

    fn get_first_tls_cert(&self) -> KeystoreApiFuture<(CertDigest, Cert, CertPrivKey)> {
        let this = self.clone();
        KeystoreApiFuture::new(async move { this.tls_cert(false).await })
    }

    fn get_or_create_first_tls_cert(&self) -> KeystoreApiFuture<(CertDigest, Cert, CertPrivKey)> {
        let this = self.clone();
        KeystoreApiFuture::new(async move { this.tls_cert(true).await })
    }

    fn create_x25519_keypair(&self) -> KeystoreApiFuture<X25519PubKey> {
        let this = self.clone();
        KeystoreApiFuture::new(
            async move { Ok((*this.new_seed(false).await?.x25519_pub_key).into()) },
        )
    }

    fn x_25519_x_salsa20_poly1305_encrypt(
        &self,
        input: X25519XSalsa20Poly1305Encrypt,
    ) -> KeystoreApiFuture<XSalsa20Poly1305EncryptedData> {
        KeystoreApiFuture::new(crate::crypto_box::encrypt(self.clone(), input))
    }

    fn x_25519_x_salsa20_poly1305_decrypt(
        &self,
        input: X25519XSalsa20Poly1305Decrypt,
    ) -> KeystoreApiFuture<Option<XSalsa20Poly1305Data>> {
        KeystoreApiFuture::new(crate::crypto_box::decrypt(self.clone(), input))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_keystore::spawn_test_keystore;

    #[tokio::test]
    async fn test_tls_cert_get_or_create() {
        let keystore = spawn_test_keystore().await.unwrap();
        assert!(keystore.get_first_tls_cert().await.is_err());
        let (a, b) = tokio::join!(
            keystore.get_or_create_first_tls_cert(),
            keystore.get_or_create_first_tls_cert()
        );
        let (dig1, cert1, priv1) = a.unwrap();
        let (dig2, cert2, priv2) = b.unwrap();
        assert_eq!(dig1, dig2);
        assert_eq!(cert1, cert2);
        assert!(priv1 == priv2);
        assert!(!priv1.is_empty());
        assert_eq!(keystore.get_first_tls_cert().await.unwrap().0, dig1);
    }

    #[tokio::test]
    async fn network_tag_wins_over_other_tls_certificates() {
        let keystore = spawn_test_keystore().await.unwrap();
        let client = keystore.client().unwrap();
        let other = client.new_wka_tls_cert("other".into()).await.unwrap();
        assert_eq!(keystore.get_first_tls_cert().await.unwrap().0, other.digest);
        let network = client
            .new_wka_tls_cert(NETWORK_TLS_TAG.into())
            .await
            .unwrap();
        assert_eq!(
            keystore.get_or_create_first_tls_cert().await.unwrap().0,
            network.digest
        );
    }
}
