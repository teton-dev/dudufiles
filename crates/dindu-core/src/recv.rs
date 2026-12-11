//! Receiver: connects with a ticket, reviews the offer, and pulls the data.
//!
//! Data path per stream: async QUIC reader → blocking writer that verifies the
//! BLAKE3 chunk hash and writes it at its offset into a `.dindu-part` file.
//! When the last chunk of a file lands, the file gets Mark of the Web and is
//! renamed (never replacing) to its final name.

use std::{
    collections::{HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail};
use iroh::{Endpoint, EndpointId, endpoint::Connection};
use tokio::{sync::mpsc, task::JoinSet};
use tokio_util::{sync::CancellationToken, task::AbortOnDropHandle};
use tracing::{debug, warn};

use crate::{
    Cancelled, PIPELINE_DEPTH, Progress,
    fsutil::{self, ConflictPolicy, SafeDirs, write_all_at},
    human_bytes,
    manifest::{EntryKind, Manifest, system_time},
    net::{PathKind, path_kind, watch_path},
    proto::{
        self, CHUNK_HEADER_LEN, ChunkHeader, ChunkRequest, ChunkStatus, ClientMsg,
        MAX_MANIFEST_MSG, ServerMsg, codes,
    },
    rate::{RateLimiter, SLICE_BYTES},
    ticket::Ticket,
};

#[derive(Debug, Clone)]
pub struct ReceiveOptions {
    pub dest: PathBuf,
    pub conflict: ConflictPolicy,
    /// Parallel QUIC data streams.
    pub streams: usize,
    /// Chunks per request.
    pub batch_chunks: u32,
    /// Requests in flight per stream.
    pub outstanding: usize,
    /// Apply the sender's modification times.
    pub keep_mtime: bool,
    /// Caps the download rate. Share one limiter between transfers to cap their
    /// combined rate. Enforced by reading slower, which QUIC flow control turns
    /// into a slower sender; up to one receive window may arrive faster at first.
    pub limiter: Option<Arc<RateLimiter>>,
    /// Receives the new path kind whenever the connection's path changes
    /// (e.g. relayed → direct after hole punching).
    pub path_events: Option<mpsc::UnboundedSender<PathKind>>,
    /// How long the sender has to connect and present its offer; `None` waits as
    /// long as the connection lives. Set for senders the user did not choose.
    pub offer_timeout: Option<Duration>,
    /// How long `approve` may take; `None` waits as long as the sender does.
    pub decision_timeout: Option<Duration>,
}

impl ReceiveOptions {
    pub fn new(dest: impl Into<PathBuf>) -> Self {
        Self {
            dest: dest.into(),
            conflict: ConflictPolicy::Rename,
            streams: 4,
            batch_chunks: 8,
            outstanding: 2,
            keep_mtime: true,
            limiter: None,
            path_events: None,
            offer_timeout: None,
            decision_timeout: None,
        }
    }
}

/// What the user is asked to approve.
#[derive(Debug, Clone)]
pub struct OfferSummary {
    pub sender: EndpointId,
    pub path: PathKind,
    pub manifest: Arc<Manifest>,
    pub total_bytes: u64,
    pub files: usize,
}

#[derive(Debug, Clone)]
pub struct ReceiveReport {
    pub accepted: bool,
    pub sender: EndpointId,
    pub path: PathKind,
    pub files_written: Vec<PathBuf>,
    pub skipped: Vec<PathBuf>,
    pub bytes: u64,
    pub elapsed: Duration,
}

/// Smallest space a non-empty file normally takes (the default NTFS cluster).
const ALLOCATION_UNIT_BYTES: u64 = 4096;

/// Returned (inside `anyhow::Error`) when an accepted download cannot fit on the
/// destination drive. Nothing has been written, and the invitation stays open.
#[derive(Debug, thiserror::Error)]
#[error(
    "not enough free space in {}: this download needs {} but only {} is free. \
     Nothing was saved. Free up space or choose another folder, then try again (an \
     invitation code you were given still works)",
    dest.display(),
    human_bytes(*needed_bytes),
    human_bytes(*free_bytes)
)]
pub struct InsufficientSpace {
    pub dest: PathBuf,
    pub needed_bytes: u64,
    pub free_bytes: u64,
}

