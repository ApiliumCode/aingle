// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! Crate for discovering AIngle peers over MDNS
//! Works by broadcasting a service named `AI_SERVICE_NAME`
//! and adding base64 encoded data in a TXT record
//!
//! Uses libmdns crate for broadcasting
//! Discovery preserves the order of the fragments in a Kitsune TXT record.
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use futures_core::Stream;
use simple_dns::{rdata::RData, Name, Packet, Question, CLASS, TYPE};
use std::convert::TryFrom;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddrV4};
use std::time::Duration;
use thiserror::Error;

use std::sync::atomic::{AtomicBool, Ordering};

const AI_SERVICE_PROTOCOL: &str = "._udp";
const BROADCAST_INTERVAL_SEC: u64 = 8;
const QUERY_INTERVAL_SEC: u64 = 5;
const MAX_TXT_SIZE: usize = 192;

/// Errors that can occur during MDNS operations.
#[derive(Debug, Error)]
pub enum MdnsError {
    /// Regular MDNS error.
    #[error("Regular Mdns error: {0}")]
    Mdns(#[from] std::io::Error),
    /// DNS request serialization failed.
    #[error("Invalid DNS request: {0}")]
    Dns(#[from] simple_dns::SimpleDnsError),
    /// Base64 decoding error.
    #[error("Base64 decoding error: {0}")]
    Base64(#[from] base64::DecodeError),
}

/// Stop thread created by `mdns_create_broadcast_thread()`
pub fn mdns_kill_thread(can_run: ::std::sync::Arc<AtomicBool>) {
    can_run.store(false, Ordering::Relaxed);
}

/// Create a thread that will broadcast a aingle service over mdns
/// Returns Sender for sending thread termination command
pub fn mdns_create_broadcast_thread(
    service_type: String,
    service_name: String,
    buffer: &[u8],
) -> ::std::sync::Arc<AtomicBool> {
    let svc_type = format!("_{}{}", service_type, AI_SERVICE_PROTOCOL);
    // Constraints in libmdns
    assert!(
        svc_type.len() < 63,
        "len = {} ({}) ; {}",
        svc_type.len(),
        service_type.len(),
        service_type
    );
    assert!(service_name.len() < 63);
    // Create Termination command variable
    let can_run = ::std::sync::Arc::new(AtomicBool::new(true));
    let can_run_clone = can_run.clone();
    // Change buffer to base64 string
    let mut b64 = format!("u{}", URL_SAFE_NO_PAD.encode(buffer));
    //println!(
    //    "Broadcasting service type '{}', named '{}' over mdns ({})",
    //    svc_type,
    //    service_name,
    //    b64.len()
    //);
    // Create thread
    let _handle = tokio::task::spawn(async move {
        // Split buffer to fix TXT max size
        let mut substrs = Vec::new();
        while b64.len() > MAX_TXT_SIZE {
            let start: String = b64.drain(..MAX_TXT_SIZE).collect();
            substrs.push(start);
        }
        substrs.push(b64);
        let txts: Vec<_> = substrs.iter().map(AsRef::as_ref).collect();
        //println!("Entering mdns broadcasting thread...");
        // Create mdns responder

        let Ok(responder) = libmdns::Responder::spawn(&tokio::runtime::Handle::current()) else {
            can_run_clone.store(false, Ordering::Relaxed);
            return;
        };
        let _svc = responder.register(&svc_type, &service_name, 0, &txts);
        // Loop forever unless termination command received
        loop {
            tokio::time::sleep(::std::time::Duration::from_secs(BROADCAST_INTERVAL_SEC)).await;
            if !can_run_clone.load(Ordering::Relaxed) {
                //println!("Terminating.");
                break;
            }
        }
    });
    // Done
    can_run
}

///
#[derive(Debug, Clone)]
pub struct MdnsResponse {
    /// Service type used
    pub service_type: String,
    /// Service name used
    pub service_name: String,
    /// IP address that responded to the mdns query
    pub addr: std::net::IpAddr,
    /// Data contained in the TXT record
    pub buffer: Vec<u8>,
}

const MULTICAST: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::new(224, 0, 0, 251), 5353);

fn multicast_socket() -> std::io::Result<tokio::net::UdpSocket> {
    use socket2::{Domain, Protocol, Socket, Type};
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    socket.set_reuse_address(true)?;
    #[cfg(all(
        unix,
        not(any(
            target_os = "solaris",
            target_os = "illumos",
            target_os = "cygwin",
            target_os = "nuttx",
            target_os = "wasi"
        ))
    ))]
    socket.set_reuse_port(true)?;
    socket.bind(&SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, MULTICAST.port()).into())?;
    socket.set_multicast_loop_v4(false)?;
    socket.join_multicast_v4(MULTICAST.ip(), &Ipv4Addr::UNSPECIFIED)?;
    socket.set_nonblocking(true)?;
    tokio::net::UdpSocket::from_std(socket.into())
}

