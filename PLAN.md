# Dindufiles: Development Plan

This is the authoritative development record across sessions and AI instances.
Update it after every significant change. Mark an item done only when it is
implemented **and** tested. Label each test result as *unit*, *integration (in-process)*,
*loopback benchmark*, *simulated network* or *real-world*.

> **Naming rule (from the project owner):** "Dindufiles" is the internal/development name only.
> Any public release (GitHub repository, installers, binaries, store listings, docs for users)
> must use the name **Dudufiles**. Nothing has been published yet.

> Note: the original requirements document was cut off partway through
> "Milestone 7: Distribution" (it ends at "Establish signed release"). Anything
> after that point is unknown. Ask the project owner before planning past it.

---

## 1. Current status (2026-11-25)

| Milestone | Status |
|---|---|
| M0: Research and architecture | **Done**. Decisions are in `ARCHITECTURE.md`. The raw-network baseline has not been run (no second host or iperf3, see §6.2). |
| M1: Encrypted direct transport and CLI transfer | **Done**, verified by unit and in-process integration tests plus loopback benchmarks only. **No real two-machine transfer has been run yet.** |
| M2: Internet connectivity (signaling, NAT traversal, pairing codes) | Not started |
| M3: Production transfer engine (resume, persistence, reconnection) | Partially started. M1 already includes the pipelined multi-stream engine, directories, `.dindu-part` files and atomic finalize. Missing: resume, pause, reconnection, persistent state. |
| M4: Windows desktop app | Not started. UI stack chosen (`ARCHITECTURE.md` §6). |
| M5: Relay and self-hosting | Not started |
| M6: Optimization and security hardening | Not started. Single-connection throughput ceiling identified (§6.1, R-07). |
| M7: Distribution | Not started. Public name must be **Dudufiles** (see naming rule above). |

### Immediate next steps
1. **Real LAN test:** copy `dindu.exe` to a second Windows PC, run `send`/`receive`, and record iperf3 vs dindu throughput.
2. **R-07 (perf):** profile the ~3 Gbit/s single-connection ceiling (noq datapath: GSO/USO, crypto, UDP syscalls) before tuning anything.
3. **R-08 (perf):** small-file throughput. Batch many small files per request, then measure the fsync cost separately.
4. **M3 resume:** a `.dindu-state` sidecar holding the manifest hash plus a verified-chunk bitmap; the receiver re-requests only missing chunks. Keep part files on failure once resume exists (see R-05).
5. **M2:** relay-assisted hole punching behind explicit settings, with the "file data only over a direct path" gate (`ARCHITECTURE.md` §3), then PAKE pairing codes and a rendezvous service.
6. Fuzz targets for `proto`/`manifest`/`sanitize` decoders (needs nightly + cargo-fuzz), and `cargo audit` in CI.

---

## 2. Environment observed

- Windows 11 IoT Enterprise LTSC 2024 (10.0.26100), AMD Ryzen 7 7800X3D (8C/16T), 32 GB RAM. `S:` has about 414 GB free.
- Rust 1.99.1 (`x86_64-pc-windows-msvc`), VS 2026 Build Tools, .NET SDK 10.0.403, CMake, Node, Python 3.15.
- **Not available:** iperf3, Docker, a second machine, a NAT or impairment lab. Everything that needs these is listed as unverified.

---

## 3. Architecture
See `ARCHITECTURE.md` (stack choice, connectivity policy, pairing, protocol v1, UI choice,
credential storage, dependency justification, resource ownership).

---

## 4. Implemented features (M1)

Test levels: **U** = unit, **I** = in-process integration (two real iroh endpoints over loopback UDP), **B** = loopback benchmark.

