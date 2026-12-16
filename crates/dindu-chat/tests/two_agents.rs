//! Two agents in one process over loopback UDP, direct only (no relay): pairing,
//! messages, files (auto-accepted and accepted by hand), memory sync in both
//! directions, and a third device being refused.

use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use dindu_chat::{
    daemon,
    home::{EventBody, Home, InboxEvent, OutboxItem},
    memory::MemoryStore,
    pair,
    wire::{self, CHAT_ALPN, Request},
};
use dindu_core::{
    CancellationToken, SecretKey, identity,
    net::{self, NetConfig},
    ticket::Ticket,
};

const AUTO_ACCEPT_BYTES: u64 = 1024 * 1024;
const WAIT: Duration = Duration::from_secs(30);

fn free_port() -> u16 {
    std::net::UdpSocket::bind("0.0.0.0:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn net_cfg(port: u16) -> NetConfig {
    NetConfig {
        port,
        use_relays: false,
        ..Default::default()
    }
}

fn id_of(home: &Path) -> String {
    identity::load_or_create(&Home::at(home.to_path_buf()).unwrap().identity_path())
        .unwrap()
        .public()
        .to_string()
}

/// Polls `home`'s inbox until `pred` matches an event.
async fn wait_for(home: &Path, what: &str, pred: impl Fn(&InboxEvent) -> bool) -> InboxEvent {
    let home = Home::at(home.to_path_buf()).unwrap();
    let start = Instant::now();
    loop {
        if let Some(e) = home.inbox().unwrap().into_iter().find(&pred) {
            return e;
        }
        assert!(start.elapsed() < WAIT, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn wait_until(what: &str, cond: impl Fn() -> bool) {
    let start = Instant::now();
    while !cond() {
        assert!(start.elapsed() < WAIT, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn data(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| (i as u8).wrapping_mul(31).wrapping_add(seed))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn two_agents_chat_send_files_and_sync_memory() {
    let tmp = tempfile::tempdir().unwrap();
    let (dir_a, dir_b): (PathBuf, PathBuf) = (tmp.path().join("a"), tmp.path().join("b"));
    let (port_a, port_b) = (free_port(), free_port());

    // Pairing.
    let (code_tx, code_rx) = tokio::sync::oneshot::channel();
    let inviter = tokio::spawn({
        let dir_a = dir_a.clone();
        async move {
            let home = Home::at(dir_a).unwrap();
            pair::invite(
                &home,
                &net_cfg(port_a),
                Duration::from_secs(60),
                false,
                |code| code_tx.send(code.to_owned()).unwrap(),
            )
            .await
        }
    });
    let code = code_rx.await.unwrap();
    let home_b = Home::at(dir_b.clone()).unwrap();
    // A wrong code is refused and does not use up the invitation.
    let mut wrong = Ticket::decode(&code).unwrap();
    wrong.secret[0] ^= 1;
    let refused = pair::join(&home_b, &net_cfg(port_b), &wrong.encode(), false).await;
    assert!(
        format!("{:#}", refused.unwrap_err()).contains("wrong pairing code"),
        "a wrong secret must be refused by the inviter"
    );
    let peer_of_b = pair::join(&home_b, &net_cfg(port_b), &code, false)
        .await
        .unwrap();
    let peer_of_a = inviter.await.unwrap().unwrap();
    let (id_a, id_b) = (id_of(&dir_a), id_of(&dir_b));
    assert_eq!(peer_of_b.id().to_string(), id_a);
    assert_eq!(peer_of_a.id().to_string(), id_b);
    // Pairing again without --replace is refused.
    assert!(
        pair::join(&home_b, &net_cfg(port_b), &code, false)
            .await
            .is_err()
    );

    // Both daemons.
    let cancel = CancellationToken::new();
    let mut daemons = Vec::new();
    for (dir, port) in [(&dir_a, port_a), (&dir_b, port_b)] {
        let cfg = daemon::Config {
            net: net_cfg(port),
            auto_accept_bytes: AUTO_ACCEPT_BYTES,
        };
        let (home, cancel) = (Home::at(dir.clone()).unwrap(), cancel.clone());
        daemons.push(tokio::spawn(daemon::run(home, cfg, cancel)));
    }
    let home_a = Home::at(dir_a.clone()).unwrap();
    wait_until("both daemons connected", || {
        [&home_a, &home_b]
            .iter()
            .all(|h| h.load_status().unwrap().is_some_and(|s| s.connected))
    })
    .await;
    assert!(home_a.network_busy(), "the daemon holds the network lock");

    // A message each way.
    home_a
        .enqueue(&OutboxItem::Text {
            project: "proj".into(),
            text: "hello b\nsecond line".into(),
        })
        .unwrap();
    home_b
        .enqueue(&OutboxItem::Text {
            project: "general".into(),
            text: "hello a".into(),
        })
        .unwrap();
    let got = wait_for(&dir_b, "text at b", |e| {
        matches!(e.body, EventBody::Text { .. })
    })
    .await;
    assert_eq!(got.project, "proj");
    assert!(matches!(&got.body, EventBody::Text { text } if text == "hello b\nsecond line"));
    wait_for(
        &dir_a,
        "text at a",
        |e| matches!(&e.body, EventBody::Text { text } if text == "hello a"),
    )
    .await;

    // A small file is saved without asking; a large one waits for accept.
    let src = tmp.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    let (small, large) = (data(100_000, 1), data(2 * 1024 * 1024 + 7, 2));
    std::fs::write(src.join("notes.txt"), &small).unwrap();
    std::fs::write(src.join("big.bin"), &large).unwrap();
    home_a
        .enqueue(&OutboxItem::Files {
            project: "proj".into(),
            paths: vec![src.join("notes.txt")],
        })
        .unwrap();
    home_a
        .enqueue(&OutboxItem::Files {
            project: "proj".into(),
            paths: vec![src.join("big.bin")],
        })
        .unwrap();
    wait_for(&dir_b, "small file saved", |e| {
        matches!(e.body, EventBody::FilesSaved { .. })
    })
    .await;
    assert_eq!(
        std::fs::read(dir_b.join("files/proj/notes.txt")).unwrap(),
        small
    );
    let offer = wait_for(&dir_b, "large file offered", |e| {
        matches!(e.body, EventBody::FilesOffered { .. })
    })
    .await;
    assert!(!dir_b.join("files/proj/big.bin").exists());
    home_b
        .enqueue(&OutboxItem::AcceptOffer { offer: offer.seq })
        .unwrap();
    wait_until("large file saved", || {
        std::fs::read(dir_b.join("files/proj/big.bin")).is_ok_and(|b| b == large)
    })
    .await;
    wait_for(
        &dir_a,
        "delivery noted at a",
        |e| matches!(&e.body, EventBody::FilesDelivered { label } if label == "big.bin"),
    )
    .await;

    // Memory: A writes, B sees it; B changes it, A sees that; A deletes it.
    let (mem_a, mem_b) = (
        MemoryStore::new(home_a.projects_dir()),
        MemoryStore::new(home_b.projects_dir()),
    );
    mem_a
        .update("proj", |m| m.put("plan", "step 1", &id_a))
        .unwrap();
    wait_until("memory at b", || {
        mem_b
            .load("proj")
            .unwrap()
            .entries
            .get("plan")
            .is_some_and(|e| e.body == "step 1")
    })
    .await;
    assert_eq!(
        std::fs::read_to_string(dir_b.join("projects/proj/memory/plan.md")).unwrap(),
        "step 1"
    );
    wait_for(
        &dir_b,
        "memory event at b",
        |e| matches!(&e.body, EventBody::Memory { name, deleted: false } if name == "plan"),
    )
    .await;
    mem_b
        .update("proj", |m| m.put("plan", "step 2", &id_b))
        .unwrap();
    wait_until("memory back at a", || {
        mem_a.load("proj").unwrap().entries["plan"].body == "step 2"
    })
    .await;
    mem_a.update("proj", |m| m.remove("plan", &id_a)).unwrap();
    wait_until("delete at b", || {
        mem_b.load("proj").unwrap().entries["plan"].deleted
    })
    .await;
    assert!(!dir_b.join("projects/proj/memory/plan.md").exists());

    // A device that is not the paired peer cannot talk to A.
    let stranger = net::bind(SecretKey::generate(), &net_cfg(0)).await.unwrap();
    let a_addr = home_b.load_peer().unwrap().unwrap().addr;
    // The handshake succeeds (A cannot know who it is before), so a failed
    // request below can only come from the pinning check.
    let conn = stranger
        .connect(a_addr, CHAT_ALPN)
        .await
        .expect("a stranger's QUIC/TLS handshake completes");
    let refused = wire::request(
        &conn,
        &Request::Text {
            project: "proj".into(),
            text: "let me in".into(),
        },
    )
    .await;
    assert!(
        refused.is_err(),
        "a stranger's request must not be answered"
    );
    stranger.close().await;
    assert!(
        !home_a
            .inbox()
            .unwrap()
            .iter()
            .any(|e| { matches!(&e.body, EventBody::Text { text } if text == "let me in") })
    );

    cancel.cancel();
    for d in daemons {
        d.await.unwrap().unwrap();
    }
    assert_eq!(home_a.outbox_len().unwrap(), 0);
    assert_eq!(home_b.outbox_len().unwrap(), 0);
}
