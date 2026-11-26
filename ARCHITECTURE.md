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
    recv.rs            receiver: approval, plan, pipelined verified writes, finalize/cleanup
  dindu-cli/           `dindu` binary: id / send / receive / bench
  dindu-ffi/           C ABI (cdylib + rlib) over dindu-core for the desktop app (§10)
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

## 3. Connectivity policy (designed now, implemented in M2/M5)
- iroh uses the relay connection as the *coordination* channel for hole punching. Without any relay, only directly reachable addresses work (same LAN, a public IP, or a manual address).
- So there are two independent user settings:
  1. **"Use relay for connection setup"**: the relay carries only encrypted QUIC handshake and NAT traversal frames.
  2. **"Allow file data over relay"**: off by default.
- The engine watches `Connection::paths()`. If (2) is off, data requests are held until the *selected* path `is_ip()`. If no direct path appears within a timeout, the transfer fails with "direct connection not possible".
- Connection type shown to the user: `local direct` (private, link-local or loopback remote IP), `internet direct`, or `relayed`.

## 4. Pairing
- **M1 (done): invitation tickets.** `dindu1…` contains a base32 postcard payload {sender EndpointAddr (Ed25519 ID + direct addresses), 128-bit random secret, expiry}.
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

## 6. Desktop UI (M4, first slice built)
**WinUI 3 (Windows App SDK 1.8) in C# on .NET 10**, unpackaged (`WindowsPackageType=None`), calling `dindu-core` through a hand-written C ABI (`dindu-ffi`, §10).
- Unpackaged means no MSIX or Store tooling is needed to build or run. It does require the **Windows App Runtime 1.8** on the machine (present here; the installer must bundle or bootstrap it, M7).
- Both views stay alive and switch by visibility, so changing tabs never loses an active transfer.
- **Branding:** the `BrandName` MSBuild property (default `Dindufiles`) sets the exe name, file version info and `AppInfo.DisplayName`. Public packages are built with `BrandName=Dudufiles`. Protocol and on-disk identifiers stay internal (PLAN naming rule).
- **Release packaging:** self-contained publish (`SelfContained` + `WindowsAppSDKSelfContained`), so users install nothing. `EnableMsixTooling=true` is required, or publish omits the app's PRI resources and the exe crashes at startup.
- **Package size:** the app references the Windows App SDK *component* packages (`Microsoft.WindowsAppSDK.WinUI`, plus `.Runtime` for framework-dependent builds only), not the metapackage, so the unused AI/ML, Widgets and DWriteCore payloads are not shipped. Self-contained publishes are IL-trimmed (`PublishTrimmed`). The interop's JSON uses source generation, and new code must stay trim-safe: no reflection-based serialization, and no `Type.GetType` or `Activator` on app types. Component versions must match the metapackage version they came from and are upgraded together.
- **Microsoft Store build (MSIX):** `scripts/package-store.ps1` fills a copy of `Package.appxmanifest` with the Partner Center identity and builds an unsigned `.msixupload` (the Store signs it). .NET is bundled; the Windows App Runtime is a framework dependency (`Microsoft.WindowsAppRuntime.1.8`) that the Store installs. Only capability: `runFullTrust`. `AppxSymbolPackageEnabled=false` is required (the symbol step fails with this toolchain). Same code as the unpackaged build: no package-identity APIs are used.
- **Packaged data location (unverified):** a full-trust MSIX app's writes to `%APPDATA%` are redirected to the package's private folder, so the Store build keeps its own `identity.key` (a different device ID from a zip install on the same PC), removed on uninstall. Not yet confirmed by installing the package.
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
| data-encoding | base32 tickets |
| rand | CSPRNG secrets (OsRng-backed) |
| thiserror / anyhow / tracing | errors and logging |
| clap | CLI |
| tokio-util | `CancellationToken` for operation cancellation (already a transitive dependency of iroh; no new crate) |
| serde_json (ffi only) | JSON events across the C ABI; C# reads them with System.Text.Json. Postcard would need a second decoder in C#. |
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
| `Connection` | session (one invitation use) | `serve_once` / `receive` | closed with an application code on every exit path |
| data stream + buffer pool (`PIPELINE_DEPTH + 1` chunk buffers) | per stream | stream task | dropped when the stream ends; reused per chunk |
| blocking disk reader / writer | per stream | stream task (`spawn_blocking`) | always joined before the stream task returns |
| `.dindu-part` file handle | per file | `Slot` | closed at finalize; part file deleted by `Plan::cleanup` on failure (after all writers have stopped) |
| `Progress` counters | per transfer | caller (`Arc`) | read lock-free by the UI/CLI |

Concurrency limits: at most `MAX_DATA_STREAMS` (16) data streams per connection,
enforced by QUIC stream credit, so receiver memory is bounded by
`16 × (PIPELINE_DEPTH + 1) × chunk_size` regardless of file size.

## 10. FFI boundary (`dindu-ffi`, ABI version 1)
- **Shape:** a poll-based C ABI with no callbacks. The UI calls `dindu_*_start` and gets an operation ID back immediately. It then polls `dindu_poll_event` (UTF-8 JSON) and `dindu_progress` (a `#[repr(C)]` struct of atomics), answers offers with `dindu_respond`, and stops operations with `dindu_cancel`. No export blocks on network or disk; `dindu_client_free` is the exception and waits, bounded.
- **Exactly one terminal event per operation** (`completed`, `declined`, `cancelled` or `failed`). A supervisor task maps the result, including a panic, to that event. Tested in Rust and C#.
- **Panic safety:** every export runs inside `catch_unwind`, and an unwind becomes `DINDU_INTERNAL`. Null pointers and invalid UTF-8 return `DINDU_INVALID_ARG`.
- **One invitation at a time per client:** two `serve_once` loops on one endpoint would steal each other's connections and bad-secret budget. A second `send_start` returns `DINDU_BUSY`. A dispatcher keyed on invitation would lift this (PLAN R-20).
- **Cancellation:** sends are dropped through `select!`, which is safe because a sender writes nothing. Receives pass a `CancellationToken` into the core, so writers are stopped and drained and partial files removed before `cancelled` is emitted.
- **Secrets:** `ticket` events carry the invitation secret. Events are never logged on either side.
- **Event queue:** capped at 4096 non-terminal events. Terminal events are never dropped. Progress is polled, not evented, so the queue stays small.
