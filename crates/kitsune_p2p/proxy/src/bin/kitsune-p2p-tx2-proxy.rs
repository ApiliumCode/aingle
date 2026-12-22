// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

use clap::Parser;
use futures::stream::StreamExt;
use kitsune_p2p_proxy::tx2::*;
use kitsune_p2p_transport_quic::tx2::*;
use kitsune_p2p_types::config::KitsuneP2pTuningParams;
use kitsune_p2p_types::dependencies::{ghost_actor::dependencies::tracing, serde_json};
use kitsune_p2p_types::metrics::*;
use kitsune_p2p_types::tls::*;
use kitsune_p2p_types::tx2::tx2_pool::*;
use kitsune_p2p_types::tx2::tx2_pool_promote::*;
use kitsune_p2p_types::*;

/// Option Parsing
#[derive(clap::Parser, Debug)]
#[command(name = "kitsune-p2p-tx2-proxy")]
pub struct Opt {
    /// Generate a new self-signed certificate file/priv key and exit.
    /// Danger - this cert is written unencrypted to disk.
    #[arg(long)]
    pub danger_gen_unenc_cert: Option<std::path::PathBuf>,

    /// Use a dangerous unencryted tls cert/priv key for this proxy.
    #[arg(long)]
    pub danger_use_unenc_cert: Option<std::path::PathBuf>,

    /// To which network interface / port should we bind?
    #[arg(short = 'b', long, default_value = "kitsune-quic://0.0.0.0:0")]
    pub bind_to: String,
}

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    observability::test_run().ok();
    kitsune_p2p_types::metrics::init_sys_info_poll();

    if let Err(e) = inner().await {
        eprintln!("{:?}", e);
    }
}

async fn inner() -> KitsuneResult<()> {
    // TODO - FIXME - all setting via config
    let tuning_params = KitsuneP2pTuningParams::default();

    let opt = Opt::parse();

    if let Some(gen_cert) = &opt.danger_gen_unenc_cert {
        kitsune_p2p_proxy::tls_file::generate(gen_cert).await?;
        println!("Generated proxy certificate.");
        return Ok(());
    }

    let tls_conf = if let Some(use_cert) = &opt.danger_use_unenc_cert {
        kitsune_p2p_proxy::tls_file::load(use_cert).await?
    } else {
        TlsConfig::new_ephemeral().await?
    };

    let mut conf = QuicConfig::default();
    conf.tls = Some(tls_conf.clone());
    conf.tuning_params = Some(tuning_params.clone());

    let f = QuicBackendAdapt::new(conf).await?;
    let f = tx2_pool_promote(f, tuning_params.clone());
    let mut conf = ProxyConfig::default();
    conf.tuning_params = Some(tuning_params.clone());
    conf.allow_proxy_fwd = true;
    let f = tx2_proxy(f, conf)?;

    let ep = f
        .bind(opt.bind_to.into(), KitsuneTimeout::from_millis(30 * 1000))
        .await?;
    println!("{}", ep.handle().local_addr()?);

    let ep_hnd = ep.handle().clone();
    let ep_hnd = &ep_hnd;
    ep.for_each_concurrent(
        tuning_params.concurrent_limit_per_thread,
        move |evt| async move {
            if let EpEvent::IncomingData(EpIncomingData {
                con,
                msg_id,
                mut data,
                ..
            }) = evt
            {
                let debug = serde_json::json!({
                    "proxy": ep_hnd.debug(),
                    "sys_info": get_sys_info(),
                });
                let debug = serde_json::to_string_pretty(&debug).unwrap();
                data.clear();
                data.extend_from_slice(debug.as_bytes());
                let t = KitsuneTimeout::from_millis(30 * 3000);
                let msg_id = if msg_id.is_notify() {
                    0.into()
                } else {
                    msg_id.as_res()
                };
                if let Err(e) = con.write(msg_id, data, t).await {
                    tracing::error!("write proxy debug error: {:?}", e);
                }
            }
        },
    )
    .await;

    Ok(())
}
