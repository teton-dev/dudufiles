//! Transfer manifests: what the sender offers.
//!
//! The manifest crosses the trust boundary, so [`Manifest::validate`] must be
//! called on every manifest received from a peer before it is used.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    fsutil::is_reparse,
    sanitize::{self, PathError},
};

/// Hard limits applied to manifests received from peers.
pub const MAX_ENTRIES: usize = 1_000_000;
pub const MIN_CHUNK_SIZE: u32 = 64 * 1024;
pub const MAX_CHUNK_SIZE: u32 = 16 * 1024 * 1024;
pub const DEFAULT_CHUNK_SIZE: u32 = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EntryKind {
    File,
    Dir,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// Relative path components. Never a joined string.
    pub path: Vec<String>,
    pub kind: EntryKind,
    /// Size in bytes (0 for directories).
    pub size: u64,
    /// Modification time, milliseconds since the Unix epoch.
    pub mtime_ms: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub chunk_size: u32,
    pub entries: Vec<Entry>,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum ManifestError {
    #[error("too many entries")]
    TooManyEntries,
    #[error("invalid chunk size")]
    ChunkSize,
    #[error("entry {index}: invalid path: {err}")]
    Path { index: usize, err: PathError },
    #[error("entry {index}: duplicate path")]
    Duplicate { index: usize },
    #[error("entry {index}: path is nested under a file")]
    NestedUnderFile { index: usize },
    #[error("entry {index}: directory with non-zero size")]
    DirSize { index: usize },
    #[error("total size overflows")]
    Overflow,
}

impl Manifest {
    /// Number of chunks for a file of `size` bytes with this manifest's chunk size.
    pub fn chunk_count(&self, size: u64) -> u64 {
        size.div_ceil(self.chunk_size as u64)
    }

    /// Length of chunk `idx` of a file of `size` bytes, or `None` if out of range.
    pub fn chunk_len(&self, size: u64, idx: u64) -> Option<u32> {
        let cs = self.chunk_size as u64;
        let start = idx.checked_mul(cs)?;
        if start >= size {
            return None;
        }
        Some((size - start).min(cs) as u32)
    }

    /// Total number of file bytes, checked for overflow.
    pub fn total_bytes(&self) -> Result<u64, ManifestError> {
        self.entries
            .iter()
            .try_fold(0u64, |acc, e| acc.checked_add(e.size))
            .ok_or(ManifestError::Overflow)
    }

    pub fn file_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| e.kind == EntryKind::File)
            .count()
    }

    /// Validates a manifest received from an untrusted peer.
    pub fn validate(&self) -> Result<(), ManifestError> {
        if self.entries.len() > MAX_ENTRIES {
            return Err(ManifestError::TooManyEntries);
        }
        if !(MIN_CHUNK_SIZE..=MAX_CHUNK_SIZE).contains(&self.chunk_size) {
            return Err(ManifestError::ChunkSize);
        }
        self.total_bytes()?;
        let mut seen: HashSet<String> = HashSet::with_capacity(self.entries.len());
        let mut files: HashSet<String> = HashSet::new();
        for (index, e) in self.entries.iter().enumerate() {
            sanitize::check_path(&e.path).map_err(|err| ManifestError::Path { index, err })?;
            if e.kind == EntryKind::Dir && e.size != 0 {
                return Err(ManifestError::DirSize { index });
            }
            let key = sanitize::fold_key(&e.path);
            if !seen.insert(key.clone()) {
                return Err(ManifestError::Duplicate { index });
            }
            if e.kind == EntryKind::File {
                files.insert(key);
            }
        }
        // No entry may live underneath a path that is a file.
        for (index, e) in self.entries.iter().enumerate() {
            for depth in 1..e.path.len() {
                if files.contains(&sanitize::fold_key(&e.path[..depth])) {
                    return Err(ManifestError::NestedUnderFile { index });
                }
            }
        }
        Ok(())
    }
}

