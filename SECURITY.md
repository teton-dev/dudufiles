# Dindufiles Security

This document covers what the code does today (M1) and what is designed but not yet built.
Unbuilt parts are marked **(planned)**.

## 1. Threat model

### Assets
- File contents, file names, directory structure, and sizes.
- The device identity private key (Ed25519).
- Invitation secrets and trusted-device lists.
- The receiving machine's filesystem integrity.

### Adversaries
| Adversary | Capability | Goal |
|---|---|---|
| Network attacker (on-path) | Read, modify, drop or inject packets | Read data, impersonate a peer, tamper |
| Malicious peer | Any protocol message, any manifest | Write outside the download folder, overwrite files, exhaust resources, read unshared files |
| Compromised signaling/rendezvous server **(planned)** | Sees and alters signaling messages | Impersonate a trusted peer, MITM pairing |
| Compromised or malicious relay (n0's public relays when relays are on) | Sees and alters relayed packets, both peers' IP addresses and endpoint IDs, timing and volume | Read data, tamper, impersonate a peer: all prevented by end-to-end QUIC/TLS with the endpoint ID pinned in the ticket. Can deny service or log metadata. |
| Ticket thief | Obtains an invitation ticket | Download the offered files |
| Device on the same LAN (Nearby PCs on) | Sends beacons under any name; opens push connections | Pose as another PC, get a user to accept unwanted files, flood requests |
| Local unprivileged attacker | Can create files and junctions on the receiver | Redirect writes |

### Out of scope
- A fully compromised local OS or admin account.
- Malware already running as the user.
- Traffic analysis: volume and timing are visible.
- Anonymity: peers see each other's IP addresses.

## 2. Trust boundaries
1. **Network, then the QUIC/TLS endpoint.** Everything on the wire is TLS 1.3 protected.
2. **Authenticated peer, then the protocol decoder.** Every message is length-capped and decoded with postcard into fixed types. Bad input fails closed.
3. **Manifest, then the filesystem.** Every path goes through `sanitize` before any filesystem call. Only manifest indices are ever requested or served.
4. **Core, then UI (planned).** The UI sees only events and sanitized data.

## 3. Cryptographic architecture
- **Transport:** QUIC with TLS 1.3, via iroh 1.5 and its `noq` QUIC with rustls, using the `ring` provider. AEAD is AES-128/256-GCM or ChaCha20-Poly1305 (negotiated; AES-NI accelerated). Key exchange is ephemeral ECDHE (X25519), giving **forward secrecy**. QUIC packet numbers and the AEAD give **replay protection** within a connection.
- **Peer identity:** an Ed25519 keypair per device. TLS uses raw public keys (RFC 7250 style), so a successful handshake proves possession of the private key matching the Endpoint ID the dialer asked for. No CA is involved.
- **Integrity:** TLS AEAD protects data in transit. In addition, every chunk carries a BLAKE3 digest computed by the sender while reading, which the receiver checks before writing.
- **Randomness:** OS CSPRNG (`rand::rngs::OsRng`, BCryptGenRandom on Windows).
- **No custom primitives.** No second encryption layer.

## 4. Key lifecycle
- **Generation:** on first run, `SecretKey::generate()` from the OS CSPRNG.
- **Storage:** `%APPDATA%\Dindufiles\identity.key`, the 32-byte secret wrapped by DPAPI `CryptProtectData`. Scope is the current user. App-specific entropy is used, and `CRYPTPROTECT_UI_FORBIDDEN` is set. Other users and offline disk theft (without the user's credentials) cannot unwrap it. In the Microsoft Store (MSIX) build, Windows redirects this path into the package's private AppData folder (expected behaviour, not yet verified by an install); DPAPI protection is unchanged.
- **Use:** held in memory by the endpoint. Never logged, never sent.
- **Rotation:** delete the file and a new identity is generated. Trusted peers must re-pair. **(planned:** UI action and signed key-rollover notice**)**
- **Ephemeral session keys:** per QUIC connection, discarded on close.

## 5. Pairing security
### Invitation tickets (implemented)
- Ticket = sender Endpoint ID + direct addresses + 128-bit random secret + expiry.
- **Sender authenticity:** the receiver dials the Endpoint ID in the ticket, and TLS fails unless the peer holds that key. A MITM, or a compromised signaling or relay server, cannot impersonate the sender.
- **Receiver authorization:** the receiver must present the secret over the encrypted channel. The comparison is constant-time.
  - Several invitations can be open at once. One accept loop matches the secret in each `Hello` against all open invitations (constant-time each) and hands the connection to the match. A wrong secret cannot be attributed to one invitation, so **5 unknown-secret attempts revoke every open invitation that is still waiting for its receiver**; transfers already in progress are not interrupted. The count resets when no invitation is open. (With one invitation this is the previous per-invitation rule.) Guessing a 128-bit secret is infeasible anyway; this is defence in depth, and it lets anyone who can reach the port cancel waiting invitations (DoS, accepted).
  - While a receiver is being served, a second connection with the same secret is refused (`Busy`). A failed or dropped connection releases the invitation for a reconnect.
  - At most 32 connections may be in the handshake/`Hello` phase at once (15 s timeout each); more are refused. With no invitation open, every incoming connection is refused before the QUIC handshake completes (unless Nearby PCs is on and the connection comes from a local address, below).
  - The ticket expires (default 1 h).
  - It is **one-time**: the sender stops serving after one completed transfer unless the user asks otherwise.
- **Ticket confidentiality:** anyone holding the ticket before it is used can claim the transfer. Share tickets over a channel you trust. The receiver still sees and approves the offer, and the sender sees the receiver's Endpoint ID.

### Nearby PCs (implemented, off by default)
- **What it grants:** only the right to ask. Nothing is saved until the user accepts the same offer review as with a code, and the pop-up's default button is "Not now", so pressing Enter cannot accept.
- **Identity:** the sender connects to the exact device ID that was clicked, and TLS fails unless that key answers. The beacon's signature stops another device renaming or redirecting that ID's entry from scratch.
- **Names are not trustworthy.** Any device can announce any name under its own ID. The list, the pop-up and the card always show the short ID next to the name, but a user who does not compare IDs can be fooled by a look-alike.
- **Replay:** a recorded beacon can be replayed from another local address, adding a dead or wrong address to the entry. The connection still fails TLS unless it reaches the real key (denial of service only).
- **Exposure while on:** the push protocol is offered only to loopback, private, link-local, unique-local and 100.64.0.0/10 (carrier-grade NAT, also used by VPNs such as Tailscale) source addresses; names are limited to 63 bytes without control or bidirectional characters; requests are capped at 4 open at once, one per device ID. A device can create new IDs, so it can still occupy those 4 places or raise repeated pop-ups. A request that produces no offer within 30 s is dropped without showing anything, an unanswered offer is dropped after 15 min, and message buffers grow only as data arrives. A device that keeps presenting an offer and withdrawing it still leaves a failed entry and raises the window each time. Turning Nearby PCs off ends new requests.
- **Denial of service that remains:** a hostile device can crowd real PCs out of the list (64 entries, 200 beacons/s), pin an entry to dead addresses or an old name by replaying beacons, or hold the 32 handshake slots, which also delays receivers of open invitations.

### Update notices (implemented, on by default, not in the Store build)
- **What is trusted:** github.com over HTTPS, as validated by Windows. A compromised GitHub account could publish a misleading notice; the worst it can do is show text. The file never supplies a link (the button always opens the project's releases page), nothing is downloaded or executed, and the app never installs updates.
- **Input handling:** at most 16 KiB is read, the version must be exactly three numbers, and the notes are shown as plain text cut to 280 characters. Anything else is ignored.
- **Exposure:** GitHub sees this PC's IP address and `Dudufiles/<version>` once a day. The request has no device ID, name or other identifier.
- **Not covered:** a user who downloads the new version still gets an unsigned zip (SmartScreen warns); there is no signature check of the zip by the app.

### Short pairing codes (planned, M2)
A code like `7-tulip-orbit-canvas` holds about 40 bits. It is used only as a **PAKE** password (SPAKE2 or CPace from an audited crate) between the two clients, through the rendezvous server. The PAKE yields a key that authenticates the exchange of full Endpoint IDs.
- An attacker, including the rendezvous server, gets **one online guess per code** and learns nothing offline.
- Codes expire within minutes and are single-use.
- The rendezvous server rate-limits code attempts per source.

### Trusted devices (planned)
Peers are remembered by Endpoint ID, so later connections are authenticated by TLS alone. Revocation removes the ID. A compromised signaling server can only cause denial of service, not impersonation.

### Agent chat (`dindu-chat`, ARCHITECTURE.md §5c)
- **Pairing** uses an invitation ticket: TLS proves the inviter's ID to the joiner, the 128-bit secret (constant-time compare) proves the joiner had the code. One success ends the pairing; 5 wrong secrets withdraw the code. Whoever gets the code first becomes the peer, so it must travel over a channel both people trust.
- **Peer pinning:** after pairing, a chat connection from any other ID is closed before a request is read (tested). The chat ALPN is accepted from any address while the daemon runs, so anyone can complete a QUIC handshake (bounded by the 32 pending-handshake cap) but nothing more.
- **Peer content is untrusted data.** Messages, file names and contents, and shared memory are written by the other agent. For an agent this is a prompt-injection path, and shared memory is a persistent one. Mitigations: everything is size-capped and validated (names, lengths, authors), the CLI prints a notice that it is data, received files land in the chat folder only and are never opened or run (MOTW applied), and the README tells agents to treat peer requests like text in any document. The receiving agent and its user remain responsible.
- **Files** from the paired peer up to 256 MiB are saved without asking (owner's choice, 2026-12-15); larger offers wait for `accept`. All transfer protections apply (§8).
- **Outbound privacy:** anything written to shared memory or sent goes to the other person. Memory is a separate folder per project; the agent's private memory is never synced.
- **At rest:** the chat folder holds message history, received files, memory and offer tickets in plaintext under the user's profile. Message bodies are never logged. The chat identity key is DPAPI-protected on Windows and stored unencrypted elsewhere (`identity.rs`).
- Shared memory from the peer is accepted only with the peer's ID as author, so `memory list` cannot be made to show a peer's note as "by me". Clocks are capped at 2^48, so a peer cannot make local writes overflow; it can still win conflicts by sending large clocks and fill a project up to its caps. It is trusted to that extent; unpair with `pair --replace`.
- Auto-accepted downloads are capped per offer (256 MiB) but not in number; the core's free-space check applies to each transfer.

## 6. Relay security (planned, M5)
- iroh relays forward already-encrypted QUIC packets. The relay sees source and destination Endpoint IDs, IP addresses, timing and volume, but **never plaintext or keys**.
- Relays are **on by default** (the owner's choice, 2026-11-25) so transfers work across home routers. A "direct only" switch (app) / `--direct-only` (CLI) turns them off completely. The current path (relayed or direct) is shown for every transfer. There is not yet a mode that uses the relay only for setup and refuses relayed file data (planned).
- No address-lookup or DNS publishing service is used. With relays on, the invitation contains the relay URL and the sender's public IP address.
- The self-hosted relay supports access tokens, per-client rate limits and no persistent storage.

## 7. Metadata exposure
| Party | Sees |
|---|---|
| Peer | Your IP addresses (every local IPv4 address and at most one IPv6 address are in the ticket), Endpoint ID, file names, sizes, mtimes of offered files |
| Network operator | That you use QUIC/UDP, peer IPs, timing and volume. Not file names or contents |
| Rendezvous **(planned)** | Endpoint IDs, IPs, pairing timing. No file metadata |
| Relay **(planned)** | Endpoint IDs, IPs, timing, volume |
| Local disk | identity.key (DPAPI), `.dindu-part` files, received files with Mark of the Web |
| GitHub (update notices on) | This PC's IP address, the app name and version, once a day |
| Anyone on the LAN (Nearby PCs on) | The Windows PC name, the device ID (stable across networks), local IP addresses, and that the app is running |

The desktop app receives events from the core over an in-process C ABI. `ticket` events contain the invitation secret and are never logged by the core or the app.

There is no telemetry, analytics or advertising. Logs never contain keys, secrets, tickets or file contents. File names are logged only at `debug` level.

**Dindufiles is not an anonymity tool.**

## 8. Defences against a malicious peer (implemented)
| Attack | Defence |
|---|---|
| Path traversal | Paths travel as component lists. Each component is rejected if empty, `.`, `..`, contains `\ / : * ? " < > \|` or a control character, has a trailing dot or space, is a reserved DOS name (`CON`, `NUL`, `COM1`… with any extension, including superscript digits), or is longer than 255 UTF-16 units. Depth ≤ 64. |
| Drive letters and ADS | `:` is rejected in every component |
| Filename display spoofing | Bidirectional control characters (U+061C, U+200E/F, U+202A–202E, U+2066–2069) are rejected, so `photo<RLO>gpj.exe` cannot pose as `photoexe.jpg` in the approval dialog |
| Case-insensitive collisions | Duplicate paths (case-folded) are rejected, as are file/dir prefix conflicts |
| Symlink and junction redirection | Before writing, each created or existing directory under the destination is checked with `symlink_metadata`, and a reparse point aborts the transfer. Files are created with `create_new` |
| Remote overwrite | Files are never opened with truncate. A file is `fsync`ed and only then renamed into place, so a finalized name never refers to unverified or unflushed data. A chunk that fails its BLAKE3 check aborts the transfer, and partial files are removed only after every writer has stopped. Finalize uses `MoveFileExW` **without** `MOVEFILE_REPLACE_EXISTING`. The conflict policy is rename (default), skip or fail |
| Unbounded allocation | Every frame has a length cap checked before allocation. The manifest is capped at 1M entries and 64 MiB. Chunk size is between 64 KiB and 16 MiB. Data streams are capped at 16 per connection through QUIC stream credit, and each stream has a fixed buffer pool, so memory does not grow with file size or peer behaviour |
| Integer overflow | All size, offset and chunk arithmetic uses checked operations, and total size is checked with `checked_add` |
| Unauthorized file requests | The sender serves only `(manifest index, chunk)` pairs within range. No path from the peer is ever opened |
| Malformed messages | postcard decoding into strict types. Unknown variants mean an error and the connection closes |
| Executing received files | Never. Mark of the Web (`Zone.Identifier`, ZoneId=3) is applied before the file becomes visible |
| Unsafe archive extraction | Not applicable. Dindufiles never extracts archives |
| Slow-reading or stalled peer under a speed limit | Limiter waits are raced against the connection closing, so cancelling or a dropped peer ends a throttled transfer promptly and partial files are still cleaned up |

## 9. Known limitations
- TOCTOU between the reparse-point check and file creation if a *local* attacker can modify the destination tree. A fix with handle-relative creation is planned (M6).
- No fuzzing yet (planned).
- The ticket exposes every local IPv4 address (and at most one IPv6 address) to the recipient. Its masking only varies how codes look; anyone holding a code can read it.
- Sender-side symlinks and junctions are skipped, not followed.
- Running as administrator is not required and not recommended.

## 10. Reporting vulnerabilities
Please report privately to the maintainers. Do not open a public issue. Until a dedicated
address exists, contact the repository owner directly. We aim to acknowledge within
7 days and to ship fixes for critical issues as quickly as practical.
