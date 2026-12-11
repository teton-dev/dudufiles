//! C ABI over `dindu-core` for the Windows desktop app.
//!
//! Design (see ARCHITECTURE.md §10):
//! - One [`Client`] per process owns the tokio runtime, the device identity and a
//!   lazily bound endpoint shared by all operations.
//! - Calls never block on network or disk. Operations run as tasks; the UI learns
//!   about them by polling JSON events ([`dindu_poll_event`]) and lock-free
//!   progress counters ([`dindu_progress`]). No callbacks cross the boundary.
//! - Every operation emits exactly one terminal event (`completed`, `declined`,
//!   `cancelled` or `failed`), even if its task panics.
//! - Every export catches panics; an unwind across `extern "C"` would abort the UI.
//! - Events may contain the invitation secret (`ticket`). They are never logged.
//! - Any number of sends and receives may run at once (up to [`MAX_ACTIVE_OPS`]).
//!   Sends share one [`send::Server`], which routes each connection to its
//!   invitation. Upload and download limits are client-wide and apply to the
//!   combined traffic of all operations, including ones already running.

use std::{
    collections::{HashMap, VecDeque},
    ffi::{CStr, c_char},
    panic::{AssertUnwindSafe, catch_unwind},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail};
use dindu_core::{
    CancellationToken, Cancelled, Endpoint, Progress, SecretKey,
    fsutil::ConflictPolicy,
    identity,
    manifest::{self, EntryKind},
    net::{self, NetConfig},
    rate::RateLimiter,
    recv::{self, OfferSummary, ReceiveOptions},
    send::{self, SendEvent, SendOptions, SendOutcome},
    ticket::Ticket,
};
use serde::Serialize;
use tokio::{
    runtime::Runtime,
    sync::{OnceCell, oneshot},
    task::JoinSet,
};

/// Bumped on any incompatible change to exports, structs or event JSON.
pub const ABI_VERSION: u32 = 3;

pub const DINDU_OK: i32 = 0;
pub const DINDU_NO_EVENT: i32 = 1;
pub const DINDU_BUFFER_TOO_SMALL: i32 = 2;
pub const DINDU_INVALID_ARG: i32 = -1;
pub const DINDU_NOT_FOUND: i32 = -2;
pub const DINDU_BUSY: i32 = -3;
pub const DINDU_INTERNAL: i32 = -4;
pub const DINDU_IO: i32 = -5;

/// Non-terminal events beyond this are dropped (terminal events never are).
const MAX_QUEUED_EVENTS: usize = 4096;
/// Entries listed in an `offer` event; the rest are summarized as `more`.
const MAX_OFFER_ENTRIES: usize = 200;
const SHUTDOWN_GRACE: Duration = Duration::from_secs(3);
/// Operations (sends and receives) running at once. Each transfer holds up to
/// `streams × 5` chunk buffers and a blocking thread per stream.
pub const MAX_ACTIVE_OPS: usize = 16;

#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub struct DinduProgress {
    pub bytes: u64,
    pub total_bytes: u64,
    pub files: u64,
    pub total_files: u64,
}

#[derive(Serialize)]
struct OfferEntry {
    path: String,
    dir: bool,
    size: u64,
}

#[derive(Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum EventKind {
    Ticket {
        ticket: String,
        addresses: Vec<String>,
        /// Relay server in the invitation, if any (NAT traversal / fallback).
        relay: Option<String>,
        files: usize,
        total_bytes: u64,
        skipped: usize,
    },
    Connected {
        peer: String,
        path: String,
    },
    /// The connection moved to another kind of path (e.g. relayed → direct).
    PathChanged {
        path: String,
    },
    AttemptRejected {
        peer: String,
        reason: String,
    },
    ConnectionLost {
        error: String,
    },
    Offer {
        sender: String,
        path: String,
        files: usize,
        total_bytes: u64,
        entries: Vec<OfferEntry>,
        more: usize,
    },
    Completed {
        peer: String,
        path: String,
        files: usize,
        bytes: u64,
        elapsed_ms: u64,
        skipped: usize,
    },
    Declined,
    Cancelled,
    Failed {
        error: String,
    },
}

impl EventKind {
    fn is_terminal(&self) -> bool {
        matches!(
            self,
            Self::Completed { .. } | Self::Declined | Self::Cancelled | Self::Failed { .. }
        )
    }
}

