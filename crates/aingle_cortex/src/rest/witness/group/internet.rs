// Copyright 2019-2026 Apilium Technologies OÜ. All rights reserved.
// SPDX-License-Identifier: Apache-2.0 OR Commercial

//! A closed libp2p overlay for checkpoint exchange. A route is never an
//! authorization. The swarm authenticates the transport, then the same
//! witness code as the LAN listener verifies the signed request and receipt.
use super::*;
use futures::StreamExt;
use libp2p::{
    allow_block_list::{AllowedPeers, Behaviour as Gate},
    autonat, dcutr, identify, identity, kad,
    multiaddr::Protocol,
    noise, relay, rendezvous, request_response as rpc,
    swarm::{behaviour::toggle::Toggle, ConnectionId, NetworkBehaviour, SwarmEvent},
    tcp, yamux, Multiaddr, PeerId, StreamProtocol, Swarm, SwarmBuilder,
};
use std::{
    collections::HashSet,
    net::{IpAddr, SocketAddr},
};
use tokio::sync::{mpsc, oneshot};
pub(crate) mod federation;
const PREFIX: &str = "aingle://connect";
fn namespace() -> rendezvous::Namespace {
    rendezvous::Namespace::from_static("aingle-witness-v1")
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Config {
    keys: BTreeMap<String, String>,
    listen: SocketAddr,
    advertise: Option<SocketAddr>,
    #[serde(default)]
    seeds: Vec<String>,
    #[serde(default)]
    relay: bool,
}

#[derive(NetworkBehaviour)]
struct Protocols {
    gate: Gate<AllowedPeers>,
    limits: libp2p::connection_limits::Behaviour,
    kad: kad::Behaviour<kad::store::MemoryStore>,
    identify: identify::Behaviour,
    nat: autonat::Behaviour,
    relay: relay::client::Behaviour,
    server: Toggle<relay::Behaviour>,
    upgrade: dcutr::Behaviour,
    directory: rendezvous::server::Behaviour,
    lookup: rendezvous::client::Behaviour,
    reads: rpc::json::Behaviour<federation::Request, Option<Value>>,
    receipts: rpc::json::Behaviour<Request, Option<Receipt>>,
}
fn protocols(
    k: &identity::Keypair,
    relay: relay::client::Behaviour,
    peers: &BTreeMap<PeerId, String>,
    volunteer: bool,
) -> Protocols {
    let own = k.public().to_peer_id();
    let mut gate = Gate::default();
    for p in peers.keys() {
        gate.allow_peer(*p);
    }
    let mut config = kad::Config::new(StreamProtocol::new("/aingle/witness/kad/1"));
    config
        .set_record_filtering(kad::StoreInserts::FilterBoth)
        .set_query_timeout(Duration::from_secs(8));
    let mut kad = kad::Behaviour::with_config(own, kad::store::MemoryStore::new(own), config);
    kad.set_mode(Some(kad::Mode::Server));
    let server = volunteer.then(|| {
        let mut b = relay::Behaviour::new(
            own,
            relay::Config {
                max_reservations: 16,
                max_circuits: 32,
                ..Default::default()
            },
        );
        b.set_status(Some(relay::Status::Enable));
        b
    });
    let limits = libp2p::connection_limits::ConnectionLimits::default()
        .with_max_pending_incoming(Some(24))
        .with_max_established_per_peer(Some(6))
        .with_max_established(Some(48));
    Protocols {
        gate,
        kad,
        relay,
        server: server.into(),
        limits: libp2p::connection_limits::Behaviour::new(limits),
        identify: identify::Behaviour::new(
            identify::Config::new("/aingle/witness/1".into(), k.public())
                .with_push_listen_addr_updates(true),
        ),
        nat: autonat::Behaviour::new(own, Default::default()),
        upgrade: dcutr::Behaviour::new(own),
        directory: rendezvous::server::Behaviour::new(Default::default()),
        lookup: rendezvous::client::Behaviour::new(k.clone()),
        reads: rpc::Behaviour::with_codec(
            rpc::json::codec::Codec::default()
                .set_request_size_maximum(512)
                .set_response_size_maximum(131072),
            [(
                StreamProtocol::new("/aingle/federation/1"),
                rpc::ProtocolSupport::Full,
            )],
            rpc::Config::default()
                .with_request_timeout(Duration::from_secs(3))
                .with_max_concurrent_streams(8),
        ),
        receipts: rpc::Behaviour::with_codec(
            rpc::json::codec::Codec::default()
                .set_request_size_maximum(2048)
                .set_response_size_maximum(2048),
            [(
                StreamProtocol::new("/aingle/witness/1"),
                rpc::ProtocolSupport::Full,
            )],
            rpc::Config::default()
                .with_request_timeout(Duration::from_secs(3))
                .with_max_concurrent_streams(32),
        ),
    }
}

// Bootstrap contacts are deliberately literal IP endpoints. A local lab
// cannot reference the Internet and Internet invitations cannot dial a LAN.
fn permitted(ip: IpAddr, local: bool) -> bool {
    if local {
        return ip.is_loopback();
    }
    match ip {
        IpAddr::V4(v) => {
            !v.is_private()
                && !v.is_loopback()
                && !v.is_link_local()
                && !v.is_documentation()
                && v.octets()[0] != 0
                && v.octets()[0] < 224
                && !(v.octets()[0] == 100 && (64..128).contains(&v.octets()[1]))
                && !(v.octets()[0] == 198 && (18..=19).contains(&v.octets()[1]))
        }
        IpAddr::V6(v) => {
            (v.segments()[0] & 0xe000) == 0x2000 && !v.segments().starts_with(&[0x2001, 0xdb8])
        }
    }
}

fn direct(addr: &Multiaddr, local: bool) -> bool {
    let mut it = addr.iter();
    let ip = match it.next() {
        Some(Protocol::Ip4(v)) => IpAddr::V4(v),
        Some(Protocol::Ip6(v)) => IpAddr::V6(v),
        _ => return false,
    };
    permitted(ip, local)
        && match it.next() {
            Some(Protocol::Udp(p)) if p != 0 => {
                it.next() == Some(Protocol::QuicV1) && it.next().is_none()
            }
            Some(Protocol::Tcp(p)) if p != 0 => it.next().is_none(),
            _ => false,
        }
}
fn endpoint(addr: SocketAddr, udp: bool) -> Multiaddr {
    let base = Multiaddr::from(addr.ip());
    if udp {
        base.with(Protocol::Udp(addr.port())).with(Protocol::QuicV1)
    } else {
        base.with(Protocol::Tcp(addr.port()))
    }
}
fn link(peer: PeerId, addr: &Multiaddr) -> String {
    format!("{PREFIX}{addr}/p2p/{peer}")
}
fn parse(link: &str, local: bool, peers: &BTreeMap<PeerId, String>) -> Option<(PeerId, Multiaddr)> {
    if link.len() > 360 {
        return None;
    }
    let mut addr: Multiaddr = link.strip_prefix(PREFIX)?.parse().ok()?;
    let Protocol::P2p(peer) = addr.pop()? else {
        return None;
    };
    (direct(&addr, local) && peers.contains_key(&peer)).then_some((peer, addr))
}

type Reply = oneshot::Sender<Option<Receipt>>;
enum Command {
    Read(PeerId, federation::Request, federation::Reply),
    Send(PeerId, Box<Request>, Reply),
    Add(String, oneshot::Sender<bool>),
}

#[derive(Default)]
struct View {
    routes: BTreeMap<String, &'static str>,
    nat: &'static str,
    invite: Option<String>,
    reservations: usize,
    known: usize,
    lookups: u64,
    circuits: u64,
}
#[derive(Clone)]
pub(super) struct Handle {
    grants: federation::Grants,
    peers: Arc<BTreeMap<PeerId, String>>,
    tx: mpsc::Sender<Command>,
    view: Arc<RwLock<View>>,
    own: PeerId,
    relay: bool,
    local: bool,
}
impl Handle {
    pub(super) fn clear_grants(&self) {
        if let Ok(mut grants) = self.grants.lock() {
            grants.clear();
        }
    }
    pub(super) async fn connected(&self) -> Vec<String> {
        if self.tx.is_closed() {
            return vec![];
        }
        self.view.read().await.routes.keys().cloned().collect()
    }
    pub(super) async fn query(&self, req: &Request) -> Option<Receipt> {
        let id = self.peers.iter().find(|(_, k)| **k == req.witness)?.0;
        let (tx, rx) = oneshot::channel();
        self.tx
            .try_send(Command::Send(*id, Box::new(req.clone()), tx))
            .ok()?;
        tokio::time::timeout(Duration::from_secs(4), rx)
            .await
            .ok()?
            .ok()?
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Invitation {
    link: String,
}
pub(crate) async fn connect(
    State(s): State<AppState>,
    Json(input): Json<Invitation>,
) -> Result<Json<Value>, StatusCode> {
    let handle = s
        .witness_group
        .as_ref()
        .and_then(|g| g.network.as_ref())
        .ok_or(BAD)?;
    let (tx, rx) = oneshot::channel();
    handle
        .tx
        .try_send(Command::Add(input.link, tx))
        .map_err(|_| IO)?;
    match tokio::time::timeout(Duration::from_secs(3), rx).await {
        Ok(Ok(true)) => Ok(Json(json!({"accepted":true}))),
        _ => Err(BAD),
    }
}
fn matrix(link: &str) -> Option<Vec<String>> {
    let code = qrcode::QrCode::new(link).ok()?;
    let n = code.width();
    Some(
        (0..n)
            .map(|y| {
                (0..n)
                    .map(|x| {
                        if code[(x, y)] == qrcode::Color::Dark {
                            '1'
                        } else {
                            '0'
                        }
                    })
                    .collect()
            })
            .collect(),
    )
}
pub(crate) async fn show(State(s): State<AppState>) -> Result<Json<Value>, StatusCode> {
    let Some(group) = s.witness_group.as_ref() else {
        return Ok(Json(json!({"mode":"local"})));
    };
    let Some(net) = group.network.as_ref() else {
        return Ok(Json(json!({"mode":"lan"})));
    };
    if net.tx.is_closed() {
        return Err(IO);
    }
    let view = net.view.read().await;
    let round = group.last.read().await;
    let peers: Vec<_> = net
        .peers
        .iter()
        .map(|(id, k)| {
            let latency = round
                .observed
                .filter(|t| t.elapsed() < Duration::from_secs(FRESH))
                .and_then(|_| round.latency.get(k));
            json!({"key":k,"id":id.to_string(),"transport":view.routes.get(k),"ms":latency})
        })
        .collect();
    Ok(Json(
        json!({"mode":"internet","local":net.local,"id":net.own.to_string(),"relay":net.relay,
        "nat":view.nat,"reservations":view.reservations,"known":view.known,"lookups":view.lookups,
        "circuits":view.circuits,"peers":peers,"invite":view.invite,"qr":view.invite.as_deref().and_then(matrix)}),
    ))
}

pub(super) struct Overlay {
    swarm: Swarm<Protocols>,
    handle: Handle,
    rx: mpsc::Receiver<Command>,
    pending: HashMap<rpc::OutboundRequestId, Reply>,
    reading: HashMap<rpc::OutboundRequestId, federation::Reply>,
    cache: PathBuf,
    contacts: BTreeMap<PeerId, Vec<Multiaddr>>,
    // Track physical paths, including a direct upgrade of a relayed session.
    paths: HashMap<ConnectionId, (PeerId, bool)>,
    reservations: HashSet<PeerId>,
    reserving: HashMap<libp2p::core::transport::ListenerId, PeerId>,
    public: Option<Multiaddr>,
    lookups: u64,
    circuits: u64,
}
fn error(e: impl std::fmt::Display) -> String {
    format!("Witness network: {e}")
}
impl Overlay {
    pub(super) fn prepare(
        cfg: Config,
        dir: &Path,
        members: &[String],
        own: &str,
    ) -> Fallible<Self> {
        let local = cfg.listen.ip().is_loopback();
        if cfg.listen.port() == 0
            || cfg.seeds.len() > 32
            || cfg.keys.len() != members.len()
            || cfg.listen.ip().is_multicast()
        {
            return Err(error("Invalid endpoints or membership"));
        }
        let key = identity::Keypair::ed25519_from_bytes(
            fs::read(dir.join("network.key")).map_err(error)?,
        )
        .map_err(error)?;
        let me = key.public().to_peer_id();
        let mut peers = BTreeMap::new();
        for member in members {
            let bytes = hex::decode(cfg.keys.get(member).ok_or("Missing libp2p identity")?)
                .map_err(error)?;
            let pk = identity::ed25519::PublicKey::try_from_bytes(&bytes).map_err(error)?;
            let id = identity::PublicKey::from(pk).to_peer_id();
            if (member == own) != (id == me)
                || peers.insert(id, member.clone()).is_some()
                || members.contains(&hex::encode(bytes))
            {
                return Err(error("Invalid or reused libp2p identity"));
            }
        }
        peers.remove(&me);
        let mut swarm = SwarmBuilder::with_existing_identity(key)
            .with_tokio()
            .with_tcp(
                tcp::Config::default().nodelay(true),
                noise::Config::new,
                yamux::Config::default,
            )
            .map_err(error)?
            .with_quic()
            .with_relay_client(noise::Config::new, yamux::Config::default)
            .map_err(error)?
            .with_behaviour(|key, relay| protocols(key, relay, &peers, cfg.relay))
            .map_err(error)?
            .with_swarm_config(|c| c.with_idle_connection_timeout(Duration::from_secs(90)))
            .build();
        for udp in [true, false] {
            let address = endpoint(cfg.listen, udp);
            swarm
                .listen_on(address.clone())
                .map_err(|e| error(format!("cannot listen on {address}: {e:?}")))?;
        }
        let public = cfg
            .advertise
            .or_else(|| permitted(cfg.listen.ip(), local).then_some(cfg.listen));
        if let Some(addr) = public {
            if !permitted(addr.ip(), local) || addr.port() == 0 {
                return Err(error("Invalid published address"));
            }
            for udp in [true, false] {
                swarm.add_external_address(endpoint(addr, udp));
            }
        }
        let cache = dir.join("routes.json");
        let (tx, rx) = mpsc::channel(64);
        let mut net = Self {
            swarm,
            handle: Handle {
                grants: Default::default(),
                peers: Arc::new(peers),
                tx,
                view: Default::default(),
                own: me,
                relay: cfg.relay,
                local,
            },
            rx,
            pending: Default::default(),
            reading: Default::default(),
            cache,
            contacts: Default::default(),
            paths: Default::default(),
            reserving: Default::default(),
            reservations: Default::default(),
            public: public.map(|p| endpoint(p, true)),
            lookups: 0,
            circuits: 0,
        };
        for s in cfg.seeds {
            let (id, addr) =
                parse(&s, local, &net.handle.peers).ok_or("Invalid or unauthorized seed")?;
            net.bootstrap(id, addr);
        }
        if net.cache.exists() {
            let bytes = fs::read(&net.cache).map_err(error)?;
            let saved: Vec<String> = serde_json::from_slice(&bytes).map_err(error)?;
            for s in saved.into_iter().take(32) {
                if let Some((id, addr)) = parse(&s, local, &net.handle.peers) {
                    net.remember(id, addr);
                }
            }
        }
        if let Some(addr) = net.public.as_ref() {
            tracing::info!(link=%link(me,addr),"libp2p witness contact");
        }
        Ok(net)
    }
    pub(super) fn start(self, service: Arc<Listener>) -> Handle {
        let handle = self.handle.clone();
        tokio::spawn(self.run(service));
        handle
    }

    // Each Córtex listener binds both transports on the advertised port.
    // Also try TCP when a firewall prevents the first QUIC handshake.
    fn bootstrap(&mut self, id: PeerId, addr: Multiaddr) {
        if let [ip, Protocol::Udp(port), Protocol::QuicV1] =
            addr.iter().collect::<Vec<_>>().as_slice()
        {
            self.remember(
                id,
                Multiaddr::empty()
                    .with(ip.clone())
                    .with(Protocol::Tcp(*port)),
            );
        }
        self.remember(id, addr);
    }
    fn remember(&mut self, peer: PeerId, mut addr: Multiaddr) {
        if addr.iter().last() == Some(Protocol::P2p(peer)) {
            addr.pop();
        }
        if !self.handle.peers.contains_key(&peer) || !direct(&addr, self.handle.local) {
            return;
        }
        let set = self.contacts.entry(peer).or_default();
        if set.contains(&addr) {
            return;
        }
        self.swarm
            .behaviour_mut()
            .kad
            .add_address(&peer, addr.clone());
        set.insert(0, addr);
        if set.len() > 4 {
            if let Some(old) = set.pop() {
                self.swarm.behaviour_mut().kad.remove_address(&peer, &old);
            }
        }
    }

    fn save(&self) -> Fallible<()> {
        let links: Vec<_> = self
            .contacts
            .iter()
            .flat_map(|(id, addrs)| addrs.iter().map(|a| link(*id, a)))
            .collect();
        let data = serde_json::to_vec(&links).map_err(error)?;
        if fs::read(&self.cache).is_ok_and(|old| old == data) {
            return Ok(());
        }
        let tmp = self.cache.with_extension("tmp");
        fs::write(&tmp, data).map_err(error)?;
        fs::rename(tmp, &self.cache).map_err(error)
    }

    async fn publish(&mut self) {
        let mut v = self.handle.view.write().await;
        v.routes.clear();
        for (peer, via) in self.paths.values() {
            if let Some(key) = self.handle.peers.get(peer) {
                let route = v.routes.entry(key.clone()).or_insert("relay");
                if !via {
                    *route = "direct";
                }
            }
        }
        v.nat = if self.handle.local {
            "loopback"
        } else {
            match self.swarm.behaviour().nat.nat_status() {
                autonat::NatStatus::Public(_) => "public",
                autonat::NatStatus::Private => "private",
                _ => "unknown",
            }
        };
        v.invite = self.public.as_ref().map(|a| link(self.handle.own, a));
        v.reservations = self.reservations.len();
        v.known = self.contacts.len();
        v.lookups = self.lookups;
        v.circuits = self.circuits;
    }

    fn find(&mut self, peer: PeerId) {
        let b = self.swarm.behaviour_mut();
        let _ = b.lookup.register(namespace(), peer, None);
        b.lookup.discover(Some(namespace()), None, Some(12), peer);
    }

    fn dial(&mut self, id: PeerId, via: bool) {
        if self.swarm.is_connected(&id) {
            return;
        }
        let mut addrs = self.contacts.get(&id).cloned().unwrap_or_default();
        addrs.sort_by_key(|a| !matches!(a.iter().last(), Some(Protocol::QuicV1)));
        for relay in &self.reservations {
            if relay == &id {
                continue;
            }
            if let Some(addr) = self.contacts.get(relay).and_then(|a| a.first()) {
                let circuit = addr
                    .clone()
                    .with(Protocol::P2p(*relay))
                    .with(Protocol::P2pCircuit);
                if via {
                    addrs.insert(0, circuit);
                } else {
                    addrs.push(circuit);
                }
            }
        }
        if !addrs.is_empty() {
            let opts = libp2p::swarm::dial_opts::DialOpts::peer_id(id)
                .addresses(addrs)
                .build();
            let _ = self.swarm.dial(opts);
        }
    }

    fn maintain(&mut self, tick: u64) {
        for id in self.handle.peers.keys().copied().collect::<Vec<_>>() {
            if self.swarm.is_connected(&id) {
                if tick.is_multiple_of(10) {
                    self.find(id);
                }
            } else {
                self.dial(id, tick % 2 == 1);
                if tick.is_multiple_of(3) && !self.paths.is_empty() {
                    self.swarm.behaviour_mut().kad.get_closest_peers(id);
                }
            }
        }
    }

    async fn run(mut self, service: Arc<Listener>) {
        if let Err(e) = self.save() {
            tracing::warn!("{e}");
        }
        let mut timer = tokio::time::interval(ROUND);
        timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut tick = 0;
        loop {
            tokio::select! {
                _=timer.tick()=>{self.maintain(tick); tick+=1;}
                Some(command)=self.rx.recv()=>match command {
                    Command::Read(id,req,reply)=>{
                        if self.swarm.is_connected(&id) && self.reading.len()<16 {
                            let request=self.swarm.behaviour_mut().reads.send_request(&id,req);
                            self.reading.insert(request,reply);
                        }
                    }
                    Command::Send(id,req,reply)=>{
                        if self.swarm.is_connected(&id){
                            let request=self.swarm.behaviour_mut().receipts.send_request(&id,*req);
                            self.pending.insert(request,reply);
                        }
                    }
                    Command::Add(value,reply)=>{
                        let ok=if let Some((id,addr))=parse(&value,self.handle.local,&self.handle.peers){
                            self.bootstrap(id,addr);
                            self.dial(id,false);
                            self.save().is_ok()
                        }else{false};
                        let _=reply.send(ok);
                    }
                },
                event=self.swarm.select_next_some()=>self.event(event,&service).await,
            }
            self.publish().await;
        }
    }

    async fn event(&mut self, event: SwarmEvent<ProtocolsEvent>, service: &Arc<Listener>) {
        use ProtocolsEvent as E;
        use SwarmEvent as S;
        match event {
            S::ConnectionEstablished {
                peer_id,
                connection_id,
                endpoint,
                ..
            } => {
                let via = endpoint.is_relayed();
                self.paths.insert(connection_id, (peer_id, via));
                if via {
                    self.circuits += 1;
                }
                if endpoint.is_dialer() && !via {
                    self.remember(peer_id, endpoint.get_remote_address().clone());
                }
                self.find(peer_id);
                for id in self.handle.peers.keys() {
                    if !self.swarm.is_connected(id) {
                        self.swarm.behaviour_mut().kad.get_closest_peers(*id);
                    }
                }
            }
            S::ConnectionClosed { connection_id, .. } => {
                self.paths.remove(&connection_id);
            }
            S::ListenerClosed { listener_id, .. } => {
                if let Some(id) = self.reserving.remove(&listener_id) {
                    self.reservations.remove(&id);
                }
            }
            S::Behaviour(E::Identify(identify::Event::Received { peer_id, info, .. })) => {
                for addr in info.listen_addrs.into_iter().take(16) {
                    self.remember(peer_id, addr);
                }
                if info.protocols.contains(&relay::HOP_PROTOCOL_NAME)
                    && !self.reserving.values().any(|p| *p == peer_id)
                {
                    if let Some(addr) = self.contacts.get(&peer_id).and_then(|v| v.first()) {
                        let route = addr
                            .clone()
                            .with(Protocol::P2p(peer_id))
                            .with(Protocol::P2pCircuit);
                        if let Ok(listener) = self.swarm.listen_on(route) {
                            self.reserving.insert(listener, peer_id);
                        }
                    }
                }
                if !self.contacts.is_empty() {
                    let _ = self.swarm.behaviour_mut().kad.bootstrap();
                }
                if let Err(e) = self.save() {
                    tracing::warn!("{e}");
                }
            }
            S::Behaviour(E::Relay(relay::client::Event::ReservationReqAccepted {
                relay_peer_id,
                ..
            })) => {
                self.reservations.insert(relay_peer_id);
                self.find(relay_peer_id);
            }
            S::Behaviour(E::Kad(kad::Event::OutboundQueryProgressed {
                result: kad::QueryResult::GetClosestPeers(Ok(found)),
                ..
            })) => {
                self.lookups += 1;
                for peer in found.peers {
                    if !self.handle.peers.contains_key(&peer.peer_id) {
                        continue;
                    }
                    for a in peer.addrs.into_iter().take(8) {
                        self.remember(peer.peer_id, a);
                    }
                    self.dial(peer.peer_id, false);
                }
            }
            S::Behaviour(E::Lookup(rendezvous::client::Event::Discovered {
                registrations,
                ..
            })) => {
                for entry in registrations {
                    let id = entry.record.peer_id();
                    if !self.handle.peers.contains_key(&id) || entry.namespace != namespace() {
                        continue;
                    }
                    for a in entry.record.addresses().iter().take(8) {
                        self.remember(id, a.clone());
                    }
                    self.dial(id, false);
                }
            }
            S::Behaviour(E::Reads(rpc::Event::Message { peer, message, .. })) => match message {
                rpc::Message::Request {
                    request, channel, ..
                } => {
                    let result = self.handle.peers.get(&peer).and_then(|reader| {
                        federation::answer(&self.handle.grants, reader, request)
                    });
                    let _ = self
                        .swarm
                        .behaviour_mut()
                        .reads
                        .send_response(channel, result);
                }
                rpc::Message::Response {
                    request_id,
                    response,
                } => {
                    if let Some(tx) = self.reading.remove(&request_id) {
                        let _ = tx.send(response);
                    }
                }
            },
            S::Behaviour(E::Reads(rpc::Event::OutboundFailure { request_id, .. })) => {
                self.reading.remove(&request_id);
            }
            S::Behaviour(E::Receipts(rpc::Event::Message { peer, message, .. })) => match message {
                rpc::Message::Request {
                    request, channel, ..
                } => {
                    let result = if self.handle.peers.get(&peer) == Some(&request.signer) {
                        receive(State(service.clone()), Json(request))
                            .await
                            .ok()
                            .and_then(|Json(v)| serde_json::from_value(v).ok())
                    } else {
                        None
                    };
                    let _ = self
                        .swarm
                        .behaviour_mut()
                        .receipts
                        .send_response(channel, result);
                }
                rpc::Message::Response {
                    request_id,
                    response,
                } => {
                    if let Some(tx) = self.pending.remove(&request_id) {
                        let _ = tx.send(response);
                    }
                }
            },
            S::Behaviour(E::Receipts(rpc::Event::OutboundFailure { request_id, .. })) => {
                self.pending.remove(&request_id);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn invitations_only_locate_an_enrolled_key_on_the_correct_network() {
        let id = identity::Keypair::generate_ed25519().public().to_peer_id();
        let peers = BTreeMap::from([(id, "alice".into())]);
        for ip in [
            "127.0.0.1",
            "169.254.169.254",
            "10.0.0.1",
            "192.168.3.4",
            "::1",
            "fc00::1",
            "::ffff:127.0.0.1",
            "100.64.0.1",
            "224.0.0.1",
        ] {
            let addr = endpoint(SocketAddr::new(ip.parse().unwrap(), 8075), true);
            assert!(parse(&link(id, &addr), false, &peers).is_none());
        }
        let example = endpoint("8.8.8.8:4881".parse().unwrap(), true);
        let s = link(id, &example);
        assert!(parse(&s, false, &peers).is_some());
        assert!(parse(&s, true, &peers).is_none());
        assert!(parse(&s, false, &BTreeMap::new()).is_none());
        assert!(parse(
            &s.replace("/ip4/8.8.8.8", "/dns4/example.test"),
            false,
            &peers
        )
        .is_none());
        assert!(parse(&format!("{s}/p2p-circuit/p2p/{id}"), false, &peers).is_none());
    }

    #[tokio::test]
    async fn signed_receipt_over_an_encrypted_relay_circuit() {
        use ProtocolsEvent as E;
        use SwarmEvent as S;
        let temp = tempfile::tempdir().unwrap();
        let signers = [
            DagSigningKey::generate(),
            DagSigningKey::generate(),
            DagSigningKey::generate(),
        ];
        let members = signers.each_ref().map(DagSigningKey::public_key_hex);
        let signers = signers.map(Arc::new);
        let mut keys = BTreeMap::new();
        for name in &members {
            let path = temp.path().join(name);
            fs::create_dir(&path).unwrap();
            let key = DagSigningKey::generate();
            fs::write(path.join("network.key"), key.seed()).unwrap();
            keys.insert(name.clone(), key.public_key_hex());
        }
        let create = |i: usize| {
            // The overlay needs one port for both QUIC and TCP. Windows may
            // reserve different ranges for the two protocols.
            let listen = (0..64)
                .find_map(|_| {
                    let udp = std::net::UdpSocket::bind("127.0.0.1:0").ok()?;
                    let addr = udp.local_addr().ok()?;
                    let _tcp = std::net::TcpListener::bind(addr).ok()?;
                    Some(addr)
                })
                .expect("no available loopback TCP/UDP port pair");
            let config = Config {
                listen,
                keys: keys.clone(),
                seeds: vec![],
                advertise: None,
                relay: i == 0,
            };
            Overlay::prepare(
                config,
                &temp.path().join(&members[i]),
                &members,
                &members[i],
            )
            .unwrap()
        };
        let mut a = create(0);
        let mut b = create(1);
        let mut c = create(2);
        let route = a
            .public
            .clone()
            .unwrap()
            .with(Protocol::P2p(a.handle.own))
            .with(Protocol::P2pCircuit);
        b.swarm.listen_on(route.clone()).unwrap();
        let db = sled::Config::new().temporary(true).open().unwrap();
        let witness = Witness::new(db, signers[2].verifying_key(), signers[1].clone()).unwrap();
        let server = Arc::new(Listener {
            group: "test".into(),
            own: members[1].clone(),
            peers: BTreeMap::from([(members[2].clone(), Arc::new(witness))]),
        });
        let mut req = Request {
            group: "test".into(),
            signer: members[2].clone(),
            witness: members[1].clone(),
            nonce: hex::encode(rand::random::<[u8; 32]>()),
            checkpoint: None,
            signature: String::new(),
        };
        req.signature = hex::encode(signers[2].sign_hash(&req.hash()));
        // Only give the caller a circuit address. No direct contact exchange.
        let mut connection = None;
        tokio::time::timeout(Duration::from_secs(20),async{
            loop{
                tokio::select!{
                    _=a.swarm.select_next_some()=>{},
                    event=b.swarm.select_next_some()=>match event{
                        S::NewListenAddr{address,..} if address.iter().any(|p|p==Protocol::P2pCircuit)=>{
                            c.swarm.dial(route.clone().with(Protocol::P2p(b.handle.own))).unwrap();
                        }
                        S::Behaviour(E::Receipts(_))=>b.event(event,&server).await,
                        _=>{}
                    },
                    event=c.swarm.select_next_some()=>match event{
                        S::ConnectionEstablished{peer_id,connection_id,endpoint,..} if peer_id==b.handle.own && endpoint.is_relayed()=>{
                            connection=Some(connection_id);
                            c.swarm.behaviour_mut().receipts.send_request(&peer_id,req.clone());
                        }
                        S::Behaviour(E::Receipts(rpc::Event::Message{connection_id,message:rpc::Message::Response{response,..},..}))=>{
                            assert_eq!(connection,Some(connection_id));
                            assert!(response.unwrap().authentic(&req));
                            break;
                        }
                        _=>{}
                    }
                }
            }
        }).await.expect("relay failed to deliver the signed receipt");
    }
}
