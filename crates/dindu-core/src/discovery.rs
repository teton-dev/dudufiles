//! LAN discovery: PCs with discovery on announce themselves by UDP multicast, and
//! one can ask another to fetch an offer without an invitation code.
//!
//! A beacon is `"DNDU"`, version, QUIC port (big-endian), device ID, name length,
//! name, and an Ed25519 signature by that ID over all of it. The signature stops
//! anyone renaming another PC's entry. It does not make a name trustworthy: any
//! device may announce any name under its own ID.
//!
//! Discovery grants no trust. A push (see [`send::PushRequest`]) goes over QUIC
//! to the ID the user picked, and the receiver still approves the offer.

use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, SocketAddr, SocketAddrV4},
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use iroh::{Endpoint, EndpointAddr, EndpointId, SecretKey, Signature, TransportAddr};
use socket2::{Domain, Protocol, SockRef, Socket, Type};
use tokio::{
    net::UdpSocket,
    sync::mpsc,
    time::{Instant, MissedTickBehavior, timeout},
};
use tracing::debug;

use crate::{
    Progress,
    manifest::LocalManifest,
    net::is_local_ip,
    proto::{self, PushMsg, PushReply, codes},
    sanitize::{self, MAX_DEVICE_NAME},
    send::{PushHandler, SendEvent, SendOptions, SendOutcome, Server},
    ticket::Ticket,
};

const MAGIC: [u8; 4] = *b"DNDU";
const BEACON_VERSION: u8 = 1;
const SIGN_CONTEXT: &[u8] = b"dindufiles beacon v1";
const ID_LEN: usize = 32;
const SIGNATURE_LEN: usize = Signature::LENGTH;
/// Magic, version, port, ID, name length.
const HEADER_LEN: usize = MAGIC.len() + 1 + 2 + ID_LEN + 1;

const MAX_PEERS: usize = 64;
const MAX_ADDRS_PER_PEER: usize = 4;
/// Beacons beyond this are dropped unread, so a flood costs little.
const MAX_BEACONS_PER_SECOND: u32 = 200;
/// Large enough for any datagram: Windows reports a longer one as an error.
const RECV_BUFFER: usize = 64 * 1024;

/// How long the other PC's user has to answer a push.
pub const PUSH_TTL: Duration = Duration::from_secs(15 * 60);
/// How long a PC that pushed has to be reached and present its offer. Until then
/// the receiving app shows nothing and holds one of its few incoming places.
pub const PUSH_OFFER_TIMEOUT: Duration = Duration::from_secs(30);
const PUSH_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy)]
pub struct DiscoveryConfig {
    /// Administratively scoped group: routers do not forward it off the site, and
    /// beacons are sent with a TTL of 1.
    pub group: Ipv4Addr,
    pub port: u16,
    pub interval: Duration,
}

impl Default for DiscoveryConfig {
    fn default() -> Self {
        Self {
            group: Ipv4Addr::new(239, 255, 68, 68),
            port: 47816,
            interval: Duration::from_secs(3),
        }
    }
}

/// Another PC currently announcing itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Peer {
    pub id: EndpointId,
    pub name: String,
    pub addrs: Vec<SocketAddr>,
}

impl Peer {
    pub fn endpoint_addr(&self) -> EndpointAddr {
        EndpointAddr::from_parts(self.id, self.addrs.iter().copied().map(TransportAddr::Ip))
    }
}

struct Seen {
    name: String,
    addrs: Vec<(SocketAddr, Instant)>,
}

/// The PCs heard from recently.
pub struct PeerTable {
    /// A PC is dropped after this long without a beacon.
    expiry: Duration,
    seen: Mutex<HashMap<EndpointId, Seen>>,
}

impl Default for PeerTable {
    fn default() -> Self {
        Self::new(Duration::from_secs(10))
    }
}

impl PeerTable {
    pub fn new(expiry: Duration) -> Self {
        Self {
            expiry,
            seen: Mutex::default(),
        }
    }

    fn record(&self, id: EndpointId, name: String, addr: SocketAddr) {
        let now = Instant::now();
        let mut seen = self.seen.lock().unwrap();
        self.prune(&mut seen, now);
        if seen.len() >= MAX_PEERS && !seen.contains_key(&id) {
            return;
        }
        let peer = seen.entry(id).or_insert_with(|| Seen {
            name: String::new(),
            addrs: Vec::new(),
        });
        peer.name = name;
        if let Some((_, at)) = peer.addrs.iter_mut().find(|(a, _)| *a == addr) {
            *at = now;
        } else if peer.addrs.len() < MAX_ADDRS_PER_PEER {
            peer.addrs.push((addr, now));
        }
    }

