//! In-process integration tests: two real iroh endpoints over loopback UDP.

use std::{
    net::{Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use dindu_core::{
    CancellationToken, Endpoint, EndpointAddr, Progress, SecretKey,
    discovery::{self, DiscoveryConfig, PeerTable},
    fsutil::ConflictPolicy,
    manifest::{self, Entry, EntryKind, Manifest},
    net::{self, NetConfig},
    proto::{self, ClientMsg, PushReply, ServerMsg},
    rate::{MIN_RATE_BPS, RateLimiter},
    recv::{self, ReceiveOptions},
    send::{self, SendOptions, SendOutcome},
    ticket::Ticket,
};
use iroh::endpoint::{QuicTransportConfig, presets};

async fn endpoint() -> Endpoint {
    net::bind(SecretKey::generate(), &NetConfig::default())
        .await
        .unwrap()
}

fn loopback_addr(ep: &Endpoint) -> EndpointAddr {
    let port = ep
        .bound_sockets()
        .into_iter()
        .find(|s| s.is_ipv4())
        .expect("ipv4 socket")
        .port();
    EndpointAddr::new(ep.id()).with_ip_addr(SocketAddr::from((Ipv4Addr::LOCALHOST, port)))
}

fn write_pattern(path: &Path, len: u64, seed: u8) {
    use std::io::Write;
    let mut f = std::io::BufWriter::new(std::fs::File::create(path).unwrap());
    let mut x = seed as u64 | 1;
    let mut left = len;
    let mut buf = vec![0u8; 64 * 1024];
    while left > 0 {
        for b in buf.iter_mut() {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            *b = x as u8;
        }
        let n = left.min(buf.len() as u64) as usize;
        f.write_all(&buf[..n]).unwrap();
        left -= n as u64;
    }
}

fn hash_file(p: &Path) -> blake3::Hash {
    let mut h = blake3::Hasher::new();
    h.update_reader(std::fs::File::open(p).unwrap()).unwrap();
    h.finalize()
}

fn has_motw(p: &Path) -> bool {
    let mut s = p.as_os_str().to_owned();
    s.push(":Zone.Identifier");
    std::fs::read_to_string(PathBuf::from(s))
        .map(|c| c.contains("ZoneId=3"))
        .unwrap_or(false)
}

fn no_part_files(dir: &Path) -> bool {
    fn walk(d: &Path) -> bool {
        std::fs::read_dir(d).unwrap().all(|e| {
            let e = e.unwrap();
            let p = e.path();
            if p.is_dir() {
                walk(&p)
            } else {
                !p.to_string_lossy().ends_with(".dindu-part")
            }
        })
    }
    walk(dir)
}

struct Pair {
    sender: Endpoint,
    receiver: Endpoint,
    ticket: Ticket,
}

async fn pair(ttl: Duration) -> Pair {
    let sender = endpoint().await;
    let receiver = endpoint().await;
    let ticket = Ticket::new(loopback_addr(&sender), ttl);
    Pair {
        sender,
        receiver,
        ticket,
    }
}

async fn run(
    p: &Pair,
    share: Vec<PathBuf>,
    chunk: u32,
    opts: ReceiveOptions,
    approve: bool,
) -> (
    anyhow::Result<SendOutcome>,
    anyhow::Result<recv::ReceiveReport>,
) {
    let lm = Arc::new(manifest::build(&share, chunk).unwrap());
    let s = send::serve_once(
        &p.sender,
        lm,
        &p.ticket,
        SendOptions::default(),
        Arc::new(Progress::default()),
        None,
    );
    let r = recv::receive(
        &p.receiver,
        &p.ticket,
        opts,
        Arc::new(Progress::default()),
        CancellationToken::new(),
        async move |_| approve,
    );
    let (s, r) = tokio::join!(tokio::time::timeout(Duration::from_secs(60), s), r);
    (s.expect("sender timed out"), r)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn directory_transfer_roundtrip() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("src").join("Photos 📷");
    std::fs::create_dir_all(src.join("nested").join("deeper")).unwrap();
    std::fs::create_dir_all(src.join("empty dir")).unwrap();
    write_pattern(&src.join("big.bin"), 3 * 1024 * 1024 + 12345, 1); // multi-chunk, odd tail
    write_pattern(&src.join("nested").join("日本語.txt"), 70_000, 2);
    write_pattern(
        &src.join("nested").join("deeper").join("exact.bin"),
        64 * 1024 * 4,
        3,
    );
    std::fs::write(src.join("zero.txt"), b"").unwrap();
    let solo = tmp.path().join("src").join("solo.dat");
    write_pattern(&solo, 1, 4);

    let dest = tmp.path().join("dest");
    let p = pair(Duration::from_secs(60)).await;
    let mut opts = ReceiveOptions::new(&dest);
    opts.batch_chunks = 3;
    opts.streams = 3;
    let (s, r) = run(&p, vec![src.clone(), solo.clone()], 64 * 1024, opts, true).await;
    assert!(matches!(s.unwrap(), SendOutcome::Completed { .. }));
    let report = r.unwrap();
    assert!(report.accepted);
    assert_eq!(report.sender, p.sender.id());
    assert_eq!(report.files_written.len(), 5);

    let out = dest.join("Photos 📷");
    for rel in [
        "big.bin",
        "nested/日本語.txt",
        "nested/deeper/exact.bin",
        "zero.txt",
    ] {
        let a = src.join(rel);
        let b = out.join(rel);
        assert_eq!(hash_file(&a), hash_file(&b), "{rel}");
        assert!(has_motw(&b), "MOTW missing on {rel}");
        // mtime preserved (ms precision)
        let ma = std::fs::metadata(&a).unwrap().modified().unwrap();
        let mb = std::fs::metadata(&b).unwrap().modified().unwrap();
        let diff = if ma > mb {
            ma.duration_since(mb)
        } else {
            mb.duration_since(ma)
        }
        .unwrap();
        assert!(
            diff < Duration::from_millis(2),
            "{rel} mtime differs by {diff:?}"
        );
    }
    assert_eq!(hash_file(&solo), hash_file(&dest.join("solo.dat")));
    assert!(out.join("empty dir").is_dir());
    assert!(no_part_files(&dest));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn never_overwrites_existing_files() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("report.txt");
    std::fs::write(&src, b"new contents").unwrap();
    let dest = tmp.path().join("dest");
    std::fs::create_dir_all(&dest).unwrap();
    std::fs::write(dest.join("report.txt"), b"precious").unwrap();

    // Rename (default)
    let p = pair(Duration::from_secs(60)).await;
    let (s, r) = run(
        &p,
        vec![src.clone()],
        manifest::DEFAULT_CHUNK_SIZE,
        ReceiveOptions::new(&dest),
        true,
    )
    .await;
    s.unwrap();
    r.unwrap();
    assert_eq!(std::fs::read(dest.join("report.txt")).unwrap(), b"precious");
    assert_eq!(
        std::fs::read(dest.join("report (1).txt")).unwrap(),
        b"new contents"
    );

    // Skip
    let p = pair(Duration::from_secs(60)).await;
    let mut o = ReceiveOptions::new(&dest);
    o.conflict = ConflictPolicy::Skip;
    let (s, r) = run(&p, vec![src.clone()], manifest::DEFAULT_CHUNK_SIZE, o, true).await;
    s.unwrap();
    let rep = r.unwrap();
    assert_eq!(rep.skipped.len(), 1);
    assert!(!dest.join("report (2).txt").exists());

    // Fail
    let p = pair(Duration::from_secs(60)).await;
    let mut o = ReceiveOptions::new(&dest);
    o.conflict = ConflictPolicy::Fail;
    let lm = Arc::new(
        manifest::build(std::slice::from_ref(&src), manifest::DEFAULT_CHUNK_SIZE).unwrap(),
    );
    let sender = p.sender.clone();
    let ticket = p.ticket.clone();
    let st = tokio::spawn(async move {
        send::serve_once(
            &sender,
            lm,
            &ticket,
            SendOptions::default(),
            Arc::new(Progress::default()),
            None,
        )
        .await
    });
    let r = recv::receive(
        &p.receiver,
        &p.ticket,
        o,
        Arc::new(Progress::default()),
        CancellationToken::new(),
        async |_| true,
    )
    .await;
    assert!(r.is_err());
    st.abort();
    assert_eq!(std::fs::read(dest.join("report.txt")).unwrap(), b"precious");
}

#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn download_that_cannot_fit_writes_nothing_and_keeps_the_invitation() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("huge.bin");
    std::fs::write(&src, b"x").unwrap();
    let mut share = manifest::build(&[src], 1024 * 1024).unwrap();
    share.manifest.entries[0].size = 1 << 60; // more than any drive holds
    let p = pair(Duration::from_secs(60)).await;
    let (events, mut sender_events) = tokio::sync::mpsc::unbounded_channel();
    let serving = tokio::spawn({
        let (sender, ticket) = (p.sender.clone(), p.ticket.clone());
        async move {
            send::serve_once(
                &sender,
                Arc::new(share),
                &ticket,
                SendOptions::default(),
                Arc::new(Progress::default()),
                Some(events),
            )
            .await
        }
    });
    let dest = tmp.path().join("dest");
    let attempt = async |approve: bool| {
        recv::receive(
            &p.receiver,
            &p.ticket,
            ReceiveOptions::new(&dest),
            Arc::new(Progress::default()),
            CancellationToken::new(),
            async move |_| approve,
        )
        .await
    };

    let err = attempt(true).await.unwrap_err();
    assert!(err.is::<recv::InsufficientSpace>(), "{err:#}");
    assert!(!dest.exists(), "nothing may be created");

    // The sender sees a lost connection, not a refusal: the code still works.
    loop {
        let event = tokio::time::timeout(Duration::from_secs(30), sender_events.recv())
            .await
            .expect("sender never noticed")
            .expect("invitation ended");
        if matches!(event, send::SendEvent::ConnectionFailed { .. }) {
            break;
        }
    }
    assert!(!attempt(false).await.unwrap().accepted);
    assert!(matches!(
        serving.await.unwrap().unwrap(),
        SendOutcome::Declined { .. }
    ));
}

/// A destination Windows (or our own junction check) refuses is reported with
/// the folder named, and does not use up the one-time invitation.
#[cfg(windows)]
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unwritable_destination_names_the_folder_and_keeps_the_invitation() {
    let tmp = tempfile::tempdir().unwrap();
    let pack = tmp.path().join("pack");
    std::fs::create_dir_all(&pack).unwrap();
    std::fs::write(pack.join("f.txt"), b"contents").unwrap();
    let blocked = tmp.path().join("blocked");
    let outside = tmp.path().join("outside");
    std::fs::create_dir_all(&blocked).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    // The offered folder "pack" would land on a junction: refused.
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(blocked.join("pack"))
        .arg(&outside)
        .output()
        .unwrap();
    assert!(made.status.success(), "mklink failed");

    let p = pair(Duration::from_secs(60)).await;
    let lm = Arc::new(manifest::build(&[pack], manifest::DEFAULT_CHUNK_SIZE).unwrap());
    let (events, mut sender_events) = tokio::sync::mpsc::unbounded_channel();
    let serving = tokio::spawn({
        let (sender, ticket) = (p.sender.clone(), p.ticket.clone());
        async move {
            send::serve_once(
                &sender,
                lm,
                &ticket,
                SendOptions::default(),
                Arc::new(Progress::default()),
                Some(events),
            )
            .await
        }
    });
    let attempt = async |dest: &Path| {
        recv::receive(
            &p.receiver,
            &p.ticket,
            ReceiveOptions::new(dest),
            Arc::new(Progress::default()),
            CancellationToken::new(),
            async |_| true,
        )
        .await
    };

    let err = format!("{:#}", attempt(&blocked).await.unwrap_err());
    assert!(
        err.contains("Windows refused access to") && err.contains("blocked"),
        "{err}"
    );
    assert!(std::fs::read_dir(&outside).unwrap().next().is_none());

    // The sender sees a lost connection, not a refusal, so the code still works
    // for a folder that can take the files.
    loop {
        let event = tokio::time::timeout(Duration::from_secs(30), sender_events.recv())
            .await
            .expect("sender never noticed")
            .expect("invitation ended");
        if matches!(event, send::SendEvent::ConnectionFailed { .. }) {
            break;
        }
    }
    let good = tmp.path().join("good");
    attempt(&good).await.unwrap();
    assert_eq!(
        std::fs::read(good.join("pack").join("f.txt")).unwrap(),
        b"contents"
    );
    assert!(matches!(
        serving.await.unwrap().unwrap(),
        SendOutcome::Completed { .. }
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn decline_writes_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("a.bin");
    write_pattern(&src, 1000, 9);
    let dest = tmp.path().join("dest");
    let p = pair(Duration::from_secs(60)).await;
    let (s, r) = run(
        &p,
        vec![src],
        manifest::DEFAULT_CHUNK_SIZE,
        ReceiveOptions::new(&dest),
        false,
    )
    .await;
    assert!(matches!(s.unwrap(), SendOutcome::Declined { .. }));
    assert!(!r.unwrap().accepted);
    assert!(!dest.exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wrong_secret_rejected_and_revoked_after_limit() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("a.bin");
    write_pattern(&src, 1000, 9);
    let p = pair(Duration::from_secs(60)).await;
    let lm = Arc::new(manifest::build(&[src], manifest::DEFAULT_CHUNK_SIZE).unwrap());
    let sender = p.sender.clone();
    let ticket = p.ticket.clone();
    let st = tokio::spawn(async move {
        let server = send::Server::new(
            sender,
            send::ServerOptions {
                max_bad_attempts: 3,
                ..Default::default()
            },
        );
        server
            .serve(
                lm,
                &ticket,
                SendOptions::default(),
                Arc::new(Progress::default()),
                None,
            )
            .await
    });
    let mut forged = p.ticket.clone();
    forged.secret[0] ^= 0xff;
    for _ in 0..3 {
        let dest = tmp.path().join("dest");
        let r = recv::receive(
            &p.receiver,
            &forged,
            ReceiveOptions::new(&dest),
            Arc::new(Progress::default()),
            CancellationToken::new(),
            async |_| true,
        )
        .await;
        let err = format!("{:#}", r.unwrap_err());
        assert!(
            err.contains("BadSecret") || err.contains("closed") || err.contains("connect"),
            "{err}"
        );
        assert!(!dest.exists());
    }
    let res = tokio::time::timeout(Duration::from_secs(10), st)
        .await
        .unwrap()
        .unwrap();
    assert!(format!("{:#}", res.unwrap_err()).contains("revoked"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn expired_ticket_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("a.bin");
    write_pattern(&src, 10, 9);
    let lm = Arc::new(
        manifest::build(std::slice::from_ref(&src), manifest::DEFAULT_CHUNK_SIZE).unwrap(),
    );

    // Already expired: the sender refuses to serve at all.
    let mut p = pair(Duration::from_secs(60)).await;
    p.ticket.expires_unix = 1;
    let r = send::serve_once(
        &p.sender,
        lm.clone(),
        &p.ticket,
        SendOptions::default(),
        Arc::new(Progress::default()),
        None,
    )
    .await;
    assert!(format!("{:#}", r.unwrap_err()).contains("expired"));

    // Expires while waiting: the sender stops listening at the deadline.
    let p = pair(Duration::from_secs(2)).await;
    let started = std::time::Instant::now();
    let r = tokio::time::timeout(
        Duration::from_secs(10),
        send::serve_once(
            &p.sender,
            lm,
            &p.ticket,
            SendOptions::default(),
            Arc::new(Progress::default()),
            None,
        ),
    )
    .await
    .expect("sender must stop listening when the invitation expires");
    assert!(format!("{:#}", r.unwrap_err()).contains("expired"));
    assert!(started.elapsed() <= Duration::from_secs(4));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn wrong_peer_identity_fails_tls() {
    let p = pair(Duration::from_secs(60)).await;
    // Same address, different claimed identity: TLS must fail (MITM protection).
    let mut t = p.ticket.clone();
    let real = loopback_addr(&p.sender);
    t.addr = EndpointAddr::from_parts(SecretKey::generate().public(), real.addrs.clone());
    let accept = {
        let s = p.sender.clone();
        tokio::spawn(async move {
            if let Some(inc) = s.accept().await {
                let _ = inc.accept().map(|c| async {
                    let _ = c.await;
                });
            }
        })
    };
    let tmp = tempfile::tempdir().unwrap();
    let r = tokio::time::timeout(
        Duration::from_secs(20),
        recv::receive(
            &p.receiver,
            &t,
            ReceiveOptions::new(tmp.path()),
            Arc::new(Progress::default()),
            CancellationToken::new(),
            async |_| true,
        ),
    )
    .await;
    assert!(
        matches!(r, Err(_) | Ok(Err(_))),
        "connection with wrong identity must not succeed"
    );
    accept.abort();
}

/// A malicious sender that offers a hand-crafted manifest.
async fn malicious_offer(
    manifest: Manifest,
) -> (anyhow::Result<recv::ReceiveReport>, tempfile::TempDir) {
    let p = pair(Duration::from_secs(60)).await;
    let sender = p.sender.clone();
    let srv = tokio::spawn(async move {
        let conn = sender
            .accept()
            .await
            .unwrap()
            .accept()
            .unwrap()
            .await
            .unwrap();
        let (mut s, mut r) = conn.accept_bi().await.unwrap();
        let _: ClientMsg = proto::expect_msg(&mut r, proto::MAX_CONTROL_MSG)
            .await
            .unwrap();
        proto::write_msg(&mut s, &ServerMsg::Offer(manifest))
            .await
            .unwrap();
        let _ = conn.closed().await;
    });
    let tmp = tempfile::tempdir().unwrap();
    let dest = tmp.path().join("inbox");
    let r = recv::receive(
        &p.receiver,
        &p.ticket,
        ReceiveOptions::new(&dest),
        Arc::new(Progress::default()),
        CancellationToken::new(),
        async |_| true,
    )
    .await;
    srv.abort();
    (r, tmp)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn malicious_manifests_rejected() {
    let f = |path: &[&str]| Entry {
        path: path.iter().map(|s| s.to_string()).collect(),
        kind: EntryKind::File,
        size: 5,
        mtime_ms: None,
    };
    let cases = vec![
        vec![f(&["..", "evil.txt"])],
        vec![f(&["C:", "Windows", "evil.dll"])],
        vec![f(&["ok.txt:hidden"])],
        vec![f(&["CON"])],
        vec![f(&["a"]), f(&["A"])],
        vec![
            Entry {
                path: vec!["huge".into()],
                kind: EntryKind::File,
                size: u64::MAX,
                mtime_ms: None,
            },
            f(&["b"]),
        ],
    ];
    for entries in cases {
        let (r, tmp) = malicious_offer(Manifest {
            chunk_size: manifest::DEFAULT_CHUNK_SIZE,
            entries,
        })
        .await;
        assert!(format!("{:#}", r.unwrap_err()).contains("invalid manifest"));
        assert!(!tmp.path().join("inbox").exists(), "nothing may be written");
        assert!(!tmp.path().join("evil.txt").exists());
    }
}

/// A sender whose chunk does not match its hash (or is otherwise tampered) must
/// never produce a finalized file, and the partial file must be removed.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn corrupted_chunk_is_never_finalized() {
    use dindu_core::proto::{CHUNK_HEADER_LEN, ChunkHeader, ChunkRequest, ChunkStatus};
    let p = pair(Duration::from_secs(60)).await;
    let sender = p.sender.clone();
    let srv = tokio::spawn(async move {
        let conn = sender
            .accept()
            .await
            .unwrap()
            .accept()
            .unwrap()
            .await
            .unwrap();
        let (mut cs, mut cr) = conn.accept_bi().await.unwrap();
        let _: ClientMsg = proto::expect_msg(&mut cr, proto::MAX_CONTROL_MSG)
            .await
            .unwrap();
        let entry = Entry {
            path: vec!["victim.bin".into()],
            kind: EntryKind::File,
            size: 100,
            mtime_ms: None,
        };
        proto::write_msg(
            &mut cs,
            &ServerMsg::Offer(Manifest {
                chunk_size: manifest::DEFAULT_CHUNK_SIZE,
                entries: vec![entry],
            }),
        )
        .await
        .unwrap();
        let accept: ClientMsg = proto::expect_msg(&mut cr, proto::MAX_CONTROL_MSG)
            .await
            .unwrap();
        assert_eq!(accept, ClientMsg::Accept);
        // Workers that find the queue empty close their stream immediately;
        // serve the first stream that actually carries a request.
        let (mut ds, req) = loop {
            let (ds, mut dr) = conn.accept_bi().await.unwrap();
            if let Some(req) = proto::read_msg::<_, ChunkRequest>(&mut dr, proto::MAX_CONTROL_MSG)
                .await
                .unwrap()
            {
                break (ds, req);
            }
        };
        let data = [0xAAu8; 100];
        let mut hash = *blake3::hash(&data).as_bytes();
        hash[0] ^= 1; // tamper
        let hdr = ChunkHeader {
            status: ChunkStatus::Ok,
            file: req.file,
            chunk: 0,
            len: 100,
            hash,
        };
        let enc: [u8; CHUNK_HEADER_LEN] = hdr.encode();
        ds.write_all(&enc).await.unwrap();
        ds.write_all(&data).await.unwrap();
        let _ = conn.closed().await;
    });
    let tmp = tempfile::tempdir().unwrap();
    let dest = tmp.path().join("inbox");
    let r = recv::receive(
        &p.receiver,
        &p.ticket,
        ReceiveOptions::new(&dest),
        Arc::new(Progress::default()),
        CancellationToken::new(),
        async |_| true,
    )
    .await;
    srv.abort();
    let err = format!("{:#}", r.unwrap_err());
    assert!(err.contains("integrity"), "{err}");
    assert!(
        !dest.join("victim.bin").exists(),
        "corrupt file must not be finalized"
    );
    assert!(no_part_files(&dest), "partial file must be cleaned up");
}

/// Cancelling mid-transfer stops all writers, removes partial files, finalizes
/// nothing further and reports `Cancelled` (not a generic failure).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_mid_transfer_cleans_up() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("big.bin");
    write_pattern(&src, 256 * 1024 * 1024, 5);
    let dest = tmp.path().join("dest");
    let p = pair(Duration::from_secs(60)).await;
    let lm = Arc::new(manifest::build(std::slice::from_ref(&src), 64 * 1024).unwrap());
    let sender = p.sender.clone();
    let ticket = p.ticket.clone();
    let st = tokio::spawn(async move {
        send::serve_once(
            &sender,
            lm,
            &ticket,
            SendOptions::default(),
            Arc::new(Progress::default()),
            None,
        )
        .await
    });
    let progress = Arc::new(Progress::default());
    let cancel = CancellationToken::new();
    let watcher = {
        let (progress, cancel) = (progress.clone(), cancel.clone());
        tokio::spawn(async move {
            while progress.bytes.load(std::sync::atomic::Ordering::Relaxed) == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            cancel.cancel();
        })
    };
    let mut opts = ReceiveOptions::new(&dest);
    opts.streams = 4;
    let r = tokio::time::timeout(
        Duration::from_secs(60),
        recv::receive(
            &p.receiver,
            &p.ticket,
            opts,
            progress.clone(),
            cancel,
            async |_| true,
        ),
    )
    .await
    .expect("cancel must not hang");
    watcher.await.unwrap();
    let err = r.unwrap_err();
    assert!(
        err.is::<dindu_core::Cancelled>(),
        "expected Cancelled, got {err:#}"
    );
    let done = progress.bytes.load(std::sync::atomic::Ordering::Relaxed);
    assert!(
        done < 256 * 1024 * 1024,
        "cancel landed after completion; test proves nothing"
    );
    assert!(no_part_files(&dest), "partial files must be removed");
    assert!(!dest.join("big.bin").exists());
    st.abort();
}

/// A receiver that drops mid-transfer and reconnects with the same (still valid)
/// ticket must complete, and the sender's counters must describe only the
/// successful attempt (never more than 100%).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn reconnect_after_interrupted_attempt_resets_sender_progress() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("big.bin");
    let size = 64 * 1024 * 1024u64;
    write_pattern(&src, size, 6);
    let p = pair(Duration::from_secs(60)).await;
    let lm = Arc::new(manifest::build(std::slice::from_ref(&src), 64 * 1024).unwrap());
    let send_progress = Arc::new(Progress::default());
    let st = {
        let (sender, ticket, sp) = (p.sender.clone(), p.ticket.clone(), send_progress.clone());
        tokio::spawn(async move {
            send::serve_once(&sender, lm, &ticket, SendOptions::default(), sp, None).await
        })
    };

    // Attempt 1: cancelled once data flows.
    let recv_progress = Arc::new(Progress::default());
    let cancel = CancellationToken::new();
    let watcher = {
        let (rp, c) = (recv_progress.clone(), cancel.clone());
        tokio::spawn(async move {
            while rp.bytes.load(std::sync::atomic::Ordering::Relaxed) == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            c.cancel();
        })
    };
    let r1 = recv::receive(
        &p.receiver,
        &p.ticket,
        ReceiveOptions::new(tmp.path().join("d1")),
        recv_progress,
        cancel,
        async |_| true,
    )
    .await;
    watcher.await.unwrap();
    assert!(r1.unwrap_err().is::<dindu_core::Cancelled>());

    // Attempt 2: same ticket, completes.
    let r2 = recv::receive(
        &p.receiver,
        &p.ticket,
        ReceiveOptions::new(tmp.path().join("d2")),
        Arc::new(Progress::default()),
        CancellationToken::new(),
        async |_| true,
    )
    .await;
    r2.unwrap();
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(30), st)
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
        SendOutcome::Completed { .. }
    ));
    let (bytes, total, files, total_files) = send_progress.snapshot();
    assert_eq!(total, size);
    assert_eq!(bytes, size, "sender progress must restart per connection");
    assert!(files <= total_files);
    assert_eq!(
        hash_file(&src),
        hash_file(&tmp.path().join("d2").join("big.bin"))
    );
}

/// > 4 GiB file (sparse source). Slow: run with `cargo test -- --ignored`.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[ignore]
async fn file_larger_than_4gib() {
    let tmp = tempfile::tempdir_in(std::env::var("DINDU_TEST_DIR").unwrap_or_else(|_| ".".into()))
        .unwrap();
    let src = tmp.path().join("big.img");
    let size = (4u64 << 30) + 4097;
    {
        let f = std::fs::File::create(&src).unwrap();
        f.set_len(size).unwrap();
        use std::os::windows::fs::FileExt;
        f.seek_write(b"head", 0).unwrap();
        f.seek_write(b"tail", size - 4).unwrap();
        f.seek_write(b"past4g", 1u64 << 32).unwrap();
    }
    let dest = tmp.path().join("dest");
    let p = pair(Duration::from_secs(600)).await;
    let lm = Arc::new(
        manifest::build(std::slice::from_ref(&src), manifest::DEFAULT_CHUNK_SIZE).unwrap(),
    );
    let s = send::serve_once(
        &p.sender,
        lm,
        &p.ticket,
        SendOptions::default(),
        Arc::new(Progress::default()),
        None,
    );
    let r = recv::receive(
        &p.receiver,
        &p.ticket,
        ReceiveOptions::new(&dest),
        Arc::new(Progress::default()),
        CancellationToken::new(),
        async |_| true,
    );
    let (s, r) = tokio::join!(s, r);
    s.unwrap();
    r.unwrap();
    let out = dest.join("big.img");
    assert_eq!(std::fs::metadata(&out).unwrap().len(), size);
    assert_eq!(hash_file(&src), hash_file(&out));
}

/// Receives `ticket` on `ep` into `dest`, approving the offer. Owns its inputs so
/// it can be spawned.
async fn receive_owned(
    ep: Endpoint,
    ticket: Ticket,
    opts: ReceiveOptions,
    progress: Arc<Progress>,
    cancel: CancellationToken,
) -> anyhow::Result<recv::ReceiveReport> {
    recv::receive(&ep, &ticket, opts, progress, cancel, async |_| true).await
}

fn limiter(bps: u64) -> Option<Arc<RateLimiter>> {
    Some(Arc::new(RateLimiter::new(bps)))
}

/// Several invitations on one endpoint are served at the same time, and a
/// wrong secret in between does not disturb them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_invitations_on_one_endpoint() {
    let tmp = tempfile::tempdir().unwrap();
    let p = pair(Duration::from_secs(60)).await;
    let server = Arc::new(send::Server::new(p.sender.clone(), Default::default()));
    let mut senders = Vec::new();
    let mut tickets = Vec::new();
    for i in 0..3u8 {
        let src = tmp.path().join(format!("src{i}.bin"));
        write_pattern(&src, 8 * 1024 * 1024 + i as u64, 20 + i);
        let lm = Arc::new(manifest::build(&[src], 256 * 1024).unwrap());
        let ticket = Ticket::new(loopback_addr(&p.sender), Duration::from_secs(60));
        tickets.push(ticket.clone());
        let server = server.clone();
        senders.push(tokio::spawn(async move {
            server
                .serve(
                    lm,
                    &ticket,
                    SendOptions::default(),
                    Arc::new(Progress::default()),
                    None,
                )
                .await
        }));
    }
    tokio::time::sleep(Duration::from_millis(100)).await;

    let mut forged = tickets[0].clone();
    forged.secret[0] ^= 0xff;
    let bad = tokio::spawn(receive_owned(
        p.receiver.clone(),
        forged,
        ReceiveOptions::new(tmp.path().join("bad")),
        Arc::new(Progress::default()),
        CancellationToken::new(),
    ));
    // Each receive from its own endpoint (separate devices), all at once.
    let mut receivers = Vec::new();
    let progresses: Vec<_> = (0..3).map(|_| Arc::new(Progress::default())).collect();
    for (i, t) in tickets.iter().enumerate() {
        let mut opts = ReceiveOptions::new(tmp.path().join(format!("d{i}")));
        opts.limiter = limiter(8 << 20); // ~1 s each, so the transfers overlap
        receivers.push(tokio::spawn(receive_owned(
            endpoint().await,
            t.clone(),
            opts,
            progresses[i].clone(),
            CancellationToken::new(),
        )));
    }
    // Prove overlap: at some point every transfer has moved data while none is done.
    let mut overlapped = false;
    for _ in 0..400 {
        let started = progresses
            .iter()
            .all(|p| p.bytes.load(std::sync::atomic::Ordering::Relaxed) > 0);
        let any_done = receivers.iter().any(|h| h.is_finished());
        if started && !any_done {
            overlapped = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(overlapped, "transfers did not run concurrently");

    assert!(format!("{:#}", bad.await.unwrap().unwrap_err()).contains("BadSecret"));
    for r in receivers {
        r.await.unwrap().unwrap();
    }
    for (i, s) in senders.into_iter().enumerate() {
        let outcome = tokio::time::timeout(Duration::from_secs(30), s)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert!(matches!(outcome, SendOutcome::Completed { .. }));
        let name = format!("src{i}.bin");
        assert_eq!(
            hash_file(&tmp.path().join(&name)),
            hash_file(&tmp.path().join(format!("d{i}")).join(&name))
        );
    }
}

/// While one receiver is being served, a second connection presenting the same
/// invitation is refused as Busy; the first transfer is unaffected.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn second_receiver_with_same_invitation_is_busy() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("a.bin");
    write_pattern(&src, 16 * 1024 * 1024, 31);
    let p = pair(Duration::from_secs(60)).await;
    let lm = Arc::new(manifest::build(std::slice::from_ref(&src), 256 * 1024).unwrap());
    let st = {
        let (ep, t) = (p.sender.clone(), p.ticket.clone());
        // Slow the transfer (~2 s) so the second attempt surely overlaps it.
        let opts = SendOptions {
            limiter: limiter(8 << 20),
        };
        tokio::spawn(async move {
            send::serve_once(&ep, lm, &t, opts, Arc::new(Progress::default()), None).await
        })
    };
    let first_progress = Arc::new(Progress::default());
    let first = tokio::spawn(receive_owned(
        p.receiver.clone(),
        p.ticket.clone(),
        ReceiveOptions::new(tmp.path().join("d1")),
        first_progress.clone(),
        CancellationToken::new(),
    ));
    while first_progress
        .bytes
        .load(std::sync::atomic::Ordering::Relaxed)
        == 0
    {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let second = receive_owned(
        endpoint().await,
        p.ticket.clone(),
        ReceiveOptions::new(tmp.path().join("d2")),
        Arc::new(Progress::default()),
        CancellationToken::new(),
    )
    .await;
    assert!(format!("{:#}", second.unwrap_err()).contains("Busy"));
    assert!(!tmp.path().join("d2").exists());
    assert!(
        !first.is_finished(),
        "first transfer ended before the Busy check; test proves nothing"
    );
    first.await.unwrap().unwrap();
    assert!(matches!(
        st.await.unwrap().unwrap(),
        SendOutcome::Completed { .. }
    ));
    assert_eq!(
        hash_file(&src),
        hash_file(&tmp.path().join("d1").join("a.bin"))
    );
}

/// With no invitation open, the sender refuses connections outright.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn no_open_invitation_refuses_connections() {
    let p = pair(Duration::from_secs(60)).await;
    let _server = send::Server::new(p.sender.clone(), Default::default());
    let tmp = tempfile::tempdir().unwrap();
    let r = tokio::time::timeout(
        Duration::from_secs(20),
        receive_owned(
            p.receiver.clone(),
            p.ticket.clone(),
            ReceiveOptions::new(tmp.path().join("d")),
            Arc::new(Progress::default()),
            CancellationToken::new(),
        ),
    )
    .await
    .expect("refusal must be prompt");
    assert!(r.is_err());
    assert!(!tmp.path().join("d").exists());
}

async fn limited_transfer(sender_side: bool) {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("a.bin");
    // Larger than the 32 MiB QUIC receive window, so a receiver-side limit
    // cannot be hidden by buffering.
    let size = 48 * 1024 * 1024u64;
    write_pattern(&src, size, 41);
    let p = pair(Duration::from_secs(60)).await;
    let lm = Arc::new(manifest::build(std::slice::from_ref(&src), 1024 * 1024).unwrap());
    let rate = 16u64 << 20; // 16 MiB/s → ~3 s
    let sopts = SendOptions {
        limiter: if sender_side { limiter(rate) } else { None },
    };
    let mut ropts = ReceiveOptions::new(tmp.path().join("d"));
    if !sender_side {
        ropts.limiter = limiter(rate);
    }
    let started = std::time::Instant::now();
    let s = send::serve_once(
        &p.sender,
        lm,
        &p.ticket,
        sopts,
        Arc::new(Progress::default()),
        None,
    );
    let r = receive_owned(
        p.receiver.clone(),
        p.ticket.clone(),
        ropts,
        Arc::new(Progress::default()),
        CancellationToken::new(),
    );
    let (s, r) = tokio::join!(s, r);
    s.unwrap();
    r.unwrap();
    let secs = started.elapsed().as_secs_f64();
    assert!(secs >= 2.6, "48 MiB at 16 MiB/s finished in {secs:.2}s");
    assert!(secs < 20.0, "too slow: {secs:.2}s");
    assert_eq!(
        hash_file(&src),
        hash_file(&tmp.path().join("d").join("a.bin"))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sender_side_limit_is_enforced() {
    limited_transfer(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn receiver_side_limit_is_enforced() {
    limited_transfer(false).await;
}

/// Cancelling a throttled receive returns promptly (limiter waits are not
/// uncancellable sleeps) and leaves no partial files.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cancel_during_throttled_receive_is_prompt() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("a.bin");
    write_pattern(&src, 64 * 1024 * 1024, 51);
    let dest = tmp.path().join("d");
    let p = pair(Duration::from_secs(60)).await;
    let lm = Arc::new(manifest::build(std::slice::from_ref(&src), 1024 * 1024).unwrap());
    let st = {
        let (ep, t) = (p.sender.clone(), p.ticket.clone());
        tokio::spawn(async move {
            send::serve_once(
                &ep,
                lm,
                &t,
                SendOptions::default(),
                Arc::new(Progress::default()),
                None,
            )
            .await
        })
    };
    let mut opts = ReceiveOptions::new(&dest);
    // The minimum rate: with 4 streams each slice waits seconds.
    opts.limiter = limiter(MIN_RATE_BPS);
    let progress = Arc::new(Progress::default());
    let cancel = CancellationToken::new();
    let watcher = {
        let (pr, c) = (progress.clone(), cancel.clone());
        tokio::spawn(async move {
            // Totals are set once the offer is accepted; at 16 KiB/s the first
            // 1 MiB chunk would take a minute, so cancel while slices are waiting.
            while pr.total_bytes.load(std::sync::atomic::Ordering::Relaxed) == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
            c.cancel();
            std::time::Instant::now()
        })
    };
    let r = tokio::time::timeout(
        Duration::from_secs(60),
        recv::receive(&p.receiver, &p.ticket, opts, progress, cancel, async |_| {
            true
        }),
    )
    .await
    .expect("throttled receive must not hang");
    let cancelled_at = watcher.await.unwrap();
    assert!(r.unwrap_err().is::<dindu_core::Cancelled>());
    assert!(
        cancelled_at.elapsed() < Duration::from_secs(3),
        "cancel took {:?}",
        cancelled_at.elapsed()
    );
    assert!(no_part_files(&dest));
    st.abort();
}

/// Reaching the bad-secret limit while a transfer is running revokes nothing that
/// is in use: the running transfer completes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn bad_secrets_do_not_interrupt_a_running_transfer() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("a.bin");
    write_pattern(&src, 16 * 1024 * 1024, 61);
    let p = pair(Duration::from_secs(60)).await;
    let lm = Arc::new(manifest::build(std::slice::from_ref(&src), 256 * 1024).unwrap());
    let st = {
        let (ep, t) = (p.sender.clone(), p.ticket.clone());
        tokio::spawn(async move {
            let server = send::Server::new(
                ep,
                send::ServerOptions {
                    max_bad_attempts: 2,
                    ..Default::default()
                },
            );
            // ~2 s, so the bad attempts land mid-transfer.
            let opts = SendOptions {
                limiter: limiter(8 << 20),
            };
            server
                .serve(lm, &t, opts, Arc::new(Progress::default()), None)
                .await
        })
    };
    let progress = Arc::new(Progress::default());
    let good = tokio::spawn(receive_owned(
        p.receiver.clone(),
        p.ticket.clone(),
        ReceiveOptions::new(tmp.path().join("d")),
        progress.clone(),
        CancellationToken::new(),
    ));
    while progress.bytes.load(std::sync::atomic::Ordering::Relaxed) == 0 {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    let mut forged = p.ticket.clone();
    forged.secret[0] ^= 0xff;
    for _ in 0..3 {
        let r = receive_owned(
            endpoint().await,
            forged.clone(),
            ReceiveOptions::new(tmp.path().join("bad")),
            Arc::new(Progress::default()),
            CancellationToken::new(),
        )
        .await;
        assert!(format!("{:#}", r.unwrap_err()).contains("BadSecret"));
    }
    assert!(
        !good.is_finished(),
        "transfer ended before the bad attempts; test proves nothing"
    );
    good.await.unwrap().unwrap();
    assert!(matches!(
        st.await.unwrap().unwrap(),
        SendOutcome::Completed { .. }
    ));
    assert_eq!(
        hash_file(&src),
        hash_file(&tmp.path().join("d").join("a.bin"))
    );
}

/// The fifth bad secret revokes the invitations that are waiting. They are
/// ended only once the Reject has been delivered, so a receiver arriving in
/// between must be refused at once, not served and then cut off.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn receiver_arriving_during_a_revocation_is_refused_not_cut_off() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("a.bin");
    write_pattern(&src, 1000, 71);
    let p = pair(Duration::from_secs(60)).await;
    let lm = Arc::new(manifest::build(&[src], manifest::DEFAULT_CHUNK_SIZE).unwrap());
    let st = {
        let (ep, t) = (p.sender.clone(), p.ticket.clone());
        tokio::spawn(async move {
            let server = send::Server::new(
                ep,
                send::ServerOptions {
                    max_bad_attempts: 1,
                    ..Default::default()
                },
            );
            server
                .serve(
                    lm,
                    &t,
                    SendOptions::default(),
                    Arc::new(Progress::default()),
                    None,
                )
                .await
        })
    };
    // A guesser that reads the Reject but keeps the connection open, which
    // holds the sender in its linger while the invitation is being revoked.
    let guesser = endpoint().await;
    let conn = guesser
        .connect(p.ticket.addr.clone(), proto::ALPN)
        .await
        .unwrap();
    let (mut s, mut r) = conn.open_bi().await.unwrap();
    let mut forged = p.ticket.secret;
    forged[0] ^= 0xff;
    proto::write_msg(
        &mut s,
        &ClientMsg::Hello {
            version: proto::PROTOCOL_VERSION,
            secret: forged,
        },
    )
    .await
    .unwrap();
    let reply: ServerMsg = proto::expect_msg(&mut r, proto::MAX_CONTROL_MSG)
        .await
        .unwrap();
    assert!(matches!(reply, ServerMsg::Reject(_)));

    let dest = tmp.path().join("dest");
    let late = tokio::time::timeout(
        Duration::from_secs(3),
        receive_owned(
            p.receiver.clone(),
            p.ticket.clone(),
            ReceiveOptions::new(&dest),
            Arc::new(Progress::default()),
            CancellationToken::new(),
        ),
    )
    .await
    .expect("the late receiver must be refused promptly, not left waiting");
    assert!(
        format!("{:#}", late.unwrap_err()).contains("rejected"),
        "late receiver was not rejected"
    );
    assert!(!dest.exists());

    drop(conn);
    let res = tokio::time::timeout(Duration::from_secs(10), st)
        .await
        .unwrap()
        .unwrap();
    assert!(format!("{:#}", res.unwrap_err()).contains("revoked"));
}

/// Through n0's public relay: the ticket carries only the relay URL (no IP
/// addresses), so the connection must start relayed. Needs internet access:
/// `cargo test -p dindu-core --test transfer via_public_relay -- --ignored`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore]
async fn transfer_via_public_relay() {
    let cfg = NetConfig {
        use_relays: true,
        ..Default::default()
    };
    let sender = net::bind(SecretKey::generate(), &cfg).await.unwrap();
    let receiver = net::bind(SecretKey::generate(), &cfg).await.unwrap();
    assert!(net::wait_online(&sender, &cfg).await, "relay unreachable");
    assert!(net::wait_online(&receiver, &cfg).await, "relay unreachable");
    let full = sender.addr();
    let relay = full
        .relay_urls()
        .next()
        .expect("ticket address has a relay")
        .clone();
    let mut ticket = Ticket::new(full.clone(), Duration::from_secs(120));
    ticket.addr = EndpointAddr::new(full.id).with_relay_url(relay.clone());
    assert_eq!(ticket.addr.ip_addrs().count(), 0);
    // The ticket still fits comfortably in the size limit.
    assert!(Ticket::decode(&ticket.encode()).is_ok());

    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("a.bin");
    write_pattern(&src, 4 * 1024 * 1024, 71);
    let lm = Arc::new(manifest::build(std::slice::from_ref(&src), 256 * 1024).unwrap());
    let st = {
        let (ep, t) = (sender.clone(), ticket.clone());
        tokio::spawn(async move {
            send::serve_once(
                &ep,
                lm,
                &t,
                SendOptions::default(),
                Arc::new(Progress::default()),
                None,
            )
            .await
        })
    };
    let (path_tx, mut path_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut opts = ReceiveOptions::new(tmp.path().join("d"));
    opts.path_events = Some(path_tx);
    let first_path = Arc::new(std::sync::Mutex::new(None));
    let report = {
        let fp = first_path.clone();
        recv::receive(
            &receiver,
            &ticket,
            opts,
            Arc::new(Progress::default()),
            CancellationToken::new(),
            async move |s| {
                *fp.lock().unwrap() = Some(s.path);
                // Give hole punching a moment so the upgrade is observable.
                tokio::time::sleep(Duration::from_secs(3)).await;
                true
            },
        )
        .await
        .unwrap()
    };
    let mut changes = Vec::new();
    while let Ok(p) = path_rx.try_recv() {
        changes.push(p);
    }
    eprintln!(
        "relay {relay}: first path {:?}, changes {changes:?}, final {:?}",
        first_path.lock().unwrap(),
        report.path
    );
    assert!(matches!(
        st.await.unwrap().unwrap(),
        SendOutcome::Completed { .. }
    ));
    assert_eq!(
        hash_file(&src),
        hash_file(&tmp.path().join("d").join("a.bin"))
    );
}

/// A server that takes every push and hands it to the returned channel.
fn push_server(
    ep: &Endpoint,
) -> (
    send::Server,
    tokio::sync::mpsc::UnboundedReceiver<send::PushRequest>,
) {
    let server = send::Server::new(ep.clone(), Default::default());
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    server.set_push_handler(Some(Arc::new(move |request| {
        tx.send(request).unwrap();
        PushReply::Delivered
    })));
    (server, rx)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn nearby_pc_receives_a_pushed_offer() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("pushed.bin");
    write_pattern(&src, 300_000, 9);
    let (a, b) = (endpoint().await, endpoint().await);
    let sender = send::Server::new(a.clone(), Default::default());
    let (_receiver, mut requests) = push_server(&b);
    let share = Arc::new(manifest::build(std::slice::from_ref(&src), 64 * 1024).unwrap());
    let to = loopback_addr(&b);
    let sending = tokio::spawn(async move {
        discovery::send_to(
            &sender,
            to,
            "Sender PC",
            share,
            SendOptions::default(),
            Arc::new(Progress::default()),
            None,
        )
        .await
    });

    let request = tokio::time::timeout(Duration::from_secs(30), requests.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(request.from, a.id());
    assert_eq!(request.name, "Sender PC");
    let dest = tmp.path().join("dest");
    let report = recv::receive(
        &b,
        &request.ticket(),
        ReceiveOptions::new(&dest),
        Arc::new(Progress::default()),
        CancellationToken::new(),
        async |_| true,
    )
    .await
    .unwrap();
    assert!(report.accepted);
    assert_eq!(hash_file(&src), hash_file(&dest.join("pushed.bin")));
    assert!(matches!(
        sending.await.unwrap().unwrap(),
        SendOutcome::Completed { .. }
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn push_is_not_offered_while_discovery_is_off() {
    let (a, b) = (endpoint().await, endpoint().await);
    let server = send::Server::new(b.clone(), Default::default());
    let connect = || {
        let (a, to) = (a.clone(), loopback_addr(&b));
        async move {
            let attempt = a.connect(to, proto::PUSH_ALPN);
            tokio::time::timeout(Duration::from_secs(20), attempt)
                .await
                .expect("must fail fast")
        }
    };
    // Nothing offered at all.
    assert!(connect().await.is_err());

    // An open invitation must not open the push protocol, nor be affected.
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("f");
    std::fs::write(&src, b"x").unwrap();
    let share = Arc::new(manifest::build(&[src], 64 * 1024).unwrap());
    let ticket = Ticket::new(loopback_addr(&b), Duration::from_secs(60));
    let serving = server.serve(
        share,
        &ticket,
        SendOptions::default(),
        Arc::new(Progress::default()),
        None,
    );
    tokio::pin!(serving);
    tokio::select! {
        biased;
        r = &mut serving => panic!("invitation ended: {r:?}"),
        r = connect() => assert!(r.is_err()),
    }
    // Switching the handler on and off again leaves it refused.
    server.set_push_handler(Some(Arc::new(|_| PushReply::Delivered)));
    server.set_push_handler(None);
    tokio::select! {
        biased;
        r = &mut serving => panic!("invitation ended: {r:?}"),
        r = connect() => assert!(r.is_err()),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn busy_pc_ends_the_push_with_a_reason() {
    let (a, b) = (endpoint().await, endpoint().await);
    let sender = send::Server::new(a.clone(), Default::default());
    let receiver = send::Server::new(b.clone(), Default::default());
    receiver.set_push_handler(Some(Arc::new(|_| PushReply::Busy)));
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("f");
    std::fs::write(&src, b"x").unwrap();
    let share = Arc::new(manifest::build(&[src], 64 * 1024).unwrap());
    let err = discovery::send_to(
        &sender,
        loopback_addr(&b),
        "Sender PC",
        share,
        SendOptions::default(),
        Arc::new(Progress::default()),
        None,
    )
    .await
    .unwrap_err();
    assert!(
        format!("{err:#}").contains("already has a request"),
        "{err:#}"
    );
}

/// Receives from `a`, which accepts the connection and then does nothing, and
/// expects the offer time limit to end it.
async fn expect_offer_timeout(a: Endpoint) {
    let b = endpoint().await;
    let ticket = Ticket::new(loopback_addr(&a), Duration::from_secs(60));
    let silent = tokio::spawn({
        let a = a.clone();
        async move {
            let conn = a.accept().await.unwrap().await.unwrap();
            conn.closed().await;
        }
    });
    let tmp = tempfile::tempdir().unwrap();
    let mut opts = ReceiveOptions::new(tmp.path());
    opts.offer_timeout = Some(Duration::from_secs(2));
    let receiving = recv::receive(
        &b,
        &ticket,
        opts,
        Arc::new(Progress::default()),
        CancellationToken::new(),
        async |_| true,
    );
    let err = tokio::time::timeout(Duration::from_secs(20), receiving)
        .await
        .expect("the offer time limit did not apply")
        .unwrap_err();
    assert!(format!("{err:#}").contains("did not present"), "{err:#}");
    silent.abort();
}

/// A pushed receive must not wait on a PC that never presents an offer.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn silent_sender_hits_the_offer_timeout() {
    expect_offer_timeout(endpoint().await).await;
}

/// Nor on one that grants no stream to ask for the offer on.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sender_granting_no_stream_hits_the_offer_timeout() {
    let no_streams = QuicTransportConfig::builder()
        .max_concurrent_bidi_streams(0u32.into())
        .build();
    let a = Endpoint::builder(presets::Minimal)
        .alpns(vec![proto::ALPN.to_vec()])
        .transport_config(no_streams)
        .bind()
        .await
        .unwrap();
    expect_offer_timeout(a).await;
}

/// An offer nobody answers ends when its deadline passes or the sender leaves.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn undecided_offer_ends() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("f");
    std::fs::write(&src, b"x").unwrap();
    let (a, b) = (endpoint().await, endpoint().await);
    let server = send::Server::new(a.clone(), Default::default());
    let share = Arc::new(manifest::build(&[src], 64 * 1024).unwrap());

    for (decision_timeout, expected) in [
        (Some(Duration::from_secs(1)), "not answered in time"),
        (None, "withdrew the offer"),
    ] {
        let ticket = Ticket::new(loopback_addr(&a), Duration::from_secs(60));
        let serving = server.serve(
            share.clone(),
            &ticket,
            SendOptions::default(),
            Arc::new(Progress::default()),
            None,
        );
        let (offered_tx, offered) = tokio::sync::oneshot::channel();
        let mut opts = ReceiveOptions::new(tmp.path().join("dest"));
        opts.decision_timeout = decision_timeout;
        let receiving = recv::receive(
            &b,
            &ticket,
            opts,
            Arc::new(Progress::default()),
            CancellationToken::new(),
            async |_| {
                offered_tx.send(()).unwrap();
                std::future::pending().await
            },
        );
        // With no deadline of its own, the receiver must notice the sender
        // cancelling, which dropping `serving` does once the offer is up. After
        // a timeout the invitation stays open for a reconnect, as it should.
        let sender_leaves = async {
            let cancel_after_offer = async {
                offered.await.unwrap();
                if decision_timeout.is_some() {
                    std::future::pending::<()>().await;
                }
            };
            tokio::select! {
                // First, so the invitation is open before the receiver dials.
                biased;
                _ = serving => {}
                _ = cancel_after_offer => {}
            }
        };
        tokio::pin!(receiving);
        let received = tokio::time::timeout(Duration::from_secs(30), async {
            tokio::select! {
                biased;
                _ = sender_leaves => receiving.await,
                r = &mut receiving => r,
            }
        })
        .await
        .expect("an undecided offer must end");
        let err = received.unwrap_err();
        assert!(format!("{err:#}").contains(expected), "{err:#}");
    }
}

/// Real multicast between two instances; needs an active IPv4 network adapter.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_instances_discover_each_other() {
    let cfg = DiscoveryConfig {
        port: 47_999, // not the app's, so a running app does not join in
        interval: Duration::from_millis(200),
        ..Default::default()
    };
    let start = |name: &'static str| async move {
        let key = SecretKey::generate();
        let ep = net::bind(key.clone(), &NetConfig::default()).await.unwrap();
        let peers = Arc::new(PeerTable::default());
        let task = tokio::spawn({
            let (peers, ep) = (peers.clone(), ep.clone());
            async move {
                let server = send::Server::new(ep, Default::default());
                let reply = Arc::new(|_| PushReply::Busy);
                discovery::run(&server, &key, name, &cfg, &peers, reply).await
            }
        });
        (ep, peers, task)
    };
    let a = start("Alpha").await;
    let b = start("Bravo").await;
    let found = async {
        loop {
            let (seen_by_a, seen_by_b) = (a.1.list(), b.1.list());
            if seen_by_a
                .iter()
                .any(|p| p.id == b.0.id() && p.name == "Bravo")
                && seen_by_b
                    .iter()
                    .any(|p| p.id == a.0.id() && p.name == "Alpha")
            {
                // A PC never lists itself.
                assert!(seen_by_a.iter().all(|p| p.id != a.0.id()));
                break;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    };
    tokio::time::timeout(Duration::from_secs(15), found)
        .await
        .expect("instances did not find each other");
    a.2.abort();
    b.2.abort();
}
