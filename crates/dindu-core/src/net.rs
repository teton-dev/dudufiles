//! Endpoint construction and connection-path reporting.

use std::net::{IpAddr, SocketAddr, SocketAddrV4, SocketAddrV6};

use anyhow::Result;
use iroh::{
    Endpoint, SecretKey,
    endpoint::{Connection, QuicTransportConfig, presets},
};

use crate::proto::{ALPN, MAX_DATA_STREAMS};

/// Network options. Defaults are safe: no relay, no address lookup.
#[derive(Debug, Clone)]
pub struct NetConfig {
    /// UDP port to bind (0 = random). Applies to both IPv4 and IPv6.
    pub port: u16,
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
            stream_receive_window: 8 * 1024 * 1024,
            receive_window: 32 * 1024 * 1024,
            send_window: 32 * 1024 * 1024,
        }
    }
}

/// Binds an endpoint with direct (IP) transports only. No relay, no discovery:
/// nothing leaves this machine except QUIC packets to the peer we dial or accept.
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
        .transport_config(transport);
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
            PathKind::Relayed => "RELAYED",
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