#[derive(Serialize)]
struct Event {
    op: u64,
    #[serde(flatten)]
    kind: EventKind,
}

struct Op {
    cancel: CancellationToken,
    progress: Arc<Progress>,
    /// Pending accept/decline answer for a receive offer.
    decision: Mutex<Option<oneshot::Sender<bool>>>,
}

struct Shared {
    key: SecretKey,
    net: NetConfig,
    endpoint: OnceCell<Endpoint>,
    /// The endpoint's single accept loop, shared by all sends.
    server: OnceCell<send::Server>,
    events: Mutex<VecDeque<String>>,
    ops: Mutex<HashMap<u64, Arc<Op>>>,
    next_op: AtomicU64,
    /// Client-wide caps (bytes/s, 0 = unlimited) over all sends / all receives.
    upload: Arc<RateLimiter>,
    download: Arc<RateLimiter>,
}

impl Shared {
    fn emit(&self, op: u64, kind: EventKind) {
        let terminal = kind.is_terminal();
        let json = serde_json::to_string(&Event { op, kind }).expect("event serializes");
        let mut q = self.events.lock().unwrap();
        if terminal || q.len() < MAX_QUEUED_EVENTS {
            q.push_back(json);
        }
    }

    async fn endpoint(&self) -> Result<&Endpoint> {
        self.endpoint
            .get_or_try_init(|| net::bind(self.key.clone(), &self.net))
            .await
    }

    async fn server(&self) -> Result<&send::Server> {
        let endpoint = self.endpoint().await?;
        Ok(self
            .server
            .get_or_init(|| async { send::Server::new(endpoint.clone(), Default::default()) })
            .await)
    }

    fn op(&self, id: u64) -> Option<Arc<Op>> {
        self.ops.lock().unwrap().get(&id).cloned()
    }
}

/// Opaque client handle.
pub struct Client {
    rt: Runtime,
    shared: Arc<Shared>,
    tasks: Mutex<JoinSet<()>>,
}

impl Client {
    /// Starts an operation. `body` returns the terminal event on success.
    /// Returns `None` if [`MAX_ACTIVE_OPS`] operations are already running.
    fn start<F, Fut>(&self, body: F) -> Option<u64>
    where
        F: FnOnce(Arc<Shared>, u64, Arc<Op>) -> Fut,
        Fut: Future<Output = Result<EventKind>> + Send + 'static,
    {
        let id = self.shared.next_op.fetch_add(1, Ordering::Relaxed) + 1;
        let op = Arc::new(Op {
            cancel: CancellationToken::new(),
            progress: Arc::new(Progress::default()),
            decision: Mutex::new(None),
        });
        {
            let mut ops = self.shared.ops.lock().unwrap();
            if ops.len() >= MAX_ACTIVE_OPS {
                return None;
            }
            ops.insert(id, op.clone());
        }
        let shared = self.shared.clone();
        let inner = self.rt.spawn(body(shared.clone(), id, op));
        let mut tasks = self.tasks.lock().unwrap();
        while tasks.try_join_next().is_some() {} // reap finished supervisors
        tasks.spawn_on(
            async move {
                // Exactly one terminal event, whatever happened inside.
                let terminal = match inner.await {
                    Ok(Ok(kind)) => kind,
                    Ok(Err(e)) if e.is::<Cancelled>() => EventKind::Cancelled,
                    Ok(Err(e)) => EventKind::Failed {
                        error: format!("{e:#}"),
                    },
                    Err(_) => EventKind::Failed {
                        error: "internal error".into(),
                    },
                };
                shared.ops.lock().unwrap().remove(&id);
                shared.emit(id, terminal);
            },
            self.rt.handle(),
        );
        Some(id)
    }
}

fn guard(f: impl FnOnce() -> i32) -> i32 {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(DINDU_INTERNAL)
}

/// # Safety
/// `p` must be null or a valid NUL-terminated string.
unsafe fn arg_str<'a>(p: *const c_char) -> Option<&'a str> {
    if p.is_null() {
        return None;
    }
    unsafe { CStr::from_ptr(p) }.to_str().ok()
}

