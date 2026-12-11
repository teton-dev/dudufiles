//! Dindufiles core: identity, encrypted P2P transport, transfer protocol and
//! filesystem safety. Has no UI dependencies.

pub mod discovery;
pub mod fsutil;
pub mod identity;
pub mod manifest;
pub mod net;
pub mod proto;
pub mod rate;
pub mod recv;
pub mod sanitize;
pub mod send;
pub mod ticket;

use std::sync::atomic::{AtomicU64, Ordering};

/// Chunks buffered per data stream between disk and network (each side).
/// Per-stream memory is `(PIPELINE_DEPTH + 1) × chunk_size`.
pub(crate) const PIPELINE_DEPTH: usize = 4;

pub use iroh::{Endpoint, EndpointAddr, EndpointId, SecretKey};
pub use tokio_util::sync::CancellationToken;

/// A byte count for people: "512 B", "1.50 GiB".
pub fn human_bytes(n: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{v:.2} {}", UNITS[i])
    }
}

/// Returned (inside `anyhow::Error`) when the caller cancelled an operation.
/// Distinguish it with `err.is::<Cancelled>()`.
#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("transfer cancelled")]
pub struct Cancelled;

/// Lock-free transfer progress counters, safe to poll from a UI thread.
#[derive(Debug, Default)]
pub struct Progress {
    pub total_bytes: AtomicU64,
    pub bytes: AtomicU64,
    pub total_files: AtomicU64,
    pub files: AtomicU64,
}

impl Progress {
    pub fn set_totals(&self, bytes: u64, files: u64) {
        self.total_bytes.store(bytes, Ordering::Relaxed);
        self.total_files.store(files, Ordering::Relaxed);
    }
    /// Zeroes the done-counters (totals stay), e.g. when a new attempt starts.
    pub fn restart(&self) {
        self.bytes.store(0, Ordering::Relaxed);
        self.files.store(0, Ordering::Relaxed);
    }
    pub fn add_bytes(&self, n: u64) {
        self.bytes.fetch_add(n, Ordering::Relaxed);
    }
    pub fn file_done(&self) {
        self.files.fetch_add(1, Ordering::Relaxed);
    }
    pub fn snapshot(&self) -> (u64, u64, u64, u64) {
        (
            self.bytes.load(Ordering::Relaxed),
            self.total_bytes.load(Ordering::Relaxed),
            self.files.load(Ordering::Relaxed),
            self.total_files.load(Ordering::Relaxed),
        )
    }
}