- [x] Device identity, generation, DPAPI-protected storage; a corrupted file fails closed. **U**
- [x] Invitation tickets with a 128-bit secret and expiry. The sender stops listening at expiry. **U, I**
- [x] Encrypted, authenticated QUIC (TLS 1.3, raw public keys) to a direct address. **I**
- [x] Manually specified sender address: `receive --addr ip:port` (repeatable) adds to the ticket's addresses, and `send --port` fixes the port. Exercised once on one machine (127.0.0.1). Not shown to be the path actually chosen, because the ticket's LAN addresses were also present.
- [x] A wrong peer identity at the right address fails (MITM protection). **I**
- [x] A wrong secret is rejected, and the invitation is revoked after N attempts. **I**
- [x] Path sanitizer: `..`, absolute paths, drive letters, `:`/ADS, reserved device names (including superscripts), trailing dot/space, control characters, over-long names, depth limit, case-insensitive duplicates, nested-under-file. **U, I** (malicious sender)
- [x] Manifest limits: entries, sizes, chunk size, overflow-checked totals. **U, I**
- [x] Receiver writes `*.dindu-part`, applies Mark of the Web, sets the mtime, fsyncs, then renames with no replace. Never overwrites. Conflict policy rename, skip or fail. **U, I**
- [x] Refuses to write through junctions inside the destination tree. **U**
- [x] Explicit accept before any byte is written; decline writes nothing. **I**
- [x] A tampered chunk (bad BLAKE3) is never finalized, and its part file is removed. **I**
- [x] Pipelined multi-stream engine with bounded buffers and positional I/O; at most 16 streams per connection. **I, B**
- [x] Directories, empty dirs, empty files, Unicode names, multi-chunk files with odd tails, mtime preservation. **I**
- [x] A file over 4 GiB (4 GiB + 4097 B, sparse source), byte-identical. **I** (`--ignored`, release)
- [x] Sender-side symlinks and junctions are skipped, not followed. **U**
- [x] CLI: `dindu id | send | receive | bench`. `send`/`receive` verified as two processes on one machine; two separate machines untested.
- [ ] Resume across restarts (M3)
- [ ] Pause (M3)
- [ ] Reconnection (M3)
- [ ] Long-path (>260 chars) receive test (code uses verbatim paths; untested, see T-04)

---

## 5. Known bugs and limitations
- No NAT traversal or relay yet. Peers must be directly reachable (same LAN or a public address). The Windows Firewall prompts on first `send`.
- No persistent resume. When the transfer fails in-process (network error, integrity failure), unfinished `.dindu-part` files are deleted and finalized files are kept. If the receiver **process is killed** (Ctrl-C, crash), `.dindu-part` files are left behind, and a rerun names its output `name (1)` because the part path is treated as taken (R-15).
- The sender handles one connection at a time, and an unauthenticated peer can hold the slot for up to the 15 s hello timeout (R-03).
- Directory symlinks and junctions on the **sender** side are skipped, not followed (by design).
- TOCTOU: a local attacker on the receiving machine who can swap a directory for a junction between the check and the create could redirect writes (R-04).
- Ticket expiry uses the sender's clock.
- The ticket exposes every local interface address to the recipient (privacy, documented in `SECURITY.md`).

---

## 6. Benchmarks

### 6.1 Recorded runs (loopback, NOT network evidence)
Environment: one machine (7800X3D, 32 GB, Windows 11 LTSC 24H2), sender and receiver in **one process** over 127.0.0.1 UDP, release build (`lto=thin`), source and destination on `S:`. Input is generated incompressible data (`dindu bench`). Times include connection setup and the final fsync/rename.

| Date | Workload | Config | Result |
|---|---|---|---|
| 2026-11-25 | 2 GiB single file | streams 4, chunk 1 MiB, batch 8 | 338, 363 MiB/s (2.8–3.0 Gbit/s) |
| 2026-11-25 | 2 GiB single file | streams 1 / 2 / 8 | 323 / 371 / 289 MiB/s |
| 2026-11-25 | 2 GiB single file | chunk 4 MiB; batch 32 | 301; 307 MiB/s |
| 2026-11-25 | 2 GiB single file, after fsync + stream cap | streams 4, chunk 1 MiB | 357, 355, 362 MiB/s (no regression) |
| 2026-11-25 | 5,000 × 16 KiB files (78 MiB) | streams 4 | 11 MiB/s (first run), 24 MiB/s (second run), about 0.7–1.4 ms per file |
| 2026-11-25 | Reference: `Copy-Item` of the 2 GiB file, same disk | n/a | about 4,150 MiB/s |

**Interpretation:**
- Stream count barely matters, and the disk is more than 10× faster than the transfer. So the ceiling is per-connection processing (the noq/QUIC datapath on one core, TLS crypto, UDP syscalls, and both endpoints sharing one process), not disk or stream concurrency. This is a hypothesis to profile (R-07), not a conclusion.
- Small-file cost is likely dominated by one request round trip per file plus a per-file fsync. Unmeasured (R-08).
- 3 Gbit/s on loopback does not imply 3 Gbit/s on a real NIC, in either direction.

