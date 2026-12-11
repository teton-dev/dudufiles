# Dudufiles Privacy Policy

Effective date: 2026-12-11

Dudufiles is a Windows app that sends files directly from one PC to another. This
policy describes what the app does with your data. It applies to the app as
published by teton-dev (Microsoft Store and the release zip).

## Summary

- Dudufiles has no accounts, no analytics, no telemetry and no ads. The developer
  runs no servers.
- Files travel end-to-end encrypted from the sending PC to the receiving PC. They
  are never stored on any server, and nobody in between can read them.
- To connect PCs on different networks, the app uses public relay servers run by
  a third party (see "Relay servers" below). You can turn this off.
- The release zip checks GitHub once a day for a newer version (see "Update
  notices" below). You can turn this off. The Microsoft Store version does not.
- We (the developer) never receive your files, file names, invitations or
  device IDs.

## Data the app handles

**Device identity.** On first start the app creates a cryptographic key pair
for your PC. The private key is stored only on your PC, encrypted with Windows
Data Protection (DPAPI) for your Windows account. The public part is your
"device ID", which the app shows and which you may share with others.

**Invitations.** When you send, the app creates an invitation code. It contains
the sending PC's device ID, a one-time secret, an expiry time and the PC's
network addresses (IP addresses and port, including local network addresses).
You choose who to give the invitation to. Anyone holding it can see those
addresses and, until it expires or is used, request the offered files.

**Files and file names.** The receiver sees the names, sizes and folder
structure of the files offered, and receives the file contents only after
accepting. All of this travels over an end-to-end encrypted connection (QUIC
with TLS 1.3) between the two PCs, directly or through a relay that cannot read it.

**Network addresses.** Like any direct connection, each PC learns the other's
IP address. With relays on, the invitation also contains your public IP address
and the relay server's address.

## Nearby PCs (optional, off by default)

If you turn on "Nearby PCs", the app announces your PC on the local network every
few seconds so that other PCs running it can list yours and send to it without an
invitation code.

- Anyone on that network can see your Windows PC name, your device ID and your
  PC's local network address, and can ask to send you files. Nothing is saved
  unless you accept. Because the device ID does not change, someone could
  recognize your PC again on another network. Leave it off on public Wi-Fi.
- The announcements stay on your local network. Nothing is sent to the developer
  or to any server because of this option.
- If relay servers are also on, the app connects to a relay when it starts.

## Update notices (release zip only, on by default)

Once a day the release zip asks github.com for a small text file (`whatsnew.txt`)
that names the newest version and what changed. If a newer version exists, the
app shows a notice with a short summary and a link to the releases page.

- GitHub receives the request, so it sees this PC's IP address and the app
  name and version (in the standard User-Agent header). The request contains
  nothing else about you, your device or your transfers, and nothing is sent to
  the developer.
- Nothing is downloaded, installed or run: you choose whether to open the link.
- The Microsoft Store version never makes this request; the Store delivers its
  updates.
- To turn it off, open the connection settings in the app and switch off
  "Update notices". GitHub's own privacy terms apply to the request.

## Relay servers

Most home routers block incoming connections. So that PCs on different networks
can still connect, the app (by default) uses public relay servers operated by
number0 (n0.computer), the maker of the networking library the app is built on.
A relay helps the two PCs find a direct path through their routers and, if no
direct path is possible, forwards the transfer.

- What a relay can see: both PCs' IP addresses, their device IDs, and when and
  how much data is exchanged.
- What a relay cannot see: your files, file names or invitations. Everything is
  end-to-end encrypted between the two PCs, and a relay cannot pretend to be
  the other PC.
- The app connects to a relay only once you start your first send or receive
  (or at startup if "Nearby PCs" is on), and stays connected until you close
  the app.
- The app shows whether each transfer is direct or relayed.
- To turn relays off, open the connection settings in the app and choose
  "Direct only". Then no third-party server is contacted, and only PCs that can
  reach each other directly (for example on the same network) can connect.

The relay operator's own privacy terms apply to the data they handle.

## Data the app does not collect

Apart from the relay servers and update notices described above (both of which you
can turn off), the app contacts no server. It uses no address lookup services or cloud storage. It does
not collect usage statistics, crash reports, contacts, location or advertising
identifiers.

## Storage and deletion

Received files are saved to the folder you choose and marked as downloaded from
the internet (Mark of the Web). The app keeps no transfer history. To remove
the device identity, uninstall the app (Microsoft Store version) or delete the
`identity.key` file in the app's folder under `%APPDATA%` (zip version).

## Children

The app is not directed at children and collects no personal data from anyone.

## Changes and contact

Changes to this policy are published at the same address as this policy. For
questions, open an issue in the project's GitHub repository.
