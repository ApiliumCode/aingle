// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

/// Option Parsing
#[derive(clap::Parser, Debug)]
#[command(name = "kitsune-p2p-proxy", disable_help_flag = true)]
pub struct Opt {
    /// Print help.
    #[arg(long, action = clap::ArgAction::Help)]
    pub help: Option<bool>,

    /// Generate a new self-signed certificate file/priv key and exit.
    /// Danger - this cert is written unencrypted to disk.
    #[arg(long)]
    pub danger_gen_unenc_cert: Option<std::path::PathBuf>,

    /// Use a dangerous unencryted tls cert/priv key for this proxy.
    #[arg(long)]
    pub danger_use_unenc_cert: Option<std::path::PathBuf>,

    /// To which network interface / port should we bind?
    /// Default: "kitsune-quic://0.0.0.0:0".
    #[arg(short = 'b', long)]
    pub bind_to: Option<String>,

    /// If you have port-forwarding set up,
    /// or wish to apply a vanity domain name,
    /// you may need to override the local NIC ip.
    /// Default: None = use NIC ip.
    #[arg(short = 'h', long)]
    pub override_host: Option<String>,
}

impl From<&Opt> for kitsune_p2p_transport_quic::ConfigListenerQuic {
    fn from(o: &Opt) -> Self {
        let mut out = Self::default();
        if let Some(b) = &o.bind_to {
            out = out.set_bind_to(Some(kitsune_p2p_types::dependencies::url2::url2!("{}", b)));
        }
        if let Some(h) = &o.override_host {
            out = out.set_override_host(Some(h));
        }
        out
    }
}

impl From<Opt> for kitsune_p2p_transport_quic::ConfigListenerQuic {
    fn from(o: Opt) -> Self {
        (&o).into()
    }
}
