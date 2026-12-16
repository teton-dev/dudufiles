//! Shared project memory: named notes that both agents can write and that the
//! daemons keep in sync.
//!
//! Each project is a last-writer-wins map: every entry carries a Lamport clock
//! and its author's ID, and the larger `(clock, author)` wins, so both sides
//! converge on the same state whatever order changes arrive in. Deletions are
//! kept as tombstones so they win over older copies. A local write takes a
//! clock above every clock already in the project, so it wins over anything
//! this agent has seen.
//!
//! On disk: `projects/<project>/memory.json` is the source of truth, guarded by
//! `memory.lock` because the CLI and the daemon both write it. After every change
//! `projects/<project>/memory/<name>.md` is rewritten so agents can read notes
//! as plain files. Those files are a view: edits to them are not synced.

use std::{
    collections::BTreeMap,
    fs::{self, File},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::home::{now_unix_ms, write_atomic};

pub const MAX_NAME_LEN: usize = 64;
pub const MAX_BODY_BYTES: usize = 32 * 1024;
/// Entries per project, tombstones included.
pub const MAX_ENTRIES: usize = 1000;
pub const MAX_PROJECTS: usize = 100;
/// Highest clock accepted. Far beyond any real number of writes; it stops a peer
/// from pushing clocks to where `+ 1` overflows and local writes stop winning.
pub const MAX_CLOCK: u64 = 1 << 48;

/// Project and entry names: lowercase ASCII letters, digits, `-`, `_` and `.`,
/// starting with a letter or digit. Safe as a file name on every OS.
pub fn check_name(kind: &str, name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= MAX_NAME_LEN
        && name.starts_with(|c: char| c.is_ascii_lowercase() || c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || "-_.".contains(c))
        && !name.ends_with('.')
        && dindu_core::sanitize::check_component(name).is_ok();
    ensure!(
        ok,
        "invalid {kind} name {name:?}: use 1-{MAX_NAME_LEN} lowercase letters, digits, '-', '_' or '.', starting with a letter or digit"
    );
    Ok(())
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Entry {
    /// Empty for a deleted entry.
    pub body: String,
    pub deleted: bool,
    pub clock: u64,
    /// Endpoint ID of the agent that wrote this version.
    pub author: String,
    pub updated_unix_ms: u64,
}

impl Entry {
    fn stamp(&self) -> (u64, &str) {
        (self.clock, &self.author)
    }
}

/// One entry's version, as exchanged during sync.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DigestEntry {
    pub name: String,
    pub clock: u64,
    pub author: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProjectMemory {
    pub entries: BTreeMap<String, Entry>,
}

impl ProjectMemory {
    fn next_clock(&self) -> Result<u64> {
        let clock = self.entries.values().map(|e| e.clock).max().unwrap_or(0) + 1;
        ensure!(
            clock <= MAX_CLOCK,
            "this project's memory clock is exhausted"
        );
        Ok(clock)
    }

    fn check_room(&self, name: &str) -> Result<()> {
        ensure!(
            self.entries.contains_key(name) || self.entries.len() < MAX_ENTRIES,
            "this project already has {MAX_ENTRIES} memory entries (deleted ones count)"
        );
        Ok(())
    }

    /// Writes `name` locally.
    pub fn put(&mut self, name: &str, body: &str, author: &str) -> Result<()> {
        check_name("memory", name)?;
        ensure!(
            body.len() <= MAX_BODY_BYTES,
            "memory entry is {} bytes; the limit is {MAX_BODY_BYTES}",
            body.len()
        );
        self.check_room(name)?;
        let entry = Entry {
            body: body.to_owned(),
            deleted: false,
            clock: self.next_clock()?,
            author: author.to_owned(),
            updated_unix_ms: now_unix_ms(),
        };
        self.entries.insert(name.to_owned(), entry);
        Ok(())
    }

    /// Deletes `name` locally. Returns false if there was nothing to delete.
    pub fn remove(&mut self, name: &str, author: &str) -> Result<bool> {
        check_name("memory", name)?;
        if !self.entries.get(name).is_some_and(|e| !e.deleted) {
            return Ok(false);
        }
        let entry = Entry {
            body: String::new(),
            deleted: true,
            clock: self.next_clock()?,
            author: author.to_owned(),
            updated_unix_ms: now_unix_ms(),
        };
        self.entries.insert(name.to_owned(), entry);
        Ok(true)
    }

    /// Applies a peer's version of `name` if it is newer. `authors` are the IDs
    /// allowed to have written it (the two paired agents). Returns whether it
    /// changed anything.
    pub fn merge(&mut self, name: &str, entry: Entry, authors: &[&str]) -> Result<bool> {
        check_name("memory", name)?;
        ensure!(
            authors.contains(&entry.author.as_str()),
            "memory entry {name:?} names an author that is not one of the paired agents"
        );
        ensure!(
            entry.body.len() <= MAX_BODY_BYTES,
            "memory entry {name:?} is over {MAX_BODY_BYTES} bytes"
        );
        ensure!(
            entry.clock <= MAX_CLOCK,
            "memory entry {name:?} has a clock over {MAX_CLOCK}"
        );
        ensure!(
            !entry.deleted || entry.body.is_empty(),
            "deleted memory entry {name:?} has a body"
        );
        if self
            .entries
            .get(name)
            .is_some_and(|local| local.stamp() >= entry.stamp())
        {
            return Ok(false);
        }
        self.check_room(name)?;
        self.entries.insert(name.to_owned(), entry);
        Ok(true)
    }

    /// Applies entries sent by the paired peer. Only entries the peer wrote are
    /// taken: one claiming our own ID is skipped, so the peer can never write in
    /// our name (our own notes are therefore not restored from the peer after
    /// local data loss). Returns `(name, deleted)` for each entry that changed.
    pub fn merge_from_peer(
        &mut self,
        entries: Vec<(String, Entry)>,
        me: &str,
        peer: &str,
    ) -> Result<Vec<(String, bool)>> {
        let mut changed = Vec::new();
        for (name, entry) in entries {
            if entry.author == me {
                continue;
            }
            let deleted = entry.deleted;
            if self.merge(&name, entry, &[peer])? {
                changed.push((name, deleted));
            }
        }
        Ok(changed)
    }

    pub fn digest(&self) -> Vec<DigestEntry> {
        self.entries
            .iter()
            .map(|(name, e)| DigestEntry {
                name: name.clone(),
                clock: e.clock,
                author: e.author.clone(),
            })
            .collect()
    }

    /// Names whose remote version is newer than ours.
    pub fn wanted(&self, remote: &[DigestEntry]) -> Vec<String> {
        remote
            .iter()
            .filter(|r| {
                self.entries
                    .get(&r.name)
                    .is_none_or(|local| local.stamp() < (r.clock, r.author.as_str()))
            })
            .map(|r| r.name.clone())
            .collect()
    }
}

/// All projects' memory under one folder.
pub struct MemoryStore {
    root: PathBuf,
}

impl MemoryStore {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }

    fn project_dir(&self, project: &str) -> Result<PathBuf> {
        check_name("project", project)?;
        Ok(self.root.join(project))
    }

    /// Projects that have memory, sorted.
    pub fn projects(&self) -> Result<Vec<String>> {
        let entries = match fs::read_dir(&self.root) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
            Err(e) => {
                return Err(e).with_context(|| format!("could not list {}", self.root.display()));
            }
        };
        let mut out = Vec::new();
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if check_name("project", &name).is_ok() && entry.path().join("memory.json").is_file() {
                out.push(name);
            }
        }
        out.sort();
        Ok(out)
    }

    /// The project's memory (empty if it has none yet).
    pub fn load(&self, project: &str) -> Result<ProjectMemory> {
        let dir = self.project_dir(project)?;
        if !dir.join("memory.json").is_file() {
            return Ok(ProjectMemory::default());
        }
        let _lock = lock(&dir, false)?;
        read(&dir)
    }

    /// Changes the project's memory under its lock, then saves it and refreshes
    /// the `.md` view. A new project counts against [`MAX_PROJECTS`].
    pub fn update<R>(
        &self,
        project: &str,
        change: impl FnOnce(&mut ProjectMemory) -> Result<R>,
    ) -> Result<R> {
        let dir = self.project_dir(project)?;
        if !dir.join("memory.json").is_file() {
            ensure!(
                self.projects()?.len() < MAX_PROJECTS,
                "there are already {MAX_PROJECTS} projects with shared memory"
            );
        }
        fs::create_dir_all(&dir).with_context(|| format!("could not create {}", dir.display()))?;
        let _lock = lock(&dir, true)?;
        let mut memory = if dir.join("memory.json").is_file() {
            read(&dir)?
        } else {
            ProjectMemory::default()
        };
        let result = change(&mut memory)?;
        write_atomic(
            &dir.join("memory.json"),
            serde_json::to_string_pretty(&memory)?.as_bytes(),
        )?;
        write_view(&dir, &memory)?;
        Ok(result)
    }
}

