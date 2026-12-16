//! Chat protocol (ALPN `dindufiles/chat/1`), on the same endpoint as file
//! transfers.
//!
//! Each side dials the other and sends its own requests on the connection it
//! dialed, one bidirectional stream per request: the request, then exactly one
//! [`Reply`]. Requests on one connection are handled in order. Framing and size
//! caps are `dindu_core::proto`'s; encryption and peer authentication are
//! QUIC/TLS with the paired peer's pinned Ed25519 ID.

use anyhow::{Result, bail};
use dindu_core::{
    EndpointAddr,
    proto::{self, SECRET_LEN},
};
use iroh::endpoint::Connection;
use serde::{Deserialize, Serialize};

use crate::memory::{DigestEntry, Entry};

pub const CHAT_ALPN: &[u8] = b"dindufiles/chat/1";
pub const CHAT_VERSION: u32 = 1;
/// Largest encoded request or reply (a full memory digest fits).
pub const MAX_WIRE_MSG: usize = 512 * 1024;
pub const MAX_TEXT_BYTES: usize = 32 * 1024;
/// Memory entries are sent in batches whose bodies add up to at most this.
pub const MEMORY_BATCH_BYTES: usize = 256 * 1024;
pub const MAX_LABEL_CHARS: usize = 200;

#[derive(Debug, Serialize, Deserialize)]
pub enum Request {
    /// First request of a pairing connection: proves the joiner holds the code.
    Pair {
        version: u32,
        secret: [u8; SECRET_LEN],
        addr: EndpointAddr,
    },
    /// First request of every chat connection: the dialer's current addresses.
    Hello {
        version: u32,
        addr: EndpointAddr,
    },
    Text {
        project: String,
        text: String,
    },
    /// Files are waiting under a one-time invitation on the sender's endpoint;
    /// the receiver fetches them with the normal transfer protocol.
    Files {
        project: String,
        label: String,
        total_bytes: u64,
        secret: [u8; SECRET_LEN],
        expires_unix: u64,
    },
    /// The sender's versions of every entry in a project; answered with `Want`.
    MemoryDigest {
        project: String,
        entries: Vec<DigestEntry>,
    },
    MemoryEntries {
        project: String,
        entries: Vec<(String, Entry)>,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub enum Reply {
    Ok,
    Paired {
        addr: EndpointAddr,
    },
    Want(Vec<String>),
    /// The request was understood but not taken; the reason is for people.
    Refused(String),
}

/// Sends one request on its own stream and waits for the reply.
pub async fn request(conn: &Connection, req: &Request) -> Result<Reply> {
    let (mut send, mut recv) = conn.open_bi().await?;
    proto::write_msg(&mut send, req).await?;
    send.finish()?;
    Ok(proto::expect_msg(&mut recv, MAX_WIRE_MSG).await?)
}

/// Like [`request`], for requests whose only success is `Ok`.
pub async fn request_ok(
    conn: &Connection,
    req: &Request,
) -> Result<std::result::Result<(), String>> {
    match request(conn, req).await? {
        Reply::Ok => Ok(Ok(())),
        Reply::Refused(why) => Ok(Err(why)),
        other => bail!("unexpected reply {other:?}"),
    }
}

/// A one-line label for people: no control characters, bounded length.
pub fn clean_label(s: &str) -> String {
    let mut out: String = s
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MAX_LABEL_CHARS)
        .collect();
    if s.chars().count() > MAX_LABEL_CHARS {
        out.push('…');
    }
    out
}