    fn prune(&self, seen: &mut HashMap<EndpointId, Seen>, now: Instant) {
        seen.retain(|_, peer| {
            peer.addrs
                .retain(|(_, at)| now.duration_since(*at) < self.expiry);
            !peer.addrs.is_empty()
        });
    }

    /// Current peers, ordered by name and then ID.
    pub fn list(&self) -> Vec<Peer> {
        let mut seen = self.seen.lock().unwrap();
        self.prune(&mut seen, Instant::now());
        let mut peers: Vec<Peer> = seen
            .iter()
            .map(|(id, p)| Peer {
                id: *id,
                name: p.name.clone(),
                addrs: p.addrs.iter().map(|(a, _)| *a).collect(),
            })
            .collect();
        peers.sort_by(|a, b| (&a.name, a.id.as_bytes()).cmp(&(&b.name, b.id.as_bytes())));
        peers
    }

    pub fn clear(&self) {
        self.seen.lock().unwrap().clear();
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Beacon {
    id: EndpointId,
    port: u16,
    name: String,
}

fn signed_bytes(body: &[u8]) -> Vec<u8> {
    [SIGN_CONTEXT, body].concat()
}

/// `name` must pass [`sanitize::is_device_name`].
fn encode_beacon(key: &SecretKey, port: u16, name: &str) -> Vec<u8> {
    let mut packet = Vec::with_capacity(HEADER_LEN + name.len() + SIGNATURE_LEN);
    packet.extend(MAGIC);
    packet.push(BEACON_VERSION);
    packet.extend(port.to_be_bytes());
    packet.extend(key.public().as_bytes());
    packet.push(name.len() as u8);
    packet.extend(name.as_bytes());
    let signature = key.sign(&signed_bytes(&packet));
    packet.extend(signature.to_bytes());
    packet
}

/// Strict: anything unexpected, including trailing bytes, is rejected.
fn decode_beacon(packet: &[u8]) -> Option<Beacon> {
    if packet.len() > HEADER_LEN + MAX_DEVICE_NAME + SIGNATURE_LEN {
        return None;
    }
    let (header, rest) = packet.split_at_checked(HEADER_LEN)?;
    let (magic, header) = header.split_at(MAGIC.len());
    if magic != MAGIC || header[0] != BEACON_VERSION {
        return None;
    }
    let port = u16::from_be_bytes([header[1], header[2]]);
    let id = EndpointId::from_bytes(header[3..3 + ID_LEN].try_into().ok()?).ok()?;
    let name_len = usize::from(header[3 + ID_LEN]);
    if port == 0 || rest.len() != name_len + SIGNATURE_LEN {
        return None;
    }
    let (name, signature) = rest.split_at(name_len);
    let name = std::str::from_utf8(name).ok()?;
    if !sanitize::is_device_name(name) {
        return None;
    }
    let signature = Signature::from_bytes(signature.try_into().ok()?);
    let body = &packet[..packet.len() - SIGNATURE_LEN];
    id.verify(&signed_bytes(body), &signature).ok()?;
    Some(Beacon {
        id,
        port,
        name: name.to_owned(),
    })
}

fn open_socket(cfg: &DiscoveryConfig) -> Result<UdpSocket> {
    let socket = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    // Lets several instances on one PC share the port.
    socket.set_reuse_address(true)?;
    socket.set_nonblocking(true)?;
    socket.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, cfg.port)).into())?;
    socket.set_multicast_loop_v4(true)?;
    socket.set_multicast_ttl_v4(1)?;
    Ok(UdpSocket::from_std(socket.into())?)
}

/// This PC's IPv4 addresses on local networks (one per adapter).
fn local_adapters(endpoint: &Endpoint) -> Vec<Ipv4Addr> {
    endpoint
        .addr()
        .ip_addrs()
        .filter_map(|a| match a.ip() {
            IpAddr::V4(ip) if !ip.is_loopback() && is_local_ip(ip.into()) => Some(ip),
            _ => None,
        })
        .collect()
}

