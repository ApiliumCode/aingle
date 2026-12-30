// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

use super::*;
use futures::stream::StreamExt;

pub(crate) async fn run(opt: KdOptNode) -> KdResult<()> {
    let persist = new_persist_mem();

    let conf = KitsuneDirectV1Config {
        persist,
        proxy: opt.proxy_url.into(),
        ui_port: 0,
    };

    let (kd, driver) = new_kitsune_direct_v1(conf).await?;
    let (done_s, done_r) = tokio::sync::oneshot::channel();
    tokio::task::spawn(async move {
        driver.await;
        let _ = done_s.send(());
    });

    let node_addrs = kd.list_transport_bindings().await?;
    for addr in node_addrs {
        println!("{}", addr);
    }
    let ui_addr = kd.get_ui_addr()?;

    let _root = mk_demo(&kd).await?;

    println!("http://{}", ui_addr);
    done_r.await.map_err(KdError::other)?;

    Ok(())
}

const ICON: &[u8] = include_bytes!("../../aingle-tab.svg");

const INDEX: &[u8] = br#"<!DOCTYPE html>
<html>
  <head>
    <meta charset="UTF-8" />
    <link rel="icon" type="image/svg+xml" href="favicon.svg" />
  </head>
  <body>
    <img src="favicon.svg" />
  </body>
</html>"#;

async fn mk_demo(kd: &KitsuneDirect) -> KdResult<KdHash> {
    let (hnd, mut evt) = kd.bind_control_handle().await?;
    tokio::task::spawn(async move { while evt.next().await.is_some() {} });

    let persist = kd.get_persist();
    let root = persist.generate_signing_keypair().await?;

    let mk_entry = |t: &'static str, p: &KdHash, d: serde_json::Value, b: &[u8]| {
        let b = b.to_vec().into_boxed_slice().into();
        let e = KdEntryContent {
            kind: t.to_string(),
            parent: p.clone(),
            author: root.clone(),
            verify: "".to_string(),
            data: d,
        };
        async {
            let e = hnd
                .entry_author(root.clone(), root.clone(), e, b)
                .await
                .map_err(KdError::other)?;

            KdResult::Ok(e.hash().clone())
        }
    };

    let app = mk_entry("s.app", &root, serde_json::json!({}), &[]).await?;
    let ui = mk_entry("s.ui", &app, serde_json::json!({}), &[]).await?;
    let _favicon = mk_entry(
        "s.file",
        &ui,
        serde_json::json!({
            "name": "favicon.svg",
            "mime": "image/svg+xml",
        }),
        ICON,
    )
    .await?;
    let _index_html = mk_entry(
        "s.file",
        &ui,
        serde_json::json!({
            "name": "index.html",
            "mime": "text/html",
        }),
        INDEX,
    )
    .await?;
    let _index = mk_entry(
        "s.index",
        &ui,
        serde_json::json!({
            "path": "/index.html",
        }),
        &[],
    )
    .await?;

    Ok(root)
}
