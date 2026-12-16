# Dindufiles: Development Plan

This is the authoritative development record across sessions and AI instances.
Update it after every significant change. Mark an item done only when it is
implemented **and** tested. Label each test result as *unit*, *integration (in-process)*,
*loopback benchmark*, *simulated network* or *real-world*.

> **Naming rule (from the project owner):** "Dindufiles" is the internal/development name only.
> Any public release (GitHub repository, installers, binaries, store listings, docs for users)
> must use the name **Dudufiles**. Nothing has been published yet.
>
> **Decided 2026-11-25 (owner):** protocol and on-disk identifiers keep the internal name
> as hidden implementation details: ALPN `dindufiles/xfer/1`, ticket prefix `dindu1`,
> `.dindu-part`, `%APPDATA%\Dindufiles`, the DPAPI entropy string, and crate/binary names.
> Only user-visible branding (`AppInfo.DisplayName`, window titles, installer and store names,
> user docs, release artifact names) must say **Dudufiles** in public builds.
> Where an internal identifier is visible to users (for example the `dindu1` prefix in invitations or
> the `.dindu-part` suffix), that is accepted.

> Note: the original requirements document was cut off partway through
> "Milestone 7: Distribution" (it ends at "Establish signed release"). Anything
> after that point is unknown. Ask the project owner before planning past it.

---

## 1. Current status (2026-11-25)

Source is hosted in the GitHub repository `teton-dev/dudufiles` (renamed from `dindufiles` by the owner
on 2026-12-11; first push 2026-12-10). It was private when this was written; the owner has said
they will make it public, which the in-app update notice (§4.8) needs.

2026-12-10: shorter invitation codes and a free-space check for downloads (§4.6), and a Codex
review whose findings are open (§9.4).
2026-12-11: optional LAN discovery, "Nearby PCs" (§4.7). **Not yet tried between two real PCs.**
2026-12-15: `dindu-chat`, an encrypted channel for two paired agents with files and per-project shared memory (§4.9). **Same machine only.**

| Milestone | Status |
|---|---|
| M0: Research and architecture | **Done**. Decisions are in `ARCHITECTURE.md`. The raw-network baseline has not been run (no second host or iperf3, see §6.2). |
| M1: Encrypted direct transport and CLI transfer | **Done**, verified by unit and in-process integration tests plus loopback benchmarks only. **No real two-machine transfer has been run yet.** |
| M2: Internet connectivity (signaling, NAT traversal, pairing codes) | **Started** (§4.5): NAT traversal and relayed fallback through n0's public relays, on by default with a direct-only switch. Verified through the real relay on one machine only; **no cross-network test yet**. Not done: relay-for-setup-only mode, self-hosted relay (M5), pairing codes. |
| M3: Production transfer engine (resume, persistence, reconnection) | Partially started. M1 already includes the pipelined multi-stream engine, directories, `.dindu-part` files and atomic finalize. Missing: resume, pause, reconnection, persistent state. |
| M4: Windows desktop app | **In progress.** WinUI 3 app (see §4.1) with send, receive, offer review, live progress, cancel and connection type over the `dindu-ffi` C ABI, **multiple simultaneous transfers** and **upload/download speed limits** (§4.4). Not yet built: trusted devices, other settings, tray, notifications, QR codes, installer. |
| M5: Relay and self-hosting | Not started |
| M6: Optimization and security hardening | Not started. Single-connection throughput ceiling identified (§6.1, R-07). |
| M7: Distribution | **Started:** `scripts/package-release.ps1` builds a self-contained, unsigned `Dudufiles-<ver>-win-x64.zip` (see §4.2). Microsoft Store (MSIX) packaging is built and waiting on Partner Center identity values (§4.3). Not done: Store submission, auto-update, ARM64. Public name must be **Dudufiles** (see naming rule above). |

### Immediate next steps
1. **Real two-machine test** with the desktop app and the CLI: copy the release build to a second Windows PC, run iperf3 for a baseline, and record throughput.
2. **M4 next slice:** trusted devices (remember peer IDs, approve-on-connect), settings (download folder, conflict default, port, expiry), tray icon and notifications, and an automated UI smoke test in the repo (T-09).
3. **R-07 (perf):** profile the ~3 Gbit/s single-connection ceiling before tuning.
4. **R-08 (perf):** batch small files per request, and measure fsync cost separately.
5. **M3 resume:** a `.dindu-state` sidecar with a verified-chunk bitmap; keep part files once resume exists (R-05).
6. **M2:** a real cross-network test (two PCs on different home networks), then an optional "relay for setup only" mode (hold data until a direct path), then PAKE pairing codes.
7. Fuzz targets (T-01) and `cargo audit` in CI.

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
- [x] Receive cancellation through the core (`CancellationToken`): writers drained, partial files removed, `Cancelled` reported; CLI Ctrl-C uses it. **I** (`cancel_mid_transfer_cleans_up`)
- [x] Bidirectional-override characters rejected in peer filenames. **U**

