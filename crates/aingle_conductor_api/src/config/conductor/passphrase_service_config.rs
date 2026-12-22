// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

use serde::Deserialize;
use serde::Serialize;
use std::path::PathBuf;

/// The interactive conductor uses a hidden terminal prompt. Legacy modes
/// are accepted when reading old configurations but require an injected
/// keystore client. Never put a new Lair password in the configuration.
#[derive(Deserialize, Serialize, Clone, PartialEq)]
#[serde(tag = "type", rename_all = "lowercase")]
#[derive(Default)]
pub enum PassphraseServiceConfig {
    /// Passphrase is requested from the command line
    #[default]
    Cmd,
    /// Passphrase is requested over a Unix domain socket at the given path.
    UnixSocket {
        /// Path of the socket
        path: PathBuf,
    },
    /// Passphrase is pulled directly from the config file
    FromConfig {
        /// Legacy passphrase
        passphrase: String,
    },
}

impl std::fmt::Debug for PassphraseServiceConfig {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(match self {
            Self::Cmd => "Cmd",
            Self::UnixSocket { .. } => "UnixSocket",
            Self::FromConfig { .. } => "FromConfig([redacted])",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_credentials_are_redacted_from_debug_logs() {
        let config = PassphraseServiceConfig::FromConfig {
            passphrase: std::process::id().to_string(),
        };
        assert_eq!(format!("{config:?}"), "FromConfig([redacted])");
    }
}
