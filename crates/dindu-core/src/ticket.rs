//! Invitation tickets:
//! `dindu1` + base64url(secret ‖ mask(device ID ‖ postcard(Body)) ‖ check).
//!
//! The mask is derived from the secret, so two invitations from one device share
//! no visible text beyond the prefix. It protects nothing: whoever has the code
//! has the secret. `check` catches a code that was cut off or altered in transit.

use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use data_encoding::BASE64URL_NOPAD;
use iroh::{EndpointAddr, EndpointId, RelayUrl, TransportAddr};
use rand::TryRngCore;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{net::is_local_ip, proto::SECRET_LEN};

pub const PREFIX: &str = "dindu1";
const MAX_TICKET_LEN: usize = 4096;
const ID_LEN: usize = 32;
const CHECK_LEN: usize = 2;
const MASK_CONTEXT: &str = "dindufiles 2026-12-10 invitation mask";
/// Relays written as their position in this list instead of their URL. Part of
/// the wire format: only ever append.
const KNOWN_RELAYS: [&str; 4] = [
    "https://use1-1.relay.n0.iroh.link./",
    "https://usw1-1.relay.n0.iroh.link./",
    "https://euc1-1.relay.n0.iroh.link./",
    "https://aps1-1.relay.n0.iroh.link./",
];

#[derive(Serialize, Deserialize)]
enum WireRelay {
    Known(u8),
    Url(String),
}

/// The part of a ticket after the device ID, with addresses as raw bytes
/// (IP octets, then the port big-endian).
#[derive(Serialize, Deserialize)]
struct Body {
    expires_unix: [u8; 4],
    relays: Vec<WireRelay>,
    ipv4: Vec<[u8; 6]>,
    ipv6: Vec<[u8; 18]>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ticket {
    /// Sender endpoint (Ed25519 ID + direct addresses).
    pub addr: EndpointAddr,
    /// One-time secret proving the holder was invited.
    pub secret: [u8; SECRET_LEN],
    /// Expiry, seconds since the Unix epoch (enforced by the sender).
    pub expires_unix: u64,
}

#[derive(Debug, Error)]
pub enum TicketError {
    #[error("not an invitation code (it should start with {PREFIX})")]
    Prefix,
    #[error("invitation code is too long")]
    TooLong,
    #[error(
        "invitation code is incomplete, altered or from a different app version; copy it again"
    )]
    Damaged,
    #[error("invitation code has invalid contents")]
    Decode,
}

