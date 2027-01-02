// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: MPL-2.0

use jsonwebtoken::{DecodingKey, EncodingKey};
use rsa::pkcs8::{EncodePrivateKey, EncodePublicKey, LineEnding};
use rsa::{Generate, PrivateKey};
use std::sync::LazyLock;

// Each test binary gets one fresh key pair. No key material is written to disk.
pub(super) static KEY: LazyLock<PrivateKey> = LazyLock::new(PrivateKey::generate);

pub(super) fn ekey() -> EncodingKey {
    let pem = KEY.to_pkcs8_pem(LineEnding::LF).unwrap();
    EncodingKey::from_rsa_pem(pem.as_bytes()).unwrap()
}

pub(super) fn dkey() -> DecodingKey {
    let pem = KEY
        .to_public_key()
        .to_public_key_pem(LineEnding::LF)
        .unwrap();
    DecodingKey::from_rsa_pem(pem.as_bytes()).unwrap()
}