/// Disk space the files to be written will take. Files that `Skip` leaves alone
/// do not count.
fn required_bytes(manifest: &Manifest, dest: &Path, conflict: ConflictPolicy) -> Result<u64> {
    let mut total = 0u64;
    for e in manifest
        .entries
        .iter()
        .filter(|e| e.kind == EntryKind::File)
    {
        if conflict == ConflictPolicy::Skip {
            let (name, parents) = e.path.split_last().expect("validated non-empty");
            let dir = parents.iter().fold(dest.to_owned(), |d, c| d.join(c));
            if fsutil::resolve_target(&dir, name, conflict, &HashSet::new())?.is_none() {
                continue;
            }
        }
        let on_disk = e
            .size
            .div_ceil(ALLOCATION_UNIT_BYTES)
            .saturating_mul(ALLOCATION_UNIT_BYTES);
        total = total.saturating_add(on_disk);
    }
    Ok(total)
}

/// Fails before anything is created if the download cannot fit. Only a snapshot:
/// the drive can still fill up while receiving.
fn check_space(manifest: &Manifest, opts: &ReceiveOptions) -> Result<()> {
    let free_bytes = match fsutil::free_space(&opts.dest) {
        Ok(Some(free)) => free,
        Ok(None) => return Ok(()),
        // Some network drives cannot answer; writing still reports a full disk.
        Err(e) => {
            warn!("could not check free disk space: {e}");
            return Ok(());
        }
    };
    let needed_bytes = required_bytes(manifest, &opts.dest, opts.conflict)?;
    if needed_bytes > free_bytes {
        return Err(InsufficientSpace {
            dest: opts.dest.clone(),
            needed_bytes,
            free_bytes,
        }
        .into());
    }
    Ok(())
}

/// Names the destination folder in a failure to prepare it. Windows reports a
/// refusal as a bare "Access is denied. (os error 5)", which says neither which
/// folder nor what to do about it.
fn explain_destination(e: anyhow::Error, dest: &Path) -> anyhow::Error {
    let denied = e.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::PermissionDenied)
    });
    if denied {
        e.context(format!(
            "Windows refused access to {}. Nothing was saved. Choose a folder you can \
             write to (Controlled folder access in Windows Security blocks programs it \
             does not know from folders such as Documents and Desktop), then try again \
             (an invitation code you were given still works)",
            dest.display()
        ))
    } else {
        e.context(format!(
            "cannot save into {}. Nothing was saved. Choose another folder or check \
             the conflict setting, then try again (an invitation code you were given \
             still works)",
            dest.display()
        ))
    }
}

/// Adds advice to a failure caused by the drive filling up while receiving.
fn explain_full_disk(e: anyhow::Error) -> anyhow::Error {
    let full = e.chain().any(|cause| {
        cause
            .downcast_ref::<std::io::Error>()
            .is_some_and(|io| io.kind() == std::io::ErrorKind::StorageFull)
    });
    if full {
        e.context(
            "the destination drive filled up while receiving. Free up space or choose \
             another folder, then try again (an invitation code you were given still works)",
        )
    } else {
        e
    }
}

struct Slot {
    index: u32,
    size: u64,
    chunks: u64,
    mtime_ms: Option<u64>,
    target: Mutex<PathBuf>,
    part: PathBuf,
    done: AtomicU64,
    finalized: AtomicBool,
    /// Set once this transfer itself created the part file. `cleanup` removes
    /// only such files: a part file this transfer never created belongs to
    /// someone else (another receive into the same folder, or the user).
    created: AtomicBool,
    handle: Mutex<Option<Arc<std::fs::File>>>,
}

impl Slot {
    /// Creates the part file. `create_new` never opens (or truncates) anything
    /// that already exists, so success proves the file is ours.
    fn create_part(&self) -> std::io::Result<std::fs::File> {
        let f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&self.part)?;
        self.created.store(true, Ordering::Release);
        Ok(f)
    }

    fn file(&self) -> std::io::Result<Arc<std::fs::File>> {
        let mut h = self.handle.lock().unwrap();
        if let Some(f) = h.as_ref() {
            return Ok(f.clone());
        }
        let f = Arc::new(self.create_part()?);
        *h = Some(f.clone());
        Ok(f)
    }
}

