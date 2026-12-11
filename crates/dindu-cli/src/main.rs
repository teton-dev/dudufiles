//! `dindu`: command-line client for Dindufiles.

use std::{
    io::Write,
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use dindu_core::{
    CancellationToken, Progress, SecretKey,
    fsutil::ConflictPolicy,
    identity, manifest,
    net::{self, NetConfig},
    rate::{self, RateLimiter},
    recv::{self, OfferSummary, ReceiveOptions},
    send::{self, SendEvent, SendOptions, SendOutcome},
    ticket::Ticket,
};

#[derive(Parser)]
#[command(
    name = "dindu",
    version,
    about = "Direct, encrypted PC-to-PC file transfer"
)]
struct Cli {
    /// Identity file (default: %APPDATA%\Dindufiles\identity.key)
    #[arg(long, global = true)]
    identity: Option<PathBuf>,
    /// Never use relay servers: no NAT traversal, and no third-party servers are
    /// contacted. Peers must be able to reach each other's IP addresses directly.
    #[arg(long, global = true)]
    direct_only: bool,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Print this device's ID.
    Id,
    /// Offer files/directories and print an invitation ticket.
    Send {
        #[arg(required = true)]
        paths: Vec<PathBuf>,
        /// UDP port to listen on (0 = random).
        #[arg(long, default_value_t = 0)]
        port: u16,
        /// Invitation lifetime in minutes.
        #[arg(long, default_value_t = 60)]
        expires_min: u64,
        /// Chunk size in KiB (64..=16384).
        #[arg(long, default_value_t = 1024)]
        chunk_kib: u32,
        /// Upload limit in bytes per second, with optional K, M or G suffix
        /// (binary: 1M = 1 MiB/s). 0 = unlimited.
        #[arg(long, value_parser = parse_rate, default_value = "0")]
        limit: u64,
    },
    /// Receive using an invitation ticket.
    Receive {
        ticket: String,
        /// Destination directory.
        #[arg(long, short, default_value = ".")]
        out: PathBuf,
        /// Accept without prompting.
        #[arg(long)]
        yes: bool,
        /// rename | skip | fail
        #[arg(long, default_value = "rename")]
        on_conflict: ConflictPolicy,
        /// Parallel data streams.
        #[arg(long, default_value_t = 4)]
        streams: usize,
        /// Do not apply the sender's modification times.
        #[arg(long)]
        no_mtime: bool,
        /// Extra sender address to try (repeatable), e.g. a public IP with a
        /// forwarded port. The sender's identity from the ticket is still verified.
        #[arg(long = "addr")]
        addrs: Vec<std::net::SocketAddr>,
        /// Download limit in bytes per second, with optional K, M or G suffix
        /// (binary: 1M = 1 MiB/s). 0 = unlimited.
        #[arg(long, value_parser = parse_rate, default_value = "0")]
        limit: u64,
    },
    /// Loopback benchmark: send a file to this machine over real QUIC.
    Bench {
        /// File or directory to send. If omitted, a random file is generated.
        #[arg(long)]
        path: Option<PathBuf>,
        /// Size of the generated file in MiB.
        #[arg(long, default_value_t = 2048)]
        size_mib: u64,
        /// Working directory for generated input and received output.
        #[arg(long, default_value = "bench-data")]
        dir: PathBuf,
        #[arg(long, default_value_t = 4)]
        streams: usize,
        #[arg(long, default_value_t = 1024)]
        chunk_kib: u32,
        #[arg(long, default_value_t = 8)]
        batch: u32,
    },
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    let cli = Cli::parse();
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(run(cli))
}

fn load_identity(path: Option<PathBuf>) -> Result<SecretKey> {
    let path = match path {
        Some(p) => p,
        None => identity::default_path()?,
    };
    identity::load_or_create(&path)
}

async fn run(cli: Cli) -> Result<()> {
    let use_relays = !cli.direct_only;
    match cli.cmd {
        Cmd::Id => {
            println!("{}", load_identity(cli.identity)?.public());
            Ok(())
        }
        Cmd::Send {
            paths,
            port,
            expires_min,
            chunk_kib,
            limit,
        } => {
            send_cmd(
                load_identity(cli.identity)?,
                paths,
                port,
                expires_min,
                chunk_kib,
                limiter(limit),
                use_relays,
            )
            .await
        }
        Cmd::Receive {
            ticket,
            out,
            yes,
            on_conflict,
            streams,
            no_mtime,
            addrs,
            limit,
        } => {
            let mut ticket = Ticket::decode(&ticket)?;
            for a in addrs {
                ticket.addr = ticket.addr.with_ip_addr(a);
            }
            let mut opts = ReceiveOptions::new(out);
            opts.conflict = on_conflict;
            opts.streams = streams;
            opts.keep_mtime = !no_mtime;
            opts.limiter = limiter(limit);
            receive_cmd(load_identity(cli.identity)?, ticket, opts, yes, use_relays).await
        }
        Cmd::Bench {
            path,
            size_mib,
            dir,
            streams,
            chunk_kib,
            batch,
        } => bench_cmd(path, size_mib, dir, streams, chunk_kib, batch).await,
    }
}