/// Copies `data` into a caller buffer. Returns BUFFER_TOO_SMALL (with the needed
/// length in `out_len`) without copying if it does not fit.
///
/// # Safety
/// `buf` must be valid for `cap` bytes (or null with `cap == 0`); `out_len` valid.
unsafe fn write_out(data: &[u8], buf: *mut u8, cap: usize, out_len: *mut usize) -> i32 {
    if out_len.is_null() {
        return DINDU_INVALID_ARG;
    }
    unsafe { *out_len = data.len() };
    if data.len() > cap {
        return DINDU_BUFFER_TOO_SMALL;
    }
    if !data.is_empty() {
        if buf.is_null() {
            return DINDU_INVALID_ARG;
        }
        unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), buf, data.len()) };
    }
    DINDU_OK
}

#[unsafe(no_mangle)]
pub extern "C" fn dindu_abi_version() -> u32 {
    ABI_VERSION
}

/// Creates a client. `identity_path` may be null for the default location.
/// `port` is the UDP port for incoming connections (0 = random).
/// `use_relays`: use public relay servers for NAT traversal and as a fallback
/// path; false means direct connections only and no third-party servers.
///
/// # Safety
/// `identity_path` must be null or a valid NUL-terminated UTF-8 string;
/// `out` must be a valid pointer. Free the result with [`dindu_client_free`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dindu_client_new(
    identity_path: *const c_char,
    port: u16,
    use_relays: bool,
    out: *mut *mut Client,
) -> i32 {
    guard(|| {
        if out.is_null() {
            return DINDU_INVALID_ARG;
        }
        let path = if identity_path.is_null() {
            match identity::default_path() {
                Ok(p) => p,
                Err(_) => return DINDU_IO,
            }
        } else {
            match unsafe { arg_str(identity_path) } {
                Some(s) => PathBuf::from(s),
                None => return DINDU_INVALID_ARG,
            }
        };
        let Ok(key) = identity::load_or_create(&path) else {
            return DINDU_IO;
        };
        let Ok(rt) = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("dindu")
            .build()
        else {
            return DINDU_INTERNAL;
        };
        let client = Client {
            rt,
            shared: Arc::new(Shared {
                key,
                net: NetConfig {
                    port,
                    use_relays,
                    ..Default::default()
                },
                endpoint: OnceCell::new(),
                server: OnceCell::new(),
                events: Mutex::new(VecDeque::new()),
                ops: Mutex::new(HashMap::new()),
                next_op: AtomicU64::new(0),
                upload: Arc::new(RateLimiter::new(0)),
                download: Arc::new(RateLimiter::new(0)),
            }),
            tasks: Mutex::new(JoinSet::new()),
        };
        unsafe { *out = Box::into_raw(Box::new(client)) };
        DINDU_OK
    })
}

/// Cancels all operations, waits (bounded) for them to clean up, closes the
/// endpoint and frees the client. Must not be called from a client callback
/// thread (there are none) and must be called at most once.
///
/// # Safety
/// `client` must be null or a pointer returned by [`dindu_client_new`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dindu_client_free(client: *mut Client) {
    let _ = guard(|| {
        if client.is_null() {
            return DINDU_OK;
        }
        let client = unsafe { Box::from_raw(client) };
        for op in client.shared.ops.lock().unwrap().values() {
            op.cancel.cancel();
        }
        let mut tasks = std::mem::take(&mut *client.tasks.lock().unwrap());
        let shared = client.shared.clone();
        client.rt.block_on(async move {
            // Receivers remove partial files while draining; give them time.
            let _ = tokio::time::timeout(SHUTDOWN_GRACE, async {
                while tasks.join_next().await.is_some() {}
            })
            .await;
            if let Some(ep) = shared.endpoint.get() {
                let _ = tokio::time::timeout(SHUTDOWN_GRACE, ep.close()).await;
            }
        });
        let Client { rt, .. } = *client;
        rt.shutdown_timeout(Duration::from_secs(1));
        DINDU_OK
    });
}

/// Writes this device's ID (UTF-8, no NUL) into `buf`.
///
/// # Safety
/// `client` valid; `buf` valid for `cap` bytes; `out_len` valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dindu_device_id(
    client: *const Client,
    buf: *mut u8,
    cap: usize,
    out_len: *mut usize,
) -> i32 {
    guard(|| {
        let Some(c) = (unsafe { client.as_ref() }) else {
            return DINDU_INVALID_ARG;
        };
        let id = c.shared.key.public().to_string();
        unsafe { write_out(id.as_bytes(), buf, cap, out_len) }
    })
}