### 6.2 Not yet measured
- Raw network baseline (iperf3 not installed, and no second host)
- Any real LAN or WAN transfer, CPU and memory under load, startup latency
- 100 GB / 1 TB workloads
- Packet loss, latency or jitter impairment (needs clumsy or a netem VM)
- Direct-connection success rate across NAT types; relay fallback (not implemented)

---

## 7. Security concerns and open items
See `SECURITY.md`. Open items:
- Decoder fuzzing (T-01)
- Handle-relative file creation (R-04)
- PAKE crate selection and audit status (M2)
- Rendezvous rate limiting (M2)
- Unauthenticated-peer slot holding (R-03)

---

## 8. Regression test log
| Date | Command | Result |
|---|---|---|
| 2026-11-25 | `cargo fmt --all` | applied |
| 2026-11-25 | `cargo clippy --workspace --all-targets` | 0 warnings |
| 2026-11-25 | `cargo test --workspace` | 25 unit + 8 integration passed, 1 ignored (2.1 s) |
| 2026-11-25 | `cargo test --release -p dindu-core --test transfer file_larger_than_4gib -- --ignored` | passed |
| 2026-11-25 | Two-process CLI run: `dindu send` / `dindu receive` (same machine, LAN address 192.168.x) | passed: direct (local network), prompt shown, byte-identical, MOTW present, sender exit 0 |
| 2026-11-25 | CLI `send --port 47901` / `receive --addr 127.0.0.1:47901 --yes` | passed; an invalid `--addr` is rejected by the argument parser |
| 2026-11-25 | `cargo audit` | 0 vulnerabilities; 11 warnings: `heapless 0.7.17` unsound ×9 and `atomic-polyfill` unmaintained, both via `postcard` (also used by iroh-relay); `chrono` unmaintained (transitive). See R-14. |

---

## 9. Code review against AGENTS.md (2026-11-25)

Scope: all of `crates/` at the end of M1. Severity reflects potential impact; priority reflects when it should be done. Items marked **Fixed** were addressed immediately because they affected correctness or security. Each has a regression test where one is practical.

### 9.1 Fixed during this review
| ID | Severity | Issue | Fix | Test |
|---|---|---|---|---|
| F-01 | High | **Cancellation race** (fixed by construction; the race itself is not reproduced by a test, see T-08): on failure the receiver aborted workers while their blocking writers kept running. A writer could recreate a `.dindu-part` file after `cleanup` deleted it, or finalize after cancellation. | `Plan.cancelled` flag checked by writers. On the first error the receiver closes the connection and drains every worker (each joins its writer) before cleanup. No `abort_all`. | `corrupted_chunk_is_never_finalized` covers the failure path (single stream), not the race |
| F-02 | High | **No durability before finalize:** the rename could reach disk before the data, so after a power loss a "finalized" file could be truncated or zero-filled (violates the AGENTS §15 invariant). | `sync_all` before the no-replace rename. | Covered by the roundtrip tests (durability itself is not testable in-process). Benchmark showed no large-file regression. |
| F-03 | Medium | **Memory amplification:** an authorized receiver could open up to the QUIC default number of streams, each allocating 5 chunk buffers on the sender. | `MAX_DATA_STREAMS = 16` enforced through QUIC `max_concurrent_bidi_streams` (17 including control) and `max_concurrent_uni_streams = 0`; the receiver clamps to the same constant. | Indirect (config). Explicit test T-05 still pending. |
| F-04 | Medium | **Invitation outlived its expiry:** the sender checked expiry only between connections, so it kept listening indefinitely. | `accept()` is bounded by `Ticket::remaining()`. `is_expired` is derived from `remaining` (one source of truth). | `expired_ticket_rejected` (both cases) |
| F-05 | Medium | **Arbitrary sleep** (50 ms) before closing a rejected connection (AGENTS §7). | Wait, bounded, for the peer to close after reading `Reject`. | `wrong_secret_rejected_and_revoked_after_limit` |
| F-06 | Low | MOTW stream write changed the file's mtime after it was set. | MOTW is written first, then the mtime. | `directory_transfer_roundtrip` (found by it) |
| F-07 | Low | Silently swallowed `set_modified` error. | Logged as a warning (non-fatal by design). | n/a |
| F-08 | Low | Duplicate positional-I/O helpers (`read_exact_at` in send, `write_all_at` in recv); duplicate `DEPTH` constants; `is_reparse` owned by `manifest` but used by `fsutil` (back-dependency). | One canonical copy each in `fsutil` / `lib.rs` (`PIPELINE_DEPTH`). | Existing suite |
| F-09 | Low | Hand-rolled PRNG in the CLI duplicating the existing `rand` dependency; unused CLI deps (`iroh`, `tracing`, `data-encoding`). | Uses `rand::StdRng`; unused deps removed. | Build plus bench |
| F-10 | Low | `SendOptions` passed by reference despite being a tiny value type (forced temporaries at every call site). | `Copy`, passed by value. | Build |