/// A manifest plus the sender-local source paths (never sent to the peer).
#[derive(Debug, Clone)]
pub struct LocalManifest {
    pub manifest: Manifest,
    /// Parallel to `manifest.entries`; `None` for directories.
    pub sources: Vec<Option<PathBuf>>,
    /// Names that were skipped while building, with a reason.
    pub skipped: Vec<(PathBuf, String)>,
}

pub(crate) fn mtime_ms(md: &std::fs::Metadata) -> Option<u64> {
    md.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis() as u64)
}

/// Builds a manifest from local files and directories chosen by the user.
///
/// Symlinks and junctions are skipped (not followed) so that sharing a folder
/// never exposes data outside it.
pub fn build(paths: &[PathBuf], chunk_size: u32) -> std::io::Result<LocalManifest> {
    let mut lm = LocalManifest {
        manifest: Manifest {
            chunk_size,
            entries: Vec::new(),
        },
        sources: Vec::new(),
        skipped: Vec::new(),
    };
    let mut seen = HashSet::new();
    for p in paths {
        let md = std::fs::symlink_metadata(p)?;
        let Some(name) = p.file_name().and_then(|n| n.to_str()).map(str::to_owned) else {
            lm.skipped
                .push((p.clone(), "name is not valid Unicode".into()));
            continue;
        };
        walk(p, &md, vec![name], &mut lm, &mut seen)?;
    }
    Ok(lm)
}

fn walk(
    path: &Path,
    md: &std::fs::Metadata,
    rel: Vec<String>,
    lm: &mut LocalManifest,
    seen: &mut HashSet<String>,
) -> std::io::Result<()> {
    if is_reparse(md) {
        lm.skipped
            .push((path.to_owned(), "symlink/junction not followed".into()));
        return Ok(());
    }
    if let Err(e) = sanitize::check_path(&rel) {
        lm.skipped
            .push((path.to_owned(), format!("name not portable: {e}")));
        return Ok(());
    }
    if !seen.insert(sanitize::fold_key(&rel)) {
        lm.skipped.push((path.to_owned(), "duplicate name".into()));
        return Ok(());
    }
    if md.is_file() {
        lm.manifest.entries.push(Entry {
            path: rel,
            kind: EntryKind::File,
            size: md.len(),
            mtime_ms: mtime_ms(md),
        });
        lm.sources.push(Some(path.to_owned()));
    } else if md.is_dir() {
        lm.manifest.entries.push(Entry {
            path: rel.clone(),
            kind: EntryKind::Dir,
            size: 0,
            mtime_ms: mtime_ms(md),
        });
        lm.sources.push(None);
        let mut children: Vec<_> = std::fs::read_dir(path)?.collect::<Result<_, _>>()?;
        children.sort_by_key(|c| c.file_name());
        for child in children {
            let cpath = child.path();
            let cmd = match std::fs::symlink_metadata(&cpath) {
                Ok(m) => m,
                Err(e) => {
                    lm.skipped.push((cpath, e.to_string()));
                    continue;
                }
            };
            let Some(name) = child.file_name().to_str().map(str::to_owned) else {
                lm.skipped.push((cpath, "name is not valid Unicode".into()));
                continue;
            };
            let mut crel = rel.clone();
            crel.push(name);
            walk(&cpath, &cmd, crel, lm, seen)?;
        }
    } else {
        lm.skipped
            .push((path.to_owned(), "not a regular file or directory".into()));
    }
    Ok(())
}

