//! Sender: serves invitations to authorized receivers.
//!
//! A [`Server`] owns the endpoint's single accept loop and routes each incoming
//! connection to the open invitation whose secret its `Hello` presents, so any
//! number of invitations can be served at once without stealing each other's
//! connections. [`serve_once`] is the one-invitation convenience wrapper.
//!
//! Data path per stream: request reader (async) → blocking disk reader that
//! hashes each chunk → async QUIC writer. All channels and buffer pools are
//! bounded, so memory use is `streams × (PIPELINE_DEPTH+1) × chunk_size`.

use std::{
    net::SocketAddr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
use iroh::{
    Endpoint, EndpointAddr, EndpointId, TransportAddr,
    endpoint::{Connection, Incoming, IncomingAddr, RecvStream, SendStream},
};
use tokio::{
    sync::{mpsc, oneshot},
    task::{JoinHandle, JoinSet},
    time::timeout,
};
use tokio_util::{sync::CancellationToken, task::AbortOnDropHandle};
use tracing::{debug, info, warn};

use crate::{
    PIPELINE_DEPTH, Progress,
    fsutil::read_exact_at,
    manifest::{EntryKind, LocalManifest, mtime_ms},
    net::{PathKind, is_local_ip, path_kind, watch_path},
    proto::{
        self, ChunkHeader, ChunkRequest, ChunkStatus, ClientMsg, MAX_CONTROL_MSG, MAX_PUSH_MSG,
        MAX_REQUEST_CHUNKS, PushMsg, PushReply, RejectReason, SECRET_LEN, ServerMsg, codes,
    },
    rate::{RateLimiter, SLICE_BYTES},
    sanitize,
    ticket::Ticket,
};

const HELLO_TIMEOUT: Duration = Duration::from_secs(15);
const DECISION_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const REJECT_LINGER: Duration = Duration::from_secs(5);

/// Settings for one invitation.
#[derive(Debug, Clone, Default)]
pub struct SendOptions {
    /// Caps the upload rate of this invitation's transfer. Share one limiter
    /// between invitations to cap their combined rate.
    pub limiter: Option<Arc<RateLimiter>>,
}

/// Settings for the accept loop shared by all invitations of a [`Server`].
#[derive(Debug, Clone, Copy)]
pub struct ServerOptions {
    /// Connections presenting an unknown secret are counted; at this many, every
    /// open invitation that is not currently serving a receiver is revoked
    /// (transfers in progress continue). The count resets when no invitation is open.
    pub max_bad_attempts: u32,
    /// Connections not yet authenticated (QUIC handshake + `Hello`) handled at
    /// once. Further connections are refused, so idle peers cannot block others.
    pub max_pending_handshakes: usize,
}

impl Default for ServerOptions {
    fn default() -> Self {
        Self {
            max_bad_attempts: 5,
            max_pending_handshakes: 32,
        }
    }
}

#[derive(Debug, Clone)]
pub enum SendEvent {
    Connected {
        peer: EndpointId,
        path: PathKind,
    },
    /// The connection moved to another kind of path (e.g. relayed → direct).
    PathChanged {
        path: PathKind,
    },
    Rejected {
        peer: EndpointId,
        reason: RejectReason,
    },
    Declined {
        peer: EndpointId,
    },
    ConnectionFailed {
        error: String,
    },
    /// A nearby PC took the request to fetch this offer (see [`crate::discovery`]).
    RequestDelivered,
}

/// A request from a PC on the local network to fetch what it offers.
#[derive(Clone)]
pub struct PushRequest {
    /// Authenticated by TLS: only the holder of this identity can have sent it.
    pub from: EndpointId,
    /// The local address the request came from.
    pub addr: SocketAddr,
    /// Chosen by the sender, so not proof of who it is.
    pub name: String,
    secret: [u8; SECRET_LEN],
    expires_unix: u64,
}

impl PushRequest {
    /// The invitation to receive with.
    pub fn ticket(&self) -> Ticket {
        Ticket {
            addr: EndpointAddr::from_parts(self.from, [TransportAddr::Ip(self.addr)]),
            secret: self.secret,
            expires_unix: self.expires_unix,
        }
    }
}

/// Decides, without blocking, whether to take a push.
pub type PushHandler = Arc<dyn Fn(PushRequest) -> PushReply + Send + Sync>;

/// Takes over a connection of another application protocol (see
/// [`Server::set_protocol_handler`]). Called once the QUIC/TLS handshake is done,
/// so `conn.remote_id()` is authenticated; the handler must decide whether that
/// peer is allowed. Must not block: spawn any work.
pub type ConnHandler = Arc<dyn Fn(Connection) + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendOutcome {
    Completed { peer: EndpointId },
    Declined { peer: EndpointId },
}

enum ConnOutcome {
    Completed,
    Declined,
}

/// One open invitation, owned by the [`Server::serve`] call that registered it.
struct Invitation {
    share: Arc<LocalManifest>,
    ticket: Ticket,
    opts: SendOptions,
    progress: Arc<Progress>,
    events: Option<mpsc::UnboundedSender<SendEvent>>,
    /// Set (under the registry lock) while a receiver is being served, so a
    /// second connection with the same secret is refused as `Busy`.
    claimed: AtomicBool,
    /// Cancelled when the invitation ends for any reason; closes its connection.
    stop: CancellationToken,
    outcome: Mutex<Option<oneshot::Sender<Result<SendOutcome>>>>,
}

impl Invitation {
    fn emit(&self, e: SendEvent) {
        if let Some(tx) = &self.events {
            let _ = tx.send(e);
        }
    }

    /// Ends the invitation with `r`; later calls are ignored.
    fn finish(&self, r: Result<SendOutcome>) {
        if let Some(tx) = self.outcome.lock().unwrap().take() {
            let _ = tx.send(r);
        }
    }
}

#[derive(Default)]
struct Registry {
    open: Vec<Arc<Invitation>>,
    bad_attempts: u32,
}

struct Inner {
    opts: ServerOptions,
    registry: Mutex<Registry>,
    pending: AtomicUsize,
    push: Mutex<Option<PushHandler>>,
    /// Another protocol served on this endpoint, by ALPN, from any address.
    protocol: Mutex<Option<(&'static [u8], ConnHandler)>>,
}

/// Serves any number of invitations on one endpoint. Dropping it stops the
/// accept loop and closes every connection it was serving.
pub struct Server {
    endpoint: Endpoint,
    inner: Arc<Inner>,
    accept_loop: JoinHandle<()>,
}

impl Drop for Server {
    fn drop(&mut self) {
        // Aborting the loop drops its JoinSet, which aborts every connection task.
        self.accept_loop.abort();
        for inv in self.inner.registry.lock().unwrap().open.drain(..) {
            inv.stop.cancel();
            inv.finish(Err(anyhow!("sender stopped")));
        }
    }
}

impl Server {
    /// Starts the accept loop. Must be called within a tokio runtime, and at most
    /// once per endpoint: a second accept loop would take connections meant for
    /// the first one's invitations.
    pub fn new(endpoint: Endpoint, opts: ServerOptions) -> Self {
        let inner = Arc::new(Inner {
            opts,
            registry: Mutex::new(Registry::default()),
            pending: AtomicUsize::new(0),
            push: Mutex::new(None),
            protocol: Mutex::new(None),
        });
        let accept_loop = tokio::spawn(accept_loop(endpoint.clone(), inner.clone()));
        Self {
            endpoint,
            inner,
            accept_loop,
        }
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// Accepts pushes from the local network with `handler`, or stops accepting
    /// them. Without a handler the endpoint does not even offer the protocol.
    pub fn set_push_handler(&self, handler: Option<PushHandler>) {
        *self.inner.push.lock().unwrap() = handler;
        self.update_alpns();
    }

    /// Hands every connection that negotiates `alpn` to `handler`, from any
    /// address and also while no invitation is open; `None` stops it. One extra
    /// protocol at a time. Its connections share the pending-handshake cap.
    pub fn set_protocol_handler(&self, alpn: &'static [u8], handler: Option<ConnHandler>) {
        *self.inner.protocol.lock().unwrap() = handler.map(|h| (alpn, h));
        self.update_alpns();
    }

    /// The one place the endpoint's ALPN list is built, from what is enabled.
    fn update_alpns(&self) {
        let mut alpns = vec![proto::ALPN.to_vec()];
        if self.inner.push.lock().unwrap().is_some() {
            alpns.push(proto::PUSH_ALPN.to_vec());
        }
        if let Some((alpn, _)) = &*self.inner.protocol.lock().unwrap() {
            alpns.push(alpn.to_vec());
        }
        self.endpoint.set_alpns(alpns);
    }

    /// Serves `share` under `ticket` until one receiver completes or declines,
    /// the invitation expires (while nobody is being served), or it is revoked.
    /// Dropping the future withdraws the invitation and closes its connection.
    pub async fn serve(
        &self,
        share: Arc<LocalManifest>,
        ticket: &Ticket,
        opts: SendOptions,
        progress: Arc<Progress>,
        events: Option<mpsc::UnboundedSender<SendEvent>>,
    ) -> Result<SendOutcome> {
        if ticket.is_expired() {
            bail!("invitation expired");
        }
        progress.set_totals(
            share.manifest.total_bytes()?,
            share.manifest.file_count() as u64,
        );
        let (tx, mut rx) = oneshot::channel();
        let inv = Arc::new(Invitation {
            share,
            ticket: ticket.clone(),
            opts,
            progress,
            events,
            claimed: AtomicBool::new(false),
            stop: CancellationToken::new(),
            outcome: Mutex::new(Some(tx)),
        });
        self.inner.registry.lock().unwrap().open.push(inv.clone());
        let _registration = Registration {
            inner: &self.inner,
            inv: &inv,
        };

        let deadline = tokio::time::sleep(ticket.remaining());
        tokio::pin!(deadline);
        let mut expired = false;
        loop {
            tokio::select! {
                r = &mut rx => return r.unwrap_or_else(|_| Err(anyhow!("sender stopped"))),
                _ = &mut deadline, if !expired => {
                    // Stop listening at expiry, but let a transfer already in
                    // progress finish (it ends the invitation either way).
                    if !inv.claimed.load(Ordering::Acquire) {
                        bail!("invitation expired");
                    }
                    expired = true;
                }
            }
        }
    }
}

/// Removes an invitation from the registry when its `serve` call ends.
struct Registration<'a> {
    inner: &'a Inner,
    inv: &'a Arc<Invitation>,
}

impl Drop for Registration<'_> {
    fn drop(&mut self) {
        self.inv.stop.cancel();
        let mut reg = self.inner.registry.lock().unwrap();
        reg.open.retain(|i| !Arc::ptr_eq(i, self.inv));
        if reg.open.is_empty() {
            reg.bad_attempts = 0;
        }
    }
}

/// Serves `share` under `ticket` until one receiver completes or declines.
/// Runs its own [`Server`]; use one shared `Server` to serve several invitations.
pub async fn serve_once(
    endpoint: &Endpoint,
    share: Arc<LocalManifest>,
    ticket: &Ticket,
    opts: SendOptions,
    progress: Arc<Progress>,
    events: Option<mpsc::UnboundedSender<SendEvent>>,
) -> Result<SendOutcome> {
    Server::new(endpoint.clone(), ServerOptions::default())
        .serve(share, ticket, opts, progress, events)
        .await
}

async fn accept_loop(endpoint: Endpoint, inner: Arc<Inner>) {
    let mut conns = JoinSet::new();
    while let Some(incoming) = endpoint.accept().await {
        while conns.try_join_next().is_some() {}
        let idle = inner.registry.lock().unwrap().open.is_empty();
        let may_push =
            inner.push.lock().unwrap().is_some() && local_source(&incoming.remote_addr()).is_some();
        let other_protocol = inner.protocol.lock().unwrap().is_some();
        // Nothing is offered and no push or other protocol can come: don't even
        // complete a handshake.
        if (idle && !may_push && !other_protocol)
            || inner.pending.load(Ordering::Acquire) >= inner.opts.max_pending_handshakes
        {
            debug!(idle, "refusing incoming connection");
            incoming.refuse();
            continue;
        }
        inner.pending.fetch_add(1, Ordering::AcqRel);
        conns.spawn(handle_incoming(incoming, inner.clone()));
    }
    debug!("endpoint closed; accept loop stopped");
}

/// The address of a connection that came directly from the local network.
fn local_source(from: &IncomingAddr) -> Option<SocketAddr> {
    match from {
        IncomingAddr::Ip(a) if is_local_ip(a.ip().to_canonical()) => Some(*a),
        _ => None,
    }
}

/// Reads one push and answers it with the handler's decision.
async fn receive_push(conn: Connection, from: Option<SocketAddr>, inner: &Inner) -> Result<()> {
    let addr = from.context("push from outside the local network")?;
    let (mut send, mut recv) = conn.accept_bi().await?;
    let msg: PushMsg = proto::expect_msg(&mut recv, MAX_PUSH_MSG).await?;
    if msg.version != proto::PUSH_VERSION {
        bail!("unsupported push version {}", msg.version);
    }
    if !sanitize::is_device_name(&msg.name) {
        bail!("push with an unacceptable device name");
    }
    let handler = inner.push.lock().unwrap().clone();
    let handler = handler.context("push while not accepting pushes")?;
    let reply = handler(PushRequest {
        from: conn.remote_id(),
        addr,
        name: msg.name,
        secret: msg.secret,
        expires_unix: msg.expires_unix,
    });
    proto::write_msg(&mut send, &reply).await?;
    let _ = send.finish();
    // The pusher closes once it has the reply.
    let _ = timeout(REJECT_LINGER, conn.closed()).await;
    conn.close(codes::OK.into(), b"done");
    Ok(())
}

/// Decrements the pending-handshake count once authentication has finished.
struct PendingSlot<'a>(Option<&'a AtomicUsize>);