struct Plan {
    manifest: Arc<Manifest>,
    slots: Vec<Option<Arc<Slot>>>,
    skipped: Vec<PathBuf>,
    conflict: ConflictPolicy,
    keep_mtime: bool,
    /// Set on failure so blocking writers stop creating or finalizing files
    /// before `cleanup` runs.
    cancelled: AtomicBool,
}

impl Plan {
    fn build(manifest: Arc<Manifest>, opts: &ReceiveOptions) -> Result<Self> {
        let mut dirs = SafeDirs::new(&opts.dest)?;
        let mut taken = HashSet::new();
        let mut slots = Vec::with_capacity(manifest.entries.len());
        let mut skipped = Vec::new();
        for (i, e) in manifest.entries.iter().enumerate() {
            match e.kind {
                EntryKind::Dir => {
                    dirs.ensure(&e.path)?;
                    slots.push(None);
                }
                EntryKind::File => {
                    let (name, parent) = e.path.split_last().expect("validated non-empty");
                    let dir = dirs.ensure(parent)?;
                    match fsutil::resolve_target(&dir, name, opts.conflict, &taken)? {
                        None => {
                            skipped.push(dir.join(name));
                            slots.push(None);
                        }
                        Some(target) => {
                            // Reserve the part name too: a later entry (or an
                            // entry named like another's part file) must not
                            // pick it as a final name.
                            taken.insert(fsutil::part_path(&target));
                            taken.insert(target.clone());
                            slots.push(Some(Arc::new(Slot {
                                index: i as u32,
                                size: e.size,
                                chunks: manifest.chunk_count(e.size),
                                mtime_ms: e.mtime_ms,
                                part: fsutil::part_path(&target),
                                target: Mutex::new(target),
                                done: AtomicU64::new(0),
                                finalized: AtomicBool::new(false),
                                created: AtomicBool::new(false),
                                handle: Mutex::new(None),
                            })));
                        }
                    }
                }
            }
        }
        Ok(Self {
            manifest,
            slots,
            skipped,
            conflict: opts.conflict,
            keep_mtime: opts.keep_mtime,
            cancelled: AtomicBool::new(false),
        })
    }

    fn slot(&self, file: u32) -> Option<&Arc<Slot>> {
        self.slots.get(file as usize).and_then(|s| s.as_ref())
    }

    fn work(&self, batch: u32) -> VecDeque<ChunkRequest> {
        let mut q = VecDeque::new();
        for s in self.slots.iter().flatten() {
            let mut c = 0;
            while c < s.chunks {
                let count = (s.chunks - c).min(batch as u64) as u32;
                q.push_back(ChunkRequest {
                    file: s.index,
                    first_chunk: c,
                    count,
                });
                c += count as u64;
            }
        }
        q
    }

    /// Applies Mark of the Web and the mtime, makes the data durable, then moves
    /// the part file into place. Only called once every chunk has been verified.
    fn finalize(&self, slot: &Slot) -> Result<()> {
        let f = match slot.handle.lock().unwrap().take() {
            Some(f) => f,
            // Zero-length file: no chunk ever created it.
            None => Arc::new(slot.create_part()?),
        };
        // MOTW first: writing the alternate stream updates the file's mtime.
        if let Err(e) = fsutil::mark_of_the_web(&slot.part) {
            // Entry index only: file names are not logged above debug level.
            warn!(entry = slot.index, "could not apply Mark of the Web: {e}");
        }
        if self.keep_mtime
            && let Some(ms) = slot.mtime_ms
            && let Err(e) = f.set_modified(system_time(ms))
        {
            warn!(entry = slot.index, "could not set modification time: {e}");
        }
        // Flush before the rename so a crash can never leave a finalized name
        // pointing at data that never reached the disk.
        f.sync_all()
            .with_context(|| format!("flushing {}", slot.part.display()))?;
        drop(f);
        let mut target = slot.target.lock().unwrap();
        match fsutil::rename_no_replace(&slot.part, &target) {
            Ok(()) => {}
            Err(_) if fsutil::exists_any(&target) && self.conflict == ConflictPolicy::Rename => {
                // Someone created the target meanwhile: pick another free name.
                let dir = target
                    .parent()
                    .ok_or_else(|| anyhow!("no parent"))?
                    .to_owned();
                let name = target
                    .file_name()
                    .and_then(|n| n.to_str())
                    .ok_or_else(|| anyhow!("bad name"))?
                    .to_owned();
                let alt =
                    fsutil::resolve_target(&dir, &name, ConflictPolicy::Rename, &HashSet::new())?
                        .ok_or_else(|| anyhow!("no free name"))?;
                fsutil::rename_no_replace(&slot.part, &alt)?;
                *target = alt;
            }
            Err(e) => return Err(e).with_context(|| format!("finalizing {}", target.display())),
        }
        slot.finalized.store(true, Ordering::Release);
        Ok(())
    }

