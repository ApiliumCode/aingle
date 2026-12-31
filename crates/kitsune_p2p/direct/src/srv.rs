// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0

use crate::dependencies::tracing;
use crate::*;

use futures::future::{BoxFuture, FutureExt};
use futures::sink::SinkExt;
use futures::stream::StreamExt;
use http_body_util::{BodyExt, Full};
use hyper::body::{Bytes, Incoming};
use hyper_util::rt::{TokioExecutor, TokioIo};
use kitsune_p2p_direct_api::KdApi;
use kitsune_p2p_types::config::KitsuneP2pTuningParams;
use kitsune_p2p_types::tx2::tx2_utils::*;
use std::collections::HashMap;
use std::net::SocketAddr;
use tokio_tungstenite::tungstenite;
use types::srv::*;

/// create a new KdSrv instance on localhost for given port
pub async fn new_srv(
    tuning_params: KitsuneP2pTuningParams,
    port: u16,
) -> KdResult<(KdSrv, KdSrvEvtStream)> {
    with_control_key(tuning_params, port, None).await
}

pub(crate) async fn with_control_key(
    tuning_params: KitsuneP2pTuningParams,
    port: u16,
    key: Option<ring::hmac::Key>,
) -> KdResult<(KdSrv, KdSrvEvtStream)> {
    let logic_chan = LogicChan::new(tuning_params.concurrent_limit_per_thread);
    let lhnd = logic_chan.handle().clone();
    let kdsrv = Srv::new(port, lhnd, key).await?;

    let kdsrv = KdSrv(kdsrv);

    Ok((kdsrv, Box::new(logic_chan)))
}

// -- private -- //

type WsWrite = futures::channel::mpsc::Sender<Result<tungstenite::Message, tungstenite::Error>>;

struct SrvInner {
    addr: SocketAddr,
    lhnd: LogicChanHandle<KdSrvEvt>,
    websockets: HashMap<Uniq, WsWrite>,
    // Dropping the shared state signals the accept loop, including on explicit close.
    _shutdown: tokio::sync::oneshot::Sender<()>,
    listener: Option<tokio::task::JoinHandle<()>>,
}

#[derive(Clone)]
struct Srv {
    uniq: Uniq,
    inner: Share<SrvInner>,
    control_key: Option<ring::hmac::Key>,
}

impl Srv {
    pub async fn new(
        port: u16,
        lhnd: LogicChanHandle<KdSrvEvt>,
        control_key: Option<ring::hmac::Key>,
    ) -> KdResult<Arc<Self>> {
        // kdirect only binds to local host for security reasons
        let addr = SocketAddr::from(([127, 0, 0, 1], port));

        let listener = tokio::net::TcpListener::bind(addr)
            .await
            .map_err(KdError::other)?;
        let addr = listener.local_addr().map_err(KdError::other)?;
        let (shutdown, mut stop) = tokio::sync::oneshot::channel();
        let kdsrv = Arc::new(Self {
            uniq: Uniq::default(),
            control_key,
            inner: Share::new(SrvInner {
                addr,
                lhnd,
                websockets: HashMap::new(),
                _shutdown: shutdown,
                listener: None,
            }),
        });

        let server = Arc::downgrade(&kdsrv);
        let task = tokio::spawn(async move {
            loop {
                let accepted = tokio::select! {
                    _ = &mut stop => break,
                    result = listener.accept() => result,
                };
                let (stream, _) = match accepted {
                    Ok(connection) => connection,
                    Err(error) => {
                        tracing::warn!(?error, "KdSrv accept failed");
                        break;
                    }
                };
                let Some(server) = server.upgrade() else {
                    break;
                };
                tokio::spawn(async move {
                    let service = hyper::service::service_fn(move |request| {
                        let server = server.clone();
                        async move { server.handle_incoming(request).await }
                    });
                    let builder =
                        hyper_util::server::conn::auto::Builder::new(TokioExecutor::new());
                    if let Err(error) = builder
                        .serve_connection_with_upgrades(TokioIo::new(stream), service)
                        .await
                    {
                        tracing::debug!(?error, "KdSrv connection ended");
                    }
                });
            }
        });
        kdsrv
            .inner
            .share_mut(move |inner, _| {
                inner.listener = Some(task);
                Ok(())
            })
            .map_err(KdError::other)?;

        Ok(kdsrv)
    }