/// Parses "0", "250K", "10M", "1.5G" (binary multiples) into bytes per second.
fn parse_rate(s: &str) -> Result<u64, String> {
    let s = s.trim();
    let (num, mult) = match s.char_indices().last() {
        Some((i, c)) if c.is_ascii_alphabetic() => {
            let m = match c.to_ascii_uppercase() {
                'K' => 1u64 << 10,
                'M' => 1 << 20,
                'G' => 1 << 30,
                _ => return Err(format!("unknown unit '{c}' (use K, M or G)")),
            };
            (&s[..i], m)
        }
        _ => (s, 1),
    };
    let v: f64 = num
        .trim()
        .parse()
        .map_err(|_| format!("not a rate: '{s}'"))?;
    if !v.is_finite() || v < 0.0 {
        return Err(format!("not a rate: '{s}'"));
    }
    let bps = (v * mult as f64).round();
    if bps > u64::MAX as f64 {
        return Err("rate too large".into());
    }
    let bps = bps as u64;
    if bps != 0 && bps < rate::MIN_RATE_BPS {
        return Err(format!("minimum limit is {}K", rate::MIN_RATE_BPS / 1024));
    }
    Ok(bps)
}

fn limiter(bps: u64) -> Option<Arc<RateLimiter>> {
    (bps > 0).then(|| Arc::new(RateLimiter::new(bps)))
}

fn chunk_bytes(kib: u32) -> Result<u32> {
    let b = kib.checked_mul(1024).context("chunk size too large")?;
    if !(manifest::MIN_CHUNK_SIZE..=manifest::MAX_CHUNK_SIZE).contains(&b) {
        bail!("chunk size must be 64..=16384 KiB");
    }
    Ok(b)
}

async fn send_cmd(
    key: SecretKey,
    paths: Vec<PathBuf>,
    port: u16,
    expires_min: u64,
    chunk_kib: u32,
    limiter: Option<Arc<RateLimiter>>,
    use_relays: bool,
) -> Result<()> {
    let share = manifest::build(&paths, chunk_bytes(chunk_kib)?)?;
    for (p, why) in &share.skipped {
        eprintln!("skipped {}: {why}", p.display());
    }
    if share.manifest.entries.is_empty() {
        bail!("nothing to send");
    }
    let total = share.manifest.total_bytes()?;
    let cfg = NetConfig {
        port,
        use_relays,
        ..Default::default()
    };
    let endpoint = net::bind(key, &cfg).await?;
    // With relays: wait for the home relay so the invitation includes it and the
    // public address it reports.
    let relayed = net::wait_online(&endpoint, &cfg).await;
    let ticket = Ticket::new(endpoint.addr(), Duration::from_secs(expires_min * 60));
    if ticket.addr.ip_addrs().next().is_none() && ticket.addr.relay_urls().next().is_none() {
        bail!("no usable network address found");
    }
    eprintln!(
        "Offering {} file(s), {} — device {}",
        share.manifest.file_count(),
        human_bytes(total),
        endpoint.id().fmt_short()
    );
    eprintln!(
        "Listening on: {}",
        ticket
            .addr
            .ip_addrs()
            .map(|a| a.to_string())
            .collect::<Vec<_>>()
            .join(", ")
    );
    match ticket.addr.relay_urls().next() {
        Some(r) => eprintln!("Relay for NAT traversal: {r}"),
        None if use_relays && !relayed => {
            eprintln!("Relay server unreachable: only direct connections will work.")
        }
        None => eprintln!("Direct connections only (no relay)."),
    }
    eprintln!("Share this one-time invitation (valid {expires_min} min):\n");
    println!("{ticket}");
    eprintln!();

    let progress = Arc::new(Progress::default());
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let ev = tokio::spawn(async move {
        while let Some(e) = rx.recv().await {
            match e {
                SendEvent::Connected { peer, path } => {
                    eprintln!("Peer {} connected, {path}", peer.fmt_short())
                }
                SendEvent::PathChanged { path } => eprintln!("Connection now {path}"),
                SendEvent::Rejected { peer, reason } => {
                    eprintln!("Rejected {}: {reason:?}", peer.fmt_short())
                }
                SendEvent::Declined { peer } => {
                    eprintln!("{} declined the transfer", peer.fmt_short())
                }
                SendEvent::ConnectionFailed { error } => eprintln!("Connection failed: {error}"),
            }
        }
    });
    let ticker = spawn_progress(progress.clone(), "sent");
    let res = tokio::select! {
        r = send::serve_once(&endpoint, Arc::new(share), &ticket, SendOptions { limiter }, progress.clone(), Some(tx)) => r,
        _ = tokio::signal::ctrl_c() => bail!("cancelled"),
    };
    ticker.abort();
    ev.abort();
    endpoint.close().await;
    match res? {
        SendOutcome::Completed { peer } => {
            eprintln!("\nTransfer to {} complete.", peer.fmt_short())
        }
        SendOutcome::Declined { .. } => eprintln!("\nTransfer declined."),
    }
    Ok(())
}

