//! The daemon: owns the endpoint, keeps a connection to the paired peer, sends
//! what the agent queued, records what arrives, and syncs shared memory.
//!
//! Two connections exist when both daemons run: each side dials the other and
//! sends only its own requests on the connection it dialed (`session`), and
//! answers the peer's requests on the connection it accepted (`serve_peer`). So
//! there is no "who dials" rule to break when one side's address goes stale.
//! Messages are delivered only while both daemons run; until then they wait in
//! the sender's outbox.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use dindu_core::{
    CancellationToken, Endpoint, Progress, human_bytes, identity,
    manifest::{self, DEFAULT_CHUNK_SIZE},
    net::{self, NetConfig, PathKind},
    proto::{self, codes},
    recv::{self, OfferSummary, ReceiveOptions},
    send::{SendOptions, SendOutcome, Server, ServerOptions},
    ticket::Ticket,
};
use iroh::endpoint::Connection;
use tokio::time::{MissedTickBehavior, interval, sleep, timeout};
use tracing::{info, warn};

use crate::{
    home::{
        EventBody, GENERAL_PROJECT, Home, Inbox, Offer, OutboxItem, Peer, SentRecord, SentWhat,
        Status, now_unix_ms,
    },
    memory::{DigestEntry, MemoryStore, check_name},
    wire::{
        self, CHAT_ALPN, CHAT_VERSION, MAX_TEXT_BYTES, MAX_WIRE_MSG, MEMORY_BATCH_BYTES, Reply,
        Request, clean_label,
    },
};

/// Files from the peer up to this size are saved without asking.
pub const DEFAULT_AUTO_ACCEPT_BYTES: u64 = 256 * 1024 * 1024;
/// How long a file offer stays fetchable.
const FILE_INVITE_TTL: Duration = Duration::from_secs(60 * 60);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const RECONNECT_MIN: Duration = Duration::from_secs(2);
const RECONNECT_MAX: Duration = Duration::from_secs(30);
const OUTBOX_POLL: Duration = Duration::from_millis(500);
const MEMORY_POLL: Duration = Duration::from_secs(2);
/// The sender has this long to present files after announcing them.
const FILES_OFFER_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone)]
pub struct Config {
    pub net: NetConfig,
    pub auto_accept_bytes: u64,
}

struct Daemon {
    home: Home,
    cfg: Config,
    endpoint: Endpoint,
    server: Server,
    inbox: Inbox,
    peer: Mutex<Peer>,
    my_id: String,
    status: Mutex<Status>,
}

/// Runs until `cancel` fires or the endpoint fails to start.
pub async fn run(home: Home, cfg: Config, cancel: CancellationToken) -> Result<()> {
    let _lock = home.lock_network()?;
    let peer = home.load_peer()?.context(
        "not paired yet: run `dindu-chat pair` on one side and `dindu-chat join <code>` on the other",
    )?;
    let key = identity::load_or_create(&home.identity_path())?;
    let endpoint = net::bind(key, &cfg.net).await?;
    net::wait_online(&endpoint, &cfg.net).await;
    let my_id = endpoint.id().to_string();
    info!(me = %endpoint.id().fmt_short(), peer = %peer.id().fmt_short(), "chat daemon started");
    let status = Status {
        my_id: my_id.clone(),
        peer_id: peer.id().to_string(),
        ..Default::default()
    };
    let d = Arc::new(Daemon {
        inbox: home.open_inbox()?,
        server: Server::new(endpoint.clone(), ServerOptions::default()),
        home,
        cfg,
        endpoint: endpoint.clone(),
        peer: Mutex::new(peer),
        my_id,
        status: Mutex::new(status),
    });
    d.publish_status(|_| {});
    // Weak: the server (owned by the daemon) holds the handler.
    let weak: Weak<Daemon> = Arc::downgrade(&d);
    d.server.set_protocol_handler(
        CHAT_ALPN,
        Some(Arc::new(move |conn| {
            if let Some(d) = weak.upgrade() {
                tokio::spawn(d.serve_peer(conn));
            }
        })),
    );
    tokio::select! {
        _ = d.clone().dial_loop() => {}
        _ = cancel.cancelled() => {}
    }
    d.server.set_protocol_handler(CHAT_ALPN, None);
    d.publish_status(|s| {
        s.connected = false;
        s.path = None;
        s.last_error = Some("daemon stopped".into());
    });
    endpoint.close().await;
    Ok(())
}