/// Pops the next event (UTF-8 JSON, no NUL) into `buf`.
/// Returns `DINDU_NO_EVENT` if the queue is empty, or `DINDU_BUFFER_TOO_SMALL`
/// (event kept, `out_len` = needed size).
///
/// # Safety
/// `client` valid; `buf` valid for `cap` bytes; `out_len` valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dindu_poll_event(
    client: *const Client,
    buf: *mut u8,
    cap: usize,
    out_len: *mut usize,
) -> i32 {
    guard(|| {
        let Some(c) = (unsafe { client.as_ref() }) else {
            return DINDU_INVALID_ARG;
        };
        let mut q = c.shared.events.lock().unwrap();
        let Some(front) = q.front() else {
            return DINDU_NO_EVENT;
        };
        let rc = unsafe { write_out(front.as_bytes(), buf, cap, out_len) };
        if rc == DINDU_OK {
            q.pop_front();
        }
        rc
    })
}

/// Reads progress counters of a running operation.
///
/// # Safety
/// `client` and `out` valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dindu_progress(
    client: *const Client,
    op: u64,
    out: *mut DinduProgress,
) -> i32 {
    guard(|| {
        let Some(c) = (unsafe { client.as_ref() }) else {
            return DINDU_INVALID_ARG;
        };
        if out.is_null() {
            return DINDU_INVALID_ARG;
        }
        let Some(op) = c.shared.op(op) else {
            return DINDU_NOT_FOUND;
        };
        let (bytes, total_bytes, files, total_files) = op.progress.snapshot();
        unsafe {
            *out = DinduProgress {
                bytes,
                total_bytes,
                files,
                total_files,
            }
        };
        DINDU_OK
    })
}

/// Sets the client-wide upload and download limits in bytes per second
/// (0 = unlimited). They apply to the combined traffic of all operations,
/// including running ones. Non-zero values below 16 KiB/s are raised to 16 KiB/s.
///
/// # Safety
/// `client` valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dindu_set_rate_limits(
    client: *const Client,
    upload_bps: u64,
    download_bps: u64,
) -> i32 {
    guard(|| {
        let Some(c) = (unsafe { client.as_ref() }) else {
            return DINDU_INVALID_ARG;
        };
        c.shared.upload.set_rate_bps(upload_bps);
        c.shared.download.set_rate_bps(download_bps);
        DINDU_OK
    })
}

/// Requests cancellation. The operation still ends with exactly one terminal event.
///
/// # Safety
/// `client` valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dindu_cancel(client: *const Client, op: u64) -> i32 {
    guard(|| {
        let Some(c) = (unsafe { client.as_ref() }) else {
            return DINDU_INVALID_ARG;
        };
        let Some(op) = c.shared.op(op) else {
            return DINDU_NOT_FOUND;
        };
        op.cancel.cancel();
        DINDU_OK
    })
}

/// Answers a pending `offer` event.
///
/// # Safety
/// `client` valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dindu_respond(client: *const Client, op: u64, accept: bool) -> i32 {
    guard(|| {
        let Some(c) = (unsafe { client.as_ref() }) else {
            return DINDU_INVALID_ARG;
        };
        let Some(op) = c.shared.op(op) else {
            return DINDU_NOT_FOUND;
        };
        let Some(tx) = op.decision.lock().unwrap().take() else {
            return DINDU_NOT_FOUND;
        };
        let _ = tx.send(accept);
        DINDU_OK
    })
}

/// Starts offering files. `paths_json` is a JSON array of absolute paths.
/// Emits `ticket`, then `connected`/`attempt_rejected`, then a terminal event.
/// Several invitations may be open at once; returns `DINDU_BUSY` only when
/// [`MAX_ACTIVE_OPS`] operations are running.
///
/// # Safety
/// `client` valid; `paths_json` NUL-terminated UTF-8; `out_op` valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dindu_send_start(
    client: *const Client,
    paths_json: *const c_char,
    expires_min: u32,
    out_op: *mut u64,
) -> i32 {
    guard(|| {
        let Some(c) = (unsafe { client.as_ref() }) else {
            return DINDU_INVALID_ARG;
        };
        let Some(json) = (unsafe { arg_str(paths_json) }) else {
            return DINDU_INVALID_ARG;
        };
        if out_op.is_null() || expires_min == 0 {
            return DINDU_INVALID_ARG;
        }
        let Ok(paths) = serde_json::from_str::<Vec<PathBuf>>(json) else {
            return DINDU_INVALID_ARG;
        };
        if paths.is_empty() {
            return DINDU_INVALID_ARG;
        }
        let ttl = Duration::from_secs(expires_min as u64 * 60);
        // Cancelling drops `run_send`, which withdraws the invitation and closes
        // its connection (see `send::Server::serve`).
        let Some(id) = c.start(move |shared, id, op| async move {
            let cancel = op.cancel.clone();
            tokio::select! {
                biased;
                _ = cancel.cancelled() => Err(Cancelled.into()),
                r = run_send(shared, id, op, paths, ttl) => r,
            }
        }) else {
            return DINDU_BUSY;
        };
        unsafe { *out_op = id };
        DINDU_OK
    })
}

