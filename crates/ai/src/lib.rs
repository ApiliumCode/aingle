// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0

#![warn(missing_docs)]

//! Offline tools for SAF and hApp bundles.
//!
//! Use `ai saf --help` or `ai app --help` to inspect the available operations.
//! Running these commands does not require a node or a network directory.

use aingle_cli_bundle as ai_bundle;
use clap::Parser;

/// Create, pack and unpack SAF and hApp bundles.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Parser)]
#[clap(infer_subcommands = true)]
pub enum Opt {
    /// Work with hApp bundles
    #[command(subcommand)]
    App(ai_bundle::AinAppBundle),
    /// Work with SAF bundles
    #[command(subcommand)]
    Saf(ai_bundle::AinSafBundle),
}

impl Opt {
    /// Run this command
    pub async fn run(self) -> anyhow::Result<()> {
        match self {
            Self::App(cmd) => cmd.run().await?,
            Self::Saf(cmd) => cmd.run().await?,
        }
        Ok(())
    }
}

#[cfg(test)]
mod cli_tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn command_tree_is_consistent() {
        Opt::command().debug_assert();
        assert!(Opt::try_parse_from(["ai", "sandbox", "list"]).is_err());
        for cmd in ["app", "saf"] {
            let help = Opt::try_parse_from(["ai", cmd, "--help"]).unwrap_err();
            assert_eq!(help.kind(), clap::error::ErrorKind::DisplayHelp);
        }
    }
}
