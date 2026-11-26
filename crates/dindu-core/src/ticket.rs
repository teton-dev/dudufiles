//! Invitation tickets: `dindu1` + base32(postcard(TicketData)).

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use data_encoding::BASE32_NOPAD;
use iroh::EndpointAddr;
use rand::TryRngCore;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::proto::SECRET_LEN;

pub const PREFIX: &str = "dindu1";
const MAX_TICKET_LEN: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    #[error("not a Dindufiles ticket")]
    Prefix,
    #[error("ticket too long")]
    TooLong,
    #[error("invalid ticket encoding")]
    Encoding,
    #[error("invalid ticket contents")]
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
        Self {
            addr,
            secret,
            expires_unix: now_unix().saturating_add(ttl.as_secs()),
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
        let bytes = postcard::to_stdvec(self).expect("serializable");
        format!(
            "{PREFIX}{}",
            BASE32_NOPAD.encode(&bytes).to_ascii_lowercase()
        )
    }

    pub fn decode(s: &str) -> Result<Self, TicketError> {
        let s = s.trim();
        if s.len() > MAX_TICKET_LEN {
            return Err(TicketError::TooLong);
        }
        let body = s
            .get(..PREFIX.len())
            .filter(|p| p.eq_ignore_ascii_case(PREFIX))
            .map(|_| &s[PREFIX.len()..])
            .ok_or(TicketError::Prefix)?;
        let bytes = BASE32_NOPAD
            .decode(body.to_ascii_uppercase().as_bytes())
            .map_err(|_| TicketError::Encoding)?;
        postcard::from_bytes(&bytes).map_err(|_| TicketError::Decode)
    }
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

    #[test]
    fn roundtrip() {
        let id = SecretKey::generate().public();
        let addr = EndpointAddr::new(id)
            .with_ip_addr("192.168.1.5:4433".parse().unwrap())
            .with_ip_addr("[fe80::1]:4433".parse().unwrap());
        let t = Ticket::new(addr, Duration::from_secs(3600));
        let s = t.encode();
        assert!(s.starts_with(PREFIX));
        assert_eq!(Ticket::decode(&s).unwrap(), t);
        assert_eq!(Ticket::decode(&s.to_uppercase()).unwrap(), t);
        assert!(!t.is_expired());
    }

    #[test]
    fn rejects_bad() {
        assert!(matches!(Ticket::decode("hello"), Err(TicketError::Prefix)));
        assert!(matches!(
            Ticket::decode("dindu1!!!"),
            Err(TicketError::Encoding)
        ));
        assert!(matches!(
            Ticket::decode("dindu1aaaa"),
            Err(TicketError::Decode)
        ));
        assert!(matches!(
            Ticket::decode(&format!("dindu1{}", "a".repeat(5000))),
            Err(TicketError::TooLong)
        ));
        assert!(matches!(Ticket::decode("é"), Err(TicketError::Prefix)));
    }

    #[test]
    fn secrets_are_random() {
        let id = SecretKey::generate().public();
        let a = Ticket::new(EndpointAddr::new(id), Duration::from_secs(1));
        let b = Ticket::new(EndpointAddr::new(id), Duration::from_secs(1));
        assert_ne!(a.secret, b.secret);
    }
}
