// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

use aingle_middleware_bytes::prelude::*;
use aingle_websocket::*;
use std::convert::TryInto;
use tokio_stream::StreamExt;
use url2::prelude::*;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, SerializedBytes)]
struct BroadcastMessage(pub String);

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize, SerializedBytes)]
struct ResponseMessage(pub String);

#[tokio::main(flavor = "multi_thread")]
async fn main() {
    let (mut send_socket, mut recv_socket) = connect(
        url2!("ws://127.0.0.1:12345"),
        std::sync::Arc::new(WebsocketConfig::default()),
    )
    .await
    .unwrap();

    let recv_handle = recv_socket.take_handle().unwrap();

    let receive = tokio::spawn(async move {
        while let Some((msg, resp)) = recv_socket.next().await {
            let msg: BroadcastMessage = msg.try_into().unwrap();
            println!("Received: {}", msg.0);
            if resp.is_request() {
                eprintln!("This client doesn't take requests");
            }
        }
    });

    // A terminal read can outlive the socket. Keep it off the runtime so a
    // disconnect or Ctrl-C can still finish while stdin is waiting for input.
    let (tx, mut rx) = tokio::sync::mpsc::channel(1);
    std::thread::spawn(move || {
        use std::io::{BufRead, Write};
        let stdin = std::io::stdin();
        let mut lines = stdin.lock().lines();
        loop {
            print!("echo_client> ");
            if std::io::stdout().flush().is_err() {
                break;
            }
            let Some(line) = lines.next() else { break };
            if tx.blocking_send(line).is_err() {
                break;
            }
        }
    });

    tokio::pin!(receive);
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            _ = &mut receive => break,
            input = rx.recv() => {
                let Some(Ok(line)) = input else { break };
                if let Some(request) = line.strip_prefix("req ") {
                    let response: ResponseMessage = send_socket
                        .request(BroadcastMessage(request.to_owned()))
                        .await
                        .unwrap();
                    println!("Request response: {}", response.0);
                } else {
                    send_socket.signal(BroadcastMessage(line)).await.unwrap();
                }
            }
        }
    }
    recv_handle.close();
}