impl PendingSlot<'_> {
    fn release(&mut self) {
        if let Some(c) = self.0.take() {
            c.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

impl Drop for PendingSlot<'_> {
    fn drop(&mut self) {
        self.release();
    }
}

async fn handle_incoming(incoming: Incoming, inner: Arc<Inner>) {
    let mut slot = PendingSlot(Some(&inner.pending));
    let auth = timeout(HELLO_TIMEOUT, authenticate(incoming, &inner)).await;
    slot.release();
    let (conn, cs, cr, inv) = match auth {
        Err(_) => {
            debug!("connection did not authenticate in time");
            return;
        }
        Ok(Err(e)) => {
            debug!("connection not served: {e:#}");
            return;
        }
        Ok(Ok(None)) => return, // rejected; already handled
        Ok(Ok(Some(x))) => x,
    };

    let peer = conn.remote_id();
    // Each attempt starts from zero; an earlier interrupted attempt must not
    // inflate progress past 100%.
    inv.progress.restart();
    let path = path_kind(&conn).0;
    inv.emit(SendEvent::Connected { peer, path });
    let _path_watch = AbortOnDropHandle::new(tokio::spawn({
        let inv = inv.clone();
        watch_path(conn.clone(), path, move |path| {
            inv.emit(SendEvent::PathChanged { path })
        })
    }));
    let result = tokio::select! {
        r = transfer(&conn, cs, cr, &inv) => r,
        _ = inv.stop.cancelled() => {
            conn.close(codes::CANCELLED.into(), b"sender stopped");
            return;
        }
    };
    match result {
        Ok(ConnOutcome::Completed) => {
            conn.close(codes::OK.into(), b"done");
            inv.finish(Ok(SendOutcome::Completed { peer }));
        }
        Ok(ConnOutcome::Declined) => {
            inv.emit(SendEvent::Declined { peer });
            conn.close(codes::OK.into(), b"declined");
            inv.finish(Ok(SendOutcome::Declined { peer }));
        }
        Err(e) => {
            warn!(peer = %peer.fmt_short(), "connection failed: {e:#}");
            inv.emit(SendEvent::ConnectionFailed {
                error: format!("{e:#}"),
            });
            conn.close(codes::PROTOCOL.into(), b"error");
            if inv.ticket.is_expired() {
                inv.finish(Err(anyhow!("invitation expired")));
            } else {
                // The invitation stays valid; the receiver may reconnect.
                inv.claimed.store(false, Ordering::Release);
            }
        }
    }
}

/// Completes the handshake, reads `Hello` and claims the matching invitation.
/// Returns `None` after rejecting the connection, or after handling a push.
async fn authenticate(
    incoming: Incoming,
    inner: &Inner,
) -> Result<Option<(Connection, SendStream, RecvStream, Arc<Invitation>)>> {
    let from = local_source(&incoming.remote_addr());
    let conn = incoming.accept()?.await?;
    if conn.alpn() == proto::PUSH_ALPN {
        receive_push(conn, from, inner).await?;
        return Ok(None);
    }
    let protocol = inner.protocol.lock().unwrap().clone();
    if let Some((alpn, handler)) = protocol
        && conn.alpn() == alpn
    {
        handler(conn);
        return Ok(None);
    }
    // Pushes are on, or the invitation ended during the handshake: either way
    // this is not a guess at any invitation.
    if inner.registry.lock().unwrap().open.is_empty() {
        conn.close(codes::REJECTED.into(), b"nothing offered");
        return Ok(None);
    }
    let (mut cs, mut cr) = conn.accept_bi().await?;
    let hello: ClientMsg = proto::expect_msg(&mut cr, MAX_CONTROL_MSG).await?;
    let ClientMsg::Hello { version, secret } = hello else {
        bail!("expected Hello")
    };
    let peer = conn.remote_id();

    // Decide under the registry lock, so two connections with the same secret
    // cannot both claim the invitation.
    let (decision, notify, revoked) = {
        let mut reg = inner.registry.lock().unwrap();
        let found = reg
            .open
            .iter()
            .find(|i| proto::ct_eq(&secret, &i.ticket.secret))
            .cloned();
        match found {
            None => {
                reg.bad_attempts += 1;
                warn!(peer = %peer.fmt_short(), attempts = reg.bad_attempts, "unknown invitation secret");
                // Nobody can tell which invitation was targeted: tell every waiting
                // one. Invitations serving a receiver are already in use and are
                // neither notified nor revoked, so a transfer is never interrupted.
                let waiting: Vec<_> = reg
                    .open
                    .iter()
                    .filter(|i| !i.claimed.load(Ordering::Acquire))
                    .cloned()
                    .collect();
                let revoked = if reg.bad_attempts >= inner.opts.max_bad_attempts {
                    reg.bad_attempts = 0;
                    // Claim them now, under the lock: they are only ended after
                    // the Reject below is delivered (up to REJECT_LINGER), and a
                    // receiver connecting meanwhile must be refused instead of
                    // starting a transfer that the revocation would then cut off.
                    for inv in &waiting {
                        inv.claimed.store(true, Ordering::Release);
                    }
                    waiting.clone()
                } else {
                    vec![]
                };
                (Err(RejectReason::BadSecret), waiting, revoked)
            }
            Some(inv) => {
                let d = if version != proto::PROTOCOL_VERSION {
                    Err(RejectReason::Version)
                } else if inv.ticket.is_expired() {
                    Err(RejectReason::Expired)
                } else if inv.claimed.swap(true, Ordering::AcqRel) {
                    Err(RejectReason::Busy)
                } else {
                    Ok(inv.clone())
                };
                (d, vec![inv], vec![])
            }
        }
    };

    let reason = match decision {
        Ok(inv) => return Ok(Some((conn, cs, cr, inv))),
        Err(r) => r,
    };
    for inv in &notify {
        inv.emit(SendEvent::Rejected {
            peer,
            reason: reason.clone(),
        });
    }
    // Tell the peer why before ending any invitation: ending the last one can stop
    // a `serve_once` server, which would cut this connection before the Reject.
    let sent = async {
        proto::write_msg(&mut cs, &ServerMsg::Reject(reason.clone())).await?;
        let _ = cs.finish();
        // The receiver closes the connection once it has read the Reject; wait
        // for that (bounded) so the message is not lost by closing early.
        let _ = timeout(REJECT_LINGER, conn.closed()).await;
        anyhow::Ok(())
    }
    .await;
    conn.close(codes::REJECTED.into(), b"rejected");
    if reason == RejectReason::Expired {
        for inv in notify.iter().filter(|i| !i.claimed.load(Ordering::Acquire)) {
            inv.finish(Err(anyhow!("invitation expired")));
        }
    }
    for inv in &revoked {
        inv.finish(Err(anyhow!("too many failed attempts; invitation revoked")));
    }
    sent?;
    Ok(None)
}

/// Runs an authenticated connection: offer, decision, then serve data streams.
async fn transfer(
    conn: &Connection,
    mut cs: SendStream,
    mut cr: RecvStream,
    inv: &Arc<Invitation>,
) -> Result<ConnOutcome> {
    proto::write_msg(&mut cs, &ServerMsg::Offer(inv.share.manifest.clone())).await?;
    let decision: ClientMsg = timeout(
        DECISION_TIMEOUT,
        proto::expect_msg(&mut cr, MAX_CONTROL_MSG),
    )
    .await
    .context("no decision")??;
    match decision {
        ClientMsg::Accept => {}
        ClientMsg::Decline => return Ok(ConnOutcome::Declined),
        _ => bail!("expected Accept/Decline"),
    }
    info!(peer = %conn.remote_id().fmt_short(), "offer accepted");

    let mut tasks: JoinSet<Result<()>> = JoinSet::new();
    let done = proto::expect_msg::<_, ClientMsg>(&mut cr, MAX_CONTROL_MSG);
    tokio::pin!(done);
    loop {
        tokio::select! {
            msg = &mut done => {
                match msg? {
                    ClientMsg::Done => break,
                    _ => bail!("unexpected control message"),
                }
            }
            streams = conn.accept_bi() => {
                let (s, r) = streams?;
                tasks.spawn(serve_stream(
                    conn.clone(),
                    s,
                    r,
                    inv.share.clone(),
                    inv.progress.clone(),
                    inv.opts.limiter.clone(),
                ));
            }
            Some(res) = tasks.join_next(), if !tasks.is_empty() => {
                res??;
            }
        }
    }
    while let Some(res) = tasks.join_next().await {
        res??;
    }
    Ok(ConnOutcome::Completed)
}

async fn serve_stream(
    conn: Connection,
    mut send: SendStream,
    mut recv: RecvStream,
    share: Arc<LocalManifest>,
    progress: Arc<Progress>,
    limiter: Option<Arc<RateLimiter>>,
) -> Result<()> {
    let chunk_size = share.manifest.chunk_size as usize;
    let (req_tx, req_rx) = mpsc::channel::<ChunkRequest>(4);
    let (out_tx, mut out_rx) = mpsc::channel::<(ChunkHeader, Vec<u8>)>(PIPELINE_DEPTH);
    let (pool_tx, pool_rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(PIPELINE_DEPTH + 2);
    for _ in 0..PIPELINE_DEPTH + 1 {
        pool_tx.send(vec![0u8; chunk_size]).expect("pool");
    }

    let reader = async move {
        while let Some(req) = proto::read_msg::<_, ChunkRequest>(&mut recv, MAX_CONTROL_MSG).await?
        {
            if req_tx.send(req).await.is_err() {
                break;
            }
        }
        anyhow::Ok(())
    };

    let producer_share = share.clone();
    let producer =
        tokio::task::spawn_blocking(move || produce(producer_share, req_rx, out_tx, pool_rx));

    let writer = async move {
        while let Some((hdr, buf)) = out_rx.recv().await {
            send.write_all(&hdr.encode()).await?;
            let data = &buf[..hdr.len as usize];
            // Unlimited (the app's default): one write, as without a limiter.
            match limiter.as_ref().filter(|l| l.rate_bps() > 0) {
                None => send.write_all(data).await?,
                Some(l) => {
                    for piece in data.chunks(SLICE_BYTES) {
                        // A throttled wait must not outlive the connection.
                        tokio::select! {
                            _ = l.acquire(piece.len()) => {}
                            e = conn.closed() => bail!("connection closed: {e}"),
                        }
                        send.write_all(piece).await?;
                    }
                }
            }
            progress.add_bytes(hdr.len as u64);
            let _ = pool_tx.send(buf);
        }
        send.finish()?;
        anyhow::Ok(())
    };

    let (r, w, p) = tokio::join!(reader, writer, producer);
    p??;
    r?;
    w?;
    Ok(())
}

/// Blocking: reads requested chunks from disk, hashes them and hands them to the writer.
fn produce(
    share: Arc<LocalManifest>,
    mut req_rx: mpsc::Receiver<ChunkRequest>,
    out_tx: mpsc::Sender<(ChunkHeader, Vec<u8>)>,
    pool_rx: std::sync::mpsc::Receiver<Vec<u8>>,
) -> Result<()> {
    let m = &share.manifest;
    let mut open: Option<(u32, std::fs::File)> = None;
    while let Some(req) = req_rx.blocking_recv() {
        // Validate everything about the request: the peer only ever names manifest indices.
        let idx = req.file as usize;
        let entry = m
            .entries
            .get(idx)
            .ok_or_else(|| anyhow!("request for unknown file index"))?;
        if entry.kind != EntryKind::File {
            bail!("request for a directory entry");
        }
        let src = share.sources[idx]
            .as_ref()
            .ok_or_else(|| anyhow!("no source"))?;
        if req.count == 0 || req.count > MAX_REQUEST_CHUNKS {
            bail!("bad chunk count");
        }
        let end = req
            .first_chunk
            .checked_add(req.count as u64)
            .ok_or_else(|| anyhow!("overflow"))?;
        if end > m.chunk_count(entry.size) {
            bail!("chunk range out of bounds");
        }

        if open.as_ref().map(|(i, _)| *i) != Some(req.file) {
            open = std::fs::File::open(src).ok().map(|f| (req.file, f));
        }
        for chunk in req.first_chunk..end {
            let len = m.chunk_len(entry.size, chunk).expect("validated range");
            let mut buf = pool_rx.recv().map_err(|_| anyhow!("pool closed"))?;
            let mut hdr = ChunkHeader {
                status: ChunkStatus::Ok,
                file: req.file,
                chunk,
                len,
                hash: [0; 32],
            };
            match open.as_ref() {
                None => {
                    hdr.status = ChunkStatus::ReadError;
                    hdr.len = 0;
                }
                Some((_, f)) => {
                    let offset = chunk * m.chunk_size as u64;
                    let data = &mut buf[..len as usize];
                    match read_exact_at(f, data, offset) {
                        Ok(()) => {
                            // Detect modification during transfer: size and mtime must match the offer.
                            let unchanged = f
                                .metadata()
                                .map(|md| md.len() == entry.size && mtime_ms(&md) == entry.mtime_ms)
                                .unwrap_or(false);
                            if unchanged {
                                hdr.hash = *blake3::hash(data).as_bytes();
                            } else {
                                hdr.status = ChunkStatus::SourceChanged;
                                hdr.len = 0;
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                            hdr.status = ChunkStatus::SourceChanged;
                            hdr.len = 0;
                        }
                        Err(_) => {
                            hdr.status = ChunkStatus::ReadError;
                            hdr.len = 0;
                        }
                    }
                }
            }
            if out_tx.blocking_send((hdr, buf)).is_err() {
                return Ok(());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Both the accept loop and the push branch rely on this, including while an
    /// open invitation lets internet peers complete a handshake.
    #[test]
    fn only_local_addresses_may_push() {
        let from = |a: &str| local_source(&IncomingAddr::Ip(a.parse().unwrap()));
        for local in [
            "192.168.1.9:5",
            "10.0.0.2:5",
            "[fe80::1]:5",
            "[::ffff:192.168.1.9]:5",
        ] {
            assert!(from(local).is_some(), "{local}");
        }
        for public in ["8.8.8.8:5", "[2001:db8::1]:5", "[::ffff:8.8.8.8]:5"] {
            assert!(from(public).is_none(), "{public}");
        }
    }
}