impl Daemon {
    fn peer(&self) -> Peer {
        self.peer.lock().unwrap().clone()
    }

    fn publish_status(&self, change: impl FnOnce(&mut Status)) {
        let mut status = self.status.lock().unwrap();
        let before = status.clone();
        change(&mut status);
        if *status == before && status.updated_unix_ms != 0 {
            return;
        }
        status.updated_unix_ms = now_unix_ms();
        if let Err(e) = self.home.save_status(&status) {
            warn!("could not save status: {e:#}");
        }
    }

    fn notify(&self, project: &str, body: EventBody) {
        if let Err(e) = self.inbox.push(project, body) {
            warn!("could not write to the inbox: {e:#}");
        }
    }

    /// Keeps a connection to the peer for our own requests, forever.
    async fn dial_loop(self: Arc<Self>) {
        let mut backoff = RECONNECT_MIN;
        loop {
            let addr = self.peer().addr;
            let error = match timeout(CONNECT_TIMEOUT, self.endpoint.connect(addr, CHAT_ALPN)).await
            {
                Err(_) => "timed out connecting to the peer".to_owned(),
                Ok(Err(e)) => format!("could not connect to the peer: {e:#}"),
                Ok(Ok(conn)) => {
                    backoff = RECONNECT_MIN;
                    let err = self.session(&conn).await.unwrap_err();
                    conn.close(codes::OK.into(), b"bye");
                    format!("connection lost: {err:#}")
                }
            };
            info!("{error}");
            self.publish_status(|s| {
                s.connected = false;
                s.path = None;
                s.last_error = Some(error);
            });
            sleep(backoff).await;
            backoff = (backoff * 2).min(RECONNECT_MAX);
        }
    }

