// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Keep the AIngle 0.0.11 box framing for both native and migrated keys.

use crate::{KeystoreApiResult, KeystoreSender};
use aingle_zome_types::x_salsa20_poly1305::{
    data::XSalsa20Poly1305Data, encrypted_data::XSalsa20Poly1305EncryptedData,
    X25519XSalsa20Poly1305Decrypt, X25519XSalsa20Poly1305Encrypt,
};
use block_padding::{Iso7816, RawPadding};
use lair_keystore_api::dependencies::sodoken::crypto_box;
use std::convert::TryInto;
use zeroize::Zeroizing;

const BLOCK: usize = 32;

// Lair 0.0.11 always places at least one zero after the ISO 7816 delimiter.
// When the delimiter would finish a block this requires one extra full block.
fn pad(data: &[u8]) -> Vec<u8> {
    let len = data.len() + 1;
    let mut padded = vec![0; len + BLOCK - len % BLOCK];
    padded[..data.len()].copy_from_slice(data);
    Iso7816::raw_pad(&mut padded, data.len());
    padded
}

fn public_key(bytes: &[u8]) -> KeystoreApiResult<[u8; 32]> {
    Ok(bytes.try_into().map_err(|_| "invalid X25519 public key")?)
}

pub(crate) async fn encrypt(
    keystore: KeystoreSender,
    input: X25519XSalsa20Poly1305Encrypt,
) -> KeystoreApiResult<XSalsa20Poly1305EncryptedData> {
    let sender = public_key(input.as_sender_ref().as_ref())?;
    let recipient = public_key(input.as_recipient_ref().as_ref())?;
    let data = pad(input.as_data_ref().as_ref());
    let (nonce, cipher) = if let Some(mut key) = keystore.legacy_key(&sender).await? {
        // Old stores held raw secret keys, which cannot be imported as Lair seeds.
        let nonce: [u8; crypto_box::XSALSA_NONCEBYTES] =
            ring::rand::generate(&ring::rand::SystemRandom::new())
                .map_err(|_| "box nonce generation failed")?
                .expose();
        let mut cipher = vec![0; data.len() + crypto_box::XSALSA_MACBYTES];
        crypto_box::xsalsa_easy(&mut cipher, &data, &nonce, &recipient, &key.lock())?;
        (nonce, cipher)
    } else {
        let (nonce, cipher) = keystore
            .client()?
            .crypto_box_xsalsa_by_pub_key(sender.into(), recipient.into(), None, data.into())
            .await?;
        (nonce, cipher.to_vec())
    };
    Ok(XSalsa20Poly1305EncryptedData::new(nonce.into(), cipher))
}

pub(crate) async fn decrypt(
    keystore: KeystoreSender,
    input: X25519XSalsa20Poly1305Decrypt,
) -> KeystoreApiResult<Option<XSalsa20Poly1305Data>> {
    let sender = public_key(input.as_sender_ref().as_ref())?;
    let recipient = public_key(input.as_recipient_ref().as_ref())?;
    let encrypted = input.as_encrypted_data_ref();
    let nonce = encrypted
        .as_nonce_ref()
        .as_ref()
        .try_into()
        .map_err(|_| "invalid box nonce")?;
    let cipher = encrypted.as_encrypted_data_ref();
    let Some(len) = cipher.len().checked_sub(crypto_box::XSALSA_MACBYTES) else {
        return Ok(None);
    };
    let unpad = |data: &[u8]| {
        Iso7816::raw_unpad(data)
            .ok()
            .map(|bytes| bytes.to_vec().into())
    };
    if let Some(mut key) = keystore.legacy_key(&recipient).await? {
        let mut data = Zeroizing::new(vec![0; len]);
        if crypto_box::xsalsa_open_easy(&mut data, cipher, &nonce, &sender, &key.lock()).is_err() {
            return Ok(None);
        }
        Ok(unpad(&data))
    } else {
        match keystore
            .client()?
            .crypto_box_xsalsa_open_by_pub_key(
                sender.into(),
                recipient.into(),
                None,
                nonce,
                cipher.into(),
            )
            .await
        {
            Ok(data) => Ok(unpad(&data)),
            // sodoken 0.1 reports crypto_box_open_easy authentication failure
            // as io::Error::other("internal"). Preserve lookup and IPC errors.
            Err(error) if error.get_message() == Some("internal") => Ok(None),
            Err(error) => Err(error.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{test_keystore::spawn_test_keystore, KeystoreSenderExt};

    #[tokio::test]
    async fn boxes_preserve_padding_and_reject_wrong_peers_and_tampering() {
        let sender = spawn_test_keystore().await.unwrap();
        let receiver = spawn_test_keystore().await.unwrap();
        let alice = sender.create_x25519_keypair().await.unwrap();
        let bob = receiver
            .client()
            .unwrap()
            .new_seed("bob".into(), None, false)
            .await
            .unwrap();
        let bob =
            aingle_zome_types::x_salsa20_poly1305::x25519::X25519PubKey::from(*bob.x25519_pub_key);
        let carol = sender.create_x25519_keypair().await.unwrap();
        for size in [0, 1, 30, 31, 32, 33, 63, 64, 65] {
            let data = XSalsa20Poly1305Data::from(vec![0; size]);
            let encrypted = sender
                .x_25519_x_salsa20_poly1305_encrypt(X25519XSalsa20Poly1305Encrypt::new(
                    alice.clone(),
                    bob.clone(),
                    data.clone(),
                ))
                .await
                .unwrap();
            assert_eq!(
                encrypted.as_encrypted_data_ref().len(),
                ((size + 1) / 32 + 1) * 32 + 16
            );
            let request =
                |from, cipher| X25519XSalsa20Poly1305Decrypt::new(from, bob.clone(), cipher);
            assert_eq!(
                receiver
                    .x_25519_x_salsa20_poly1305_decrypt(request(alice.clone(), encrypted.clone()))
                    .await
                    .unwrap(),
                Some(data)
            );
            assert_eq!(
                receiver
                    .x_25519_x_salsa20_poly1305_decrypt(request(carol.clone(), encrypted.clone()))
                    .await
                    .unwrap(),
                None
            );
            let mut corrupted = encrypted.as_encrypted_data_ref().to_vec();
            corrupted[0] ^= 1;
            for invalid in [corrupted, vec![0; 15]] {
                let bad =
                    XSalsa20Poly1305EncryptedData::new(encrypted.as_nonce_ref().clone(), invalid);
                assert_eq!(
                    receiver
                        .x_25519_x_salsa20_poly1305_decrypt(request(alice.clone(), bad))
                        .await
                        .unwrap(),
                    None
                );
            }
            // The sender doesn't have Bob's private key. This is a lookup error.
            assert!(sender
                .x_25519_x_salsa20_poly1305_decrypt(request(alice.clone(), encrypted))
                .await
                .is_err());
        }
    }
}