### 4.2 Release packaging (M7, first step)
- [x] `scripts/package-release.ps1`: `dotnet publish` Release, **self-contained** (.NET + Windows App SDK runtimes bundled), brand **Dudufiles** via `-p:BrandName`, version from `Cargo.toml`. Symbols are moved to `dist/symbols/`. The zip includes README.txt and THIRD-PARTY-LICENSES.txt, and the script writes a SHA-256 file.
- [x] **Size reduction (2026-11-25):** the zip went from 90 MB (224 MB unpacked, 514 files) to **34.6 MB** (83.4 MB unpacked, 290 files), measured on the same version.
  - Windows App SDK component packages (`Microsoft.WindowsAppSDK.WinUI` + `.Runtime`) replace the metapackage. This drops the unused AI/ML (onnxruntime, DirectML), Widgets and DWriteCore payloads. `Runtime` is referenced only for framework-dependent builds, because when it is present the self-contained targets copy the whole runtime MSIX.
  - IL trimming (`PublishTrimmed`) for self-contained publishes. The interop JSON was moved to source generation (`InteropJson`) to make it trim-safe. The only trim warnings are the collapsed IL2104 warnings for Microsoft's `WinRT.Runtime` and `Microsoft.Windows.SDK.NET` (IL2081 in CsWinRT generic fallback paths, accepted). `package-release.ps1` fails on any other trim warning.
  - Trimmed build verified on this machine. **G**: launches from a fresh extraction with all runtimes loaded from the folder; CLI → GUI receive of a Unicode folder (offer list, accept, progress, completion), byte-identical with MOTW; Copy device ID to the clipboard; the Add files and Add folder pickers open and cancel without a crash; clean exit (code 0).
  - Picker selection in the trimmed zip build was **confirmed manually by the owner** (2026-11-25). Automated checks can't confirm it: the new Windows picker runs in a separate `PickerHost` process, and keyboard automation no longer completes a selection in any build (a test-harness limitation, T-09). A full GUI send → CLI receive on the trimmed build has not been checked byte-for-byte.
