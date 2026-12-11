//! Wire protocol v1 (ALPN `dindufiles/xfer/1`).
//!
//! Control messages are `u32` little-endian length + postcard. Every length is
//! checked against a cap *before* allocating. Chunk payloads use a fixed binary
//! header followed by raw bytes, so file data is never re-serialized.

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::manifest::Manifest;

pub const ALPN: &[u8] = b"dindufiles/xfer/1";
pub const PROTOCOL_VERSION: u32 = 1;

/// A nearby PC asking this one to fetch an offer (LAN discovery only; offered
/// by the endpoint only while discovery is on).
pub const PUSH_ALPN: &[u8] = b"dindufiles/push/1";
pub const PUSH_VERSION: u32 = 1;
pub const MAX_PUSH_MSG: usize = 256;

pub const MAX_CONTROL_MSG: usize = 64 * 1024;
pub const MAX_MANIFEST_MSG: usize = 64 * 1024 * 1024;
/// Maximum chunks in one request.
pub const MAX_REQUEST_CHUNKS: u32 = 1024;

pub const SECRET_LEN: usize = 16;

/// Maximum parallel data streams per connection. Enforced through QUIC stream
/// limits so a peer cannot multiply per-stream buffer allocations.
pub const MAX_DATA_STREAMS: u32 = 16;