    /// Removes the part files this transfer created and did not finalize, after a
    /// failed or cancelled transfer.
    fn cleanup(&self) {
        for s in self.slots.iter().flatten() {
            if s.created.load(Ordering::Acquire) && !s.finalized.load(Ordering::Acquire) {
                s.handle.lock().unwrap().take();
                let _ = std::fs::remove_file(&s.part);
            }
        }
    }
}

/// Runs `fut` unless `cancel` fires first. Only for stages before any file is
/// created, where abandoning the future is a complete cleanup.
async fn unless_cancelled<T>(
    cancel: &CancellationToken,
    fut: impl Future<Output = Result<T>>,
) -> Result<T> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(Cancelled.into()),
        r = fut => r,
    }
}

/// Fails with `what` if `fut` is not done within `limit`.
async fn within<T>(
    limit: Option<Duration>,
    what: &'static str,
    fut: impl Future<Output = Result<T>>,
) -> Result<T> {
    match limit {
        Some(limit) => tokio::time::timeout(limit, fut).await.context(what)?,
        None => fut.await,
    }
}

/// Connects using `ticket`, asks `approve` whether to accept, then receives.
///
/// Cancelling `cancel` stops the operation at any stage. Once data is being
/// written, cancellation takes the same path as a failure (writers stopped and
/// drained, partial files removed) and returns [`Cancelled`].
pub async fn receive<F>(
    endpoint: &Endpoint,
    ticket: &Ticket,
    opts: ReceiveOptions,
    progress: Arc<Progress>,
    cancel: CancellationToken,
    approve: F,
) -> Result<ReceiveReport>
where
    F: AsyncFnOnce(OfferSummary) -> bool,
{
    let start = Instant::now();
    // Everything up to the offer is one stage, under one limit: each await in it
    // depends on the sender.
    let until_offer = async {
        let conn = endpoint
            .connect(ticket.addr.clone(), proto::ALPN)
            .await
            .context("could not connect to sender")?;
        let (path, _) = path_kind(&conn);
        let path_watch = opts.path_events.clone().map(|tx| {
            AbortOnDropHandle::new(tokio::spawn(watch_path(conn.clone(), path, move |p| {
                let _ = tx.send(p);
            })))
        });
        let (mut cs, mut cr) = conn.open_bi().await?;
        proto::write_msg(
            &mut cs,
            &ClientMsg::Hello {
                version: proto::PROTOCOL_VERSION,
                secret: ticket.secret,
            },
        )
        .await?;
        let offer = proto::expect_msg::<_, ServerMsg>(&mut cr, MAX_MANIFEST_MSG).await?;
        Ok((conn, path, path_watch, cs, cr, offer))
    };
    let until_offer = within(
        opts.offer_timeout,
        "the sender did not present its offer in time",
        until_offer,
    );
    // `_cr` is held to the end: dropping it would tell the sender to stop sending.
    let (conn, path, _path_watch, mut cs, _cr, offer) =
        unless_cancelled(&cancel, until_offer).await?;
    let sender = conn.remote_id();
    let manifest = match offer {
        ServerMsg::Offer(m) => m,
        ServerMsg::Reject(r) => bail!("sender rejected the connection: {r:?}"),
    };
    if let Err(e) = manifest.validate() {
        conn.close(codes::PROTOCOL.into(), b"invalid manifest");
        bail!("sender sent an invalid manifest: {e}");
    }
    let manifest = Arc::new(manifest);
    let total_bytes = manifest.total_bytes()?;
    let summary = OfferSummary {
        sender,
        path,
        manifest: manifest.clone(),
        total_bytes,
        files: manifest.file_count(),
    };
    let mut report = ReceiveReport {
        accepted: false,
        sender,
        path,
        files_written: vec![],
        skipped: vec![],
        bytes: 0,
        elapsed: Duration::ZERO,
    };

    let decision = async {
        tokio::select! {
            accepted = approve(summary) => Ok(accepted),
            // The sender cancelled or gave up: there is nothing left to accept.
            e = conn.closed() => Err(anyhow!("the sender withdrew the offer: {e}")),
        }
    };
    let decision = within(
        opts.decision_timeout,
        "the offer was not answered in time",
        decision,
    );
    let accepted = match unless_cancelled(&cancel, decision).await {
        Ok(a) => a,
        Err(e) => {
            conn.close(codes::CANCELLED.into(), b"cancelled");
            return Err(e);
        }
    };
    if !accepted {
        proto::write_msg(&mut cs, &ClientMsg::Decline).await?;
        let _ = cs.finish();
        let _ = tokio::time::timeout(Duration::from_secs(2), conn.closed()).await;
        report.elapsed = start.elapsed();
        return Ok(report);
    }
    report.accepted = true;

    // Directory creation and existence checks are blocking filesystem work.
    let build = {
        let (m, o) = (manifest.clone(), opts.clone());
        tokio::task::spawn_blocking(move || {
            check_space(&m, &o)?;
            Plan::build(m, &o).map_err(|e| explain_destination(e, &o.dest))
        })
        .await?
    };
    let plan = match build {
        Ok(p) => Arc::new(p),
        Err(e) => {
            // `Decline` would end the invitation. A folder or drive that cannot
            // take the files is not a refusal, so only close: the sender keeps
            // the invitation open and the receiver can try another folder.
            conn.close(codes::CANCELLED.into(), b"cannot write");
            return Err(e);
        }
    };
    let wanted: u64 = plan.slots.iter().flatten().map(|s| s.size).sum();
    progress.set_totals(wanted, plan.slots.iter().flatten().count() as u64);
    proto::write_msg(&mut cs, &ClientMsg::Accept).await?;

    if let Err(e) = run_transfer(&conn, &plan, &opts, &progress, &cancel).await {
        // run_transfer returns only after every writer has stopped.
        let p = plan.clone();
        let _ = tokio::task::spawn_blocking(move || p.cleanup()).await;
        return Err(explain_full_disk(e));
    }

    proto::write_msg(&mut cs, &ClientMsg::Done).await?;
    let _ = cs.finish();
    let _ = tokio::time::timeout(Duration::from_secs(5), conn.closed()).await;

    report.files_written = plan
        .slots
        .iter()
        .flatten()
        .map(|s| s.target.lock().unwrap().clone())
        .collect();
    report.skipped = plan.skipped.clone();
    report.bytes = wanted;
    report.elapsed = start.elapsed();
    Ok(report)
}

