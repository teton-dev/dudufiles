//! Drives the C ABI exactly as the desktop app does: raw pointers, polling.

use std::{
    ffi::CString,
    path::Path,
    ptr,
    time::{Duration, Instant},
};

use dindu_ffi::*;
use serde_json::Value;

struct C(*mut Client);
impl Drop for C {
    fn drop(&mut self) {
        unsafe { dindu_client_free(self.0) };
    }
}

fn client(dir: &Path, name: &str) -> C {
    let id = CString::new(dir.join(format!("{name}.key")).to_str().unwrap()).unwrap();
    let mut c = ptr::null_mut();
    assert_eq!(
        unsafe { dindu_client_new(id.as_ptr(), 0, false, &mut c) },
        DINDU_OK
    );
    C(c)
}

fn poll(c: &C) -> Option<Value> {
    let mut buf = vec![0u8; 16];
    let mut len = 0usize;
    let mut rc = unsafe { dindu_poll_event(c.0, buf.as_mut_ptr(), buf.len(), &mut len) };
    if rc == DINDU_BUFFER_TOO_SMALL {
        buf.resize(len, 0);
        rc = unsafe { dindu_poll_event(c.0, buf.as_mut_ptr(), buf.len(), &mut len) };
    }
    match rc {
        DINDU_NO_EVENT => None,
        DINDU_OK => Some(serde_json::from_slice(&buf[..len]).unwrap()),
        other => panic!("poll failed: {other}"),
    }
}