pub fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl Ticket {
    pub fn new(addr: EndpointAddr, ttl: Duration) -> Self {
        let mut secret = [0u8; SECRET_LEN];
        rand::rngs::OsRng
            .try_fill_bytes(&mut secret)
            .expect("OS RNG failure");
        let expires_unix = now_unix().saturating_add(ttl.as_secs());
        Self {
            addr: trim_addr(addr),
            secret,
            // The code stores 32 bits (valid until 2106).
            expires_unix: expires_unix.min(u32::MAX.into()),
        }
    }

    /// Time left before the invitation expires (zero once expired).
    pub fn remaining(&self) -> Duration {
        Duration::from_secs(self.expires_unix.saturating_sub(now_unix()))
    }

    pub fn is_expired(&self) -> bool {
        self.remaining().is_zero()
    }

    pub fn encode(&self) -> String {
        let mut body = Body {
            expires_unix: u32::try_from(self.expires_unix)
                .unwrap_or(u32::MAX)
                .to_be_bytes(),
            relays: Vec::new(),
            ipv4: Vec::new(),
            ipv6: Vec::new(),
        };
        for a in &self.addr.addrs {
            match a {
                TransportAddr::Relay(url) => body.relays.push(wire_relay(url)),
                TransportAddr::Ip(SocketAddr::V4(sa)) => {
                    body.ipv4.push(join_port(sa.ip().octets(), sa.port()));
                }
                TransportAddr::Ip(SocketAddr::V6(sa)) => {
                    body.ipv6.push(join_port(sa.ip().octets(), sa.port()));
                }
                // No custom transport is ever configured.
                _ => {}
            }
        }
        let mut plain = self.addr.id.as_bytes().to_vec();
        plain.extend(postcard::to_stdvec(&body).expect("serializable"));
        apply_mask(&self.secret, &mut plain);

        let mut bytes = self.secret.to_vec();
        bytes.extend(plain);
        let check = checksum(&bytes);
        bytes.extend(check);
        format!("{PREFIX}{}", BASE64URL_NOPAD.encode(&bytes))
    }

    pub fn decode(s: &str) -> Result<Self, TicketError> {
        if s.len() > MAX_TICKET_LEN {
            return Err(TicketError::TooLong);
        }
        // Mail and chat programs wrap long lines.
        let s: String = s.chars().filter(|c| !c.is_whitespace()).collect();
        let body = s
            .get(..PREFIX.len())
            .filter(|p| p.eq_ignore_ascii_case(PREFIX))
            .map(|_| &s[PREFIX.len()..])
            .ok_or(TicketError::Prefix)?;
        let bytes = BASE64URL_NOPAD
            .decode(body.as_bytes())
            .map_err(|_| TicketError::Damaged)?;
        if bytes.len() < SECRET_LEN + ID_LEN + CHECK_LEN {
            return Err(TicketError::Damaged);
        }
        let (data, check) = bytes.split_at(bytes.len() - CHECK_LEN);
        if check != checksum(data) {
            return Err(TicketError::Damaged);
        }
        let (secret, masked) = data.split_at(SECRET_LEN);
        let secret: [u8; SECRET_LEN] = secret.try_into().expect("split at SECRET_LEN");
        let mut plain = masked.to_vec();
        apply_mask(&secret, &mut plain);
        let (id, rest) = plain.split_at(ID_LEN);
        let id = EndpointId::from_bytes(id.try_into().expect("split at ID_LEN"))
            .map_err(|_| TicketError::Decode)?;
        let body: Body = postcard::from_bytes(rest).map_err(|_| TicketError::Decode)?;

        let mut addrs = Vec::new();
        for relay in body.relays {
            let url = match &relay {
                WireRelay::Known(i) => KNOWN_RELAYS.get(usize::from(*i)).copied(),
                WireRelay::Url(url) => Some(url.as_str()),
            };
            let url = url
                .and_then(|u| u.parse().ok())
                .ok_or(TicketError::Decode)?;
            addrs.push(TransportAddr::Relay(url));
        }
        for b in body.ipv4 {
            let ip = Ipv4Addr::from(<[u8; 4]>::try_from(&b[..4]).expect("4 octets"));
            let port = u16::from_be_bytes([b[4], b[5]]);
            addrs.push(TransportAddr::Ip(SocketAddr::new(ip.into(), port)));
        }
        for b in body.ipv6 {
            let ip = Ipv6Addr::from(<[u8; 16]>::try_from(&b[..16]).expect("16 octets"));
            let port = u16::from_be_bytes([b[16], b[17]]);
            addrs.push(TransportAddr::Ip(SocketAddr::new(ip.into(), port)));
        }
        Ok(Self {
            addr: EndpointAddr::from_parts(id, addrs),
            secret,
            expires_unix: u32::from_be_bytes(body.expires_unix).into(),
        })
    }
}

/// Drops addresses that only make the code longer: IPv6 link-local needs a zone
/// ID the other PC cannot know, and one other IPv6 address (global if there is
/// one) is enough.
fn trim_addr(addr: EndpointAddr) -> EndpointAddr {
    let best_v6 = addr
        .ip_addrs()
        .filter(|a| matches!(a.ip(), IpAddr::V6(ip) if !ip.is_unicast_link_local()))
        .min_by_key(|a| is_local_ip(a.ip()))
        .copied();
    let id = addr.id;
    let keep = addr.addrs.into_iter().filter(|a| match a {
        TransportAddr::Ip(sa @ SocketAddr::V6(_)) => Some(*sa) == best_v6,
        _ => true,
    });
    EndpointAddr::from_parts(id, keep)
}

fn wire_relay(url: &RelayUrl) -> WireRelay {
    let url = url.to_string();
    match KNOWN_RELAYS.iter().position(|known| *known == url) {
        Some(i) => WireRelay::Known(i as u8),
        None => WireRelay::Url(url),
    }
}

/// `N` must be `IP + 2`.
fn join_port<const IP: usize, const N: usize>(ip: [u8; IP], port: u16) -> [u8; N] {
    let mut out = [0u8; N];
    out[..IP].copy_from_slice(&ip);
    out[IP..].copy_from_slice(&port.to_be_bytes());
    out
}

/// XORs `data` with a keystream derived from `secret`; its own inverse.
fn apply_mask(secret: &[u8; SECRET_LEN], data: &mut [u8]) {
    let mut stream = vec![0u8; data.len()];
    blake3::Hasher::new_derive_key(MASK_CONTEXT)
        .update(secret)
        .finalize_xof()
        .fill(&mut stream);
    for (d, k) in data.iter_mut().zip(stream) {
        *d ^= k;
    }
}

