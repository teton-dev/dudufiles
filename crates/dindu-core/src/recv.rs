//! Receiver: connects with a ticket, reviews the offer, and pulls the data.
//!
//! Data path per stream: async QUIC reader → blocking writer that verifies the
//! BLAKE3 chunk hash and writes it at its offset into a `.dindu-part` file.
//! When the last chunk of a file lands, the file gets Mark of the Web and is
//! renamed (never replacing) to its final name.

use std::{
    collections::{HashSet, VecDeque},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail};
use iroh::{Endpoint, EndpointId, endpoint::Connection};
use tokio::{sync::mpsc, task::JoinSet};
use tracing::{debug, warn};

use crate::{
    PIPELINE_DEPTH, Progress,
    fsutil::{self, ConflictPolicy, SafeDirs, write_all_at},
    manifest::{EntryKind, Manifest, system_time},
    net::{PathKind, path_kind},
    proto::{
        self, CHUNK_HEADER_LEN, ChunkHeader, ChunkRequest, ChunkStatus, ClientMsg,
        MAX_MANIFEST_MSG, ServerMsg, codes,
    },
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

struct Slot {
    index: u32,
    size: u64,
    chunks: u64,
    mtime_ms: Option<u64>,
    target: Mutex<PathBuf>,
    part: PathBuf,
    done: AtomicU64,
    finalized: AtomicBool,
    handle: Mutex<Option<Arc<std::fs::File>>>,
}

impl Slot {
    fn file(&self) -> std::io::Result<Arc<std::fs::File>> {
        let mut h = self.handle.lock().unwrap();
        if let Some(f) = h.as_ref() {
            return Ok(f.clone());
        }
        // create_new: never open (or truncate) anything that already exists.
        let f = Arc::new(
            std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&self.part)?,
        );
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
            None => Arc::new(
                std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&slot.part)?,
            ),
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

    /// Removes leftover part files after a failed or cancelled transfer.
    fn cleanup(&self) {
        for s in self.slots.iter().flatten() {
            if !s.finalized.load(Ordering::Acquire) {
                s.handle.lock().unwrap().take();
                let _ = std::fs::remove_file(&s.part);
            }
        }
    }
}

/// Connects using `ticket`, asks `approve` whether to accept, then receives.
pub async fn receive<F>(
    endpoint: &Endpoint,
    ticket: &Ticket,
    opts: ReceiveOptions,
    progress: Arc<Progress>,
    approve: F,
) -> Result<ReceiveReport>
where
    F: AsyncFnOnce(OfferSummary) -> bool,
{
    let start = Instant::now();
    let conn = endpoint
        .connect(ticket.addr.clone(), proto::ALPN)
        .await
        .context("could not connect to sender")?;
    let sender = conn.remote_id();
    let (path, _) = path_kind(&conn);
    let (mut cs, mut cr) = conn.open_bi().await?;
    proto::write_msg(
        &mut cs,
        &ClientMsg::Hello {
            version: proto::PROTOCOL_VERSION,
            secret: ticket.secret,
        },
    )
    .await?;
    let manifest = match proto::expect_msg::<_, ServerMsg>(&mut cr, MAX_MANIFEST_MSG).await? {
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

    if !approve(summary).await {
        proto::write_msg(&mut cs, &ClientMsg::Decline).await?;
        let _ = cs.finish();
        let _ = tokio::time::timeout(Duration::from_secs(2), conn.closed()).await;
        report.elapsed = start.elapsed();
        return Ok(report);
    }
    report.accepted = true;

    let plan = match Plan::build(manifest.clone(), &opts) {
        Ok(p) => Arc::new(p),
        Err(e) => {
            let _ = proto::write_msg(&mut cs, &ClientMsg::Decline).await;
            conn.close(codes::CANCELLED.into(), b"cannot write");
            return Err(e);
        }
    };
    let wanted: u64 = plan.slots.iter().flatten().map(|s| s.size).sum();
    progress.set_totals(wanted, plan.slots.iter().flatten().count() as u64);
    proto::write_msg(&mut cs, &ClientMsg::Accept).await?;

    match run_transfer(&conn, &plan, &opts, &progress).await {
        Ok(()) => {}
        Err(e) => {
            plan.cleanup();
            return Err(e);
        }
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
) -> Result<()> {
    // Zero-length files need no data.
    for s in plan.slots.iter().flatten().filter(|s| s.chunks == 0) {
        plan.finalize(s)?;
        progress.file_done();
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
        ));
    }
    let mut first_err = None;
    while let Some(res) = tasks.join_next().await {
        if let Err(e) = res.map_err(anyhow::Error::from).and_then(|r| r)
            && first_err.is_none()
        {
            // Stop writers, then close the connection so the remaining workers
            // fail fast. Keep draining: workers only return after their blocking
            // writer has exited, which makes cleanup race-free.
            plan.cancelled.store(true, Ordering::Release);
            conn.close(codes::INTERNAL.into(), b"receiver error");
            first_err = Some(e);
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
                recv.read_exact(&mut buf[..expected as usize]).await?;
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