/// Sends one beacon through every adapter, joining the group on new ones first.
async fn announce(
    socket: &UdpSocket,
    cfg: &DiscoveryConfig,
    endpoint: &Endpoint,
    packet: &[u8],
    joined: &mut Vec<Ipv4Addr>,
) {
    let group = SocketAddrV4::new(cfg.group, cfg.port);
    let adapters = local_adapters(endpoint);
    // An adapter that went away must be joined again if it returns.
    joined.retain(|ip| adapters.contains(ip));
    for ip in adapters {
        if !joined.contains(&ip) {
            match socket.join_multicast_v4(cfg.group, ip) {
                Ok(()) => joined.push(ip),
                Err(e) => debug!("could not listen for nearby PCs on {ip}: {e}"),
            }
        }
        let sent = match SockRef::from(socket).set_multicast_if_v4(&ip) {
            Ok(()) => socket.send_to(packet, group).await.map(drop),
            Err(e) => Err(e),
        };
        if let Err(e) = sent {
            debug!("could not announce on {ip}: {e}");
        }
    }
}

/// Withdraws this PC when [`run`] ends, however it ends.
struct Presence<'a> {
    server: &'a Server,
    peers: &'a PeerTable,
}

impl Drop for Presence<'_> {
    fn drop(&mut self) {
        self.server.set_push_handler(None);
        self.peers.clear();
    }
}

/// Announces this PC as `name`, keeps `peers` current and accepts pushes with
/// `on_push`, until the future is dropped. `key` is the endpoint's identity.
pub async fn run(
    server: &Server,
    key: &SecretKey,
    name: &str,
    cfg: &DiscoveryConfig,
    peers: &PeerTable,
    on_push: PushHandler,
) -> Result<()> {
    if !sanitize::is_device_name(name) {
        bail!("this PC's name cannot be announced: {name:?}");
    }
    let endpoint = server.endpoint();
    let port = endpoint
        .bound_sockets()
        .iter()
        .find(|s| s.is_ipv4())
        .context("no IPv4 socket")?
        .port();
    let packet = encode_beacon(key, port, name);
    let socket = open_socket(cfg)
        .with_context(|| format!("could not open the discovery port {}", cfg.port))?;
    server.set_push_handler(Some(on_push));
    let _presence = Presence { server, peers };

    let own_id = key.public();
    let mut joined = Vec::new();
    let mut tick = tokio::time::interval(cfg.interval);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut buf = vec![0u8; RECV_BUFFER];
    let (mut window, mut received) = (Instant::now(), 0u32);
    loop {
        tokio::select! {
            _ = tick.tick() => announce(&socket, cfg, endpoint, &packet, &mut joined).await,
            r = socket.recv_from(&mut buf) => {
                let (len, from) = match r {
                    Ok(x) => x,
                    // Windows reports an earlier unreachable destination here.
                    Err(e) if e.kind() == std::io::ErrorKind::ConnectionReset => continue,
                    Err(e) => return Err(e).context("could not listen for nearby PCs"),
                };
                if window.elapsed() >= Duration::from_secs(1) {
                    (window, received) = (Instant::now(), 0);
                }
                received += 1;
                if received > MAX_BEACONS_PER_SECOND || !is_local_ip(from.ip()) {
                    continue;
                }
                if let Some(b) = decode_beacon(&buf[..len])
                    && b.id != own_id
                {
                    peers.record(b.id, b.name, SocketAddr::new(from.ip(), b.port));
                }
            }
        }
    }
}

/// Hands `ticket`'s secret to the PC at `to`.
async fn push(endpoint: &Endpoint, to: EndpointAddr, name: &str, ticket: &Ticket) -> Result<()> {
    // TLS fails unless the PC that answers holds the chosen identity.
    let conn = endpoint.connect(to, proto::PUSH_ALPN).await?;
    let (mut send, mut recv) = conn.open_bi().await?;
    let msg = PushMsg {
        version: proto::PUSH_VERSION,
        name: name.to_owned(),
        secret: ticket.secret,
        expires_unix: ticket.expires_unix,
    };
    proto::write_msg(&mut send, &msg).await?;
    send.finish()?;
    let reply: PushReply = proto::expect_msg(&mut recv, proto::MAX_PUSH_MSG).await?;
    conn.close(codes::OK.into(), b"done");
    match reply {
        PushReply::Delivered => Ok(()),
        PushReply::Busy => {
            bail!("the other PC already has a request waiting; try again once it is answered")
        }
    }
}

