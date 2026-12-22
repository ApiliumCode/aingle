// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

use aingle_cli_bundle::AinSafBundle;
use clap::Parser;

/// Main `ai-saf` executable entrypoint.
#[tokio::main]
pub async fn main() -> anyhow::Result<()> {
    AinSafBundle::parse().run().await
}