async fn receive_cmd(
    key: SecretKey,
    ticket: Ticket,
    mut opts: ReceiveOptions,
    yes: bool,
    use_relays: bool,
) -> Result<()> {
    let cfg = NetConfig {
        use_relays,
        ..Default::default()
    };
    let endpoint = net::bind(key, &cfg).await?;
    let (path_tx, mut path_rx) = tokio::sync::mpsc::unbounded_channel();
    opts.path_events = Some(path_tx);
    let paths = tokio::spawn(async move {
        while let Some(p) = path_rx.recv().await {
            eprintln!("\nConnection now {p}");
        }
    });
    let progress = Arc::new(Progress::default());
    let dest = opts.dest.clone();
    let ticker = spawn_progress(progress.clone(), "received");
    let approve = async move |s: OfferSummary| {
        eprintln!("Sender {} via {}", s.sender.fmt_short(), s.path);
        eprintln!(
            "Offer: {} file(s), {} total",
            s.files,
            human_bytes(s.total_bytes)
        );
        for e in s.manifest.entries.iter().take(10) {
            eprintln!(
                "  {}{}",
                e.path.join("\\"),
                if e.kind == manifest::EntryKind::Dir {
                    "\\"
                } else {
                    ""
                }
            );
        }
        if s.manifest.entries.len() > 10 {
            eprintln!("  … and {} more", s.manifest.entries.len() - 10);
        }
        yes || tokio::task::spawn_blocking(move || {
            prompt(&format!("Save to {}? [y/N] ", dest.display()))
        })
        .await
        .unwrap_or(false)
    };
    // Ctrl-C cancels through the core so partial files are cleaned up.
    let cancel = CancellationToken::new();
    let ctrl_c = {
        let cancel = cancel.clone();
        tokio::spawn(async move {
            if tokio::signal::ctrl_c().await.is_ok() {
                cancel.cancel();
            }
        })
    };
    let res = recv::receive(&endpoint, &ticket, opts, progress, cancel, approve).await;
    ctrl_c.abort();
    paths.abort();
    ticker.abort();
    endpoint.close().await;
    let report = res?;
    if !report.accepted {
        eprintln!("Declined.");
        return Ok(());
    }
    let secs = report.elapsed.as_secs_f64();
    eprintln!(
        "\nReceived {} file(s), {} in {:.1}s ({}/s) via {}",
        report.files_written.len(),
        human_bytes(report.bytes),
        secs,
        human_bytes((report.bytes as f64 / secs.max(1e-9)) as u64),
        report.path
    );
    for s in &report.skipped {
        eprintln!("skipped (exists): {}", s.display());
    }
    Ok(())
}

fn prompt(q: &str) -> bool {
    eprint!("{q}");
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    std::io::stdin().read_line(&mut line).is_ok() && matches!(line.trim(), "y" | "Y" | "yes")
}

fn spawn_progress(p: Arc<Progress>, verb: &'static str) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let start = Instant::now();
        let mut last = (0u64, Instant::now());
        let mut tick = tokio::time::interval(Duration::from_millis(500));
        loop {
            tick.tick().await;
            let (b, tb, f, tf) = p.snapshot();
            if tf == 0 {
                continue; // nothing accepted yet
            }
            let now = Instant::now();
            let rate = (b - last.0) as f64 / now.duration_since(last.1).as_secs_f64().max(1e-9);
            let avg = b as f64 / start.elapsed().as_secs_f64().max(1e-9);
            last = (b, now);
            let pct = if tb > 0 {
                b as f64 * 100.0 / tb as f64
            } else {
                100.0
            };
            eprint!(
                "\r{verb} {} / {} ({pct:5.1}%)  files {f}/{tf}  now {}/s  avg {}/s     ",
                human_bytes(b),
                human_bytes(tb),
                human_bytes(rate as u64),
                human_bytes(avg as u64)
            );
        }
    })
}

