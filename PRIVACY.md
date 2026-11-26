# Dudufiles Privacy Policy

Effective date: 2026-11-25

Dudufiles is a Windows app that sends files directly from one PC to another. This
policy describes what the app does with your data. It applies to the app as
published by teton-dev (Microsoft Store and the release zip).

## Summary

- Dudufiles has no accounts, no servers, no analytics, no telemetry and no ads.
- Files go directly from the sending PC to the receiving PC over an encrypted
  connection. They are not uploaded to us or anyone else.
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
with TLS 1.3) directly between the two PCs.

**Network addresses.** Like any direct connection, each PC learns the other's
IP address.

## Data the app does not collect

The app does not contact any server operated by the developer or a third
party. It does not use relays, address lookup services or cloud storage in
this version. It does not collect usage statistics, crash reports, contacts,
location or advertising identifiers.

If a later version adds an optional service (for example a relay or signaling
server to connect PCs on different networks), this policy will be updated
before that version is released, and the feature will be described in the app.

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
