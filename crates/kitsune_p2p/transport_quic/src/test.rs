// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

#[cfg(test)]
mod tests {
    use crate::*;
    use futures::stream::StreamExt;
    use kitsune_p2p_types::transport::*;

    fn loopback_config() -> ConfigListenerQuic {
        ConfigListenerQuic::default().set_bind_to(Some(url2!("kitsune-quic://127.0.0.1:0")))
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_message() {
        let tls = kitsune_p2p_types::tls::TlsConfig::new_ephemeral()
            .await
            .unwrap();
        let (listener1, _events1) = spawn_transport_listener_quic(
            loopback_config()
                .set_override_host(Some("127.0.0.1"))
                .set_tls(Some((tls.cert, tls.cert_priv_key))),
        )
        .await
        .unwrap();

        let bound1 = listener1.bound_url().await.unwrap();
        assert_eq!("127.0.0.1", bound1.host_str().unwrap());
        println!("listener1 bound to: {}", bound1);

        let (listener2, mut events2) = spawn_transport_listener_quic(loopback_config())
            .await
            .unwrap();

        metric_task(async move {
            while let Some(evt) = events2.next().await {
                match evt {
                    TransportEvent::IncomingChannel(url, mut write, read) => {
                        println!("events2 incoming connection: {}", url,);
                        let data = read.read_to_end().await;
                        println!("message from {} : {}", url, String::from_utf8_lossy(&data),);
                        let data = format!("echo: {}", String::from_utf8_lossy(&data)).into_bytes();
                        write.write_and_close(data).await?;
                    }
                }
            }
            TransportResult::Ok(())
        });

        let bound2 = listener2.bound_url().await.unwrap();
        println!("listener2 bound to: {}", bound2);

        let resp = listener1.request(bound2, b"hello".to_vec()).await.unwrap();

        println!("got resp: {}", String::from_utf8_lossy(&resp));

        assert_eq!("echo: hello", &String::from_utf8_lossy(&resp));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn test_large_message() {
        let (listener1, _events1) =
            spawn_transport_listener_quic(loopback_config().set_override_host(Some("127.0.0.1")))
                .await
                .unwrap();

        let bound1 = listener1.bound_url().await.unwrap();
        assert_eq!("127.0.0.1", bound1.host_str().unwrap());
        println!("listener1 bound to: {}", bound1);

        let (listener2, mut events2) = spawn_transport_listener_quic(loopback_config())
            .await
            .unwrap();

        metric_task(async move {
            while let Some(evt) = events2.next().await {
                match evt {
                    TransportEvent::IncomingChannel(_url, mut write, read) => {
                        let data = read.read_to_end().await;
                        let data = format!("echo: {}", String::from_utf8_lossy(&data)).into_bytes();
                        write.write_and_close(data).await?;
                    }
                }
            }
            TransportResult::Ok(())
        });

        let bound2 = listener2.bound_url().await.unwrap();

        let large_msg = std::iter::repeat(b"a"[0]).take(70_000).collect::<Vec<_>>();
        let resp = listener1.request(bound2, large_msg.clone()).await.unwrap();

        assert_eq!(
            format!("echo: {}", String::from_utf8_lossy(&large_msg)),
            String::from_utf8_lossy(&resp)
        );
        assert_eq!(resp.len(), 70_006);
    }
}