fn human_bytes(n: u64) -> String {
    const U: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut v = n as f64;
    let mut i = 0;
    while v >= 1024.0 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 {
        format!("{n} B")
    } else {
        format!("{v:.2} {}", U[i])
    }
}

async fn bench_cmd(
    path: Option<PathBuf>,
    size_mib: u64,
    dir: PathBuf,
    streams: usize,
    chunk_kib: u32,
    batch: u32,
) -> Result<()> {
    std::fs::create_dir_all(&dir)?;
    let src = match path {
        Some(p) => p,
        None => {
            let p = dir.join(format!("random-{size_mib}MiB.bin"));
            let want = size_mib * 1024 * 1024;
            if std::fs::metadata(&p).map(|m| m.len()).ok() != Some(want) {
                eprintln!(
                    "Generating {} of incompressible data at {}",
                    human_bytes(want),
                    p.display()
                );
                generate_random(&p, want)?;
            }
            p
        }
    };
    let out = dir.join("received");
    if out.exists() {
        std::fs::remove_dir_all(&out)?;
    }
    let share = Arc::new(manifest::build(
        std::slice::from_ref(&src),
        chunk_bytes(chunk_kib)?,
    )?);
    let total = share.manifest.total_bytes()?;
    let sender = net::bind(SecretKey::generate(), &NetConfig::default()).await?;
    let receiver = net::bind(SecretKey::generate(), &NetConfig::default()).await?;
    let port = sender
        .bound_sockets()
        .into_iter()
        .find(|s| s.is_ipv4())
        .context("no ipv4 socket")?
        .port();
    let addr = dindu_core::EndpointAddr::new(sender.id())
        .with_ip_addr((std::net::Ipv4Addr::LOCALHOST, port).into());
    let ticket = Ticket::new(addr, Duration::from_secs(600));
    let mut opts = ReceiveOptions::new(&out);
    opts.streams = streams;
    opts.batch_chunks = batch;

    let start = Instant::now();
    let s = send::serve_once(
        &sender,
        share,
        &ticket,
        SendOptions::default(),
        Arc::new(Progress::default()),
        None,
    );
    let r = recv::receive(
        &receiver,
        &ticket,
        opts,
        Arc::new(Progress::default()),
        CancellationToken::new(),
        async |_| true,
    );
    let (s, r) = tokio::join!(s, r);
    let elapsed = start.elapsed();
    s?;
    let report = r?;
    let secs = elapsed.as_secs_f64();
    println!(
        "loopback bench: {} in {:.2}s = {:.0} MiB/s ({:.2} Gbit/s) | streams={streams} chunk={chunk_kib}KiB batch={batch} files={}",
        human_bytes(total),
        secs,
        total as f64 / secs / 1048576.0,
        total as f64 * 8.0 / secs / 1e9,
        report.files_written.len()
    );
    sender.close().await;
    receiver.close().await;
    std::fs::remove_dir_all(&out)?;
    Ok(())
}

fn generate_random(p: &std::path::Path, len: u64) -> Result<()> {
    use rand::{RngCore, SeedableRng};
    let mut f = std::io::BufWriter::with_capacity(1 << 20, std::fs::File::create(p)?);
    let mut rng = rand::rngs::StdRng::from_os_rng();
    let mut buf = vec![0u8; 1 << 20];
    let mut left = len;
    while left > 0 {
        rng.fill_bytes(&mut buf);
        let n = left.min(buf.len() as u64) as usize;
        f.write_all(&buf[..n])?;
        left -= n as u64;
    }
    f.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::parse_rate;

    #[test]
    fn rates_parse_with_binary_units() {
        assert_eq!(parse_rate("0"), Ok(0));
        assert_eq!(parse_rate("16K"), Ok(16 * 1024));
        assert_eq!(parse_rate("10m"), Ok(10 << 20));
        assert_eq!(parse_rate("1.5G"), Ok(3 << 29));
        assert_eq!(parse_rate("65536"), Ok(65536));
        for bad in ["", "-1M", "1T", "abc", "1K", "NaN"] {
            assert!(parse_rate(bad).is_err(), "{bad}");
        }
    }
}