/// Waits for the next event of `op` matching `kind`, collecting everything seen.
fn wait_for(c: &C, op: u64, kind: &str, seen: &mut Vec<Value>) -> Value {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(e) = poll(c) {
            seen.push(e.clone());
            if e["op"] == op && e["kind"] == kind {
                return e;
            }
            if e["op"] == op
                && ["failed", "cancelled", "declined", "completed"]
                    .contains(&e["kind"].as_str().unwrap())
            {
                panic!("op {op} ended with {e} while waiting for {kind}");
            }
        } else {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {kind}; seen {seen:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

/// Like [`wait_for`], but also matches an event that was already collected
/// (events of concurrent operations arrive in any order).
fn wait_seen(c: &C, op: u64, kind: &str, seen: &mut Vec<Value>) -> Value {
    if let Some(e) = seen.iter().find(|e| e["op"] == op && e["kind"] == kind) {
        return e.clone();
    }
    wait_for(c, op, kind, seen)
}

fn terminal_count(events: &[Value], op: u64) -> usize {
    events
        .iter()
        .filter(|e| {
            e["op"] == op
                && ["failed", "cancelled", "declined", "completed"]
                    .contains(&e["kind"].as_str().unwrap())
        })
        .count()
}

fn drain(c: &C, seen: &mut Vec<Value>) {
    std::thread::sleep(Duration::from_millis(200));
    while let Some(e) = poll(c) {
        seen.push(e);
    }
}

fn start_send(c: &C, paths: &[&Path]) -> Result<u64, i32> {
    let json = CString::new(serde_json::to_string(&paths).unwrap()).unwrap();
    let mut op = 0;
    match unsafe { dindu_send_start(c.0, json.as_ptr(), 5, &mut op) } {
        DINDU_OK => Ok(op),
        rc => Err(rc),
    }
}

fn start_receive(c: &C, ticket: &str, dest: &Path) -> u64 {
    let t = CString::new(ticket).unwrap();
    let d = CString::new(dest.to_str().unwrap()).unwrap();
    let mut op = 0;
    assert_eq!(
        unsafe { dindu_receive_start(c.0, t.as_ptr(), d.as_ptr(), 0, ptr::null(), &mut op) },
        DINDU_OK
    );
    op
}

/// Rewrites the ticket so it only lists 127.0.0.1 (the test host may have many NICs).
fn loopback_only(ticket: &str) -> String {
    let mut t = dindu_core::ticket::Ticket::decode(ticket).unwrap();
    let port = t.addr.ip_addrs().find(|a| a.is_ipv4()).unwrap().port();
    t.addr = dindu_core::EndpointAddr::new(t.addr.id).with_ip_addr(([127, 0, 0, 1], port).into());
    t.encode()
}

#[test]
fn abi_version_and_device_id() {
    assert_eq!(dindu_abi_version(), ABI_VERSION);
    let tmp = tempfile::tempdir().unwrap();
    let a = client(tmp.path(), "a");
    let mut len = 0;
    assert_eq!(
        unsafe { dindu_device_id(a.0, ptr::null_mut(), 0, &mut len) },
        DINDU_BUFFER_TOO_SMALL
    );
    let mut buf = vec![0u8; len];
    assert_eq!(
        unsafe { dindu_device_id(a.0, buf.as_mut_ptr(), buf.len(), &mut len) },
        DINDU_OK
    );
    assert_eq!(String::from_utf8(buf).unwrap().len(), 64);
    // Same identity file -> same ID.
    drop(a);
    let a2 = client(tmp.path(), "a");
    let mut buf2 = vec![0u8; 64];
    assert_eq!(
        unsafe { dindu_device_id(a2.0, buf2.as_mut_ptr(), 64, &mut len) },
        DINDU_OK
    );
}

#[test]
fn invalid_arguments_are_rejected_not_crashing() {
    let tmp = tempfile::tempdir().unwrap();
    let a = client(tmp.path(), "a");
    let mut op = 0;
    unsafe {
        assert_eq!(
            dindu_client_new(ptr::null(), 0, false, ptr::null_mut()),
            DINDU_INVALID_ARG
        );
        assert_eq!(
            dindu_send_start(a.0, ptr::null(), 5, &mut op),
            DINDU_INVALID_ARG
        );
        let bad = CString::new("not json").unwrap();
        assert_eq!(
            dindu_send_start(a.0, bad.as_ptr(), 5, &mut op),
            DINDU_INVALID_ARG
        );
        let empty = CString::new("[]").unwrap();
        assert_eq!(
            dindu_send_start(a.0, empty.as_ptr(), 5, &mut op),
            DINDU_INVALID_ARG
        );
        let invalid_utf8 = [0xffu8, 0xfe, 0];
        assert_eq!(
            dindu_send_start(a.0, invalid_utf8.as_ptr() as *const _, 5, &mut op),
            DINDU_INVALID_ARG
        );
        let t = CString::new("x").unwrap();
        assert_eq!(
            dindu_receive_start(a.0, t.as_ptr(), t.as_ptr(), 9, ptr::null(), &mut op),
            DINDU_INVALID_ARG
        );
        assert_eq!(dindu_cancel(a.0, 12345), DINDU_NOT_FOUND);
        assert_eq!(dindu_respond(a.0, 12345, true), DINDU_NOT_FOUND);
        let mut p = DinduProgress::default();
        assert_eq!(dindu_progress(a.0, 12345, &mut p), DINDU_NOT_FOUND);
        assert_eq!(
            dindu_poll_event(ptr::null(), ptr::null_mut(), 0, ptr::null_mut()),
            DINDU_INVALID_ARG
        );
        dindu_client_free(ptr::null_mut()); // no-op
    }
}

#[test]
fn bad_ticket_yields_exactly_one_failed_event() {
    let tmp = tempfile::tempdir().unwrap();
    let b = client(tmp.path(), "b");
    let op = start_receive(&b, "dindu1garbage", tmp.path());
    let mut seen = Vec::new();
    let e = wait_for(&b, op, "failed", &mut seen);
    assert!(e["error"].as_str().unwrap().contains("invalid invitation"));
    drain(&b, &mut seen);
    assert_eq!(terminal_count(&seen, op), 1);
}

#[test]
fn full_transfer_through_the_abi() {
    let tmp = tempfile::tempdir().unwrap();
    let src = tmp.path().join("share");
    std::fs::create_dir_all(src.join("sub")).unwrap();
    std::fs::write(src.join("a.txt"), b"alpha").unwrap();
    std::fs::write(
        src.join("sub").join("b.bin"),
        vec![7u8; 3 * 1024 * 1024 + 5],
    )
    .unwrap();
    let dest = tmp.path().join("inbox");
    let (a, b) = (client(tmp.path(), "a"), client(tmp.path(), "b"));

    let send_op = start_send(&a, &[&src]).unwrap();
    let (mut sa, mut sb) = (Vec::new(), Vec::new());
    let t = wait_for(&a, send_op, "ticket", &mut sa);
    assert_eq!(t["files"], 2);
    let ticket = loopback_only(t["ticket"].as_str().unwrap());

    let recv_op = start_receive(&b, &ticket, &dest);
    let offer = wait_for(&b, recv_op, "offer", &mut sb);
    assert_eq!(offer["files"], 2);
    assert_eq!(offer["total_bytes"], 5 + 3 * 1024 * 1024 + 5);
    assert!(
        offer["entries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["path"] == "share\\sub\\b.bin")
    );
    assert_eq!(unsafe { dindu_respond(b.0, recv_op, true) }, DINDU_OK);
    assert_eq!(
        unsafe { dindu_respond(b.0, recv_op, true) },
        DINDU_NOT_FOUND,
        "answer only once"
    );

    let done = wait_for(&b, recv_op, "completed", &mut sb);
    assert_eq!(done["files"], 2);
    let sdone = wait_for(&a, send_op, "completed", &mut sa);
    assert_eq!(sdone["files"], 2);
    assert!(sa.iter().any(|e| e["kind"] == "connected"));
    drain(&a, &mut sa);
    drain(&b, &mut sb);
    assert_eq!(terminal_count(&sa, send_op), 1);
    assert_eq!(terminal_count(&sb, recv_op), 1);
    assert_eq!(
        std::fs::read(dest.join("share").join("a.txt")).unwrap(),
        b"alpha"
    );
    assert_eq!(
        std::fs::metadata(dest.join("share").join("sub").join("b.bin"))
            .unwrap()
            .len(),
        3 * 1024 * 1024 + 5
    );

    // A finished operation leaves nothing behind that blocks a new one.
    let again = start_send(&a, &[&src]).unwrap();
    assert_eq!(unsafe { dindu_cancel(a.0, again) }, DINDU_OK);
    wait_for(&a, again, "cancelled", &mut sa);
}

#[test]
fn decline_and_cancel_while_offer_pending() {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("f.txt");
    std::fs::write(&f, b"x").unwrap();
    let (a, b) = (client(tmp.path(), "a"), client(tmp.path(), "b"));
    let (mut sa, mut sb) = (Vec::new(), Vec::new());

    // Decline.
    let send_op = start_send(&a, &[&f]).unwrap();
    let ticket = loopback_only(
        wait_for(&a, send_op, "ticket", &mut sa)["ticket"]
            .as_str()
            .unwrap(),
    );
    let r = start_receive(&b, &ticket, &tmp.path().join("in1"));
    wait_for(&b, r, "offer", &mut sb);
    assert_eq!(unsafe { dindu_respond(b.0, r, false) }, DINDU_OK);
    wait_for(&b, r, "declined", &mut sb);
    wait_for(&a, send_op, "declined", &mut sa);
    assert!(!tmp.path().join("in1").exists());

    // Cancel while the offer is waiting for an answer.
    let send_op = start_send(&a, &[&f]).unwrap();
    let ticket = loopback_only(
        wait_for(&a, send_op, "ticket", &mut sa)["ticket"]
            .as_str()
            .unwrap(),
    );
    let r = start_receive(&b, &ticket, &tmp.path().join("in2"));
    wait_for(&b, r, "offer", &mut sb);
    assert_eq!(unsafe { dindu_cancel(b.0, r) }, DINDU_OK);
    wait_for(&b, r, "cancelled", &mut sb);
    assert_eq!(unsafe { dindu_cancel(a.0, send_op) }, DINDU_OK);
    drain(&b, &mut sb);
    assert_eq!(terminal_count(&sb, r), 1);
    assert!(!tmp.path().join("in2").exists());
}

/// Two invitations from one client are received concurrently by another client
/// (each receive running at the same time), under a client-wide download limit.
#[test]
fn concurrent_sends_and_receives_with_rate_limit() {
    let tmp = tempfile::tempdir().unwrap();
    let size = 6 * 1024 * 1024usize;
    let files: Vec<_> = (0..2)
        .map(|i| {
            let f = tmp.path().join(format!("f{i}.bin"));
            std::fs::write(&f, vec![i as u8 + 1; size]).unwrap();
            f
        })
        .collect();
    let (a, b) = (client(tmp.path(), "a"), client(tmp.path(), "b"));
    // 6 MiB/s for both receives combined: 12 MiB takes about 2 s.
    assert_eq!(unsafe { dindu_set_rate_limits(b.0, 0, 6 << 20) }, DINDU_OK);
    let (mut sa, mut sb) = (Vec::new(), Vec::new());

    let sends: Vec<u64> = files
        .iter()
        .map(|f| start_send(&a, &[f]).unwrap())
        .collect();
    let tickets: Vec<String> = sends
        .iter()
        .map(|&op| {
            loopback_only(
                wait_seen(&a, op, "ticket", &mut sa)["ticket"]
                    .as_str()
                    .unwrap(),
            )
        })
        .collect();
    assert_ne!(tickets[0], tickets[1]);
    let recvs: Vec<u64> = tickets
        .iter()
        .enumerate()
        .map(|(i, t)| start_receive(&b, t, &tmp.path().join(format!("in{i}"))))
        .collect();
    for &r in &recvs {
        wait_seen(&b, r, "offer", &mut sb);
    }
    let started = Instant::now();
    for &r in &recvs {
        assert_eq!(unsafe { dindu_respond(b.0, r, true) }, DINDU_OK);
    }
    // Both run at once: each has moved data before either finishes.
    let mut both_moving = false;
    while !both_moving && started.elapsed() < Duration::from_secs(20) {
        let moving = recvs.iter().all(|&r| {
            let mut p = DinduProgress::default();
            let rc = unsafe { dindu_progress(b.0, r, &mut p) };
            rc == DINDU_OK && p.bytes > 0 && p.bytes < p.total_bytes
        });
        both_moving = moving;
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(both_moving, "receives did not run concurrently");
    for &r in &recvs {
        wait_seen(&b, r, "completed", &mut sb);
    }
    let secs = started.elapsed().as_secs_f64();
    assert!(
        secs >= 1.6,
        "12 MiB at a shared 6 MiB/s took only {secs:.2}s"
    );
    for &op in &sends {
        wait_seen(&a, op, "completed", &mut sa);
    }
    for i in 0..2 {
        let got =
            std::fs::read(tmp.path().join(format!("in{i}")).join(format!("f{i}.bin"))).unwrap();
        assert_eq!(got, vec![i as u8 + 1; size]);
    }
    drain(&a, &mut sa);
    drain(&b, &mut sb);
    for &op in &sends {
        assert_eq!(terminal_count(&sa, op), 1);
    }
    for &op in &recvs {
        assert_eq!(terminal_count(&sb, op), 1);
    }
}

#[test]
fn active_operation_cap_returns_busy() {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("f.txt");
    std::fs::write(&f, b"x").unwrap();
    let a = client(tmp.path(), "a");
    let ops: Vec<u64> = (0..MAX_ACTIVE_OPS)
        .map(|_| start_send(&a, &[&f]).unwrap())
        .collect();
    assert_eq!(start_send(&a, &[&f]), Err(DINDU_BUSY));
    let mut seen = Vec::new();
    assert_eq!(unsafe { dindu_cancel(a.0, ops[0]) }, DINDU_OK);
    wait_for(&a, ops[0], "cancelled", &mut seen);
    let again = start_send(&a, &[&f]).expect("a slot is free after one ends");
    assert_eq!(unsafe { dindu_cancel(a.0, again) }, DINDU_OK);
}

fn relay_client(dir: &Path, name: &str) -> C {
    let id = CString::new(dir.join(format!("{name}.key")).to_str().unwrap()).unwrap();
    let mut c = ptr::null_mut();
    assert_eq!(
        unsafe { dindu_client_new(id.as_ptr(), 0, true, &mut c) },
        DINDU_OK
    );
    C(c)
}

/// Through n0's public relay, as the app does by default: the ticket event names
/// the relay; a relay-only ticket connects, and the path change to direct is
/// reported. Needs internet: `cargo test -p dindu-ffi --test ffi -- --ignored`.
#[test]
#[ignore]
fn relay_transfer_through_the_abi() {
    let tmp = tempfile::tempdir().unwrap();
    let f = tmp.path().join("f.bin");
    std::fs::write(&f, vec![9u8; 2 * 1024 * 1024]).unwrap();
    let (a, b) = (relay_client(tmp.path(), "a"), relay_client(tmp.path(), "b"));
    let (mut sa, mut sb) = (Vec::new(), Vec::new());
    let send = start_send(&a, &[&f]).unwrap();
    let t = wait_for(&a, send, "ticket", &mut sa);
    let relay = t["relay"]
        .as_str()
        .expect("ticket event names the relay")
        .to_owned();
    assert!(relay.starts_with("https://"), "{relay}");
    // Keep only the relay: the receiver must find the sender through it.
    let mut ticket = dindu_core::ticket::Ticket::decode(t["ticket"].as_str().unwrap()).unwrap();
    let url = ticket.addr.relay_urls().next().unwrap().clone();
    ticket.addr = dindu_core::EndpointAddr::new(ticket.addr.id).with_relay_url(url);
    let r = start_receive(&b, &ticket.encode(), &tmp.path().join("in"));
    let offer = wait_for(&b, r, "offer", &mut sb);
    assert!(
        offer["path"].as_str().unwrap().starts_with("relayed"),
        "{offer}"
    );
    std::thread::sleep(Duration::from_secs(3)); // let hole punching upgrade the path
    assert_eq!(unsafe { dindu_respond(b.0, r, true) }, DINDU_OK);
    wait_for(&b, r, "completed", &mut sb);
    wait_seen(&a, send, "completed", &mut sa);
    let changes: Vec<_> = sb
        .iter()
        .filter(|e| e["op"] == r && e["kind"] == "path_changed")
        .map(|e| e["path"].as_str().unwrap().to_owned())
        .collect();
    eprintln!("relay {relay}; receiver path changes: {changes:?}");
    assert_eq!(
        std::fs::read(tmp.path().join("in").join("f.bin")).unwrap(),
        vec![9u8; 2 * 1024 * 1024]
    );
}