/// QUIC application error codes.
pub mod codes {
    pub const OK: u32 = 0;
    pub const REJECTED: u32 = 1;
    pub const PROTOCOL: u32 = 2;
    pub const CANCELLED: u32 = 3;
    pub const INTERNAL: u32 = 4;
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum ClientMsg {
    Hello {
        version: u32,
        secret: [u8; SECRET_LEN],
    },
    Accept,
    Decline,
    /// All requested data received and verified.
    Done,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum RejectReason {
    Version,
    BadSecret,
    Expired,
    Busy,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum ServerMsg {
    Offer(Manifest),
    Reject(RejectReason),
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChunkRequest {
    pub file: u32,
    pub first_chunk: u64,
    pub count: u32,
}

/// What the sender of a push asks the receiver to fetch. The receiver dials the
/// connection's authenticated peer at the address it came from; nothing in this
/// message says where to connect.
#[derive(Clone, Serialize, Deserialize)]
pub struct PushMsg {
    pub version: u32,
    pub name: String,
    pub secret: [u8; SECRET_LEN],
    pub expires_unix: u64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
pub enum PushReply {
    Delivered,
    Busy,
}

/// Status of a chunk in the response header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ChunkStatus {
    Ok = 0,
    SourceChanged = 1,
    ReadError = 2,
}

/// Fixed-size chunk header: status u8, file u32, chunk u64, len u32, blake3 [32].
pub const CHUNK_HEADER_LEN: usize = 1 + 4 + 8 + 4 + 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkHeader {
    pub status: ChunkStatus,
    pub file: u32,
    pub chunk: u64,
    pub len: u32,
    pub hash: [u8; 32],
}

impl ChunkHeader {
    pub fn encode(&self) -> [u8; CHUNK_HEADER_LEN] {
        let mut b = [0u8; CHUNK_HEADER_LEN];
        b[0] = self.status as u8;
        b[1..5].copy_from_slice(&self.file.to_le_bytes());
        b[5..13].copy_from_slice(&self.chunk.to_le_bytes());
        b[13..17].copy_from_slice(&self.len.to_le_bytes());
        b[17..49].copy_from_slice(&self.hash);
        b
    }

    pub fn decode(b: &[u8; CHUNK_HEADER_LEN]) -> Result<Self, ProtoError> {
        let status = match b[0] {
            0 => ChunkStatus::Ok,
            1 => ChunkStatus::SourceChanged,
            2 => ChunkStatus::ReadError,
            _ => return Err(ProtoError::Malformed("chunk status")),
        };
        Ok(Self {
            status,
            file: u32::from_le_bytes(b[1..5].try_into().unwrap()),
            chunk: u64::from_le_bytes(b[5..13].try_into().unwrap()),
            len: u32::from_le_bytes(b[13..17].try_into().unwrap()),
            hash: b[17..49].try_into().unwrap(),
        })
    }
}

#[derive(Debug, Error)]
pub enum ProtoError {
    #[error("message too large ({0} bytes)")]
    TooLarge(usize),
    #[error("malformed message: {0}")]
    Malformed(&'static str),
    #[error("decode error: {0}")]
    Decode(#[from] postcard::Error),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
}

pub async fn write_msg<W: AsyncWrite + Unpin, T: Serialize>(
    w: &mut W,
    msg: &T,
) -> Result<(), ProtoError> {
    let buf = postcard::to_stdvec(msg)?;
    let len = u32::try_from(buf.len()).map_err(|_| ProtoError::TooLarge(buf.len()))?;
    let mut out = Vec::with_capacity(4 + buf.len());
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&buf);
    w.write_all(&out).await?;
    Ok(())
}

/// Reads one framed message. Returns `Ok(None)` on clean EOF before the length prefix.
pub async fn read_msg<R: AsyncRead + Unpin, T: DeserializeOwned>(
    r: &mut R,
    max: usize,
) -> Result<Option<T>, ProtoError> {
    let mut lenb = [0u8; 4];
    match r.read_exact(&mut lenb).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let len = u32::from_le_bytes(lenb) as usize;
    if len > max {
        return Err(ProtoError::TooLarge(len));
    }
    // Grown as bytes arrive, so a large length prefix alone costs no memory.
    let mut buf = Vec::new();
    if r.take(len as u64).read_to_end(&mut buf).await? != len {
        return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof).into());
    }
    Ok(Some(postcard::from_bytes(&buf)?))
}

/// Like [`read_msg`] but treats EOF as an error.
pub async fn expect_msg<R: AsyncRead + Unpin, T: DeserializeOwned>(
    r: &mut R,
    max: usize,
) -> Result<T, ProtoError> {
    read_msg(r, max)
        .await?
        .ok_or(ProtoError::Malformed("unexpected end of stream"))
}

/// Constant-time equality for secrets.
pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut d = 0u8;
    for (x, y) in a.iter().zip(b) {
        d |= x ^ y;
    }
    std::hint::black_box(d) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn framing_roundtrip_and_caps() {
        let msg = ClientMsg::Hello {
            version: 1,
            secret: [7; SECRET_LEN],
        };
        let mut buf = Vec::new();
        write_msg(&mut buf, &msg).await.unwrap();
        let got: ClientMsg = expect_msg(&mut buf.as_slice(), MAX_CONTROL_MSG)
            .await
            .unwrap();
        assert_eq!(got, msg);

        // Oversized length prefix is rejected before allocation.
        let huge = (u32::MAX).to_le_bytes();
        let r: Result<Option<ClientMsg>, _> = read_msg(&mut huge.as_slice(), MAX_CONTROL_MSG).await;
        assert!(matches!(r, Err(ProtoError::TooLarge(_))));

        // Garbage payload fails to decode.
        let mut bad = 3u32.to_le_bytes().to_vec();
        bad.extend_from_slice(&[0xff, 0xff, 0xff]);
        let r: Result<Option<ClientMsg>, _> = read_msg(&mut bad.as_slice(), MAX_CONTROL_MSG).await;
        assert!(r.is_err());

        // Clean EOF.
        let r: Option<ClientMsg> = read_msg(&mut [].as_slice(), MAX_CONTROL_MSG).await.unwrap();
        assert!(r.is_none());
    }

    #[test]
    fn chunk_header_roundtrip() {
        let h = ChunkHeader {
            status: ChunkStatus::Ok,
            file: 9,
            chunk: 1 << 40,
            len: 1 << 20,
            hash: [3; 32],
        };
        assert_eq!(ChunkHeader::decode(&h.encode()).unwrap(), h);
        let mut b = h.encode();
        b[0] = 9;
        assert!(ChunkHeader::decode(&b).is_err());
    }

    #[test]
    fn ct_eq_works() {
        assert!(ct_eq(b"abc", b"abc"));
        assert!(!ct_eq(b"abc", b"abd"));
        assert!(!ct_eq(b"abc", b"ab"));
    }
}