    async fn handle_incoming(
        &self,
        req: hyper::Request<Incoming>,
    ) -> KdResult<hyper::Response<Full<Bytes>>> {
        if req.headers().contains_key(hyper::header::UPGRADE) {
            // handle as a websocket
            let res = tungstenite::handshake::server::create_response_with_body(&req, || {
                Full::new(Bytes::new())
            })
            .map_err(KdError::other)?;

            self.register_websocket(req).await?;

            Ok(res)
        } else {
            // handle as an http request
            let (r_snd, r_rcv) = tokio::sync::oneshot::channel();

            let uri = req.uri().to_string();
            let method = req.method().to_string();
            let headers = req
                .headers()
                .iter()
                .map(|(k, v)| (k.as_str().to_string(), v.as_bytes().to_vec()))
                .collect();
            let body = req
                .into_body()
                .collect()
                .await
                .map_err(KdError::other)?
                .to_bytes()
                .to_vec();
            let respond_cb: HttpRespondCb = Box::new(move |resp| {
                async move {
                    let _ = r_snd.send(resp);
                    Ok(())
                }
                .boxed()
            });

            let evt = KdSrvEvt::HttpRequest {
                uri,
                method,
                headers,
                body,
                respond_cb,
            };

            self.inner
                .share_mut(move |i, _| Ok(i.lhnd.emit(evt)))
                .map_err(KdError::other)?
                .await
                .map_err(KdError::other)?;

            let resp = r_rcv.await.map_err(KdError::other)??;
            let body = Full::new(Bytes::from(resp.body));
            let mut out = hyper::Response::new(body);
            *out.status_mut() = hyper::StatusCode::from_u16(resp.status).map_err(KdError::other)?;
            for (k, v) in resp.headers {
                let k = hyper::header::HeaderName::from_lowercase(k.to_lowercase().as_bytes())
                    .map_err(KdError::other)?;
                let v = hyper::header::HeaderValue::from_bytes(&v).map_err(KdError::other)?;
                out.headers_mut().insert(k, v);
            }

            Ok(out)
        }
    }

    async fn register_websocket(&self, mut req: hyper::Request<Incoming>) -> KdResult<()> {
        let inner = self.inner.clone();
        let control_key = self.control_key.clone();
        tokio::task::spawn(async move {
            let socket = hyper::upgrade::on(&mut req).await.map_err(KdError::other)?;

            let mut ws_stream = tokio_tungstenite::WebSocketStream::from_raw_socket(
                TokioIo::new(socket),
                tungstenite::protocol::Role::Server,
                None,
            )
            .await;

            if let Some(key) = control_key {
                // A fresh challenge belongs to this socket only. Do not expose
                // control requests or broadcasts before the proof is verified.
                let handshake = async {
                    let mut challenge = [0; 32];
                    sodoken::random::randombytes_buf(&mut challenge).map_err(KdError::other)?;
                    let req = KdApi::HelloReq {
                        msg_id: "control-v1".into(),
                        salt: challenge.to_vec().into_boxed_slice().into(),
                    };
                    ws_stream
                        .send(tungstenite::Message::Text(req.to_string().into()))
                        .await
                        .map_err(KdError::other)?;
                    let Some(Ok(tungstenite::Message::Text(json))) = ws_stream.next().await else {
                        return Err(KdError::from("missing control proof"));
                    };
                    let KdApi::HelloRes { msg_id, auth } =
                        serde_json::from_str(&json).map_err(KdError::other)?
                    else {
                        return Err(KdError::from("invalid control message"));
                    };
                    if msg_id != "control-v1"
                        || ring::hmac::verify(&key, &challenge, auth.as_ref()).is_err()
                    {
                        return Err(KdError::from("invalid control proof"));
                    }
                    ws_stream
                        .send(tungstenite::Message::Pong(challenge.to_vec().into()))
                        .await
                        .map_err(KdError::other)
                };
                tokio::time::timeout(std::time::Duration::from_secs(5), handshake)
                    .await
                    .map_err(KdError::other)??;
            }
            let (ws_write, mut ws_read) = ws_stream.split();
            let (ws_write_snd, ws_write_rcv) = futures::channel::mpsc::channel(32);
            tokio::task::spawn(ws_write_rcv.forward(ws_write));

            let mut ws_write_snd2 = ws_write_snd.clone();
            let uniq = Uniq::default();
            let lhnd = inner
                .share_mut(move |i, _| {
                    i.websockets.insert(uniq, ws_write_snd);
                    Ok(i.lhnd.clone())
                })
                .map_err(KdError::other)?;

            let lhnd2 = lhnd.clone();
            tokio::task::spawn(async move {
                while let Some(msg) = ws_read.next().await {
                    let api = match msg {
                        Ok(tungstenite::Message::Text(json)) => {
                            serde_json::from_str(&json).map_err(KdError::other)
                        }
                        Ok(tungstenite::Message::Binary(json)) => {
                            serde_json::from_slice(&json).map_err(KdError::other)
                        }
                        oth => Err(KdError::other(format!("unexpected: {:?}", oth))),
                    };
                    let api = match api {
                        Ok(api) => api,
                        Err(err) => {
                            let err = format!("{:?}", err);
                            let err = KdApi::ErrorRes {
                                msg_id: "".to_string(),
                                reason: err,
                            };
                            let err = err.to_string();
                            let err = tungstenite::Message::Text(err.into());
                            if ws_write_snd2.send(Ok(err)).await.is_err() {
                                break;
                            }
                            continue;
                        }
                    };
                    if lhnd2
                        .emit(KdSrvEvt::WebsocketMessage {
                            con: uniq,
                            data: api,
                        })
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            });

            lhnd.emit(KdSrvEvt::WebsocketConnected { con: uniq })
                .await
                .map_err(KdError::other)?;

            KdResult::Ok(())
        });

        Ok(())
    }
}

impl AsKdSrv for Srv {
    fn uniq(&self) -> Uniq {
        self.uniq
    }