/// Converts a manifest mtime back to a `SystemTime`.
pub fn system_time(ms: u64) -> SystemTime {
    UNIX_EPOCH + std::time::Duration::from_millis(ms)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &[&str], size: u64) -> Entry {
        Entry {
            path: path.iter().map(|s| s.to_string()).collect(),
            kind: EntryKind::File,
            size,
            mtime_ms: None,
        }
    }
    fn dir(path: &[&str]) -> Entry {
        Entry {
            path: path.iter().map(|s| s.to_string()).collect(),
            kind: EntryKind::Dir,
            size: 0,
            mtime_ms: None,
        }
    }
    fn m(entries: Vec<Entry>) -> Manifest {
        Manifest {
            chunk_size: DEFAULT_CHUNK_SIZE,
            entries,
        }
    }

    #[test]
    fn valid_manifest() {
        let man = m(vec![
            dir(&["d"]),
            file(&["d", "a.txt"], 10),
            file(&["b"], 0),
        ]);
        assert_eq!(man.validate(), Ok(()));
        assert_eq!(man.total_bytes(), Ok(10));
    }

    #[test]
    fn rejects_malicious() {
        assert!(matches!(
            m(vec![file(&["..", "x"], 1)]).validate(),
            Err(ManifestError::Path { .. })
        ));
        assert!(matches!(
            m(vec![file(&["C:", "x"], 1)]).validate(),
            Err(ManifestError::Path { .. })
        ));
        assert!(matches!(
            m(vec![file(&[], 1)]).validate(),
            Err(ManifestError::Path { .. })
        ));
        assert_eq!(
            m(vec![file(&["a"], 1), file(&["A"], 1)]).validate(),
            Err(ManifestError::Duplicate { index: 1 })
        );
        assert_eq!(
            m(vec![file(&["a"], 1), file(&["a", "b"], 1)]).validate(),
            Err(ManifestError::NestedUnderFile { index: 1 })
        );
        assert_eq!(
            m(vec![file(&["a", "b"], 1), file(&["A"], 1)]).validate(),
            Err(ManifestError::NestedUnderFile { index: 0 })
        );
        assert_eq!(
            m(vec![file(&["a"], u64::MAX), file(&["b"], 1)]).validate(),
            Err(ManifestError::Overflow)
        );
        let mut d = dir(&["d"]);
        d.size = 5;
        assert_eq!(
            m(vec![d]).validate(),
            Err(ManifestError::DirSize { index: 0 })
        );
        let mut bad_chunk = m(vec![]);
        bad_chunk.chunk_size = 1;
        assert_eq!(bad_chunk.validate(), Err(ManifestError::ChunkSize));
        bad_chunk.chunk_size = u32::MAX;
        assert_eq!(bad_chunk.validate(), Err(ManifestError::ChunkSize));
    }

    #[test]
    fn chunk_math() {
        let man = m(vec![]);
        let cs = DEFAULT_CHUNK_SIZE as u64;
        assert_eq!(man.chunk_count(0), 0);
        assert_eq!(man.chunk_count(1), 1);
        assert_eq!(man.chunk_count(cs), 1);
        assert_eq!(man.chunk_count(cs + 1), 2);
        assert_eq!(man.chunk_len(cs + 1, 1), Some(1));
        assert_eq!(man.chunk_len(cs + 1, 2), None);
        assert_eq!(man.chunk_len(u64::MAX, u64::MAX), None);
        // > 1 TB file
        let tb = 1u64 << 41;
        assert_eq!(man.chunk_count(tb), tb / cs);
        assert_eq!(man.chunk_len(tb, tb / cs - 1), Some(DEFAULT_CHUNK_SIZE));
    }

    #[test]
    fn build_walks_and_skips_links() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("share");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("sub").join("x.bin"), b"hello").unwrap();
        std::fs::write(root.join("y.txt"), b"").unwrap();
        // A junction pointing outside the shared folder must be skipped.
        let outside = tmp.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        std::fs::write(outside.join("secret.txt"), b"s").unwrap();
        let _ = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(root.join("link"))
            .arg(&outside)
            .output();
        let lm = build(&[root], DEFAULT_CHUNK_SIZE).unwrap();
        let names: Vec<String> = lm
            .manifest
            .entries
            .iter()
            .map(|e| e.path.join("/"))
            .collect();
        assert_eq!(
            names,
            vec!["share", "share/sub", "share/sub/x.bin", "share/y.txt"]
        );
        assert!(lm.manifest.validate().is_ok());
        assert!(!names.iter().any(|n| n.contains("secret")));
    }
}
