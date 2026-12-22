// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

use clap::{Args, Parser, Subcommand};
use kitsune_p2p_direct::prelude::*;

#[derive(Debug, Args)]
struct KdOptProxy {}

#[derive(Debug, Args)]
struct KdOptNode {
    /// You must specify a proxy address to connect to
    proxy_url: String,
}

#[derive(Debug, Subcommand)]
enum KdOptCmd {
    /// Run a KitsuneDirect compatible proxy server.
    Proxy(KdOptProxy),

    /// Run a KitsuneDirect node.
    Node(KdOptNode),
}

#[derive(Debug, Parser)]
#[command(name = "kd", about = "Kitsune Direct Control CLI")]
struct KdOpt {
    #[command(subcommand)]
    cmd: KdOptCmd,
}

mod cmd_node;
mod cmd_proxy;

#[tokio::main(flavor = "multi_thread")]
async fn main() -> KdResult<()> {
    let KdOpt { cmd } = KdOpt::parse();

    match cmd {
        KdOptCmd::Proxy(proxy_opt) => {
            cmd_proxy::run(proxy_opt).await?;
        }
        KdOptCmd::Node(node_opt) => {
            cmd_node::run(node_opt).await.map_err(KdError::other)?;
        }
    }

    Ok(())
}