    fn is_closed(&self) -> bool {
        self.inner.is_closed()
    }

    fn close(&self) -> BoxFuture<'static, ()> {
        let listener = self
            .inner
            .share_mut(|inner, close| {
                *close = true;
                Ok(inner.listener.take())
            })
            .ok()
            .flatten();
        async move {
            if let Some(task) = listener {
                let _ = task.await;
            }
        }
        .boxed()
    }

    fn local_addr(&self) -> KdResult<std::net::SocketAddr> {
        self.inner
            .share_mut(|i, _| Ok(i.addr))
            .map_err(KdError::other)
    }

    fn websocket_broadcast(&self, data: KdApi) -> BoxFuture<'static, KdResult<()>> {
        let inner = self.inner.clone();
        async move {
            let data = data.to_string();
            let data = tungstenite::Message::Text(data.into());
            let all = inner
                .share_mut(|i, _| {
                    let mut all = Vec::new();
                    for ws in i.websockets.values() {
                        let mut ws = ws.clone();
                        let data = data.clone();
                        all.push(async move { ws.send(Ok(data)).await });
                    }
                    Ok(all)
                })
                .map_err(KdError::other)?;
            futures::future::try_join_all(all)
                .await
                .map_err(KdError::other)?;
            Ok(())
        }
        .boxed()
    }

    fn websocket_send(&self, con: Uniq, data: KdApi) -> BoxFuture<'static, KdResult<()>> {
        let inner = self.inner.clone();
        async move {
            let data = data.to_string();
            let data = tungstenite::Message::Text(data.into());
            inner
                .share_mut(move |i, _| {
                    if let Some(ws) = i.websockets.get(&con) {
                        let mut ws = ws.clone();
                        Ok(async move { ws.send(Ok(data)).await })
                    } else {
                        Err("no such websocket connection".into())
                    }
                })
                .map_err(KdError::other)?
                .await
                .map_err(KdError::other)?;
            Ok(())
        }
        .boxed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[test]
    fn control_uri_only_accepts_loopback_addresses() {
        use crate::handle_ws::control_uri;
        for addr in ["127.0.0.1:9000", "[::1]:9000"] {
            assert_eq!(
                control_uri(addr.parse().unwrap())
                    .unwrap()
                    .authority()
                    .unwrap()
                    .as_str(),
                addr
            );
        }
        for addr in ["0.0.0.0:9000", "192.0.2.1:9000", "[::]:9000"] {
            assert!(control_uri(addr.parse().unwrap()).is_err());
        }
    }

    #[tokio::test]
    async fn loopback_http_and_websocket_share_the_listener() {
        let (srv, mut events) = new_srv(Default::default(), 0).await.unwrap();
        let addr = srv.local_addr().unwrap();
        assert!(addr.ip().is_loopback());
        let mut http = tokio::net::TcpStream::connect(addr).await.unwrap();
        http.write_all(b"POST /test HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: 4\r\n\r\nping").await.unwrap();
        let Some(KdSrvEvt::HttpRequest {
            method,
            uri,
            body,
            respond_cb,
            ..
        }) = events.next().await
        else {
            panic!("expected an HTTP request");
        };
        assert_eq!((method.as_str(), uri.as_str()), ("POST", "/test"));
        assert_eq!(body, b"ping");
        respond_cb(Ok(HttpResponse {
            body: b"pong".to_vec(),
            ..Default::default()
        }))
        .await
        .unwrap();
        let mut response = Vec::new();
        http.read_to_end(&mut response).await.unwrap();
        assert!(response.starts_with(b"HTTP/1.1 200"));
        assert!(response.ends_with(b"pong"));

        let (mut socket, _) =
            tokio_tungstenite::connect_async(crate::handle_ws::control_uri(addr).unwrap())
                .await
                .unwrap();
        let Some(KdSrvEvt::WebsocketConnected { con }) = events.next().await else {
            panic!("expected a WebSocket connection");
        };
        let message = KdApi::User {
            user: serde_json::json!({"n": 17}),
        };
        let expected = message.to_string();
        srv.websocket_send(con, message).await.unwrap();
        let text = socket.next().await.unwrap().unwrap().into_text().unwrap();
        assert_eq!(text.as_str(), expected);
        socket
            .send(tungstenite::Message::Binary(
                expected.as_bytes().to_vec().into(),
            ))
            .await
            .unwrap();
        let Some(KdSrvEvt::WebsocketMessage { con: peer, data }) = events.next().await else {
            panic!("expected a WebSocket message");
        };
        assert_eq!(peer, con);
        assert_eq!(data.to_string(), expected);
        socket.close(None).await.unwrap();
        srv.close().await;
        tokio::task::yield_now().await;
        assert!(tokio::net::TcpListener::bind(addr).await.is_ok());
    }
}
