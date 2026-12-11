//! Endpoint construction and connection-path reporting.
//!
//! Two connectivity modes (ARCHITECTURE.md §3):
//! - **Direct only** (`use_relays: false`, the default): no third-party servers
//!   are contacted. Peers must be able to reach each other's IP addresses.
//! - **Relays** (`use_relays: true`): the endpoint keeps a connection to a home
//!   relay server (n0's public relays). The relay tells it its public address,
//!   forwards encrypted packets when no direct path exists, and coordinates NAT
//!   hole punching, after which traffic moves to a direct path. Relays only see
//!   encrypted QUIC packets, both peers' IP addresses and endpoint IDs.
//!   No address-lookup service is used: nothing is published under our ID;
//!   the ticket carries the relay URL itself. (LAN discovery, `discovery.rs`,
//!   is a separate opt-in that never leaves the local network.)

use std::{
    net::{IpAddr, SocketAddr, SocketAddrV4, SocketAddrV6},
    time::Duration,
};

use anyhow::Result;
use iroh::{
    Endpoint, SecretKey,
    endpoint::{Connection, QuicTransportConfig, RelayMode, presets},
};
use tracing::warn;

use crate::proto::{ALPN, MAX_DATA_STREAMS};

/// How long [`wait_online`] waits for the home relay before giving up.
pub const RELAY_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Network options. Defaults are safe: no relay, no address lookup.
#[derive(Debug, Clone)]
pub struct NetConfig {
    /// UDP port to bind (0 = random). Applies to both IPv4 and IPv6.
    pub port: u16,
    /// Use n0's public relay servers for NAT traversal and as a fallback path.
    /// Off means direct connections only and no third-party servers.
    pub use_relays: bool,
    /// Per-stream QUIC receive window (bytes).
    pub stream_receive_window: u32,
    /// Connection-wide QUIC receive window (bytes).
    pub receive_window: u32,
    /// QUIC send window (bytes).
    pub send_window: u64,
}

impl Default for NetConfig {
    fn default() -> Self {
        Self {
            port: 0,
            use_relays: false,
            stream_receive_window: 8 * 1024 * 1024,
            receive_window: 32 * 1024 * 1024,
            send_window: 32 * 1024 * 1024,
        }
    }
}

/// Binds an endpoint. Without `use_relays`, nothing leaves this machine except
/// QUIC packets to the peer we dial or accept. Address lookup is never enabled.
pub async fn bind(secret: SecretKey, cfg: &NetConfig) -> Result<Endpoint> {
    let transport = QuicTransportConfig::builder()
        .stream_receive_window(cfg.stream_receive_window.into())
        .receive_window(cfg.receive_window.into())
        .send_window(cfg.send_window)
        // +1 for the control stream; no unidirectional streams are used.
        .max_concurrent_bidi_streams((MAX_DATA_STREAMS + 1).into())
        .max_concurrent_uni_streams(0u32.into())
        .build();
    let mut b = Endpoint::builder(presets::Minimal)
        .secret_key(secret)
        .alpns(vec![ALPN.to_vec()])
        .transport_config(transport)
        .relay_mode(if cfg.use_relays {
            RelayMode::Default
        } else {
            RelayMode::Disabled
        });
    if cfg.port != 0 {
        b = b
            .bind_addr(SocketAddrV4::new(std::net::Ipv4Addr::UNSPECIFIED, cfg.port))?
            .bind_addr(SocketAddrV6::new(
                std::net::Ipv6Addr::UNSPECIFIED,
                cfg.port,
                0,
                0,
            ))?;
    }
    Ok(b.bind().await?)
}

/// Waits (bounded) until the endpoint is connected to its home relay, so its
/// address includes the relay URL and its public IP before a ticket is made.
/// Returns false (and logs) if the relay is unreachable; direct addresses
/// still work then. Returns at once for direct-only endpoints.
pub async fn wait_online(endpoint: &Endpoint, cfg: &NetConfig) -> bool {
    if !cfg.use_relays {
        return true;
    }
    let online = tokio::time::timeout(RELAY_CONNECT_TIMEOUT, endpoint.online())
        .await
        .is_ok();
    if !online {
        warn!("relay server unreachable; the invitation lists direct addresses only");
    }
    online
}

/// How the connection reaches the peer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathKind {
    LocalDirect,
    InternetDirect,
    Relayed,
    Unknown,
}

impl std::fmt::Display for PathKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            PathKind::LocalDirect => "direct (local network)",
            PathKind::InternetDirect => "direct (internet)",
            PathKind::Relayed => "relayed (via relay server, still end-to-end encrypted)",
            PathKind::Unknown => "unknown",
        })
    }
}

pub fn is_local_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || (v4.octets()[0] == 100 && (v4.octets()[1] & 0xc0) == 64)
        }
        IpAddr::V6(v6) => {
            v6.is_loopback()
                || (v6.segments()[0] & 0xffc0) == 0xfe80
                || (v6.segments()[0] & 0xfe00) == 0xfc00
        }
    }
}

/// Classifies the currently selected path of a connection.
pub fn path_kind(conn: &Connection) -> (PathKind, Option<SocketAddr>) {
    for p in conn.paths().iter() {
        if !p.is_selected() {
            continue;
        }
        if p.is_relay() {
            return (PathKind::Relayed, None);
        }
        if let iroh::TransportAddr::Ip(sa) = p.remote_addr() {
            let kind = if is_local_ip(sa.ip()) {
                PathKind::LocalDirect
            } else {
                PathKind::InternetDirect
            };
            return (kind, Some(*sa));
        }
    }
    (PathKind::Unknown, None)
}

/// How often [`watch_path`] samples the selected path.
const PATH_POLL: Duration = Duration::from_secs(1);

/// Calls `on_change` whenever the kind of the connection's selected path
/// changes (e.g. relayed → direct after hole punching), until it closes.
/// Polls once a second; cheap, and needs no stream dependency.
pub async fn watch_path(conn: Connection, initial: PathKind, mut on_change: impl FnMut(PathKind)) {
    let mut last = initial;
    loop {
        tokio::select! {
            _ = conn.closed() => return,
            _ = tokio::time::sleep(PATH_POLL) => {}
        }
        let now = path_kind(&conn).0;
        if now != last && now != PathKind::Unknown {
            last = now;
            on_change(now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_classification() {
        for l in [
            "127.0.0.1",
            "192.168.1.2",
            "10.0.0.1",
            "172.16.5.5",
            "169.254.1.1",
            "100.64.0.1",
            "::1",
            "fe80::1",
            "fd00::1",
        ] {
            assert!(is_local_ip(l.parse().unwrap()), "{l}");
        }
        for g in ["8.8.8.8", "2001:4860::8888", "100.128.0.1"] {
            assert!(!is_local_ip(g.parse().unwrap()), "{g}");
        }
    }
}
