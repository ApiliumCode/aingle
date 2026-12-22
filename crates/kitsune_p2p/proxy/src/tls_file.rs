// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Read and write the original unencrypted MessagePack proxy identity format.

use kitsune_p2p_types::codec::{rmp_decode, rmp_encode};
use kitsune_p2p_types::tls::{gen_tls_configs, TlsConfig};
use kitsune_p2p_types::{KitsuneError, KitsuneResult};
use std::path::Path;
use std::sync::Arc;
use zeroize::{Zeroize, Zeroizing};

#[derive(serde::Serialize, serde::Deserialize)]
struct TlsFileCert {
    #[serde(with = "serde_bytes")]
    cert: Vec<u8>,
    #[serde(with = "serde_bytes")]
    priv_key: Vec<u8>,
    #[serde(with = "serde_bytes")]
    digest: Vec<u8>,
}

impl Drop for TlsFileCert {
    fn drop(&mut self) {
        self.priv_key.zeroize();
    }
}

impl TlsFileCert {
    fn into_config(mut self) -> KitsuneResult<TlsConfig> {
        let tls = TlsConfig::from_der(
            std::mem::take(&mut self.cert).into_boxed_slice().into(),
            Arc::new(Zeroizing::new(std::mem::take(&mut self.priv_key))),
        );
        if self.digest != tls.cert_digest[..] {
            return Err("Invalid proxy certificate digest".into());
        }
        // Check the DER format and key pair before starting either listener.
        gen_tls_configs(&[], &tls, Default::default())?;
        Ok(tls)
    }
}

/// Generate a fresh identity and export it without encryption at the caller's request.
pub async fn generate(path: &Path) -> KitsuneResult<()> {
    let tls = TlsConfig::new_ephemeral().await?;
    let file = TlsFileCert {
        cert: tls.cert.to_vec(),
        priv_key: tls.cert_priv_key.to_vec(),
        digest: tls.cert_digest.to_vec(),
    };
    let mut bytes = Zeroizing::new(Vec::new());
    rmp_encode(&mut *bytes, &file).map_err(KitsuneError::other)?;
    // Move the zeroizing buffer into the writer to avoid an extra key copy.
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || {
        use std::io::Write;
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        options.open(path)?.write_all(&bytes)
    })
    .await
    .map_err(KitsuneError::other)?
    .map_err(KitsuneError::other)
}

/// Read and validate an unencrypted proxy identity.
pub async fn load(path: &Path) -> KitsuneResult<TlsConfig> {
    let bytes = Zeroizing::new(tokio::fs::read(path).await.map_err(KitsuneError::other)?);
    let file: TlsFileCert = rmp_decode(&mut bytes.as_slice()).map_err(KitsuneError::other)?;
    file.into_config()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn legacy_identity_round_trips_and_rejects_bad_digests() -> KitsuneResult<()> {
        let tls = TlsConfig::new_ephemeral().await?;
        let mut file = TlsFileCert {
            cert: tls.cert.to_vec(),
            priv_key: tls.cert_priv_key.to_vec(),
            digest: tls.cert_digest.to_vec(),
        };
        let mut bytes = Zeroizing::new(Vec::new());
        rmp_encode(&mut *bytes, &file).map_err(KitsuneError::other)?;
        let decoded: TlsFileCert =
            rmp_decode(&mut bytes.as_slice()).map_err(KitsuneError::other)?;
        let loaded = decoded.into_config()?;
        assert_eq!(loaded.cert, tls.cert);
        assert_eq!(loaded.cert_digest, tls.cert_digest);
        file.digest[0] ^= 1;
        assert!(file.into_config().is_err());
        Ok(())
    }
}