fn lock(dir: &Path, exclusive: bool) -> Result<File> {
    let path = dir.join("memory.lock");
    let file = File::create(&path).with_context(|| format!("could not open {}", path.display()))?;
    if exclusive {
        file.lock()
    } else {
        file.lock_shared()
    }
    .with_context(|| format!("could not lock {}", path.display()))?;
    Ok(file)
}

fn read(dir: &Path) -> Result<ProjectMemory> {
    let path = dir.join("memory.json");
    let text =
        fs::read_to_string(&path).with_context(|| format!("could not read {}", path.display()))?;
    serde_json::from_str(&text).with_context(|| format!("{} is not valid", path.display()))
}

/// Mirrors live entries to `memory/<name>.md` and removes deleted ones. Only
/// files named after entries are touched.
fn write_view(dir: &Path, memory: &ProjectMemory) -> Result<()> {
    let view = dir.join("memory");
    fs::create_dir_all(&view)?;
    for (name, entry) in &memory.entries {
        let path = view.join(format!("{name}.md"));
        if entry.deleted {
            match fs::remove_file(&path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    return Err(e).with_context(|| format!("could not remove {}", path.display()));
                }
            }
        } else if fs::read_to_string(&path).ok().as_deref() != Some(entry.body.as_str()) {
            write_atomic(&path, entry.body.as_bytes())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "aaaa";
    const B: &str = "bbbb";

    fn sync(from: &ProjectMemory, to: &mut ProjectMemory) {
        for name in to.wanted(&from.digest()) {
            to.merge(&name, from.entries[&name].clone(), &[A, B])
                .unwrap();
        }
    }

    #[test]
    fn names() {
        for ok in ["a", "build-steps", "v1.2_notes", "0day"] {
            check_name("memory", ok).unwrap();
        }
        for bad in [
            "",
            "A",
            "-x",
            "x.",
            "a/b",
            "..",
            "con",
            "a b",
            &"x".repeat(65),
        ] {
            assert!(check_name("memory", bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn concurrent_writes_converge() {
        let (mut a, mut b) = (ProjectMemory::default(), ProjectMemory::default());
        a.put("plan", "from a", A).unwrap();
        b.put("plan", "from b", B).unwrap();
        b.put("only-b", "x", B).unwrap();
        // Sync in both orders from the same starting point.
        let (mut a2, mut b2) = (a.clone(), b.clone());
        sync(&a, &mut b);
        sync(&b, &mut a);
        sync(&b2, &mut a2);
        sync(&a2, &mut b2);
        assert_eq!(a.entries, b.entries);
        assert_eq!(a2.entries, b2.entries);
        assert_eq!(a.entries, a2.entries);
        assert_eq!(a.entries.len(), 2);
    }

    #[test]
    fn local_write_after_sync_wins_and_delete_propagates() {
        let (mut a, mut b) = (ProjectMemory::default(), ProjectMemory::default());
        a.put("plan", "v1", A).unwrap();
        sync(&a, &mut b);
        b.put("plan", "v2", B).unwrap();
        sync(&b, &mut a);
        assert_eq!(a.entries["plan"].body, "v2");
        assert!(a.remove("plan", A).unwrap());
        sync(&a, &mut b);
        assert!(b.entries["plan"].deleted);
        // An old copy arriving later does not resurrect it.
        let stale = Entry {
            body: "v1".into(),
            deleted: false,
            clock: 1,
            author: A.into(),
            updated_unix_ms: 0,
        };
        assert!(!b.merge("plan", stale, &[A, B]).unwrap());
    }

    #[test]
    fn merge_rejects_strangers_and_oversize() {
        let mut m = ProjectMemory::default();
        let e = |author: &str, body: String| Entry {
            body,
            deleted: false,
            clock: 1,
            author: author.into(),
            updated_unix_ms: 0,
        };
        assert!(m.merge("x", e("cccc", "hi".into()), &[A, B]).is_err());
        assert!(
            m.merge("x", e(A, "y".repeat(MAX_BODY_BYTES + 1)), &[A, B])
                .is_err()
        );
        assert!(m.put("x", &"y".repeat(MAX_BODY_BYTES + 1), A).is_err());
    }

    #[test]
    fn huge_clock_from_peer_is_refused() {
        let mut m = ProjectMemory::default();
        let at = |clock| Entry {
            body: "x".into(),
            deleted: false,
            clock,
            author: B.into(),
            updated_unix_ms: 0,
        };
        assert!(m.merge("x", at(u64::MAX), &[B]).is_err());
        assert!(m.merge("x", at(MAX_CLOCK + 1), &[B]).is_err());
        // At the bound a local write fails cleanly instead of wrapping around.
        assert!(m.merge("x", at(MAX_CLOCK), &[B]).unwrap());
        assert!(m.put("y", "mine", A).is_err());
    }

    #[test]
    fn peer_cannot_write_in_our_name() {
        let mut m = ProjectMemory::default();
        let e = |author: &str| Entry {
            body: "x".into(),
            deleted: false,
            clock: 5,
            author: author.into(),
            updated_unix_ms: 0,
        };
        let changed = m
            .merge_from_peer(vec![("forged".into(), e(A)), ("real".into(), e(B))], A, B)
            .unwrap();
        assert_eq!(changed, [("real".to_owned(), false)]);
        assert!(!m.entries.contains_key("forged"));
        assert!(
            m.merge_from_peer(vec![("x".into(), e("cccc"))], A, B)
                .is_err()
        );
    }

    #[test]
    fn store_writes_view_and_removes_deleted() {
        let tmp = tempfile::tempdir().unwrap();
        let store = MemoryStore::new(tmp.path().to_path_buf());
        store.update("proj", |m| m.put("note", "hello", A)).unwrap();
        let view = tmp.path().join("proj/memory/note.md");
        assert_eq!(fs::read_to_string(&view).unwrap(), "hello");
        assert_eq!(store.projects().unwrap(), ["proj"]);
        store.update("proj", |m| m.remove("note", A)).unwrap();
        assert!(!view.exists());
        assert!(store.load("proj").unwrap().entries["note"].deleted);
        assert!(store.update("Bad", |_| Ok(())).is_err());
    }
}
