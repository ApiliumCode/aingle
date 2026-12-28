// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Match the libp2p 0.57.1 Tokio builder without activating its registry
//! transport dependencies. See UPSTREAM.md for provenance and removal criteria.

mod if_watch;
mod quic;
mod tcp;

use libp2p::{identity, noise, relay, yamux, PeerId};
use libp2p_core::{
    muxing::StreamMuxerBox,
    transport::{timeout::TransportTimeout, Boxed},
    upgrade::Version,
    Transport,
};
use std::time::Duration;

type WitnessTransport = Boxed<(PeerId, StreamMuxerBox)>;

pub(crate) fn build(
    key: &identity::Keypair,
) -> Result<(WitnessTransport, relay::client::Behaviour), noise::Error> {
    let tcp = tcp::tokio::Transport::new(tcp::Config::default().nodelay(true))
        .upgrade(Version::V1Lazy)
        .authenticate(noise::Config::new(key)?)
        .multiplex(yamux::Config::default())
        .map(|(peer, mux), _| (peer, StreamMuxerBox::new(mux)));
    let quic = quic::tokio::Transport::new(quic::Config::new(key))
        .map(|(peer, mux), _| (peer, StreamMuxerBox::new(mux)));
    let (relay, behaviour) = relay::client::new(key.public().to_peer_id());
    let transport = relay
        .upgrade(Version::V1Lazy)
        .authenticate(noise::Config::new(key)?)
        .multiplex(yamux::Config::default())
        .map(|(peer, mux), _| (peer, StreamMuxerBox::new(mux)))
        .or_transport(tcp.or_transport(quic).map(|either, _| either.into_inner()))
        .map(|either, _| either.into_inner());
    Ok((
        TransportTimeout::new(transport, Duration::from_secs(10)).boxed(),
        behaviour,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::StreamExt;
    use libp2p::{swarm::SwarmEvent, Swarm};

    fn peer() -> Swarm<relay::client::Behaviour> {
        let key = identity::Keypair::generate_ed25519();
        let (transport, relay) = build(&key).unwrap();
        Swarm::new(
            transport,
            relay,
            key.public().to_peer_id(),
            libp2p_swarm::Config::with_tokio_executor(),
        )
    }

    #[tokio::test]
    async fn both_witness_transports_authenticate_the_expected_peer() {
        for address in ["/ip4/127.0.0.1/tcp/0", "/ip4/127.0.0.1/udp/0/quic-v1"] {
            let mut listener = peer();
            let mut dialer = peer();
            listener.listen_on(address.parse().unwrap()).unwrap();
            tokio::time::timeout(Duration::from_secs(15), async {
                loop {
                    tokio::select! {
                        event = listener.select_next_some() => {
                            if let SwarmEvent::NewListenAddr { address, .. } = event {
                                dialer.dial(address.with_p2p(*listener.local_peer_id()).unwrap()).unwrap();
                            }
                        }
                        event = dialer.select_next_some() => match event {
                            SwarmEvent::ConnectionEstablished { peer_id, .. } => {
                                assert_eq!(peer_id, *listener.local_peer_id());
                                break;
                            }
                            SwarmEvent::OutgoingConnectionError { error, .. } => panic!("{address}: {error}"),
                            _ => {}
                        }
                    }
                }
            }).await.expect("witness handshake timed out");
        }
    }
}
