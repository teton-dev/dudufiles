# Microsoft Store listing draft (Dudufiles)

Copy these fields into Partner Center (App > Store listings > English).
Statements here must stay true to the shipped version; recheck after each release.

## Product name
Dudufiles

## Short description (up to 1,000 characters for "Description" start; keep first lines strong)
Send files and folders directly from one Windows PC to another. No cloud, no
account, no upload limits. Every transfer is end-to-end encrypted and every
chunk is integrity-checked.

## Description
Dudufiles moves files straight from your PC to someone else's, without uploading
them anywhere first.

Create an invitation on the sending PC, give the code to the recipient, and they
see exactly what you are offering before anything is saved. Accept, and the files
stream directly between the two PCs at the speed of your network.

- Direct: files go PC to PC, and work across home routers on different networks
  too. We run no servers; public relay servers help PCs find each other and only
  ever see encrypted data (you can turn them off).
- Encrypted: QUIC with TLS 1.3, and the receiver checks the sender's identity.
- On the same network: turn on Nearby PCs (off by default) to pick the other PC
  from a list instead of passing a code.
- Safe receiving: nothing is written until you accept, existing files are never
  overwritten, unsafe file names are refused, and received files are marked as
  downloaded from the internet so Windows treats them carefully.
- Verified: every chunk is hashed; a damaged file is never saved as complete.
- Big and small: whole folders, many small files, and files larger than 4 GB.
- Private: no account, no analytics, no ads.

Connections across the internet use NAT traversal with public relay servers as a
fallback; the app shows whether each transfer is direct or relayed.

## What's new in this version
First Store release.

## Features (up to 20, each up to 200 characters)
- Direct PC-to-PC file and folder transfers
- Optional list of PCs on your network, to send without a code (off by default)
- End-to-end encryption (QUIC, TLS 1.3) with peer identity verification
- Review the offered files before anything is saved
- Per-chunk integrity checks; incomplete files are never kept as finished
- Never overwrites existing files
- Live progress, speed and time left
- Several transfers at once, each with its own progress
- Optional upload and download speed limits
- No account, no cloud, no telemetry

## Screenshots (1366x768, in store/screenshots)
1. `1-send.png`: "Pick files or folders and create an invitation"
2. `2-offer.png`: "See exactly what is offered before you accept"
3. `3-progress.png`: "Fast, direct and encrypted"

The screenshots show a demo device and demo files, and the window title shows
version 0.1.0. Retake them from the Store build if the version shown matters.

## Search terms (up to 7)
file transfer, send files, share files, p2p, encrypted, LAN transfer, large files

## Category
Productivity (subcategory: File managers is not available; use Productivity)

## Privacy policy URL
Host `PRIVACY.md` at a public URL (for example the repository's GitHub page for that
file, or GitHub Pages) and paste that URL. Required for apps with full trust.

## Support contact
The GitHub repository's Issues page (once the repository is public), or a support
email address of your choice.

## Age rating questionnaire (expected answers)
- User-generated content sharing: files are exchanged only between people who
  share an invitation directly or, with Nearby PCs on, whose PCs are on the same
  local network and who accept each transfer; there is no public content, chat,
  or browsing.
- No violence, gambling, purchases, location or personal data collection.

## Restricted capability justification (runFullTrust)
Dudufiles is a WinUI 3 desktop app (Windows App SDK) packaged as MSIX with the
Desktop Bridge. runFullTrust is required for packaged desktop apps of this type. The
app reads files the user picks to send, writes received files only to the folder the
user chooses, and opens a UDP port only after the first send or receive. It accepts
incoming connections only while an invitation is open, and only from holders of that
invitation. If the user turns on Nearby PCs (off by default), it also sends and
receives multicast announcements on the local network and accepts requests to send
from local addresses; each needs the user's approval before anything is saved.

## Pricing and availability
Free. All markets (or as you choose).
