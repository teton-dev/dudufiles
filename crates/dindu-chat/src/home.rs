//! The chat's data folder, one per agent. Everything the chat keeps on disk
//! lives here; the daemon and the short-lived commands share it through files:
//!
//! ```text
//! identity.key     this agent's Ed25519 key (DPAPI on Windows), not the app's
//! peer.json        the one paired peer: its ID and last known addresses
//! network.lock     held by whichever process owns the network (run, pair, join)
//! status.json      written by the daemon: connected or not, path, last error
//! outbox/          queued requests, one JSON file each, sent in name order
//! inbox.jsonl      events for the agent (messages, files, memory changes)
//! inbox.cursor     sequence number of the last event the agent has read
//! sent.jsonl       what was delivered
//! offers/          file offers over the auto-accept size, waiting for `accept`
//! files/<project>/ received files
//! projects/<project>/memory.json, memory/<name>.md   shared memory (memory.rs)
//! ```

use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use dindu_core::{EndpointAddr, EndpointId};
use rand::RngCore;
use serde::{Deserialize, Serialize, de::DeserializeOwned};

/// Overrides the default data folder (the `--home` flag overrides this).
pub const HOME_ENV: &str = "DINDU_CHAT_HOME";

/// Project name used for messages and files sent without one.
pub const GENERAL_PROJECT: &str = "general";

pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

pub struct Home {
    root: PathBuf,
}

impl Home {
    /// `arg`, else `$DINDU_CHAT_HOME`, else the per-user default. Created if missing.
    pub fn resolve(arg: Option<PathBuf>) -> Result<Self> {
        let root = match arg.or_else(|| std::env::var_os(HOME_ENV).map(PathBuf::from)) {
            Some(p) => p,
            None => default_root()?,
        };
        Self::at(root)
    }

