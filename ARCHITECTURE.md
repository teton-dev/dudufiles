# Dindufiles Architecture

Durable architecture and technical decisions. Progress, status and benchmark
evidence live in `PLAN.md`; the threat model lives in `SECURITY.md`.


## 1. Language and layout
Rust workspace (memory-safe, no GC pauses, the strongest QUIC/crypto ecosystem).

```
crates/
  dindu-core/          UI-independent library
    identity.rs        Ed25519 device key, DPAPI-wrapped storage
    ticket.rs          invitation tickets (encode/decode, secret, expiry)
    net.rs             iroh endpoint construction (direct-only), path classification
    proto.rs           wire messages, framing, caps, chunk header, constant-time compare
    manifest.rs        manifest types, validation of peer manifests, sender-side tree walk
    sanitize.rs        peer path component rules (traversal, ADS, reserved names, case folding)
    fsutil.rs          receiver filesystem safety: reparse checks, safe dir creation, conflict
                       naming, Mark of the Web, no-replace rename, positional read/write
    send.rs            sender: invitation auth, offer, pipelined chunk serving
    discovery.rs       LAN beacons, the list of nearby PCs, sending to one without a code
    recv.rs            receiver: approval, plan, pipelined verified writes, finalize/cleanup
  dindu-cli/           `dindu` binary: id / send / receive / bench
  dindu-ffi/           C ABI (cdylib + rlib) over dindu-core for the desktop app (§10)
  dindu-chat/          `dindu-chat`: encrypted chat, files and shared memory for two paired agents (§5c)
app-windows/
  Dindufiles.Interop/        P/Invoke + SafeHandle wrapper; builds and ships dindu_ffi.dll
  Dindufiles.Interop.Tests/  xunit: real transfers through P/Invoke
  Dindufiles.App/            WinUI 3 desktop app (unpackaged)
    Services/TransferHub.cs  sole owner of the native client; one UI-thread event/progress pump
    Controls/TransferProgressView  shared progress/speed/ETA/connection panel (send and receive)
    Views/SendView, ReceiveView    the two flows
    AppInfo.cs               user-visible name/version, read from the BrandName build property
scripts/package-release.ps1  self-contained Release publish + zip (public brand Dudufiles)
(planned)
  dindu-rendezvous/  self-hostable signaling (M2)
```

The networking core has no UI dependency. The UI talks to it only through `dindu-ffi`.

## 2. Transport: iroh 1.5 (QUIC over noq, rustls TLS 1.3)
Evaluated options:

| Option | Verdict |
|---|---|
| **iroh 1.5** | **Chosen.** QUIC (its `noq` fork of quinn, with multipath and QUIC NAT traversal), TLS 1.3 via rustls/ring, Ed25519 identities with raw-public-key TLS (the peer ID *is* the TLS key), UDP hole punching, an optional relay (forwards encrypted QUIC, never sees plaintext), a self-hostable relay and DNS server, and IPv4+IPv6. It is actively maintained, MIT/Apache. |
| quinn alone | Good QUIC, but hole punching, relay, discovery and the identity binding would all be custom. More code and more risk. |
| MsQuic | Fast (kernel/IOCP, USO), but its C API is awkward from Rust, and NAT traversal is still DIY. Revisit only if profiling shows the noq datapath to be the bottleneck at 10 GbE. |
| WebRTC / ICE (webrtc-rs, libdatachannel) | SCTP data channels are slow for bulk transfer, and the stack is heavy. |
| WireGuard-style custom protocol | Rejected: the spec forbids custom protocols and crypto where mature options exist. |

iroh features used: `tls-ring` only (default features are off, so no portmapper or metrics yet). The build uses `presets::Minimal`, which means **no relay and no address lookup unless explicitly enabled**. This gives "never silently relay" at the API level.

