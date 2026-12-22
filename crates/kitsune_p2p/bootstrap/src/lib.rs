// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

use std::net::SocketAddr;
use std::sync::atomic::AtomicUsize;

use kitsune_p2p_types::codec::rmp_decode;
use kitsune_p2p_types::codec::rmp_encode;
use store::Store;
use tokio::sync::oneshot;
use warp::{hyper::body::Bytes, Filter};

static NOW: AtomicUsize = AtomicUsize::new(0);
static RANDOM: AtomicUsize = AtomicUsize::new(0);
static PUT: AtomicUsize = AtomicUsize::new(0);

mod clear;
mod now;
mod put;
mod random;
mod store;

/// No reason to accept a peer data bigger then 1KB.
// TODO: Maybe even that's too high?
const SIZE_LIMIT: u64 = 1024;

pub async fn run(addr: impl Into<SocketAddr> + 'static, tx: oneshot::Sender<SocketAddr>) {
    let store = Store::new();
    let boot = now::now()
        .or(put::put(store.clone()))
        .or(random::random(store.clone()))
        .or(clear::clear(store.clone()));
    let listener = match tokio::net::TcpListener::bind(addr.into()).await {
        Ok(listener) => listener,
        Err(e) => {
            eprintln!("Failed to bind socket: {e:?}");
            return;
        }
    };
    match listener.local_addr() {
        Ok(addr) => {
            let _ = tx.send(addr);
            warp::serve(boot).incoming(listener).run().await;
        }
        Err(e) => eprintln!("Failed to read bound socket address: {e:?}"),
    }
}

fn with_store(
    store: Store,
) -> impl Filter<Extract = (Store,), Error = std::convert::Infallible> + Clone {
    warp::any().map(move || store.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn ephemeral_listener_reports_its_address_and_serves_now() {
        let (tx, rx) = oneshot::channel();
        let server = tokio::spawn(run(([127, 0, 0, 1], 0), tx));
        let addr = rx.await.unwrap();
        assert!(addr.ip().is_loopback());
        assert_ne!(addr.port(), 0);
        let response = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .post(format!("http://{addr}/"))
            .header("Content-Type", "application/octet")
            .header("X-Op", "now")
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let body = response.bytes().await.unwrap();
        let now: u64 = rmp_decode(&mut body.as_ref()).unwrap();
        assert!(now > 0);
        server.abort();
    }
}