/// Offers `share` to the nearby PC `to` and serves it until that PC completes or
/// declines. A lost connection ends it: that PC holds no code to reconnect with.
/// `name` is how this PC introduces itself.
pub async fn send_to(
    server: &Server,
    to: EndpointAddr,
    name: &str,
    share: Arc<LocalManifest>,
    opts: SendOptions,
    progress: Arc<Progress>,
    events: Option<mpsc::UnboundedSender<SendEvent>>,
) -> Result<SendOutcome> {
    let ticket = Ticket::new(server.endpoint().addr(), PUSH_TTL);
    let (tx, mut served) = mpsc::unbounded_channel();
    let forward = |event| {
        if let Some(events) = &events {
            let _ = events.send(event);
        }
    };
    let serving = server.serve(share, &ticket, opts, progress, Some(tx));
    tokio::pin!(serving);
    tokio::select! {
        // Serving first, so the invitation is open before the other PC hears of it.
        biased;
        r = &mut serving => return r,
        r = timeout(PUSH_TIMEOUT, push(server.endpoint(), to, name, &ticket)) => {
            r.context("the other PC did not answer")?
                .context("could not reach the other PC")?;
        }
    }
    forward(SendEvent::RequestDelivered);
    loop {
        tokio::select! {
            // Events first, so none is lost when the invitation ends.
            biased;
            Some(event) = served.recv() => {
                if let SendEvent::ConnectionFailed { error } = &event {
                    bail!("the other PC did not finish the transfer: {error}");
                }
                forward(event);
            }
            r = &mut serving => {
                while let Ok(event) = served.try_recv() {
                    forward(event);
                }
                return r;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(port: u16) -> SocketAddr {
        SocketAddr::from(([192, 168, 1, 9], port))
    }

    #[test]
    fn beacon_roundtrip() {
        let key = SecretKey::generate();
        for name in ["DESKTOP-4F2K", &"n".repeat(MAX_DEVICE_NAME), "Büro-PC"] {
            let got = decode_beacon(&encode_beacon(&key, 50000, name)).unwrap();
            assert_eq!(got.id, key.public());
            assert_eq!((got.port, got.name.as_str()), (50000, name));
        }
    }

    #[test]
    fn rejects_forged_and_malformed_beacons() {
        let key = SecretKey::generate();
        let good = encode_beacon(&key, 50000, "PC");
        // Every single-byte change breaks the signature or the format.
        for i in 0..good.len() {
            let mut bad = good.clone();
            bad[i] ^= 1;
            assert_eq!(decode_beacon(&bad), None, "byte {i}");
        }
        assert_eq!(decode_beacon(&good[..good.len() - 1]), None);
        assert_eq!(decode_beacon(&[good.clone(), vec![0]].concat()), None);
        assert_eq!(decode_beacon(&[]), None);
        assert_eq!(decode_beacon(&vec![0u8; RECV_BUFFER]), None);
        // Validly signed, but not showable.
        for name in ["", "  ", "line\nbreak", "gpj\u{202E}exe"] {
            assert_eq!(
                decode_beacon(&encode_beacon(&key, 1, name)),
                None,
                "{name:?}"
            );
        }
        assert_eq!(decode_beacon(&encode_beacon(&key, 0, "PC")), None);
    }

    #[tokio::test(start_paused = true)]
    async fn peers_expire_and_are_bounded() {
        let table = PeerTable::new(Duration::from_secs(10));
        let id = SecretKey::generate().public();
        for port in 1..=10 {
            table.record(id, "PC".into(), addr(port));
        }
        assert_eq!(table.list()[0].addrs.len(), MAX_ADDRS_PER_PEER);
        for _ in 0..MAX_PEERS + 5 {
            table.record(SecretKey::generate().public(), "PC".into(), addr(1));
        }
        assert_eq!(table.list().len(), MAX_PEERS);

        tokio::time::advance(Duration::from_secs(9)).await;
        table.record(id, "Renamed".into(), addr(1));
        tokio::time::advance(Duration::from_secs(2)).await;
        let peers = table.list();
        assert_eq!(peers.len(), 1);
        assert_eq!(peers[0].name, "Renamed");
        assert_eq!(peers[0].addrs, [addr(1)]);
    }
}