### 9.2 Open issues
| ID | Severity | Priority | Category | Issue | Impact | Plan |
|---|---|---|---|---|---|---|
| R-01 | Medium | M2/M4 | Architecture | The library's public API returns `anyhow::Error` while modules internally use `thiserror` types. The UI/FFI needs typed, stable error categories (rejected, expired, integrity, I/O, network). | The UI can only show strings and cannot localize or react. | Introduce a `dindu_core::Error` enum at the public boundary when `dindu-ffi` is built. Keep `anyhow` internal. |
| R-02 | Medium | M3 | Reliability | `SourceChanged` / `ReadError` abort the **whole** transfer rather than failing just that file. | One file edited mid-transfer kills a large directory transfer. | Per-file failure state in `Slot`, reported in the summary. Requires the M3 state model. |
| R-03 | Medium | M2 | Security/DoS | The sender processes connections sequentially, and an unauthenticated peer that completes TLS can hold the slot for the 15 s hello timeout, repeatedly. | Invitation-level DoS by anyone who can reach the port. | Handle handshakes concurrently with a small cap. Shorten the hello timeout. Rate-limit by remote address. |
| R-04 | Medium | M6 | Security | TOCTOU between the reparse-point check and file creation (local attacker only). | Writes could be redirected outside the destination. | Handle-relative creation (`NtCreateFile` with a `RootDirectory` handle and `FILE_OPEN_REPARSE_POINT`). |
| R-05 | Medium | M3 | State | On failure the receiver deletes part files. This is correct without resume, but it must be inverted once resume exists. | None today; a design trap later. | Keep parts plus a verified-chunk bitmap in M3. |
| R-06 | Low | M3 | Correctness | When the Fail policy errors, directories already created by `Plan::build` are left behind (empty). | Clutter only; no file data is written. | Resolve all targets first, then create directories. |
| R-07 | High (perf) | M6, next | Performance | Single-connection ceiling of about 3 Gbit/s on loopback, insensitive to stream count. | Misses the 8+ Gbit/s 10 GbE target. 2.5 GbE is likely OK but unverified. | Profile first (ETW/WPA or `cargo flamegraph`): noq send path, GSO/USO enablement on Windows, AES-GCM cost, per-chunk `write_all` copy (could use `Bytes` zero-copy), per-chunk `metadata()` syscall on the sender. Consider multiple connections only if profiling shows a per-connection limit. |
| R-08 | High (perf) | M3 | Performance | Small files: about 1 ms per file (one request plus a per-file fsync, unmeasured split). | Thousands-of-files directories are slow. | Pack several small files per request (protocol change, so bump the ALPN version). Measure fsync separately. Consider deferring fsync to a batched pre-rename pass. |
| R-09 | Low | M3 | Efficiency | Receiver workers can open a data stream and then find the work queue empty (race between check and open). | One wasted stream per idle worker. | Pop the first work item before opening the stream. |
| R-10 | Low | M4 | Correctness | Sender `Progress` counts bytes handed to QUIC, not bytes acknowledged. The receiver's count is authoritative. | Sender UI briefly over-reports. The CLI sender progress line also starts printing before any peer connects and is not refreshed at completion (seen in the two-process CLI run). | Use receiver-reported progress on the control stream; start the sender ticker on Accept. |
| R-11 | Low | M6 | Dependencies | iroh compiles its relay client (reqwest, hyper, tokio-websockets) even with relays disabled, and duplicate crate versions exist (base64, cpufeatures, crypto-common). | Binary size and attack surface. | Revisit when M2 enables relays (then needed). Track iroh feature flags upstream. |
| R-12 | Low | M6 | Security | `iroh::SecretKey` zeroization on drop is unverified, and copies exist in iroh internals. | Key material may linger in freed memory. | Verify ed25519-dalek `zeroize` feature in the dependency graph and document it. |
| R-14 | Low | M6 | Dependencies | `cargo audit`: `heapless 0.7.17` (9 unsoundness advisories RUSTSEC-2026-0574..0582) and unmaintained `atomic-polyfill`, pulled in by `postcard 1.2` (ours and iroh-relay's); unmaintained `chrono` (transitive). Our code uses only postcard's `std` (de)serialization, not the affected heapless types. | Low practical exposure, but noisy and must be tracked. | Watch for a postcard release on heapless ≥0.9.4; add `cargo audit` to CI with these advisories documented, not blanket-ignored. |
| R-15 | Medium | M3 | Reliability | Receiver has no Ctrl-C/kill handling: cleanup runs only on in-process errors, so killed receivers leave `.dindu-part` files that later force `name (1)` renames. | Clutter and confusing names after interruptions. | Superseded by M3 resume (parts become resumable state). Until then, handle Ctrl-C in the CLI by cancelling through the core API. |
| R-16 | Medium | M3 | Reliability | No receive-side liveness timeouts. A writer failure surfaces only when that worker's network loop returns, so a sender that stalls after sending a bad chunk keeps the receiver waiting until the QUIC idle timeout (iroh default, value not yet checked). | Hung transfers. | Check the iroh idle and keep-alive defaults. Propagate writer failure to the network loop (cancel signal). Add a per-request progress timeout. |
| R-17 | Medium | M3 | Performance/AGENTS §6 | Blocking filesystem work runs on async executor threads: `Plan::build` (directory creation and existence checks), zero-length `finalize` (now with fsync), and `cleanup`. | Stalls the runtime on directories with 100k entries or slow disks. | Move these into `spawn_blocking`. |
| R-18 | Low | M3 | Correctness | The sender never applies its own manifest limits (entry count, encoded size ≤64 MiB) in `manifest::build`, so an oversized share fails only at the receiver. | Confusing failure after the invitation is shared. | Validate in `build` (reuse `Manifest::validate`) and report it to the user. |
| R-19 | Low | M3 | Correctness | `fold_key` uses Unicode `to_uppercase`, which folds more than NTFS does (`ß`→`SS`). The sender may skip, or the receiver reject, two legitimately distinct names. | Rare false "duplicate" errors. | Use simple per-character uppercasing that matches the NTFS upcase table more closely, and document the residual mismatch. |
| R-13 | Low | M4 | Privacy | The ticket includes all local addresses, including link-local and VPN. | Reveals network topology to the recipient. | Option to restrict advertised interfaces. |

### 9.3 Missing regression tests
| ID | Priority | Test |
|---|---|---|
| T-01 | High | Fuzz `postcard` decoding of `ClientMsg`/`ServerMsg`/`ChunkRequest`, `ChunkHeader::decode`, `Ticket::decode`, and `sanitize::check_path` (cargo-fuzz, nightly). |
| T-02 | High | Source file modified during transfer produces a `SourceChanged` error, and no file is finalized. |
| T-03 | Medium | A malicious receiver sends out-of-range or oversized `ChunkRequest`s (file index, chunk range, count 0 or >1024, a directory index), and the sender rejects them without reading anything. |
| T-04 | Medium | Destination plus relative path longer than 260 characters (verbatim-path rename). |
| T-05 | Medium | A receiver opening more than 16 data streams is limited by QUIC credit, and sender memory stays bounded. |
| T-06 | Medium | Network drop mid-transfer (close the sender endpoint) leaves the receiver clean: error reported, no part files. |
| T-08 | Medium | Multi-stream failure race: several streams in flight while one chunk fails verification. Assert no part file reappears and nothing is finalized after the error (regression for F-01). |
| T-07 | Low | `Reject(Expired)` path when expiry happens between accept and Hello (needs an injectable clock). |