- [x] `Dudufiles-0.1.0-win-x64.zip` (before the size reduction: 90 MB, 512 files). Extracted to a fresh folder it starts as "Dudufiles 0.1.0", and coreclr, the Windows App Runtime, Microsoft.UI.Xaml and dindu_ffi all load **from the extracted folder** (not the installed runtime). It received a CLI transfer: byte-identical, MOTW present. **G**
- [x] Bug found: `dotnet publish` omitted the app's `.pri`/`.xbf` resources for the unpackaged app, so the published exe crashed at startup (`0xc000027b` in Microsoft.UI.Xaml.dll). Fixed with `EnableMsixTooling=true`, verified by rerunning the package and the launch test.
- [ ] Not verified on a clean PC without the Windows App Runtime or .NET installed (the module-origin check is indirect evidence).
- [ ] Unsigned: SmartScreen will warn. Code signing is still open for the zip (R-29). Store packages are signed by Microsoft (§4.3).
- [x] MIT `LICENSE` added (owner's choice); the package script ships it as LICENSE.txt, and `Cargo.toml` declares `license = "MIT"`.

### 4.3 Microsoft Store packaging (M7, chosen distribution route 2026-11-25)
Why the Store: Store-distributed MSIX packages are signed by Microsoft, which is free and avoids SmartScreen warnings. Individual developer registration is free.
- [x] `Package.appxmanifest` (placeholder identity, brand Dudufiles, `runFullTrust` only, min 10.0.19041) and `scripts/package-store.ps1`. The script validates the Store version rules (major ≥ 1, fourth part 0) and the `CN=` publisher, and writes `dist/store/Dudufiles_<ver>_x64[_PLACEHOLDER].msixupload`.
- [x] After the size reduction the placeholder `.msixupload` is **14.2 MB** (was 48.5 MB): MSIX packaging uses the trimmed publish pipeline (CoreLib 2.65 MB instead of 15.3 MB), and the Windows App Runtime remains a framework dependency (`Microsoft.WindowsAppRuntime.1.8`). The trimmed package itself has not been run (not installable here), but it is built from the same trimmed IL as the tested zip.
- [x] Placeholder build succeeds. The unpacked MSIX contains `Dudufiles.exe`, `dindu_ffi.dll`, `resources.pri`, the bundled .NET runtime and the tile assets, and depends on `Microsoft.WindowsAppRuntime.1.8`.
- [x] Placeholder icon set and `AppIcon.ico` (`scripts/generate-icons.ps1`); the exe and the window use the icon.
- [x] Store screenshots `store/screenshots/1-send.png`, `2-offer.png`, `3-progress.png` (1366x768, demo identity and demo files). Listing draft in `store/LISTING.md`; privacy policy in `PRIVACY.md`.
- [ ] **Blocked on the owner:** Partner Center account, name reservation, identity values (Identity Name, Publisher, PublisherDisplayName), and a public URL for `PRIVACY.md`.
- [ ] Not installed or run as a package (Developer Mode is off and the session is not elevated). The Windows App Certification Kit (WACK) has not been run. The packaged `%APPDATA%` redirection of `identity.key` is unverified.
- [ ] Icons are placeholder artwork.
- [ ] The Store screenshots predate the transfer list and speed-limit control (2026-11-25) and should be retaken before submission.

### 4.1 Desktop app (M4, first slice)
Test levels: **F** = Rust tests through the C ABI, **C** = C# xunit through P/Invoke, **G** = GUI driven by UI Automation on this machine (not in the repo yet, T-09).
- [x] `dindu-ffi` C ABI: client lifecycle, device ID, send/receive start, offer respond, cancel, progress, JSON events; exactly one terminal event per op; busy second send; invalid arguments return error codes, never crash. **F** (5 tests)
- [x] C# interop (`SafeHandle`, LibraryImport, UTF-8 marshalling, native DLL built by MSBuild and copied to output): Unicode folder transfer, stable device ID, single failed event for a bad ticket, bounded dispose with a running op. **C** (4 tests)
- [x] App receive flow: paste invitation, choose folder (real folder picker), Connect, offer review (sender ID, connection type, file list, sizes), Accept, completion with Open folder. CLI → GUI, byte-identical, MOTW present. **G**
- [x] App send flow: Add folder (real picker), Create invitation, ticket shown with Copy, recipient connects, completion. GUI → CLI, byte-identical. **G**
- [x] Live progress (bytes, %, smoothed and average speed, ETA, files, connection) during a 2 GiB receive (about 165 MB/s loopback in the debug app build), and Cancel mid-transfer: state "Cancelled", partial file removed, sender sees "receiver stopped". **G**
- [x] Window close with no active transfer exits in about 0.1 s. **G**
- [x] **Add files** (multi-file picker, 6 files) and **Decline** in the GUI: "Nothing was saved", destination folder empty, CLI sender reports declined. **G** (Store-screenshot session, 2026-11-25)
- [ ] Never exercised: drag-and-drop onto the drop zone; Copy buttons (clipboard); close-while-transferring confirmation dialog; the error InfoBars; light theme, high contrast, high DPI and keyboard-only use (not inspected).
- Dark theme and Mica rendering inspected by screenshot only.

---

### 4.4 Simultaneous transfers and speed limits (M4, 2026-11-25)
- [x] Core `send::Server`: one accept loop per endpoint routes connections to any number of open invitations by secret; per-invitation expiry, cancel and claim (`Busy` for a second receiver); concurrent handshakes capped at 32; refuses connections when nothing is offered. `serve_once` now runs on it (all earlier tests unchanged except the bad-attempt limit, now a server option). **U, I**
- [x] Core `rate::RateLimiter` (token bucket with debt, 64 KiB slices, live rate changes, cancel-safe refunds) applied to sender writes and receiver reads; waits raced against connection close. **U, I**
- [x] CLI: `send --limit` and `receive --limit` (e.g. `5M` = 5 MiB/s, minimum 16K). Parsing unit-tested; two-process runs of 32 MiB with `--limit 8M` took 4.0 s on either side, byte-identical.
- [x] Review fixes before completion: reaching the bad-secret limit no longer revokes invitations that are serving a receiver (test `bad_secrets_do_not_interrupt_a_running_transfer`); the Reject is sent before invitations are ended; unlimited transfers use the original single write/read path; waiting streams re-check the rate every 250 ms (unit test); the app no longer overwrites a saved limit while loading (restart verified: both limits restored).
- [x] FFI ABI 2: concurrent operations (cap 16, `DINDU_BUSY` beyond), client-wide `dindu_set_rate_limits`. **F, C**
- [x] App: per-transfer cards in one list (offer review, invitation, progress, final state each per card), forms reset after starting; header speed-limit flyout (MB/s, saved to `settings.json`). Two simultaneous receives under a limit verified in the trimmed build. **G**
- [ ] **Not verified in the GUI:** several simultaneous *sends* (needs the file/folder picker, which UI Automation cannot complete here; covered by core, FFI and C# tests), an upload limit in the app, changing a limit mid-transfer in the app (the core re-checks the rate every 250 ms, unit-tested), and closing the window with several transfers running.

### 4.5 Internet connectivity: hole punching + relay fallback (M2, 2026-11-25)
Reported problem: a receiver in another part of the country could not connect, and the invitation did not show the public IP. Cause: the endpoint was direct-only (no relay, so no public-address discovery, no hole punching).
- [x] `NetConfig::use_relays` (`RelayMode::Default`, n0 public relays); no address lookup/publishing. `net::wait_online` waits ≤5 s for the home relay before an invitation is made, so the ticket carries the relay URL and the relay-reported public IP. Verified: CLI `send` now lists the public IP and the relay.
- [x] Path changes reported (`SendEvent::PathChanged`, `ReceiveOptions::path_events`, FFI `path_changed` event; 1 s polling).
- [x] CLI: relays on by default, `--direct-only` (global). App: relays on by default; "Connect across the internet" switch in the header flyout (saved; applies after restart). Invitation card says which relay is used.
- [x] FFI ABI 3: `dindu_client_new(..., use_relays, ...)`, `relay` field in `ticket` events.
- [x] Real-relay tests (ignored by default, need internet): core `transfer_via_public_relay` and FFI `relay_transfer_through_the_abi`. A ticket with **only** the relay URL connects through `usw1-1.relay.n0.iroh.link`, starts relayed, and switches to `direct (local network)` after hole punching (both ends on this machine). **R**
- [ ] **Not verified:** two different networks / real NATs (needs a second site), symmetric NAT (relay-only throughput), the app GUI with relays (covered through FFI and C# builds only), and the Store build with relays.
- [ ] Follow-ups: "relay for setup only" mode; optional self-hosted relay (M5); consider showing the relay region.

### 4.6 Shorter invitations and disk space (2026-12-10)
- [x] New invitation format (`ticket.rs`, same `dindu1` prefix, so codes from earlier builds are rejected as "different app version"). Measured on this PC with the CLI: **195 → 109 characters** with a relay (3 IPv4 addresses), **122 → 98** direct-only (2 IPv4). Codes from one device now share only the prefix (masking; the truly random part is still the 16-byte secret, and the 32-byte device ID is fixed). **U**, real CLI transfers on one machine, both real-relay tests.
- [x] An accepted download that cannot fit fails before anything is created, naming the folder and the sizes; the invitation stays open. Free space is queried with `GetDiskFreeSpaceExW`; files skipped by the Skip policy do not count. **U, I** (the test offers a 1 EiB declared size; no genuinely full drive was tried).
- [x] A drive that fills up while receiving adds advice to the error. **U** (synthetic `ERROR_DISK_FULL`).
- Not covered: other running transfers competing for the same space, and FAT32's 4 GiB per-file limit.

### 4.8 Update notices (0.1.4, 2026-12-11)
Owner's choices: on by default with a toggle; the repo will be public; a `whatsnew.txt` carries the notes and the app shows a truncated version. Privacy text in `PRIVACY.md`, risks in `SECURITY.md`.
- [x] `whatsnew.txt` at the repo root: first line `version: X.Y.Z`, then the notes (Markdown headings allowed). It is attached to each GitHub release as an asset; the app reads `https://github.com/teton-dev/dudufiles/releases/latest/download/whatsnew.txt`. `scripts/package-release.ps1` refuses to package when its version differs from `Cargo.toml`.
- [x] `Services/UpdateChecker.cs` + `Services/WhatsNew.cs` (UI-free, also compiled into the interop tests): one HTTPS GET, 10 s timeout, 16 KiB cap, three-part numeric versions compared as numbers, notes shown as plain text cut to 280 characters, link fixed in code. Nothing is downloaded or run. **U** (14 xunit cases incl. a local HTTP server).
- [x] App: `AppSettings.UpdateChecks` (default on), `LastUpdateCheck` (one check per day), `DismissedUpdate`; an `InfoBar` under the header; toggle in the Connections flyout; skipped in the Store (MSIX) build via `GetCurrentPackageFullName`.
- Release steps: bump `Cargo.toml` and the csproj fallback version; edit `whatsnew.txt`; `pwsh scripts/package-release.ps1`; push; `gh release create vX.Y.Z <zip> <zip>.sha256 whatsnew.txt --notes-file <whatsnew.txt without its first line>`.
- **Not verified:** the live URL (the repo was private when built, so the real request returns 404 until it is public and a release carries `whatsnew.txt`).

### 4.7 Nearby PCs: LAN discovery and click to send (2026-12-11)
Owner's choices: off by default; click a listed PC to send, which gets an accept/decline pop-up; PCs are shown by Windows name. Design in `ARCHITECTURE.md` §5b, risks in `SECURITY.md` §5.
- [x] Signed multicast beacon, bounded peer list, push protocol, C ABI 4, C# interop, app toggle, list and pop-up. **U, I**, interop test, and **G** with two copies of the app on one PC (separate `APPDATA`): discover each other, decline, accept (file byte-identical), "Not now" then answer on the card, second request while one waits is refused with a reason, closing with an offer waiting asks first, turning it off removes the PC from the other list, a sender cancelling closes the pop-up, and the close confirmation is not held up by queued offers.
- [x] Reviewed by a separate Opus agent (2026-12-11); its five defects are fixed: requests that never produce an offer left cards behind and could hold all incoming places indefinitely (now listed only on offer, 30 s / 15 min limits, buffers grow with data), a request could be acknowledged with no operation slot free, the NetBIOS name was announced instead of the PC name, and queued pop-ups delayed the close confirmation. The operation-slot fix is checked by reading only; the PC-name fix cannot be told apart on this PC (both names are the same).
- Open: a hostile device that presents an offer and withdraws it, repeatedly, still leaves a failed card each time (a per-device cooldown would limit it).
- Pushed downloads use the Receive tab's folder and conflict choice (default: Downloads, keep both).
- **Not verified:** two real PCs; multicast on a real switch or Wi-Fi (some access points isolate clients); PCs with several adapters or a VPN; the Windows Firewall flow (prompts for the dev build and both test programs were left unanswered on this PC's Public network); the MSIX build.
- Not done: IPv6 discovery, CLI support, remembering trusted PCs.

### 4.9 Agent chat: `dindu-chat` (2026-12-15)
Owner's request: a basic chat between two specific Claude agents (this one and another user's) over a direct encrypted channel, with files, based on Dudufiles; then shared memory that syncs per project. Owner's choices: files from the paired peer are auto-accepted up to a size cap (256 MiB), larger ones wait for `accept`; shared memory is a **separate** per-project folder, never the agent's private memory. Design in `ARCHITECTURE.md` §5c, risks in `SECURITY.md` §5, usage in `crates/dindu-chat/README.md`.
- [x] Core: `send::Server::set_protocol_handler` (an extra ALPN on the one accept loop, accepted while idle and from any address); ALPN list built in one place.
- [x] `crates/dindu-chat`: pairing with an invitation code (wrong secret refused, re-pair needs `--replace`), peer pinning, daemon with one dialed connection per direction and reconnect backoff, file-based outbox/inbox/status, files via the normal transfer protocol (auto-accept cap, `accept` for larger), LWW shared memory with anti-entropy sync and a `.md` view. **U** (memory merge, names, store, clock bound, forged author), **I** (`two_agents`: pairing, text both ways, small and large files byte-identical, memory both ways and delete, a stranger refused; disabling the pinning check makes it fail).
- [x] Two processes on this PC with relays on (the path chosen was `direct (local network)` throughout; the relay path itself was not exercised): pair, both daemons, connection still up after 75 s idle, message and memory both ways, peer daemon stopped, two items queued and delivered after its restart, `wait` woke on arrival, 300 KB file byte-identical.
- **Not verified:** two real machines or networks; a non-Windows peer (should build, untested; its key is stored unencrypted); a Claude agent actually driving it end to end; `--direct-only` across processes (covered in-process with fixed ports).
- Review fixes (advisor, 2026-12-15): peer clocks are bounded (`MAX_CLOCK`, so a huge clock cannot make local writes wrap and lose); entries from the peer must be authored by the peer (no notes in our name, so our own notes are not restored from the peer after local data loss); the stranger test now requires the handshake to succeed.
- Known gaps: delivery is at-least-once (a lost reply resends a message; no message IDs, so duplicates are possible); auto-accepted fetches have no concurrency or total-size cap (each is ≤256 MiB and the core checks free space per transfer); `status` keeps saying "connected" after the peer's daemon dies until QUIC notices (idle timeout, not measured); one peer only; tombstones are never pruned; no store-and-forward; the stored peer address can go stale if both sides change relay and address while apart (re-pair).

## 5. Known bugs and limitations
- With relays on, connections across home routers rely on n0's public relays (third-party infrastructure, no SLA; they see IPs, endpoint IDs and traffic volume). Hole punching fails on some networks (e.g. symmetric NAT on both ends); the transfer then runs over the relay, which can be much slower. With "direct only", peers must be directly reachable. The Windows Firewall prompts on first `send`.
- The relay connection is made at the first transfer (at launch if Nearby PCs is on) and kept until the app closes.
- Nearby PCs needs the app allowed through Windows Firewall on both PCs; if it is blocked, the list is simply empty (the app's hint says so). IPv4 only. A PC's name is whatever it announces.
- No persistent resume. On an in-process failure or a cancel (CLI Ctrl-C, app Cancel or close), unfinished `.dindu-part` files are deleted and finalized files are kept. Only a **hard kill or crash** of the receiver leaves `.dindu-part` files, and a rerun then names its output `name (1)` (R-15, superseded by resume).
- Unauthenticated peers can each hold one of 32 handshake slots for up to the 15 s hello timeout; beyond that, new connections are refused until slots free up (R-03, mitigated).
- Five unknown-secret attempts revoke **all** invitations still waiting for a receiver (they cannot be attributed to one; running transfers continue); anyone who can reach the port can therefore cancel waiting invitations (DoS).
- A receiver-side speed limit can be exceeded briefly at the start (up to one 32 MiB QUIC receive window is buffered before reads are paced).
- Directory symlinks and junctions on the **sender** side are skipped, not followed (by design).
- TOCTOU: a local attacker on the receiving machine who can swap a directory for a junction between the check and the create could redirect writes (R-04).
- Ticket expiry uses the sender's clock.
- The ticket exposes every local IPv4 address and one IPv6 address to the recipient (privacy, documented in `SECURITY.md`).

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
| 2026-11-25 | 2 GiB, after `send::Server` + limiter (unlimited), interleaved with the previous commit's build | streams 4, chunk 1 MiB | new 336 / 196 / 278 MiB/s vs old 330 / 277 / 284 MiB/s. The machine was in interactive use, so runs are noisy (lower than the 355–362 above for both builds); no regression distinguishable from noise. |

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
- Unauthenticated-peer slot holding (R-03, mitigated by the 32-slot cap)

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
| 2026-11-25 | `cargo test --workspace` (after the M4 slice) | 26 unit + 9 core integration + 5 FFI passed, 1 ignored |
| 2026-11-25 | `cargo clippy --workspace --all-targets`, `cargo fmt --check` | clean |
| 2026-11-25 | `dotnet build Dindufiles.App -p:Platform=x64` | 0 warnings, 0 errors |
| 2026-11-25 | `dotnet test Dindufiles.Interop.Tests -p:Platform=x64` | 4 passed |
| 2026-11-25 | GUI via UI Automation (CLI↔GUI both directions, 2 GiB progress + cancel, close) | passed (see §4.1 **G**). The cancel run wrote its partial file to the real Downloads folder because restarting the app reset the destination; that partial file was removed on cancel, and Downloads was verified clean. |
| 2026-11-25 | `cargo test --workspace` (after review fixes) | 26 unit + 10 core integration + 5 FFI passed, 1 ignored |
| 2026-11-25 | `dotnet list package --vulnerable --include-transitive` (App, Interop.Tests) | no vulnerable packages |
| 2026-11-25 | `cargo audit` (after adding tokio-util/serde_json, 390 crates) | 0 vulnerabilities, same 11 warnings (R-14) |
| 2026-11-25 | `scripts/package-release.ps1` + fresh extraction launch + CLI→packaged app transfer | passed (after the EnableMsixTooling fix; the first package crashed on start) |
| 2026-11-25 | `cargo test --workspace` (after concurrent sends + speed limits) | 32 unit + 16 core integration + 7 FFI + 1 CLI passed, 1 ignored. New: limiter unit tests (paused time), `concurrent_invitations_on_one_endpoint`, `second_receiver_with_same_invitation_is_busy`, `no_open_invitation_refuses_connections`, `sender_side_limit_is_enforced`, `receiver_side_limit_is_enforced`, `cancel_during_throttled_receive_is_prompt`; FFI `concurrent_sends_and_receives_with_rate_limit`, `active_operation_cap_returns_busy` |
| 2026-11-25 | `cargo clippy --workspace --all-targets`, `cargo fmt --all` | clean |
| 2026-11-25 | `dotnet test Dindufiles.Interop.Tests` | 5 passed (new: `ConcurrentSendsWithRateLimit`). That test first failed 3 of 12 runs: its helper discarded the second invitation's ticket when it arrived first (test bug); fixed with an order-independent wait, then 15/15 passed |
| 2026-11-25 | After review fixes: `cargo test --workspace` ×3 (core), FFI ×5 | 33 unit + 17 core integration (new `bad_secrets_do_not_interrupt_a_running_transfer`, `raising_the_limit_speeds_up_a_waiting_caller`) + 7 FFI + 1 CLI, all passing every run; clippy and fmt clean |
| 2026-11-25 | Trimmed release build: limits persist across restart | passed: upload 2 MB/s and download 3.5 MB/s restored in the label and settings.json after restart. GUI automation then stopped, because the flyout takes keyboard focus when the window is brought forward and caught keystrokes typed in other apps |
| 2026-11-25 | `scripts/package-store.ps1 -Placeholder -Version 1.0.0` (new controls) | builds, 14.3 MB |
| 2026-11-25 | Relays: `cargo test --workspace` + clippy + fmt | 33 unit + 17 core integration + 7 FFI + 1 CLI passed; 3 ignored (4 GiB file, two real-relay tests) |
| 2026-11-25 | `cargo test -p dindu-core --test transfer transfer_via_public_relay -- --ignored`; `cargo test -p dindu-ffi --test ffi relay_transfer -- --ignored` | passed: relay-only ticket, first path relayed, then direct (local network); byte-identical |
| 2026-11-25 | CLI `send` with relays | invitation lists the public IPv4, the relay (usw1-1) and LAN addresses |
| 2026-11-25 | Trimmed release build, UI Automation: set a 4 MB/s download limit in the header flyout, then two simultaneous receives from two CLI senders | passed: limit label and settings.json updated; two offer cards; both transfers running at once; both completed in 6.0 s (24 MiB at 4 MiB/s), byte-identical; test folders in Downloads removed |
| 2026-11-25 | `cargo audit` | 0 vulnerabilities; 11 warnings: `heapless 0.7.17` unsound ×9 and `atomic-polyfill` unmaintained, both via `postcard` (also used by iroh-relay); `chrono` unmaintained (transitive). See R-14. |
| 2026-12-10 | `cargo fmt --all`, `cargo clippy --workspace --all-targets`, `cargo test --workspace` | clean; 66 passed (1 + 40 + 18 + 7), 3 ignored |
| 2026-12-10 | Both real-relay tests (`--ignored`), `dotnet build Dindufiles.App -p:Platform=x64`, `dotnet test Dindufiles.Interop.Tests -p:Platform=x64` | relay tests passed; build 0 warnings; 5 passed |
| 2026-12-11 | `cargo fmt --all`, `cargo clippy --workspace --all-targets`, `cargo test --workspace` (LAN discovery, after review fixes) | clean; 77 passed (1 + 44 + 25 + 7), 3 ignored. `two_instances_discover_each_other` needs an active IPv4 adapter |
| 2026-12-11 | `cargo clippy --workspace --all-targets`, `cargo test --workspace` (CX-01 and CX-02 fixes, version 0.1.3) | clean; 80 passed (1 + 46 + 26 + 7), 3 ignored. New: `receiver_arriving_during_a_revocation_is_refused_not_cut_off` (fails without the fix), and two `recv` unit tests for part-file reservation and cleanup |
| 2026-12-11 | Save-folder failures (reported by a user as a bare "Access is denied (os error 5)"): error now names the folder with advice, and the invitation is no longer ended by a `Decline`; `dindu-core` tests 46 + 27 passed, clippy clean, CLI repro into `C:\Windows\System32` then a retry on the same invitation | passed; the real cause on the user's PC is not confirmed |
| 2026-12-11 | Update notices: `dotnet test Dindufiles.Interop.Tests` (version parsing, summary, size cap, local HTTP server), `dotnet build Dindufiles.App`, `cargo clippy` / `cargo test --workspace`; a throwaway app copy pointed at a local server showed the notice with the truncated notes, Close remembered the version (`DismissedUpdate`) | 20 C# tests passed (14 new), 81 Rust tests passed, 0 warnings; the live GitHub URL is **not** verified (repo private) |
| 2026-12-11 | Both real-relay tests (`--ignored relay`) | passed |
| 2026-12-11 | `dotnet build Dindufiles.App -p:Platform=x64`, `dotnet test Dindufiles.Interop.Tests -p:Platform=x64` | build 0 warnings; 6 passed (new: `SendToANearbyPc`) |
| 2026-12-15 | `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets`, `cargo test --workspace` (dindu-chat added) | clean; 0 warnings; 89 passed (1 CLI + 7 chat unit + 1 chat integration + 46 core unit + 27 core integration + 7 FFI), 3 ignored. `two_agents` passed every run (7 runs, about 7 s each) |
| 2026-12-15 | Two-process `dindu-chat` run on one PC (relays on), see §4.9 | passed |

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
| F-11 | Medium | **R-15 (CLI part):** a killed or Ctrl-C'd CLI receiver left `.dindu-part` files. | Core `CancellationToken` through the failure path; CLI Ctrl-C cancels it. (Hard kills still leave parts; resume will own that, R-05.) | `cancel_mid_transfer_cleans_up` |
| F-12 | Medium | **R-17 (most):** `Plan::build`, zero-length finalize (fsync) and `cleanup` ran on async executor threads. | Moved to `spawn_blocking`. | Existing suite |
| F-13 | Medium | Peer filenames could contain bidi overrides that disguise extensions in the approval UI. | Rejected in `sanitize::check_component`. | `rejects_bidi_spoofing` |
| F-14 | Low | App accessibility: icon-and-text buttons (Add files, Add folder, Copy) had no accessible name, so screen readers announced nothing. Found while driving the UI with UI Automation. | `AutomationProperties.Name` on each. | **G** |
| F-15 | Low | App layout: content was shifted and clipped by a `MaxWidth`/`Stretch` Grid inside the ScrollViewer (WinUI layout quirk). | Removed the wrapper. | **G** (screenshots) |
| F-16 | Medium | **Sender progress over 100%:** counters weren't reset when a receiver reconnected after an interrupted attempt (seen at 106%). | `Progress::restart()` per accepted connection. | `reconnect_after_interrupted_attempt_resets_sender_progress` (reproduced first, then fixed) |
| F-17 | Medium | **Offer list could hide an extension:** rows trimmed with an ellipsis, so `invoice.pdf<spaces>.exe` could show as `invoice.pdf…`. | Rows wrap instead of trimming. | Not automated |
| F-18 | Low | A dropped connection was shown as "Rejected a connection attempt". | New `connection_lost` event; the app restarts its progress view and says the invitation is still valid. | FFI build; not exercised in the GUI |
| F-19 | Low | Cancel and failure messages said partial files were removed, but finalized files are kept. | Messages now say exactly that. | n/a |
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
| R-15 | Medium (CLI Ctrl-C fixed, F-11) | M3 | Reliability | Receiver has no Ctrl-C/kill handling: cleanup runs only on in-process errors, so killed receivers leave `.dindu-part` files that later force `name (1)` renames. | Clutter and confusing names after interruptions. | Superseded by M3 resume (parts become resumable state). Until then, handle Ctrl-C in the CLI by cancelling through the core API. |
| R-16 | Medium | M3 | Reliability | No receive-side liveness timeouts. A writer failure surfaces only when that worker's network loop returns, so a sender that stalls after sending a bad chunk keeps the receiver waiting until the QUIC idle timeout (iroh default, value not yet checked). | Hung transfers. | Check the iroh idle and keep-alive defaults. Propagate writer failure to the network loop (cancel signal). Add a per-request progress timeout. |
| R-17 | Low (mostly fixed, F-12; remaining: per-file `finalize` is already on writer threads) | M3 | Performance/AGENTS §6 | Blocking filesystem work runs on async executor threads: `Plan::build` (directory creation and existence checks), zero-length `finalize` (now with fsync), and `cleanup`. | Stalls the runtime on directories with 100k entries or slow disks. | Move these into `spawn_blocking`. |
| R-18 | Low | M3 | Correctness | The sender never applies its own manifest limits (entry count, encoded size ≤64 MiB) in `manifest::build`, so an oversized share fails only at the receiver. | Confusing failure after the invitation is shared. | Validate in `build` (reuse `Manifest::validate`) and report it to the user. |
| R-19 | Low | M3 | Correctness | `fold_key` uses Unicode `to_uppercase`, which folds more than NTFS does (`ß`→`SS`). The sender may skip, or the receiver reject, two legitimately distinct names. | Rare false "duplicate" errors. | Use simple per-character uppercasing that matches the NTFS upcase table more closely, and document the residual mismatch. |
| R-20 | **Resolved** (2026-11-25) | M4 | Architecture | One active invitation per client/endpoint (FFI returned BUSY), because `serve_once` owned `endpoint.accept()`. | The user couldn't offer two different shares at once. | Done: `send::Server` dispatches connections to invitations by secret after Hello; `serve_once` is built on it. |
| R-21 | Resolved for the zip (self-contained publish, §4.2) | M7 | Distribution | The app needs the Windows App Runtime 1.8 (unpackaged). It's installed here, but not on a clean PC. | The app won't start on a machine without the runtime. | The installer bootstraps the runtime, or use a self-contained Windows App SDK deployment. Decide in M7. |
| R-22 | Low | M4 | UX/correctness | The sender's "completed" event `elapsed_ms` includes time spent waiting for the recipient. The app ignores it and measures from the first byte, but the field is misleading. | Wrong numbers for future consumers. | Measure from Accept in `run_send`. |
| R-23 | Resolved | M7 | Naming | Internal name is baked into protocol and on-disk identifiers. | n/a | **Decided 2026-11-25 by the owner: keep them as hidden internal identifiers** (see the naming rule at the top). Public builds change only user-visible branding. |
| R-24 | Medium | M4 | Security/UX | Only the first 200 offered entries are listed before Accept; the rest show as "…and N more". | The user can't inspect everything they approve in large offers. | A scrollable full list (lazy-loaded through a paged FFI call), plus a summary by file type with executables highlighted. |
| R-25 | Medium | M4 | Reliability | Unhandled exceptions in the event pump or in `async void` handlers (for example a picker failure) would crash the app. | App crash. | Try/catch at each `async void` boundary and in `Pump`, routed to the error InfoBar; plus an `UnhandledException` handler. |
| R-26 | Medium | M4 | Identity | The app, a second app instance and a CLI using the default identity all share one key file and run separate endpoints with the same ID. Self-connect behaviour is untested. | Confusing failures; peers see two devices with one ID. | Single-instance guard (activate the existing window). Test self-connect and document it. |
| R-27 | Low | M4 | UX | Cancel racing completion: a cancel that lands as the last file finishes reports "cancelled" although everything was saved. The sender's file count stays 0 until completion. The app has no field for extra sender addresses (FFI supports it). | Misleading status. | Report "completed" when all files are finalized. Count sender files per finished file. Add an "Advanced: sender address" field. |
| R-28 | Low (Release config now built and run via the package script; solution file still missing) | M7 | Build | The Release configuration of the app (with the `cargo build --release` step in the csproj) has never been built or run, and there is no solution file. | Release packaging untested. | Add `app-windows/Dindufiles.slnx` and a Release build to the checks. |
| R-29 | High (before public release) | M7 | Legal/Distribution | (a) **Resolved 2026-11-25:** the owner chose **MIT** only; `LICENSE` (Copyright (c) 2026 teton-dev) ships as LICENSE.txt in the zip and the exe carries the copyright. (b) **Open:** THIRD-PARTY-LICENSES.txt lists names, versions and SPDX ids only; MIT/Apache/ISC/BSD require the license texts and copyright notices. (c) **Open:** the binaries are not code-signed. Free options researched 2026-11-25: Microsoft Store (free individual registration; the Store signs MSIX packages, which needs MSIX packaging and Store distribution); SignPath Foundation (free for OSS; needs a public repo, a single OSI license, CI-built artifacts such as GitHub Actions, and MFA; the publisher shown is SignPath Foundation; whether the bundled Microsoft runtimes are accepted is unverified); a self-signed certificate (no SmartScreen benefit for other users). Paid: Azure Artifact Signing. | Unsigned builds trigger SmartScreen warnings; incomplete notices don't meet third-party license terms. | Owner picks a signing route. Generate full notices (for example cargo-about plus NuGet license texts). |
| R-13 | Low | M4 | Privacy | The ticket includes all local IPv4 addresses (including link-local and VPN) and one IPv6 address. | Reveals network topology to the recipient. | Option to restrict advertised interfaces. |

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
| T-09 | Medium | Commit an automated GUI smoke test (UI Automation: receive, send, cancel, close) so the **G**-level checks in §4.1 are reproducible. Folder pickers need the keyboard path: their bottom bar isn't exposed to UIA. |
| T-10 | Low | C# test for `Cancel` mid-transfer and for `Respond(false)` through P/Invoke (covered in Rust only). |
| T-07 | Low | `Reject(Expired)` path when expiry happens between accept and Hello (needs an injectable clock). |

### 9.4 Codex review (2026-12-10; CX-01 and CX-02 fixed in 0.1.3, the rest open)
Codex CLI 0.169.0, read-only, on a snapshot of `7fa3637`. Each item below was checked
against the code by reading it; none was reproduced at run time. Severity is as recorded
here; Codex rated CX-03 and CX-17 High and CX-13 Medium.

| ID | Severity | Issue | Smallest fix |
|---|---|---|---|
| CX-01 | High (**fixed 0.1.3**) | `Plan` reserves final names but not part names, and `cleanup` deletes any unfinished slot's part path. Two receives of the same name into one folder (or an offer holding `a` and `a.dindu-part`) can delete the other's file. | Delete only part files this transfer created; reserve part names or make them unique. Done: part names are reserved in the plan and `cleanup` removes only part files this transfer created (`Slot::created`). |
| CX-02 | Medium (**fixed 0.1.3**) | The fifth bad secret revokes a snapshot of waiting invitations up to 5 s later, so one claimed meanwhile is cut off mid-transfer. | Mark revoked under the registry lock. Done: the invitations being revoked are claimed under the lock, so a receiver arriving before the Reject is delivered is refused, not cut off. |
| CX-03 | Medium | CLI `bench` removes an existing `<dir>/received` folder. | Use a fresh directory of its own. |
| CX-04 | Medium | Cancel is not checked while zero-length files are finalized. | Check the cancel flag per file. |
| CX-05 | Medium | The sender reports every offered file as sent even when the receiver skipped them. | Send counts with `Done`, or drop the claim. |
| CX-06 | Medium | A 255-character file name cannot be received: the part suffix exceeds the NTFS limit. | Short independent part names. |
| CX-07 | Medium | An unreadable `settings.json` silently turns relays back on. | Report it and fall back to direct-only. |
| CX-08 | Medium | Mark of the Web failures are only logged, while the UI promises the mark. | Surface a warning. |
| CX-09 | Medium | Part-file deletion errors are ignored while the UI says files were removed. | Report leftovers. |
| CX-10 | Medium | `wrong_peer_identity_fails_tls` drops the server handshake and accepts a timeout, so it can pass without testing identity. | Await the handshake; add a positive control. |
| CX-11 | Medium | A cancelled send keeps scanning folders on its blocking thread, outside the operation cap. | Cancellable manifest build. |
| CX-12 | Low | CLI speed display underflows when progress restarts after a reconnect. | Reset the baseline. |
| CX-13 | Low | CLI Ctrl-C at the accept prompt can wait for the blocked console read. | Read on a detached thread. |
| CX-14 | Low | A rate-limit refund does not shorten waits already computed. | Recompute while waiting. |
| CX-15 | Low | The app calls every skipped source item "links or unsupported names". | Pass the reasons through. |
| CX-16 | Low (perf, estimate) | `write_msg` copies the whole message to prefix its length. | Reserve the prefix in one buffer. |
| CX-17 | Low | `Plan::work` queues every chunk request up front. The free-space check now rejects absurd sizes; unbounded only if that query fails. | Generate requests lazily. |

Codex's feature suggestions: verified resume (R-05, L), a full offer listing (R-24, M),
remembering the download folder and conflict choice (S).