async fn run_send(
    shared: Arc<Shared>,
    id: u64,
    op: Arc<Op>,
    paths: Vec<PathBuf>,
    ttl: Duration,
) -> Result<EventKind> {
    let share =
        tokio::task::spawn_blocking(move || manifest::build(&paths, manifest::DEFAULT_CHUNK_SIZE))
            .await??;
    if share.manifest.entries.is_empty() {
        bail!("nothing to send");
    }
    share
        .manifest
        .validate()
        .context("selection cannot be sent")?;
    let (files, total_bytes) = (share.manifest.file_count(), share.manifest.total_bytes()?);
    let skipped = share.skipped.len();
    let endpoint = shared.endpoint().await?;
    let server = shared.server().await?;
    // With relays: wait (bounded) so the invitation carries the relay and the
    // public address it reports. Without one, direct addresses still work.
    net::wait_online(endpoint, &shared.net).await;
    let ticket = Ticket::new(endpoint.addr(), ttl);
    let addresses: Vec<String> = ticket.addr.ip_addrs().map(|a| a.to_string()).collect();
    let relay = ticket.addr.relay_urls().next().map(|r| r.to_string());
    if addresses.is_empty() && relay.is_none() {
        bail!("no usable network address");
    }
    shared.emit(
        id,
        EventKind::Ticket {
            ticket: ticket.encode(),
            addresses,
            relay,
            files,
            total_bytes,
            skipped,
        },
    );

    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let fwd = {
        let shared = shared.clone();
        tokio::spawn(async move {
            while let Some(e) = rx.recv().await {
                let kind = match e {
                    SendEvent::Connected { peer, path } => EventKind::Connected {
                        peer: peer.fmt_short().to_string(),
                        path: path.to_string(),
                    },
                    SendEvent::PathChanged { path } => EventKind::PathChanged {
                        path: path.to_string(),
                    },
                    SendEvent::Rejected { peer, reason } => EventKind::AttemptRejected {
                        peer: peer.fmt_short().to_string(),
                        reason: format!("{reason:?}"),
                    },
                    // Declines end the operation; reported by the terminal event.
                    SendEvent::Declined { .. } => continue,
                    // A dropped or failed connection; the invitation stays valid.
                    SendEvent::ConnectionFailed { error } => EventKind::ConnectionLost { error },
                };
                shared.emit(id, kind);
            }
        })
    };
    let start = Instant::now();
    let outcome = server
        .serve(
            Arc::new(share),
            &ticket,
            SendOptions {
                limiter: Some(shared.upload.clone()),
            },
            op.progress.clone(),
            Some(tx),
        )
        .await;
    let _ = fwd.await; // all forwarded events precede the terminal one
    Ok(match outcome? {
        SendOutcome::Completed { peer } => EventKind::Completed {
            peer: peer.fmt_short().to_string(),
            path: String::new(),
            files,
            bytes: total_bytes,
            elapsed_ms: start.elapsed().as_millis() as u64,
            skipped: 0,
        },
        SendOutcome::Declined { .. } => EventKind::Declined,
    })
}