async fn run_transfer(
    conn: &Connection,
    plan: &Arc<Plan>,
    opts: &ReceiveOptions,
    progress: &Arc<Progress>,
    cancel: &CancellationToken,
) -> Result<()> {
    // Zero-length files need no data; finalizing them is blocking (fsync).
    {
        let (p, pr) = (plan.clone(), progress.clone());
        tokio::task::spawn_blocking(move || -> Result<()> {
            for s in p.slots.iter().flatten().filter(|s| s.chunks == 0) {
                p.finalize(s)?;
                pr.file_done();
            }
            Ok(())
        })
        .await??;
    }
    let queue = Arc::new(Mutex::new(
        plan.work(opts.batch_chunks.clamp(1, proto::MAX_REQUEST_CHUNKS)),
    ));
    let streams = opts.streams.clamp(1, proto::MAX_DATA_STREAMS as usize);
    let mut tasks = JoinSet::new();
    for _ in 0..streams {
        tasks.spawn(worker(
            conn.clone(),
            queue.clone(),
            plan.clone(),
            opts.outstanding.clamp(1, 16),
            progress.clone(),
            opts.limiter.clone(),
        ));
    }
    // On the first failure or a cancellation: stop writers, then close the
    // connection so the remaining workers fail fast. Keep draining: workers only
    // return after their blocking writer has exited, which makes cleanup race-free.
    let mut first_err: Option<anyhow::Error> = None;
    let stop = |e: anyhow::Error, code: u32, first_err: &mut Option<anyhow::Error>| {
        plan.cancelled.store(true, Ordering::Release);
        conn.close(code.into(), b"receiver stopped");
        *first_err = Some(e);
    };
    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled(), if first_err.is_none() => {
                stop(Cancelled.into(), codes::CANCELLED, &mut first_err);
            }
            res = tasks.join_next() => {
                let Some(res) = res else { break };
                if let Err(e) = res.map_err(anyhow::Error::from).and_then(|r| r)
                    && first_err.is_none()
                {
                    stop(e, codes::INTERNAL, &mut first_err);
                }
            }
        }
    }
    if let Some(e) = first_err {
        return Err(e);
    }
    for s in plan.slots.iter().flatten() {
        if !s.finalized.load(Ordering::Acquire) {
            bail!("file {} incomplete", s.part.display());
        }
    }
    Ok(())
}