## 3. Connectivity policy (implemented 2026-11-25, M2 first step)
- **Relays on (app default; CLI default, `--direct-only` to turn off):** the endpoint uses n0's public relay servers (`RelayMode::Default`). The home relay reports the endpoint's public address (included in the ticket), carries encrypted packets until a direct path exists, and coordinates NAT hole punching; iroh then moves the connection to a direct path when one works. If none does (e.g. symmetric NAT on both ends), the transfer continues over the relay.
- **No address lookup:** the n0 preset's DNS/pkarr publishing is deliberately not used (it would publish our addresses under our endpoint ID). The ticket carries the relay URL instead, so the receiver needs nothing else.
- **Relays off ("direct only"):** no third-party server is contacted. Only directly reachable addresses work (same LAN, a public IP, a forwarded port with `--port` / `--addr`).
- **Lazy:** the endpoint (and so the relay connection) is only created when the first transfer starts, or at launch if Nearby PCs is on (§5b). Creating an invitation waits up to 5 s for the relay; if it is unreachable, the invitation lists direct addresses only and says so.
- **Shown to the user:** the path kind (`direct (local network)`, `direct (internet)`, `relayed`) at connect time and whenever it changes (polled once a second; `path_changed` event).
- **Not implemented (follow-up):** a "relay for connection setup only" mode that holds file data until a direct path exists (the earlier design's second switch). Today, with relays on, file data may flow over the relay when no direct path exists; the UI shows it.

## 4. Pairing
- **M1 (done): invitation tickets.** `dindu1…` is base64url of: 128-bit random secret, then {sender Ed25519 ID, expiry, relay, direct addresses} XORed with a BLAKE3 keystream derived from the secret, then a 2-byte check. Default relays are stored as a one-byte index; IPv6 link-local is left out and at most one other IPv6 address is kept. The mask is not a protection (the code carries the secret); it makes successive invitations look unrelated. The check turns a cut-off or altered paste into a clear error. About 110 characters with a relay.
  - The receiver authenticates the sender because TLS proves possession of the ID key in the ticket. A MITM would need the sender's private key.
  - The sender authenticates the receiver by checking the secret (constant-time compare). Failed attempts are capped, and the ticket is one-time and expiring.
- **M2: short human-readable codes**, for example `7-tulip-orbit-canvas`. A code is too short to carry a key, so it must be combined with a **PAKE** (SPAKE2 or CPace, from an audited crate). The PAKE runs over the rendezvous server and yields a shared key that authenticates the exchange of full endpoint IDs. Offline guessing is impossible, and online guessing gets one try per code. The rendezvous server cannot MITM without winning the PAKE.
- **QR codes** encode the full ticket (M4).
- **Trusted devices**: store the peer Ed25519 ID with a user label, protected by DPAPI. Later connections need no secret, only an ID match plus the user's approval policy.

## 5. Transfer protocol v1 (ALPN `dindufiles/xfer/1`)
- **Pull model.** The receiver requests the data it wants. This makes resume natural. The sender only serves files by **manifest index**, so a peer can never name an arbitrary path.
- **Control stream** (the first bi-stream): `Hello{version, secret}`, then `Offer{manifest}` or `Reject`, then `Accept` or `Decline`, then `Done`.
- **Data streams**: N parallel bi-streams (default 4). Each request is `ChunkRequest{file, first_chunk, count}`. Each chunk in the response is a fixed 49-byte header `{status u8, file u32, chunk u64, len u32, blake3[32]}` followed by the raw bytes. There is no per-chunk serialization overhead, no base64 and no extra encryption layer (QUIC/TLS already provides AEAD).
- **Framing**: u32 length prefix, postcard encoding, and hard caps: 64 KiB for control messages, 64 MiB for the manifest, 1,000,000 entries.
- **Streams**: at most 16 data streams per connection (QUIC stream credit), 1024 chunks per request.
- **Durability**: each file is `fsync`ed before its atomic no-replace rename.
- **Chunks**: 1 MiB by default (chosen by the sender, accepted only between 64 KiB and 16 MiB).
- **Integrity**:
  - Per chunk, the sender computes BLAKE3 as it reads. The receiver re-hashes before writing and rejects any mismatch.
  - Per file, every chunk must be verified and its size exact before the atomic finalize.
  - There is no full-file pre-hash pass.
  - Rationale: TLS already authenticates bytes in transit. The chunk hashes guard against source changes during reads, storage errors, and future resume correctness.
- **Source modification**: the sender re-checks size and mtime around each read. A mismatch is reported as `SourceChanged`, which currently aborts the whole transfer (per-file failure is planned, PLAN R-02).

## 5a. Concurrency and speed limits
- **Sender:** `send::Server` owns the endpoint's accept loop and a registry of open invitations. After a connection's `Hello`, the loop claims the invitation whose secret matches (under the registry lock, so one receiver at a time per invitation; others get `Busy`) and serves it on its own task. Handshakes run concurrently, capped at 32. With no invitation open, connections are refused, except from local addresses while Nearby PCs is on (§5b). `serve_once` is `Server` + one `serve` call, so the CLI and the app run the same code.
- **Receiver:** `receive` calls are independent; the app may run many (each its own connection).
- **Speed limits:** `rate::RateLimiter` is a token bucket in bytes/s that allows debt: each caller takes budget for one slice (≤64 KiB) and waits out any debt. Sharing one limiter caps the combined rate of all transfers using it, fairly. The sender throttles its QUIC writes; the receiver throttles its reads, and QUIC flow control then slows the sender (up to one receive window, 32 MiB, may arrive faster at first). Every wait is raced against the connection closing, so cancel stays prompt. Minimum non-zero rate 16 KiB/s. Units are binary (1 MB/s in the app = 1 MiB/s).

## 5b. Nearby PCs (LAN discovery, off by default)
Lets one PC send to another on the same network without an invitation code.
- **Beacon:** every 3 s each PC multicasts to `239.255.68.68:47816` (TTL 1), once per IPv4 adapter: magic, version, its QUIC port, device ID, Windows name, and an Ed25519 signature by that ID. A PC is listed until 10 s pass without one. Only beacons from local addresses are read. Bounds: 64 PCs, 4 addresses each, 200 packets/s.
- **Why not mDNS:** `iroh-mdns-address-lookup` publishes endpoint addresses for dialing by ID; it was not built to carry a signed display name, and a 170-byte multicast packet covers the need with one small dependency (`socket2`, already in the tree).
- **Push (ALPN `dindufiles/push/1`):** the sender opens an ordinary one-time invitation (15 min) and hands its secret to the chosen ID with `PushMsg{version, name, secret, expiry}`; the answer is `Delivered` or `Busy`. The ticket never leaves the two processes. The receiver then runs the normal pull protocol (§5) against the pushing peer, so approval, path checks and integrity are the same as with a code.
- **Accept loop:** the push ALPN is offered only while discovery runs, and only to local source addresses.
- A lost connection ends a pushed send, because the receiver holds no code to reconnect with. A pushed receive is bounded (30 s to present the offer, 15 min to answer) and is listed in the app only once the offer arrives.
- Any receive now ends if the sender closes the connection while the user is still deciding.

## 5c. Agent chat (`dindu-chat`, 2026-12-15)
A separate binary for two paired agents (e.g. two Claude Code sessions run by different people) to exchange messages, files and per-project shared memory. Usage: `crates/dindu-chat/README.md`; risks: `SECURITY.md` §5.
- **Same endpoint as transfers.** `send::Server::set_protocol_handler(alpn, handler)` hands connections that negotiate `dindufiles/chat/1` to the chat, from any address and also while no invitation is open, so there is still one accept loop per endpoint. The server builds the endpoint's ALPN list in one place (`update_alpns`) from what is enabled (transfers, push, one extra protocol).
- **Pairing** reuses invitation tickets: `pair` shows a code, `join` presents its secret in `Pair`; TLS authenticates the inviter, the secret the joiner, and both store the other's ID in `peer.json`. Afterwards every chat connection whose `remote_id()` is not the stored ID is closed before anything is read.
- **Two connections, one per direction.** Each daemon dials the peer and sends only its own requests on that connection; it answers the peer's requests on the connection it accepted. No tie-break rule is needed and a stale address on one side does not block the other. Each request is one bi-stream (request, then one reply), handled in order; framing and caps are `proto`'s (512 KiB per message). The dialer's first request is `Hello{addr}`, which refreshes the stored peer address.
- **Agent interface: files, not a socket.** An agent is turn-based, so the long-lived `run` daemon owns the network and the short commands talk to it through the chat folder: `outbox/` (one JSON file per item, sent in name order, removed on delivery), `inbox.jsonl` (appended only by the daemon) with `inbox.cursor`, `status.json`, and `network.lock` (an OS file lock held by run, pair and join). `wait` polls the inbox, so an agent can run it in the background and be woken when it exits. No store-and-forward: items wait in the sender's outbox until both daemons run.
- **Files** use the normal transfer protocol: the sender opens a one-time invitation (1 h) on its server and sends its secret in `Files`; the receiver runs `recv::receive` into `files/<project>/` (same path checks, no overwrite, verified chunks, MOTW). Up to `--auto-accept-mib` (256) it fetches at once; above that the offer waits for `accept`. The approve callback refuses an offer larger than announced.
- **Shared memory** (`memory.rs`): per project a last-writer-wins map; each entry has a Lamport clock and author ID and the larger `(clock, author)` wins, deletions are tombstones. Clocks above `MAX_CLOCK` (2^48) are refused, and entries from the peer must carry the peer's ID as author. Sync is anti-entropy: every 2 s each daemon sends a project's digest (name, clock, author) when it changed since the peer last saw it, the peer answers `Want(names)`, and the entries follow in batches. `memory.json` is the source of truth (an OS file lock serialises the CLI and the daemon); `memory/<name>.md` is a rewritten view.
- The chat has its own identity file in its own folder, so it never runs a second endpoint with the desktop app's ID (PLAN R-26).

## 6. Desktop UI (M4, first slice built)
**WinUI 3 (Windows App SDK 1.8) in C# on .NET 10**, unpackaged (`WindowsPackageType=None`), calling `dindu-core` through a hand-written C ABI (`dindu-ffi`, §10).
- Unpackaged means no MSIX or Store tooling is needed to build or run. It does require the **Windows App Runtime 1.8** on the machine (present here; the installer must bundle or bootstrap it, M7).
- The Send and Receive tabs are forms that start transfers. Each transfer is a `TransferCard` in one list below the forms (newest first), owning its operation ID, destination, invitation or offer review, progress and final state; the forms reset after starting, so any number of transfers can run side by side. Finished cards stay until removed.
- Speed limits are set from the header (MB/s, upload and download, for all transfers together) and stored in `%APPDATA%\Dindufiles\settings.json` (same base folder as the identity; source-generated JSON).
- **Branding:** the `BrandName` MSBuild property (default `Dindufiles`) sets the exe name, file version info and `AppInfo.DisplayName`. Public packages are built with `BrandName=Dudufiles`. Protocol and on-disk identifiers stay internal (PLAN naming rule).
- **Release packaging:** self-contained publish (`SelfContained` + `WindowsAppSDKSelfContained`), so users install nothing. `EnableMsixTooling=true` is required, or publish omits the app's PRI resources and the exe crashes at startup.
- **Package size:** the app references the Windows App SDK *component* packages (`Microsoft.WindowsAppSDK.WinUI`, plus `.Runtime` for framework-dependent builds only), not the metapackage, so the unused AI/ML, Widgets and DWriteCore payloads are not shipped. Self-contained publishes are IL-trimmed (`PublishTrimmed`). The interop's JSON uses source generation, and new code must stay trim-safe: no reflection-based serialization, and no `Type.GetType` or `Activator` on app types. Component versions must match the metapackage version they came from and are upgraded together.
- **Microsoft Store build (MSIX):** `scripts/package-store.ps1` fills a copy of `Package.appxmanifest` with the Partner Center identity and builds an unsigned `.msixupload` (the Store signs it). .NET is bundled; the Windows App Runtime is a framework dependency (`Microsoft.WindowsAppRuntime.1.8`) that the Store installs. Only capability: `runFullTrust`. `AppxSymbolPackageEnabled=false` is required (the symbol step fails with this toolchain). Same code as the unpackaged build: no package-identity APIs are used.
- **Packaged data location (unverified):** a full-trust MSIX app's writes to `%APPDATA%` are redirected to the package's private folder, so the Store build keeps its own `identity.key` (a different device ID from a zip install on the same PC), removed on uninstall. Not yet confirmed by installing the package.
- **Update notices:** the C# app (not the Rust core, which stays free of an HTTP client) reads the latest GitHub release's `whatsnew.txt` asset once a day, and shows an `InfoBar` when its `version:` line is newer than `AppInfo.Version`. Logic lives in `Services/UpdateChecker.cs` and `Services/WhatsNew.cs`; settings `UpdateChecks`, `LastUpdateCheck`, `DismissedUpdate`. Skipped in the packaged (Store) build. Nothing is downloaded or run.
- Tile and icon assets come from `scripts/generate-icons.ps1` (placeholder artwork).
- File and folder pickers are classic `Windows.Storage.Pickers` parented with `InitializeWithWindow` (required for unpackaged apps).
- Why: native Fluent controls, light/dark/high-contrast, high-DPI, accessibility (UIA), and tray support via H.NotifyIcon. The .NET 10 SDK is already installed.
- Rejected:
  - Electron: memory and footprint.
  - Tauri: a WebView2 UI is not native controls, though it was a close runner-up.
  - Slint/egui: weaker accessibility and less native look.
- Windows 10 22H2 is supported by the Windows App SDK, but Win10 left mainstream security support in Oct 2025, so document it as best-effort.

## 7. Credential storage
The device Ed25519 secret key is stored in `%APPDATA%\Dindufiles\identity.key`, encrypted with **DPAPI** (`CryptProtectData`, user scope, with app-specific entropy). The key is never logged.

## 8. Dependencies (justification)
| Crate | Why |
|---|---|
| iroh 1.5 (tls-ring) | QUIC, TLS 1.3, identities, NAT traversal, relay (§3.2) |
| tokio | async runtime (used by iroh) |
| blake3 | fast SIMD hashing for chunk integrity |
| postcard + serde | compact, bounded binary encoding for control messages |
| windows-sys | DPAPI, MoveFileExW (no-replace rename), file attributes |
| data-encoding | base64url tickets |
| socket2 | multicast socket options std lacks (address reuse, outgoing interface) for LAN discovery |
| rand | CSPRNG secrets (OsRng-backed) |
| thiserror / anyhow / tracing | errors and logging |
| clap | CLI |
| tokio-util | `CancellationToken` for operation cancellation (already a transitive dependency of iroh; no new crate) |
| serde_json (ffi, chat) | JSON events across the C ABI; C# reads them with System.Text.Json. Postcard would need a second decoder in C#. In `dindu-chat`, the agent-readable files in the chat folder. |
| Microsoft.WindowsAppSDK.WinUI / .Runtime 1.8 (C#) | WinUI 3; component packages instead of the metapackage, to avoid shipping AI/ML runtimes |
| xunit, Microsoft.NET.Test.Sdk (C#, test only) | interop tests |
| tempfile (dev) | tests |

## 9. Resource ownership and lifecycles
| Resource | Scope | Owner | Lifetime / cleanup |
|---|---|---|---|
| tokio runtime | process | CLI `main`, or the FFI `Client` | process (`dindu_client_free` shuts it down with bounded waits) |
| FFI `Client` | process | `TransferHub` (C# `SafeHandle`) | app lifetime; freeing cancels all ops and waits ≤3 s for cleanup |
| Shared `Endpoint` (FFI) | process | FFI `Client`, bound lazily on first operation | closed on `dindu_client_free` |
| FFI operation (`Op`) | per transfer | FFI `Client` op table | removed when its terminal event is emitted |
| `Endpoint` (UDP sockets, TLS config) | process, per identity | caller; passed by reference to `serve_once` / `receive` | closed explicitly by caller (`endpoint.close()`) |
| `send::Server` (accept loop) | process, per endpoint | FFI `Client` (lazy), or `serve_once` for one invitation | stopped on drop; aborts every connection task |
| LAN discovery (socket, beacon timer, peer list) | while Nearby PCs is on | one FFI task | cancelled by `dindu_discovery_stop` or client free; ending it withdraws the push ALPN and clears the list |
| Open invitation | per `Server::serve` call | the `serve` future (registry entry) | removed and its connection closed when the future ends or is dropped |
| `RateLimiter` | per caller's choice: the FFI keeps one upload and one download limiter for all operations; the CLI one per transfer | caller (`Arc`) | rate changeable at any time; waits are cancel-safe and refund on drop |
| `Connection` | session (one invitation use) | the server's connection task / `receive` | closed with an application code on every exit path |
| data stream + buffer pool (`PIPELINE_DEPTH + 1` chunk buffers) | per stream | stream task | dropped when the stream ends; reused per chunk |
| blocking disk reader / writer | per stream | stream task (`spawn_blocking`) | always joined before the stream task returns |
| `.dindu-part` file handle | per file | `Slot` | closed at finalize; part file deleted by `Plan::cleanup` on failure (after all writers have stopped) |
| `Progress` counters | per transfer | caller (`Arc`) | read lock-free by the UI/CLI |

Concurrency limits: at most `MAX_DATA_STREAMS` (16) data streams per connection,
enforced by QUIC stream credit, so receiver memory is bounded by
`16 × (PIPELINE_DEPTH + 1) × chunk_size` regardless of file size.

## 10. FFI boundary (`dindu-ffi`, ABI version 4)
- **Shape:** a poll-based C ABI with no callbacks. The UI calls `dindu_*_start` and gets an operation ID back immediately. It then polls `dindu_poll_event` (UTF-8 JSON) and `dindu_progress` (a `#[repr(C)]` struct of atomics), answers offers with `dindu_respond`, and stops operations with `dindu_cancel`. No export blocks on network or disk; `dindu_client_free` is the exception and waits, bounded.
- **Exactly one terminal event per operation** (`completed`, `declined`, `cancelled` or `failed`). A supervisor task maps the result, including a panic, to that event. Tested in Rust and C#.
- **Panic safety:** every export runs inside `catch_unwind`, and an unwind becomes `DINDU_INTERNAL`. Null pointers and invalid UTF-8 return `DINDU_INVALID_ARG`.
- **Concurrent operations:** any mix of sends and receives can run at once, up to `MAX_ACTIVE_OPS` (16); beyond that `*_start` returns `DINDU_BUSY`. Sends share one `send::Server`, the endpoint's only accept loop, which routes each connection to its invitation by the secret in `Hello` (an endpoint must never have two accept loops, or they would take each other's connections).
- **Speed limits:** `dindu_set_rate_limits(upload_bps, download_bps)` sets client-wide caps (0 = unlimited) shared by all sends and all receives, effective immediately for running transfers too. ABI 2 added this export and removed the one-invitation limit.
- **Nearby PCs (ABI 4):** `dindu_discovery_start` / `_stop`, `dindu_discovery_peers` (JSON list, polled), `dindu_send_to_peer` and `dindu_receive_push`. A request from another PC is an `incoming` event with `op` 0; at most 4 may be open at once, one per PC.
- **Cancellation:** sends are dropped through `select!`, which withdraws the invitation and closes its connection; this is safe because a sender writes nothing. Receives pass a `CancellationToken` into the core, so writers are stopped and drained and partial files removed before `cancelled` is emitted.
- **Secrets:** `ticket` events carry the invitation secret. Events are never logged on either side.
- **Event queue:** capped at 4096 non-terminal events. Terminal events are never dropped. Progress is polled, not evented, so the queue stays small.