    /// Sends our requests on a connection we dialed until it fails.
    async fn session(self: &Arc<Self>, conn: &Connection) -> Result<()> {
        let hello = Request::Hello {
            version: CHAT_VERSION,
            addr: self.endpoint.addr(),
        };
        if let Err(why) = wire::request_ok(conn, &hello).await? {
            bail!("the peer refused the connection: {why}");
        }
        let mut path = net::path_kind(conn).0;
        self.publish_status(|s| {
            s.connected = true;
            s.path = Some(path.to_string());
            s.last_error = None;
        });
        // Digests the peer already has, per project, on this connection.
        let mut synced: HashMap<String, Vec<DigestEntry>> = HashMap::new();
        let mut outbox_tick = interval(OUTBOX_POLL);
        let mut memory_tick = interval(MEMORY_POLL);
        outbox_tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        memory_tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = conn.closed() => bail!("closed by the peer"),
                _ = outbox_tick.tick() => {
                    self.flush_outbox(conn).await?;
                    let now = net::path_kind(conn).0;
                    if now != path && now != PathKind::Unknown {
                        path = now;
                        self.publish_status(|s| s.path = Some(path.to_string()));
                    }
                }
                _ = memory_tick.tick() => self.push_memory(conn, &mut synced).await?,
            }
        }
    }

    /// Sends queued items in order. A network error leaves the item queued for
    /// the next connection; a refusal drops it and tells the agent.
    async fn flush_outbox(self: &Arc<Self>, conn: &Connection) -> Result<()> {
        let home = self.home.root().to_path_buf();
        let items = blocking(move || Home::at(home)?.outbox()).await?;
        for (path, item) in items {
            match item {
                OutboxItem::Text { project, text } => {
                    let req = Request::Text {
                        project: project.clone(),
                        text: text.clone(),
                    };
                    match wire::request_ok(conn, &req).await? {
                        Ok(()) => self.record_sent(&project, SentWhat::Text { text }),
                        Err(why) => self.notify(
                            &project,
                            EventBody::SendFailed {
                                what: "message".into(),
                                error: why,
                            },
                        ),
                    }
                }
                OutboxItem::Files { project, paths } => {
                    self.offer_files(conn, &project, paths).await?
                }
                OutboxItem::AcceptOffer { offer } => self.accept_offer(offer),
            }
            std::fs::remove_file(&path)
                .with_context(|| format!("could not remove {}", path.display()))?;
        }
        Ok(())
    }

    fn record_sent(&self, project: &str, what: SentWhat) {
        let record = SentRecord {
            at_unix_ms: now_unix_ms(),
            project: project.to_owned(),
            what,
        };
        if let Err(e) = self.home.append_sent(&record) {
            warn!("could not record a sent item: {e:#}");
        }
    }

    /// Opens an invitation for `paths` and tells the peer to fetch it.
    async fn offer_files(
        self: &Arc<Self>,
        conn: &Connection,
        project: &str,
        paths: Vec<PathBuf>,
    ) -> Result<()> {
        let label = clean_label(
            &paths
                .iter()
                .map(|p| {
                    p.file_name().map_or_else(
                        || p.display().to_string(),
                        |n| n.to_string_lossy().into_owned(),
                    )
                })
                .collect::<Vec<_>>()
                .join(", "),
        );
        let fail = |error: String| {
            self.notify(
                project,
                EventBody::SendFailed {
                    what: format!("files {label}"),
                    error,
                },
            )
        };
        let built = blocking(move || Ok(manifest::build(&paths, DEFAULT_CHUNK_SIZE)?)).await;
        let share = match built {
            Ok(share) if !share.manifest.entries.is_empty() => share,
            Ok(_) => {
                fail("nothing to send (missing, or only links)".into());
                return Ok(());
            }
            Err(e) => {
                fail(format!("{e:#}"));
                return Ok(());
            }
        };
        let total_bytes = share.manifest.total_bytes()?;
        let ticket = Ticket::new(self.endpoint.addr(), FILE_INVITE_TTL);
        // Registered before the peer hears of it, so its connection is expected.
        let serving = tokio::spawn({
            let (d, ticket, project, label) = (
                self.clone(),
                ticket.clone(),
                project.to_owned(),
                label.clone(),
            );
            async move {
                let r = d
                    .server
                    .serve(
                        Arc::new(share),
                        &ticket,
                        SendOptions::default(),
                        Arc::new(Progress::default()),
                        None,
                    )
                    .await;
                let body = match r {
                    Ok(SendOutcome::Completed { .. }) => EventBody::FilesDelivered { label },
                    Ok(SendOutcome::Declined { .. }) => EventBody::SendFailed {
                        what: format!("files {label}"),
                        error: "the peer declined them".into(),
                    },
                    Err(e) => EventBody::SendFailed {
                        what: format!("files {label}"),
                        error: format!("{e:#}"),
                    },
                };
                d.notify(&project, body);
            }
        });
        let req = Request::Files {
            project: project.to_owned(),
            label: label.clone(),
            total_bytes,
            secret: ticket.secret,
            expires_unix: ticket.expires_unix,
        };
        match wire::request_ok(conn, &req).await {
            Ok(Ok(())) => {
                self.record_sent(project, SentWhat::Files { label, total_bytes });
                Ok(())
            }
            Ok(Err(why)) => {
                serving.abort();
                fail(why);
                Ok(())
            }
            Err(e) => {
                // Withdraws the invitation; the item stays queued and gets a new one.
                serving.abort();
                Err(e)
            }
        }
    }

    fn accept_offer(self: &Arc<Self>, id: u64) {
        let offer = match self.home.take_offer(id) {
            Ok(o) => o,
            Err(e) => {
                return self.notify(
                    GENERAL_PROJECT,
                    EventBody::FilesFailed {
                        label: format!("offer #{id}"),
                        error: format!("{e:#}"),
                    },
                );
            }
        };
        match Ticket::decode(&offer.ticket) {
            Ok(ticket) if !ticket.is_expired() => {
                tokio::spawn(self.clone().fetch_files(
                    ticket,
                    offer.project,
                    offer.label,
                    offer.total_bytes,
                ));
            }
            Ok(_) => self.notify(
                &offer.project,
                EventBody::FilesFailed {
                    label: offer.label,
                    error: "the offer expired; ask the peer to send it again".into(),
                },
            ),
            Err(e) => self.notify(
                &offer.project,
                EventBody::FilesFailed {
                    label: offer.label,
                    error: format!("{e:#}"),
                },
            ),
        }
    }

    /// Downloads an offer into `files/<project>/` with the normal receiver:
    /// sanitized names, no overwrites, verified chunks, Mark of the Web.
    async fn fetch_files(
        self: Arc<Self>,
        ticket: Ticket,
        project: String,
        label: String,
        limit: u64,
    ) {
        let dest = self.home.files_dir(&project);
        let result = async {
            std::fs::create_dir_all(&dest)
                .with_context(|| format!("could not create {}", dest.display()))?;
            let opts = ReceiveOptions {
                offer_timeout: Some(FILES_OFFER_TIMEOUT),
                ..ReceiveOptions::new(&dest)
            };
            recv::receive(
                &self.endpoint,
                &ticket,
                opts,
                Arc::new(Progress::default()),
                CancellationToken::new(),
                // What arrives may not exceed what was announced and allowed.
                async move |offer: OfferSummary| offer.total_bytes <= limit,
            )
            .await
        }
        .await;
        let body = match result {
            Ok(r) if r.accepted => EventBody::FilesSaved {
                paths: r.files_written,
                bytes: r.bytes,
            },
            Ok(_) => EventBody::FilesFailed {
                label,
                error: format!("declined: larger than the {} announced", human_bytes(limit)),
            },
            Err(e) => EventBody::FilesFailed {
                label,
                error: format!("{e:#}"),
            },
        };
        self.notify(&project, body);
    }

    /// Offers the peer every project whose memory changed since it last synced
    /// on this connection, then sends the entries it asks for.
    async fn push_memory(
        self: &Arc<Self>,
        conn: &Connection,
        synced: &mut HashMap<String, Vec<DigestEntry>>,
    ) -> Result<()> {
        let root = self.home.projects_dir();
        let snapshot = blocking(move || {
            let store = MemoryStore::new(root);
            store
                .projects()?
                .into_iter()
                .map(|p| Ok((store.load(&p)?, p)))
                .collect::<Result<Vec<_>>>()
        })
        .await?;
        for (memory, project) in snapshot {
            let digest = memory.digest();
            if synced.get(&project) == Some(&digest) {
                continue;
            }
            let req = Request::MemoryDigest {
                project: project.clone(),
                entries: digest.clone(),
            };
            let wanted = match wire::request(conn, &req).await? {
                Reply::Want(names) => names,
                Reply::Refused(why) => {
                    warn!(project, "the peer refused memory sync: {why}");
                    synced.insert(project, digest);
                    continue;
                }
                other => bail!("unexpected reply {other:?}"),
            };
            let mut batch = Vec::new();
            let mut batch_bytes = 0;
            for name in wanted {
                let Some(entry) = memory.entries.get(&name) else {
                    continue;
                };
                if batch_bytes + entry.body.len() > MEMORY_BATCH_BYTES && !batch.is_empty() {
                    self.send_entries(conn, &project, std::mem::take(&mut batch))
                        .await?;
                    batch_bytes = 0;
                }
                batch_bytes += entry.body.len();
                batch.push((name, entry.clone()));
            }
            if !batch.is_empty() {
                self.send_entries(conn, &project, batch).await?;
            }
            synced.insert(project, digest);
        }
        Ok(())
    }

    async fn send_entries(
        &self,
        conn: &Connection,
        project: &str,
        entries: Vec<(String, crate::memory::Entry)>,
    ) -> Result<()> {
        let req = Request::MemoryEntries {
            project: project.to_owned(),
            entries,
        };
        if let Err(why) = wire::request_ok(conn, &req).await? {
            warn!(project, "the peer refused memory entries: {why}");
        }
        Ok(())
    }

    /// Answers the peer's requests on a connection it dialed.
    async fn serve_peer(self: Arc<Self>, conn: Connection) {
        let peer = self.peer().id();
        if conn.remote_id() != peer {
            warn!(from = %conn.remote_id().fmt_short(), "refused a chat connection from an unpaired device");
            conn.close(codes::REJECTED.into(), b"not paired");
            return;
        }
        info!("peer connected");
        loop {
            let Ok((mut send, mut recv)) = conn.accept_bi().await else {
                break;
            };
            let req = match proto::expect_msg::<_, Request>(&mut recv, MAX_WIRE_MSG).await {
                Ok(r) => r,
                Err(e) => {
                    warn!("bad request from the peer: {e}");
                    conn.close(codes::PROTOCOL.into(), b"bad request");
                    break;
                }
            };
            let reply = self
                .handle(req)
                .await
                .unwrap_or_else(|e| Reply::Refused(format!("{e:#}")));
            if proto::write_msg(&mut send, &reply).await.is_err() || send.finish().is_err() {
                break;
            }
        }
        info!("peer disconnected");
    }

    async fn handle(self: &Arc<Self>, req: Request) -> Result<Reply> {
        match req {
            Request::Pair { .. } => bail!("already paired"),
            Request::Hello { version, addr } => {
                ensure!(
                    version == CHAT_VERSION,
                    "unsupported chat version {version}"
                );
                let mut peer = self.peer();
                ensure!(
                    addr.id == peer.id(),
                    "the address belongs to another device"
                );
                if peer.addr != addr {
                    peer.addr = addr;
                    self.home.save_peer(&peer)?;
                    *self.peer.lock().unwrap() = peer;
                }
            }
            Request::Text { project, text } => {
                check_name("project", &project)?;
                ensure!(
                    text.len() <= MAX_TEXT_BYTES,
                    "message over {MAX_TEXT_BYTES} bytes"
                );
                self.notify(&project, EventBody::Text { text });
            }
            Request::Files {
                project,
                label,
                total_bytes,
                secret,
                expires_unix,
            } => {
                check_name("project", &project)?;
                let label = clean_label(&label);
                let ticket = Ticket {
                    addr: self.peer().addr,
                    secret,
                    expires_unix,
                };
                if total_bytes <= self.cfg.auto_accept_bytes {
                    tokio::spawn(
                        self.clone()
                            .fetch_files(ticket, project, label, total_bytes),
                    );
                } else {
                    let offer = Offer {
                        project: project.clone(),
                        label: label.clone(),
                        total_bytes,
                        ticket: ticket.encode(),
                    };
                    let id = self
                        .inbox
                        .push(&project, EventBody::FilesOffered { label, total_bytes })?;
                    self.home.save_offer(id, &offer)?;
                }
            }
            Request::MemoryDigest { project, entries } => {
                check_name("project", &project)?;
                let store = MemoryStore::new(self.home.projects_dir());
                let memory = blocking(move || store.load(&project)).await?;
                return Ok(Reply::Want(memory.wanted(&entries)));
            }
            Request::MemoryEntries { project, entries } => {
                let store = MemoryStore::new(self.home.projects_dir());
                let (me, peer) = (self.my_id.clone(), self.peer().id().to_string());
                let p = project.clone();
                let changed =
                    blocking(move || store.update(&p, |m| m.merge_from_peer(entries, &me, &peer)))
                        .await?;
                for (name, deleted) in changed {
                    self.notify(&project, EventBody::Memory { name, deleted });
                }
            }
        }
        Ok(Reply::Ok)
    }
}

/// Runs filesystem work off the async executor.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> Result<T> + Send + 'static) -> Result<T> {
    tokio::task::spawn_blocking(f).await?
}