async fn worker(
    conn: Connection,
    queue: Arc<Mutex<VecDeque<ChunkRequest>>>,
    plan: Arc<Plan>,
    max_outstanding: usize,
    progress: Arc<Progress>,
    limiter: Option<Arc<RateLimiter>>,
) -> Result<()> {
    if queue.lock().unwrap().is_empty() {
        return Ok(());
    }
    let chunk_size = plan.manifest.chunk_size as usize;
    let (mut send, mut recv) = conn.open_bi().await?;
    let (wtx, wrx) = mpsc::channel::<(ChunkHeader, Vec<u8>)>(PIPELINE_DEPTH);
    let (pool_tx, mut pool_rx) = mpsc::channel::<Vec<u8>>(PIPELINE_DEPTH + 2);
    for _ in 0..PIPELINE_DEPTH + 1 {
        pool_tx.try_send(vec![0u8; chunk_size]).expect("pool");
    }
    let wplan = plan.clone();
    let wprogress = progress.clone();
    let writer = tokio::task::spawn_blocking(move || write_loop(wrx, pool_tx, wplan, wprogress));

    let net = async {
        let mut outstanding: VecDeque<ChunkRequest> = VecDeque::new();
        loop {
            while outstanding.len() < max_outstanding {
                let next = queue.lock().unwrap().pop_front();
                let Some(req) = next else { break };
                proto::write_msg(&mut send, &req).await?;
                outstanding.push_back(req);
            }
            let Some(req) = outstanding.pop_front() else {
                break;
            };
            let slot = plan
                .slot(req.file)
                .ok_or_else(|| anyhow!("no slot"))?
                .clone();
            for i in 0..req.count as u64 {
                let mut hb = [0u8; CHUNK_HEADER_LEN];
                recv.read_exact(&mut hb).await?;
                let hdr = ChunkHeader::decode(&hb)?;
                let chunk = req.first_chunk + i;
                if hdr.file != req.file || hdr.chunk != chunk {
                    bail!("protocol error: unexpected chunk");
                }
                match hdr.status {
                    ChunkStatus::Ok => {}
                    ChunkStatus::SourceChanged => {
                        bail!("sender's file changed during transfer (entry {})", req.file)
                    }
                    ChunkStatus::ReadError => {
                        bail!("sender could not read file (entry {})", req.file)
                    }
                }
                let expected = plan
                    .manifest
                    .chunk_len(slot.size, chunk)
                    .ok_or_else(|| anyhow!("chunk out of range"))?;
                if hdr.len != expected {
                    bail!("protocol error: wrong chunk length");
                }
                let mut buf = pool_rx
                    .recv()
                    .await
                    .ok_or_else(|| anyhow!("writer stopped"))?;
                // Unlimited (the app's default): one read, as without a limiter.
                match limiter.as_ref().filter(|l| l.rate_bps() > 0) {
                    None => recv.read_exact(&mut buf[..expected as usize]).await?,
                    Some(l) => {
                        for piece in buf[..expected as usize].chunks_mut(SLICE_BYTES) {
                            // A throttled wait must end when the transfer is stopped
                            // (cancel or failure closes the connection).
                            tokio::select! {
                                _ = l.acquire(piece.len()) => {}
                                e = conn.closed() => bail!("connection closed: {e}"),
                            }
                            recv.read_exact(piece).await?;
                        }
                    }
                }
                if wtx.send((hdr, buf)).await.is_err() {
                    break;
                }
            }
        }
        let _ = send.finish();
        drop(wtx);
        anyhow::Ok(())
    };
    let net_res = net.await;
    let write_res = writer.await?;
    // Prefer the writer's error (e.g. hash mismatch) over the resulting network error.
    write_res?;
    net_res?;
    debug!("stream finished");
    Ok(())
}