fn decode_response(bytes: &[u8], service: &str) -> Result<Option<MdnsResponse>, MdnsError> {
    // Other services and malformed datagrams share the multicast socket.
    let Ok(packet) = Packet::parse(bytes) else {
        return Ok(None);
    };
    let records = || packet.answers.iter().chain(&packet.additional_records);
    let expected = format!("_{service}{AI_SERVICE_PROTOCOL}.local");
    let Some(instance) = records().find_map(|r| match &r.rdata {
        RData::PTR(ptr) if r.name.to_string() == expected => Some(&ptr.0),
        _ => None,
    }) else {
        return Ok(None);
    };
    let full_name = instance.to_string();
    let Some(name) = full_name.strip_suffix(&format!(".{expected}")) else {
        return Ok(None);
    };
    let Some(addr) = records().find_map(|r| match &r.rdata {
        RData::A(a) => Some(IpAddr::V4(Ipv4Addr::from(a.address))),
        RData::AAAA(a) => Some(IpAddr::V6(Ipv6Addr::from(a.address))),
        _ => None,
    }) else {
        return Ok(None);
    };
    // The TXT strings are ordered fragments of one multibase value. Treating
    // them as DNS-SD key/value properties would lose order and duplicates.
    let Some(text) = records().find_map(|r| match &r.rdata {
        RData::TXT(txt) if &r.name == instance => String::try_from(txt.clone()).ok(),
        _ => None,
    }) else {
        return Ok(None);
    };
    let Some(payload) = text.strip_prefix('u') else {
        return Ok(None);
    };
    Ok(Some(MdnsResponse {
        service_type: service.to_owned(),
        service_name: name.to_owned(),
        addr,
        buffer: URL_SAFE_NO_PAD.decode(payload)?,
    }))
}

fn open_query(service_type: &str) -> Result<(Vec<u8>, tokio::net::UdpSocket), MdnsError> {
    let name = format!("_{service_type}{AI_SERVICE_PROTOCOL}.local");
    let mut query = Packet::new_query(0);
    query.questions.push(Question::new(
        Name::new(&name)?,
        TYPE::PTR.into(),
        CLASS::IN.into(),
        false,
    ));
    Ok((query.build_bytes_vec()?, multicast_socket()?))
}

/// Query the network for this AIngle service until the stream is dropped.
pub fn mdns_listen(service_type: String) -> impl Stream<Item = Result<MdnsResponse, MdnsError>> {
    async_stream::stream! {
        let (request, socket) = match open_query(&service_type) {
            Ok(pair) => pair,
            Err(error) => {
                yield Err(error);
                return;
            }
        };
        let mut interval = tokio::time::interval(Duration::from_secs(QUERY_INTERVAL_SEC));
        let mut bytes = vec![0; 65535];
        loop {
            let result = tokio::select! {
                _ = interval.tick() => socket.send_to(&request, MULTICAST).await.map(|_| None),
                recv = socket.recv_from(&mut bytes) => recv.map(|(count, _)| Some(count)),
            };
            match result {
                Ok(None) => continue,
                Ok(Some(count)) => if let Some(peer) = decode_response(&bytes[..count], &service_type).transpose() {
                    yield peer;
                },
                Err(error) => {
                    yield Err(error.into());
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use simple_dns::{
        rdata::{PTR, TXT},
        ResourceRecord,
    };

    fn advertisement(chunks: &[&str]) -> Vec<u8> {
        let mut reply = Packet::new_reply(0);
        let service = Name::new("_test._udp.local").unwrap();
        let peer = Name::new("agent._test._udp.local").unwrap();
        reply.answers.push(ResourceRecord::new(
            service,
            CLASS::IN,
            60,
            RData::PTR(PTR(peer.clone())),
        ));
        let mut text = TXT::new();
        for chunk in chunks {
            text.add_string(chunk).unwrap();
        }
        reply.answers.push(ResourceRecord::new(
            peer.clone(),
            CLASS::IN,
            60,
            RData::TXT(text),
        ));
        reply.additional_records.push(ResourceRecord::new(
            peer,
            CLASS::IN,
            60,
            RData::A(Ipv4Addr::LOCALHOST.into()),
        ));
        reply.build_bytes_vec_compressed().unwrap()
    }

    #[test]
    fn txt_fragments_preserve_order_and_duplicates() {
        let packet = advertisement(&["uQUJD", "QUJD", "REVG"]);
        let peer = decode_response(&packet, "test").unwrap().unwrap();
        assert_eq!(peer.service_name, "agent");
        assert_eq!(peer.buffer, b"ABCABCDEF");
        assert_eq!(peer.addr, Ipv4Addr::LOCALHOST);
        assert!(decode_response(&packet, "different").unwrap().is_none());
    }

    #[test]
    fn unrelated_or_malformed_packets_cannot_create_peers() {
        for packet in [vec![0; 7], advertisement(&[""]), advertisement(&["other"])] {
            assert!(decode_response(&packet, "test").unwrap().is_none());
        }
        assert!(matches!(
            decode_response(&advertisement(&["u!"]), "test"),
            Err(MdnsError::Base64(_))
        ));
    }
}
