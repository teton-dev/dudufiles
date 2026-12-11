# Dudufiles

Send files and folders directly from one Windows PC to another. No cloud, no account, no upload limits. Every transfer is end-to-end encrypted and every chunk is integrity-checked.

> **Status:** early release (0.1.x). It works, but it is young: Nearby PCs has not yet been tried between two real PCs, and the download is not code-signed, so Windows SmartScreen will warn when you run it.

## How it works

1. On the sending PC, add files or folders and create an invitation. You get a short code.
2. Give the code to the other person (any chat or email will do).
3. They paste it into Dudufiles. They see exactly what is being offered, and nothing is saved until they accept.
4. The files stream straight from PC to PC.

On the same network you can instead turn on **Nearby PCs** (off by default): pick the other PC from a list and it gets an Accept / Decline pop-up, with no code to pass around.

## Features

- **Direct and encrypted.** QUIC with TLS 1.3. The invitation names the sender's exact device, and the connection fails unless that device answers, so a relay or another device on the network cannot pose as the sender.
- **Works across home routers.** NAT traversal first; public relay servers (run by [number0](https://n0.computer), maker of the networking library) are a fallback and only ever see encrypted data. You can switch relays off for direct-only connections. The app shows whether each transfer is direct or relayed.
- **Safe receiving.** Existing files are never overwritten, unsafe file names are refused, and received files are marked as downloaded from the internet. A download that will not fit on the disk is caught when you accept it.
- **Verified.** Every chunk is hashed; a damaged file is never saved as complete.
- **Big and many.** Whole folders, many small files, files larger than 4 GB, several transfers at once, and optional speed limits.
- **Private.** No account, no analytics, no ads. See [PRIVACY.md](PRIVACY.md).

## Download

Get `Dudufiles-<version>-win-x64.zip` from the [latest release](https://github.com/teton-dev/dudufiles/releases/latest), check it against the `.sha256` file, extract the whole folder and run `Dudufiles.exe`. Nothing needs installing.

Requires Windows 10 (version 2004) or later, x64.

The release zip checks GitHub once a day for a newer version and tells you what changed. It never downloads or installs anything, and you can turn it off under the connection settings.

## Build from source

You need the Rust toolchain, the .NET 10 SDK, and Windows.

```powershell
cargo test --workspace                                   # core library, CLI and C ABI tests
dotnet test app-windows/Dindufiles.Interop.Tests -p:Platform=x64
dotnet build app-windows/Dindufiles.App -p:Platform=x64  # builds the Rust library too
pwsh scripts/package-release.ps1                         # self-contained zip in dist/
```

## Project layout

| Path | What it is |
|---|---|
| `crates/dindu-core` | Transfer engine: QUIC transport, protocol, sending, receiving, Nearby PCs discovery |
| `crates/dindu-ffi` | C ABI that the Windows app calls |
| `crates/dindu-cli` | Command-line sender and receiver (`dindu`) |
| `app-windows` | The WinUI 3 desktop app and its interop layer |

"Dindufiles" and `dindu` are the internal names and still appear in code, crate names and on-disk identifiers.

## Documentation

- [ARCHITECTURE.md](ARCHITECTURE.md): design and technical decisions
- [SECURITY.md](SECURITY.md): threat model and what is and is not protected
- [PRIVACY.md](PRIVACY.md): what the app sends, and to whom
- [PLAN.md](PLAN.md): development record, test log and known limitations

## License

[MIT](LICENSE)