fn checksum(data: &[u8]) -> [u8; CHECK_LEN] {
    blake3::hash(data).as_bytes()[..CHECK_LEN]
        .try_into()
        .expect("hash is longer than the check")
}

impl std::fmt::Display for Ticket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.encode())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use iroh::SecretKey;

    fn ticket_with(ips: &[&str], relay: Option<&str>) -> Ticket {
        let mut addr = EndpointAddr::new(SecretKey::generate().public());
        for ip in ips {
            addr = addr.with_ip_addr(ip.parse().unwrap());
        }
        if let Some(url) = relay {
            addr = addr.with_relay_url(url.parse().unwrap());
        }
        Ticket::new(addr, Duration::from_secs(3600))
    }

    #[test]
    fn roundtrip() {
        for relay in [
            None,
            Some(KNOWN_RELAYS[1]),
            Some("https://relay.example.org./"),
        ] {
            let t = ticket_with(&["192.168.1.5:4433", "[2001:db8::1]:65535"], relay);
            let s = t.encode();
            assert!(s.starts_with(PREFIX));
            assert_eq!(Ticket::decode(&s).unwrap(), t);
            assert!(!t.is_expired());
        }
    }

    #[test]
    fn tolerates_wrapping_and_prefix_case() {
        let t = ticket_with(&["10.0.0.2:5000"], None);
        let s = t.encode();
        let wrapped = format!("  DINDU1{}\r\n {}\n", &s[PREFIX.len()..40], &s[40..]);
        assert_eq!(Ticket::decode(&wrapped).unwrap(), t);
    }

    #[test]
    fn known_relays_are_the_default_relays() {
        let defaults: Vec<String> = iroh::defaults::prod::default_relay_map()
            .urls::<Vec<RelayUrl>>()
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(defaults.len(), KNOWN_RELAYS.len());
        for known in KNOWN_RELAYS {
            assert!(defaults.iter().any(|d| d == known), "{known}: {defaults:?}");
        }
    }

    /// Typical relayed invitation: three IPv4 addresses and a default relay.
    #[test]
    fn stays_short() {
        let ips = ["192.168.1.5:50000", "172.20.0.1:50000", "203.0.113.9:61000"];
        let len = ticket_with(&ips, Some(KNOWN_RELAYS[0])).encode().len();
        assert!(len <= 110, "{len} characters");
    }

    #[test]
    fn two_invitations_for_one_device_look_unrelated() {
        let first = ticket_with(&["192.168.1.5:4433"], Some(KNOWN_RELAYS[0]));
        let second = Ticket::new(first.addr.clone(), Duration::from_secs(3600));
        assert_ne!(first.secret, second.secret);
        let (a, b) = (first.encode(), second.encode());
        let same = a
            .bytes()
            .zip(b.bytes())
            .skip(PREFIX.len())
            .filter(|(x, y)| x == y)
            .count();
        // Chance alone matches about 1 in 64 positions.
        assert!(same < a.len() / 4, "{same} of {} match", a.len());
    }

    #[test]
    fn drops_unusable_and_surplus_ipv6() {
        let t = ticket_with(
            &[
                "192.168.1.5:1",
                "[fe80::1]:1",
                "[fd00::1]:1",
                "[2001:db8::2]:1",
                "[2001:db8::3]:1",
            ],
            None,
        );
        let ips: Vec<String> = t.addr.ip_addrs().map(ToString::to_string).collect();
        assert_eq!(ips, ["192.168.1.5:1", "[2001:db8::2]:1"]);
    }

    #[test]
    fn rejects_bad() {
        assert!(matches!(Ticket::decode("hello"), Err(TicketError::Prefix)));
        assert!(matches!(Ticket::decode("é"), Err(TicketError::Prefix)));
        assert!(matches!(
            Ticket::decode("dindu1!!!"),
            Err(TicketError::Damaged)
        ));
        assert!(matches!(
            Ticket::decode("dindu1aaaa"),
            Err(TicketError::Damaged)
        ));
        assert!(matches!(
            Ticket::decode(&format!("dindu1{}", "a".repeat(5000))),
            Err(TicketError::TooLong)
        ));
        let s = ticket_with(&["192.168.1.5:4433"], None).encode();
        // Cut off, and one character changed.
        assert!(matches!(
            Ticket::decode(&s[..s.len() - 3]),
            Err(TicketError::Damaged)
        ));
        let mut altered = s.into_bytes();
        altered[20] = if altered[20] == b'A' { b'B' } else { b'A' };
        assert!(matches!(
            Ticket::decode(std::str::from_utf8(&altered).unwrap()),
            Err(TicketError::Damaged)
        ));
    }
}