fn write_loop(
    mut rx: mpsc::Receiver<(ChunkHeader, Vec<u8>)>,
    pool_tx: mpsc::Sender<Vec<u8>>,
    plan: Arc<Plan>,
    progress: Arc<Progress>,
) -> Result<()> {
    let cs = plan.manifest.chunk_size as u64;
    while let Some((hdr, buf)) = rx.blocking_recv() {
        if plan.cancelled.load(Ordering::Acquire) {
            bail!("transfer cancelled");
        }
        let slot = plan.slot(hdr.file).ok_or_else(|| anyhow!("no slot"))?;
        let data = &buf[..hdr.len as usize];
        if blake3::hash(data).as_bytes() != &hdr.hash {
            bail!(
                "integrity check failed for chunk {} of entry {}",
                hdr.chunk,
                hdr.file
            );
        }
        let f = slot
            .file()
            .with_context(|| format!("creating {}", slot.part.display()))?;
        write_all_at(&f, data, hdr.chunk * cs)
            .with_context(|| format!("writing {}", slot.part.display()))?;
        drop(f);
        progress.add_bytes(hdr.len as u64);
        let _ = pool_tx.blocking_send(buf);
        if slot.done.fetch_add(1, Ordering::AcqRel) + 1 == slot.chunks {
            plan.finalize(slot)?;
            progress.file_done();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::{DEFAULT_CHUNK_SIZE, Entry};

    fn file(name: &str, size: u64) -> Entry {
        Entry {
            path: vec![name.into()],
            kind: EntryKind::File,
            size,
            mtime_ms: None,
        }
    }

    #[test]
    fn required_space_rounds_up_and_ignores_skipped_files() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("have.bin"), b"x").unwrap();
        let m = Manifest {
            chunk_size: DEFAULT_CHUNK_SIZE,
            entries: vec![
                file("have.bin", 10_000),
                file("new.bin", 1),
                file("empty", 0),
            ],
        };
        let need = |c| required_bytes(&m, tmp.path(), c).unwrap();
        assert_eq!(need(ConflictPolicy::Skip), 4096);
        assert_eq!(need(ConflictPolicy::Rename), 3 * 4096 + 4096);
    }

    fn plan_for(entries: Vec<Entry>, dest: &Path) -> Plan {
        let m = Arc::new(Manifest {
            chunk_size: DEFAULT_CHUNK_SIZE,
            entries,
        });
        Plan::build(m, &ReceiveOptions::new(dest)).unwrap()
    }

    #[test]
    fn an_offered_name_cannot_collide_with_another_entrys_part_file() {
        for names in [["a", "a.dindu-part"], ["a.dindu-part", "a"]] {
            let tmp = tempfile::tempdir().unwrap();
            let plan = plan_for(names.iter().map(|n| file(n, 1)).collect(), tmp.path());
            let slots: Vec<_> = plan.slots.iter().flatten().collect();
            let mut used = HashSet::new();
            for s in &slots {
                assert!(used.insert(s.target.lock().unwrap().clone()), "{names:?}");
                assert!(used.insert(s.part.clone()), "{names:?}");
            }
        }
    }

    #[test]
    fn cleanup_keeps_a_part_file_this_transfer_did_not_create() {
        let tmp = tempfile::tempdir().unwrap();
        let plan = plan_for(vec![file("a.bin", 1), file("b.bin", 1)], tmp.path());
        let (a, b) = (plan.slot(0).unwrap(), plan.slot(1).unwrap());
        // Another receive into the same folder planned the same name and won
        // the race to create the part file.
        std::fs::write(&a.part, b"theirs").unwrap();
        assert!(a.file().is_err());
        b.file().unwrap();
        plan.cleanup();
        assert_eq!(std::fs::read(&a.part).unwrap(), b"theirs");
        assert!(!b.part.exists(), "our own part file is removed");
    }

    #[cfg(windows)]
    #[test]
    fn full_disk_errors_get_advice() {
        const ERROR_DISK_FULL: i32 = 112;
        let full = anyhow::Error::from(std::io::Error::from_raw_os_error(ERROR_DISK_FULL))
            .context("writing a part file");
        assert!(format!("{:#}", explain_full_disk(full)).contains("filled up"));
        let other = anyhow!("integrity check failed");
        assert_eq!(
            format!("{:#}", explain_full_disk(other)),
            "integrity check failed"
        );
    }
}