/// Starts receiving with a ticket into `dest_dir`.
/// `conflict`: 0 = rename, 1 = skip, 2 = fail. `extra_addrs_json` may be null or a
/// JSON array of `"ip:port"` strings to try in addition to the ticket's.
/// Emits `offer` (answer with [`dindu_respond`]), then a terminal event.
/// Returns `DINDU_BUSY` when [`MAX_ACTIVE_OPS`] operations are running.
///
/// # Safety
/// `client` valid; strings NUL-terminated UTF-8 (or null where allowed); `out_op` valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn dindu_receive_start(
    client: *const Client,
    ticket: *const c_char,
    dest_dir: *const c_char,
    conflict: i32,
    extra_addrs_json: *const c_char,
    out_op: *mut u64,
) -> i32 {
    guard(|| {
        let Some(c) = (unsafe { client.as_ref() }) else {
            return DINDU_INVALID_ARG;
        };
        let (Some(ticket), Some(dest)) = (unsafe { arg_str(ticket) }, unsafe { arg_str(dest_dir) })
        else {
            return DINDU_INVALID_ARG;
        };
        let conflict = match conflict {
            0 => ConflictPolicy::Rename,
            1 => ConflictPolicy::Skip,
            2 => ConflictPolicy::Fail,
            _ => return DINDU_INVALID_ARG,
        };
        let extra: Vec<std::net::SocketAddr> = if extra_addrs_json.is_null() {
            Vec::new()
        } else {
            match unsafe { arg_str(extra_addrs_json) }.and_then(|j| serde_json::from_str(j).ok()) {
                Some(v) => v,
                None => return DINDU_INVALID_ARG,
            }
        };
        if out_op.is_null() {
            return DINDU_INVALID_ARG;
        }
        let (ticket, dest) = (ticket.to_owned(), PathBuf::from(dest));
        let Some(id) = c.start(move |shared, id, op| {
            run_receive(shared, id, op, ticket, dest, conflict, extra)
        }) else {
            return DINDU_BUSY;
        };
        unsafe { *out_op = id };
        DINDU_OK
    })
}

async fn run_receive(
    shared: Arc<Shared>,
    id: u64,
    op: Arc<Op>,
    ticket: String,
    dest: PathBuf,
    conflict: ConflictPolicy,
    extra: Vec<std::net::SocketAddr>,
) -> Result<EventKind> {
    let mut ticket = Ticket::decode(&ticket).map_err(|e| anyhow!("invalid invitation: {e}"))?;
    for a in extra {
        ticket.addr = ticket.addr.with_ip_addr(a);
    }
    let endpoint = shared.endpoint().await?;
    let mut opts = ReceiveOptions::new(dest);
    opts.conflict = conflict;
    opts.limiter = Some(shared.download.clone());
    let (path_tx, mut path_rx) = tokio::sync::mpsc::unbounded_channel();
    opts.path_events = Some(path_tx);
    let path_fwd = {
        let shared = shared.clone();
        tokio::spawn(async move {
            while let Some(p) = path_rx.recv().await {
                shared.emit(
                    id,
                    EventKind::PathChanged {
                        path: p.to_string(),
                    },
                );
            }
        })
    };
    let approve = {
        let (shared, op) = (shared.clone(), op.clone());
        async move |s: OfferSummary| -> bool {
            let (tx, rx) = oneshot::channel();
            // Store the answer slot before announcing, so a fast reply finds it.
            *op.decision.lock().unwrap() = Some(tx);
            shared.emit(id, offer_event(&s));
            rx.await.unwrap_or(false)
        }
    };
    let report = recv::receive(
        endpoint,
        &ticket,
        opts,
        op.progress.clone(),
        op.cancel.clone(),
        approve,
    )
    .await;
    // The watcher's sender is dropped with `opts` inside `receive`; drain the
    // forwarder so every path event precedes the terminal one.
    let _ = path_fwd.await;
    let report = report?;
    Ok(if report.accepted {
        EventKind::Completed {
            peer: report.sender.fmt_short().to_string(),
            path: report.path.to_string(),
            files: report.files_written.len(),
            bytes: report.bytes,
            elapsed_ms: report.elapsed.as_millis() as u64,
            skipped: report.skipped.len(),
        }
    } else {
        EventKind::Declined
    })
}

fn offer_event(s: &OfferSummary) -> EventKind {
    let entries = s
        .manifest
        .entries
        .iter()
        .take(MAX_OFFER_ENTRIES)
        .map(|e| OfferEntry {
            path: e.path.join("\\"),
            dir: e.kind == EntryKind::Dir,
            size: e.size,
        })
        .collect();
    EventKind::Offer {
        sender: s.sender.to_string(),
        path: s.path.to_string(),
        files: s.files,
        total_bytes: s.total_bytes,
        entries,
        more: s.manifest.entries.len().saturating_sub(MAX_OFFER_ENTRIES),
    }
}
