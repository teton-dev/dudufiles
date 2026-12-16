//! Pairing: one agent shows a one-time code, the other joins with it, and each
//! stores the other's ID as its only peer.
//!
//! The code is a normal Dindufiles invitation (`ticket.rs`): the inviter's ID,
//! addresses and a 128-bit secret. TLS proves the inviter's identity to the
//! joiner (the ID is in the code); the secret proves to the inviter that the
//! joiner got the code. After that both sides pin each other's ID, and later
//! connections need no secret.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use dindu_core::{
    Endpoint, EndpointAddr, identity,
    net::{self, NetConfig},
    proto::{self, codes},
    send::{Server, ServerOptions},
    ticket::Ticket,
};
use iroh::endpoint::Connection;
use tokio::{sync::mpsc, time::timeout};
use tracing::warn;

use crate::{
    home::{Home, Peer, now_unix_ms},
    wire::{self, CHAT_ALPN, CHAT_VERSION, MAX_WIRE_MSG, Reply, Request},
};

/// Wrong codes tolerated before the pairing invitation is withdrawn.
const MAX_BAD_ATTEMPTS: u32 = 5;
const JOIN_TIMEOUT: Duration = Duration::from_secs(30);
/// How long the inviter waits for the joiner to close after it is told it paired.
const CLOSE_LINGER: Duration = Duration::from_secs(5);

fn check_unpaired(home: &Home, replace: bool) -> Result<()> {
    if !replace && let Some(peer) = home.load_peer()? {
        bail!(
            "already paired with {}; pass --replace to pair with someone else",
            peer.id()
        );
    }
    Ok(())
}

async fn bind(home: &Home, cfg: &NetConfig) -> Result<Endpoint> {
    let key = identity::load_or_create(&home.identity_path())?;
    let endpoint = net::bind(key, cfg).await?;
    net::wait_online(&endpoint, cfg).await;
    Ok(endpoint)
}

/// Shows a code through `show` and waits until someone joins with it or `ttl`
/// passes. Returns the new peer.
pub async fn invite(
    home: &Home,
    cfg: &NetConfig,
    ttl: Duration,
    replace: bool,
    show: impl FnOnce(&str),
) -> Result<Peer> {
    let _lock = home.lock_network()?;
    check_unpaired(home, replace)?;
    let endpoint = bind(home, cfg).await?;
    let ticket = Ticket::new(endpoint.addr(), ttl);
    ensure!(
        ticket.addr.ip_addrs().next().is_some() || ticket.addr.relay_urls().next().is_some(),
        "no usable network address found"
    );
    let server = Server::new(endpoint.clone(), ServerOptions::default());
    let (tx, mut results) = mpsc::unbounded_channel();
    let claimed = Arc::new(AtomicBool::new(false));
    let secret = ticket.secret;
    let my_addr = endpoint.addr();
    server.set_protocol_handler(
        CHAT_ALPN,
        Some(Arc::new(move |conn: Connection| {
            let (tx, claimed, my_addr) = (tx.clone(), claimed.clone(), my_addr.clone());
            tokio::spawn(async move {
                let _ = tx.send(answer_join(conn, secret, &claimed, my_addr).await);
            });
        })),
    );
    show(&ticket.to_string());

    let outcome = async {
        let mut bad = 0;
        loop {
            let result = timeout(ticket.remaining(), results.recv())
                .await
                .context("the pairing code expired before anyone joined")?
                .context("pairing stopped")?;
            match result {
                Ok(addr) => return Ok(addr),
                Err(e) => {
                    bad += 1;
                    warn!("pairing attempt failed: {e:#}");
                    if bad >= MAX_BAD_ATTEMPTS {
                        bail!("{bad} failed pairing attempts; the code is withdrawn");
                    }
                }
            }
        }
    }
    .await;
    server.set_protocol_handler(CHAT_ALPN, None);
    drop(server);
    endpoint.close().await;
    let peer = Peer {
        addr: outcome?,
        paired_unix_ms: now_unix_ms(),
    };
    home.save_peer(&peer)?;
    Ok(peer)
}

/// Inviter side of one pairing connection. Returns the joiner's address.
async fn answer_join(
    conn: Connection,
    secret: [u8; proto::SECRET_LEN],
    claimed: &AtomicBool,
    my_addr: EndpointAddr,
) -> Result<EndpointAddr> {
    let (mut send, mut recv) = conn.accept_bi().await?;
    let req: Request = proto::expect_msg(&mut recv, MAX_WIRE_MSG).await?;
    let Request::Pair {
        version,
        secret: presented,
        addr,
    } = req
    else {
        conn.close(codes::PROTOCOL.into(), b"expected Pair");
        bail!("expected a pairing request");
    };
    let refusal = if version != CHAT_VERSION {
        Some(format!("unsupported chat version {version}"))
    } else if !proto::ct_eq(&presented, &secret) {
        Some("wrong pairing code".to_owned())
    } else if addr.id != conn.remote_id() {
        Some("the address does not belong to the connecting device".to_owned())
    } else if claimed.swap(true, Ordering::AcqRel) {
        Some("this code was already used".to_owned())
    } else {
        None
    };
    let reply = match &refusal {
        Some(why) => Reply::Refused(why.clone()),
        None => Reply::Paired { addr: my_addr },
    };
    proto::write_msg(&mut send, &reply).await?;
    send.finish()?;
    let _ = timeout(CLOSE_LINGER, conn.closed()).await;
    if let Some(why) = refusal {
        bail!("{why}");
    }
    Ok(addr)
}

/// Joins with a code from [`invite`]. Returns the new peer.
pub async fn join(home: &Home, cfg: &NetConfig, code: &str, replace: bool) -> Result<Peer> {
    let _lock = home.lock_network()?;
    check_unpaired(home, replace)?;
    let ticket = Ticket::decode(code.trim())?;
    ensure!(!ticket.is_expired(), "this pairing code has expired");
    let endpoint = bind(home, cfg).await?;
    let result = async {
        let conn = timeout(
            JOIN_TIMEOUT,
            endpoint.connect(ticket.addr.clone(), CHAT_ALPN),
        )
        .await
        .context("timed out connecting to the other agent")?
        .context("could not connect to the other agent")?;
        let reply = wire::request(
            &conn,
            &Request::Pair {
                version: CHAT_VERSION,
                secret: ticket.secret,
                addr: endpoint.addr(),
            },
        )
        .await;
        conn.close(codes::OK.into(), b"paired");
        match reply? {
            // TLS already proved the inviter holds the ID in the code.
            Reply::Paired { addr } if addr.id == ticket.addr.id => Ok(addr),
            Reply::Paired { .. } => bail!("the other agent answered with a different ID"),
            Reply::Refused(why) => bail!("pairing refused: {why}"),
            other => bail!("unexpected reply {other:?}"),
        }
    }
    .await;
    endpoint.close().await;
    let peer = Peer {
        addr: result?,
        paired_unix_ms: now_unix_ms(),
    };
    home.save_peer(&peer)?;
    Ok(peer)
}