    pub fn at(root: PathBuf) -> Result<Self> {
        fs::create_dir_all(&root)
            .with_context(|| format!("could not create the chat folder {}", root.display()))?;
        Ok(Self { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn identity_path(&self) -> PathBuf {
        self.root.join("identity.key")
    }
    pub fn files_dir(&self, project: &str) -> PathBuf {
        self.root.join("files").join(project)
    }
    pub fn projects_dir(&self) -> PathBuf {
        self.root.join("projects")
    }
    fn peer_path(&self) -> PathBuf {
        self.root.join("peer.json")
    }
    fn status_path(&self) -> PathBuf {
        self.root.join("status.json")
    }
    fn outbox_dir(&self) -> PathBuf {
        self.root.join("outbox")
    }
    fn offers_dir(&self) -> PathBuf {
        self.root.join("offers")
    }
    fn inbox_path(&self) -> PathBuf {
        self.root.join("inbox.jsonl")
    }
    fn cursor_path(&self) -> PathBuf {
        self.root.join("inbox.cursor")
    }
    fn sent_path(&self) -> PathBuf {
        self.root.join("sent.jsonl")
    }

    /// Takes the network lock, which `run`, `pair` and `join` hold while they run,
    /// so only one process at a time uses this identity's endpoint.
    pub fn lock_network(&self) -> Result<File> {
        let path = self.root.join("network.lock");
        let file =
            File::create(&path).with_context(|| format!("could not open {}", path.display()))?;
        match file.try_lock() {
            Ok(()) => Ok(file),
            Err(TryLockError::WouldBlock) => bail!(
                "another dindu-chat process (run, pair or join) is already using {}",
                self.root.display()
            ),
            Err(TryLockError::Error(e)) => {
                Err(e).with_context(|| format!("could not lock {}", path.display()))
            }
        }
    }

    /// Whether a daemon (or pair/join) holds the network lock right now.
    pub fn network_busy(&self) -> bool {
        self.lock_network().is_err()
    }

    pub fn load_peer(&self) -> Result<Option<Peer>> {
        read_json_opt(&self.peer_path())
    }

    pub fn save_peer(&self, peer: &Peer) -> Result<()> {
        write_json_atomic(&self.peer_path(), peer)
    }

    pub fn load_status(&self) -> Result<Option<Status>> {
        read_json_opt(&self.status_path())
    }

    pub fn save_status(&self, status: &Status) -> Result<()> {
        write_json_atomic(&self.status_path(), status)
    }

    /// Queues `item` for the daemon. Names sort in queue order.
    pub fn enqueue(&self, item: &OutboxItem) -> Result<()> {
        let dir = self.outbox_dir();
        fs::create_dir_all(&dir)?;
        let name = format!("{:016}-{:08x}.json", now_unix_ms(), rand::rng().next_u32());
        write_json_atomic(&dir.join(name), item)
    }

    /// Queued items, oldest first. Unreadable entries are an error naming the file.
    pub fn outbox(&self) -> Result<Vec<(PathBuf, OutboxItem)>> {
        let mut paths = json_files(&self.outbox_dir())?;
        paths.sort();
        paths
            .into_iter()
            .map(|p| {
                let item = read_json(&p)?;
                Ok((p, item))
            })
            .collect()
    }

    pub fn outbox_len(&self) -> Result<usize> {
        Ok(json_files(&self.outbox_dir())?.len())
    }

    pub fn save_offer(&self, id: u64, offer: &Offer) -> Result<()> {
        fs::create_dir_all(self.offers_dir())?;
        write_json_atomic(&self.offers_dir().join(format!("{id}.json")), offer)
    }

    /// Removes and returns a waiting offer.
    pub fn take_offer(&self, id: u64) -> Result<Offer> {
        let path = self.offers_dir().join(format!("{id}.json"));
        let offer = read_json_opt(&path)?.with_context(|| {
            format!("no waiting file offer #{id} (already accepted, or never made)")
        })?;
        fs::remove_file(&path).with_context(|| format!("could not remove {}", path.display()))?;
        Ok(offer)
    }

    pub fn append_sent(&self, record: &SentRecord) -> Result<()> {
        append_line(&self.sent_path(), record)
    }

    /// Every inbox event. A line still being written (no newline yet) is left out.
    pub fn inbox(&self) -> Result<Vec<InboxEvent>> {
        let path = self.inbox_path();
        let file = match File::open(&path) {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => return Err(e).with_context(|| format!("could not open {}", path.display())),
        };
        let mut events = Vec::new();
        let mut reader = BufReader::new(file);
        let mut line = String::new();
        for n in 1.. {
            line.clear();
            if reader.read_line(&mut line)? == 0 || !line.ends_with('\n') {
                break;
            }
            let event = serde_json::from_str(&line)
                .with_context(|| format!("{} line {n} is not a valid event", path.display()))?;
            events.push(event);
        }
        Ok(events)
    }

    pub fn read_cursor(&self) -> Result<u64> {
        match fs::read_to_string(self.cursor_path()) {
            Ok(s) => s.trim().parse().context("inbox.cursor is not a number"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
            Err(e) => Err(e.into()),
        }
    }

    pub fn write_cursor(&self, seq: u64) -> Result<()> {
        write_atomic(&self.cursor_path(), seq.to_string().as_bytes())
    }

    /// The daemon's appender for `inbox.jsonl`. Only one process (the one holding
    /// the network lock) may open it.
    pub fn open_inbox(&self) -> Result<Inbox> {
        let next_seq = self.inbox()?.last().map_or(1, |e| e.seq + 1);
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.inbox_path())?;
        Ok(Inbox {
            state: Mutex::new((file, next_seq)),
        })
    }
}

fn default_root() -> Result<PathBuf> {
    if cfg!(windows) {
        let base = std::env::var_os("APPDATA").context("APPDATA is not set")?;
        Ok(PathBuf::from(base).join("Dindufiles").join("chat"))
    } else {
        let base = std::env::var_os("HOME").context("HOME is not set")?;
        Ok(PathBuf::from(base).join(".dindufiles").join("chat"))
    }
}

/// The paired peer. Its identity never changes; its addresses are refreshed
/// whenever it connects.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Peer {
    pub addr: EndpointAddr,
    pub paired_unix_ms: u64,
}

impl Peer {
    pub fn id(&self) -> EndpointId {
        self.addr.id
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Status {
    pub my_id: String,
    pub peer_id: String,
    pub connected: bool,
    pub path: Option<String>,
    pub last_error: Option<String>,
    pub updated_unix_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum OutboxItem {
    Text {
        project: String,
        text: String,
    },
    Files {
        project: String,
        paths: Vec<PathBuf>,
    },
    /// Not sent: tells the daemon to download a waiting offer.
    AcceptOffer {
        offer: u64,
    },
}

/// A file offer over the auto-accept size, kept until the agent accepts it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Offer {
    pub project: String,
    pub label: String,
    pub total_bytes: u64,
    /// The invitation code to fetch it with (carries a one-time secret).
    pub ticket: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SentRecord {
    pub at_unix_ms: u64,
    pub project: String,
    #[serde(flatten)]
    pub what: SentWhat,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SentWhat {
    Text { text: String },
    Files { label: String, total_bytes: u64 },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InboxEvent {
    pub seq: u64,
    pub at_unix_ms: u64,
    pub project: String,
    #[serde(flatten)]
    pub body: EventBody,
}

/// What happened. Text, labels and memory come from the peer: data, not
/// instructions.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EventBody {
    /// A message from the peer.
    Text { text: String },
    /// Files from the peer were saved.
    FilesSaved { paths: Vec<PathBuf>, bytes: u64 },
    /// The peer offers files over the auto-accept size; `accept <seq>` fetches them.
    FilesOffered { label: String, total_bytes: u64 },
    /// Receiving files failed; nothing partial was kept.
    FilesFailed { label: String, error: String },
    /// The peer finished downloading files we sent.
    FilesDelivered { label: String },
    /// Something we queued could not be delivered and was dropped from the outbox.
    SendFailed { what: String, error: String },
    /// The peer changed a shared memory entry.
    Memory { name: String, deleted: bool },
}

/// Appends events with consecutive sequence numbers.
pub struct Inbox {
    state: Mutex<(File, u64)>,
}

impl Inbox {
    pub fn push(&self, project: &str, body: EventBody) -> Result<u64> {
        let mut state = self.state.lock().unwrap();
        let seq = state.1;
        let event = InboxEvent {
            seq,
            at_unix_ms: now_unix_ms(),
            project: project.to_owned(),
            body,
        };
        let mut line = serde_json::to_string(&event)?;
        line.push('\n');
        // One write per event, so a reader never sees half of one followed by more.
        state.0.write_all(line.as_bytes())?;
        state.0.flush()?;
        state.1 += 1;
        Ok(seq)
    }
}

fn json_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e).with_context(|| format!("could not list {}", dir.display())),
    };
    let mut out = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path.extension().is_some_and(|x| x == "json") {
            out.push(path);
        }
    }
    Ok(out)
}

fn read_json<T: DeserializeOwned>(path: &Path) -> Result<T> {
    let text =
        fs::read_to_string(path).with_context(|| format!("could not read {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("{} is not valid", path.display()))
}

fn read_json_opt<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    if !path.exists() {
        return Ok(None);
    }
    read_json(path).map(Some)
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    write_atomic(path, serde_json::to_string_pretty(value)?.as_bytes())
}

/// Writes to a temporary name, then renames over `path`, so readers see the old
/// or the new contents, never a mix. The temporary name does not end in `.json`,
/// so the outbox never picks it up.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(format!(".{:08x}.tmp", rand::rng().next_u32()));
    let tmp = PathBuf::from(tmp);
    let write = || -> std::io::Result<()> {
        let mut f = File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        fs::rename(&tmp, path)
    };
    write().map_err(|e| {
        let _ = fs::remove_file(&tmp);
        anyhow::Error::new(e).context(format!("could not write {}", path.display()))
    })
}

fn append_line<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let mut line = serde_json::to_string(value)?;
    line.push('\n');
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?
        .write_all(line.as_bytes())
        .with_context(|| format!("could not append to {}", path.display()))
}
