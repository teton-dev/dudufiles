//! Sender: serves one invitation to one authorized receiver.
//!
//! Data path per stream: request reader (async) → blocking disk reader that
//! hashes each chunk → async QUIC writer. All channels and buffer pools are
//! bounded, so memory use is `streams × (PIPELINE_DEPTH+1) × chunk_size`.

use std::{sync::Arc, time::Duration};

use anyhow::{Context, Result, anyhow, bail};
use iroh::{
    Endpoint, EndpointId,
    endpoint::{Connection, RecvStream, SendStream},
};
use tokio::{sync::mpsc, task::JoinSet, time::timeout};
use tracing::{debug, info, warn};

use crate::{
    PIPELINE_DEPTH, Progress,
    fsutil::read_exact_at,
    manifest::{EntryKind, LocalManifest, mtime_ms},
    net::{PathKind, path_kind},
    proto::{
        self, ChunkHeader, ChunkRequest, ChunkStatus, ClientMsg, MAX_CONTROL_MSG,
        MAX_REQUEST_CHUNKS, RejectReason, ServerMsg, codes,
    },
    ticket::Ticket,
};

const HELLO_TIMEOUT: Duration = Duration::from_secs(15);
const DECISION_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const REJECT_LINGER: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy)]
pub struct SendOptions {
    /// Abort the invitation after this many bad-secret attempts.
    pub max_bad_attempts: u32,
}

impl Default for SendOptions {
    fn default() -> Self {
        Self {
            max_bad_attempts: 5,
        }
    }
}

#[derive(Debug, Clone)]
pub enum SendEvent {
    Connected {
        peer: EndpointId,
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
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendOutcome {
    Completed { peer: EndpointId },
    Declined { peer: EndpointId },
}

enum ConnOutcome {
    Completed,
    Declined,
    Rejected(RejectReason),
}

/// Serves `share` under `ticket` until one receiver completes or declines.
pub async fn serve_once(
    endpoint: &Endpoint,
    share: Arc<LocalManifest>,
    ticket: &Ticket,
    opts: SendOptions,
    progress: Arc<Progress>,
    events: Option<mpsc::UnboundedSender<SendEvent>>,
) -> Result<SendOutcome> {
    let emit = |e: SendEvent| {
        if let Some(tx) = &events {
            let _ = tx.send(e);
        }
    };
    progress.set_totals(
        share.manifest.total_bytes()?,
        share.manifest.file_count() as u64,
    );
    let mut bad = 0u32;
    loop {
        // Stop listening as soon as the invitation expires, not just at the
        // next connection attempt.
        let incoming = match timeout(ticket.remaining(), endpoint.accept()).await {
            Err(_) => bail!("invitation expired"),
            Ok(incoming) => incoming.ok_or_else(|| anyhow!("endpoint closed"))?,
        };
        let conn = match incoming.accept() {
            Ok(connecting) => match connecting.await {
                Ok(c) => c,
                Err(e) => {
                    emit(SendEvent::ConnectionFailed {
                        error: e.to_string(),
                    });
                    continue;
                }
            },
            Err(e) => {
                debug!("incoming refused: {e}");
                continue;
            }
        };
        let peer = conn.remote_id();
        // Each attempt starts from zero; an earlier interrupted attempt must not
        // inflate progress past 100%.
        progress.restart();
        emit(SendEvent::Connected {
            peer,
            path: path_kind(&conn).0,
        });
        match handle_conn(&conn, &share, ticket, &progress).await {
            Ok(ConnOutcome::Completed) => {
                conn.close(codes::OK.into(), b"done");
                return Ok(SendOutcome::Completed { peer });
            }
            Ok(ConnOutcome::Declined) => {
                emit(SendEvent::Declined { peer });
                conn.close(codes::OK.into(), b"declined");
                return Ok(SendOutcome::Declined { peer });
            }
            Ok(ConnOutcome::Rejected(reason)) => {
                emit(SendEvent::Rejected {
                    peer,
                    reason: reason.clone(),
                });
                // The receiver closes the connection once it has read the Reject;
                // wait for that (bounded) so the message is not lost by closing early.
                let _ = timeout(REJECT_LINGER, conn.closed()).await;
                conn.close(codes::REJECTED.into(), b"rejected");
                match reason {
                    RejectReason::BadSecret => {
                        bad += 1;
                        warn!(peer = %peer.fmt_short(), attempts = bad, "bad invitation secret");
                        if bad >= opts.max_bad_attempts {
                            bail!("too many failed attempts; invitation revoked");
                        }
                    }
                    RejectReason::Expired => bail!("invitation expired"),
                    _ => {}
                }
            }
            Err(e) => {
                warn!(peer = %peer.fmt_short(), "connection failed: {e:#}");
                emit(SendEvent::ConnectionFailed {
                    error: format!("{e:#}"),
                });
                conn.close(codes::PROTOCOL.into(), b"error");
            }
        }
    }
}

async fn handle_conn(
    conn: &Connection,
    share: &Arc<LocalManifest>,
    ticket: &Ticket,
    progress: &Arc<Progress>,
) -> Result<ConnOutcome> {
    let (mut cs, mut cr) = timeout(HELLO_TIMEOUT, conn.accept_bi())
        .await
        .context("hello timeout")??;
    let hello: ClientMsg = timeout(HELLO_TIMEOUT, proto::expect_msg(&mut cr, MAX_CONTROL_MSG))
        .await
        .context("hello timeout")??;
    let ClientMsg::Hello { version, secret } = hello else {
        bail!("expected Hello")
    };

    let reject = if version != proto::PROTOCOL_VERSION {
        Some(RejectReason::Version)
    } else if !proto::ct_eq(&secret, &ticket.secret) {
        Some(RejectReason::BadSecret)
    } else if ticket.is_expired() {
        Some(RejectReason::Expired)
    } else {
        None
    };
    if let Some(reason) = reject {
        proto::write_msg(&mut cs, &ServerMsg::Reject(reason.clone())).await?;
        let _ = cs.finish();
        return Ok(ConnOutcome::Rejected(reason));
    }

    proto::write_msg(&mut cs, &ServerMsg::Offer(share.manifest.clone())).await?;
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
                tasks.spawn(serve_stream(s, r, share.clone(), progress.clone()));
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
    mut send: SendStream,
    mut recv: RecvStream,
    share: Arc<LocalManifest>,
    progress: Arc<Progress>,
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
            if hdr.len > 0 {
                send.write_all(&buf[..hdr.len as usize]).await?;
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
