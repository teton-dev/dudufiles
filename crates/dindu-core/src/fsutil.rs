//! Receiver-side filesystem safety helpers.

use std::{
    collections::HashSet,
    io,
    path::{Path, PathBuf},
};

/// Returns true if this metadata describes a symlink or other reparse point.
pub fn is_reparse(md: &std::fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 || md.file_type().is_symlink()
    }
    #[cfg(not(windows))]
    {
        md.file_type().is_symlink()
    }
}

/// Reads exactly `buf.len()` bytes at `offset` without moving a shared file cursor.
pub fn read_exact_at(
    f: &std::fs::File,
    mut buf: &mut [u8],
    mut offset: u64,
) -> std::io::Result<()> {
    while !buf.is_empty() {
        #[cfg(windows)]
        let n = std::os::windows::fs::FileExt::seek_read(f, buf, offset)?;
        #[cfg(unix)]
        let n = std::os::unix::fs::FileExt::read_at(f, buf, offset)?;
        if n == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
        buf = &mut buf[n..];
        offset += n as u64;
    }
    Ok(())
}

/// Writes all of `data` at `offset` without moving a shared file cursor.
pub fn write_all_at(f: &std::fs::File, mut data: &[u8], mut offset: u64) -> std::io::Result<()> {
    while !data.is_empty() {
        #[cfg(windows)]
        let n = std::os::windows::fs::FileExt::seek_write(f, data, offset)?;
        #[cfg(unix)]
        let n = std::os::unix::fs::FileExt::write_at(f, data, offset)?;
        if n == 0 {
            return Err(std::io::ErrorKind::WriteZero.into());
        }
        data = &data[n..];
        offset += n as u64;
    }
    Ok(())
}

/// Bytes the current user may still write under `dir` (quotas included), or
/// `None` where there is no way to ask. `dir` need not exist yet.
pub fn free_space(dir: &Path) -> io::Result<Option<u64>> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let absolute = std::path::absolute(dir)?;
        let existing = absolute
            .ancestors()
            .find(|p| p.is_dir())
            .ok_or(io::ErrorKind::NotFound)?;
        // The trailing separator is required for network share roots.
        let path = verbatim_wide(&existing.join(""))?;
        let mut free = 0u64;
        let ok = unsafe {
            GetDiskFreeSpaceExW(
                path.as_ptr(),
                &mut free,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Some(free))
    }
    #[cfg(not(windows))]
    {
        let _ = dir;
        Ok(None)
    }
}

/// Suffix for in-progress files.
pub const PART_SUFFIX: &str = ".dindu-part";

/// What to do when the destination name already exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ConflictPolicy {
    /// Pick "name (1).ext", "name (2).ext", ...
    #[default]
    Rename,
    /// Leave the existing file alone and don't transfer this one.
    Skip,
    /// Abort the whole transfer before writing anything.
    Fail,
}

impl std::str::FromStr for ConflictPolicy {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, String> {
        match s.to_ascii_lowercase().as_str() {
            "rename" => Ok(Self::Rename),
            "skip" => Ok(Self::Skip),
            "fail" => Ok(Self::Fail),
            _ => Err(format!("unknown conflict policy '{s}' (rename|skip|fail)")),
        }
    }
}

/// Creates directories under `root` one component at a time, refusing to pass
/// through symlinks, junctions or other reparse points.
pub struct SafeDirs {
    root: PathBuf,
    verified: HashSet<PathBuf>,
}

impl SafeDirs {
    pub fn new(root: &Path) -> io::Result<Self> {
        std::fs::create_dir_all(root)?;
        let md = std::fs::metadata(root)?;
        if !md.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "destination is not a directory",
            ));
        }
        Ok(Self {
            root: root.to_owned(),
            verified: HashSet::new(),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Ensures `root/components...` exists as a real directory chain and returns it.
    pub fn ensure(&mut self, components: &[String]) -> io::Result<PathBuf> {
        let mut cur = self.root.clone();
        for c in components {
            cur.push(c);
            if self.verified.contains(&cur) {
                continue;
            }
            match std::fs::symlink_metadata(&cur) {
                Ok(md) => check_real_dir(&cur, &md)?,
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    match std::fs::create_dir(&cur) {
                        Ok(()) => {}
                        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                        Err(e) => return Err(e),
                    }
                    let md = std::fs::symlink_metadata(&cur)?;
                    check_real_dir(&cur, &md)?;
                }
                Err(e) => return Err(e),
            }
            self.verified.insert(cur.clone());
        }
        Ok(cur)
    }
}

fn check_real_dir(p: &Path, md: &std::fs::Metadata) -> io::Result<()> {
    if is_reparse(md) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "refusing to write through symlink/junction: {}",
                p.display()
            ),
        ));
    }
    if !md.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("not a directory: {}", p.display()),
        ));
    }
    Ok(())
}

/// True if anything (file, dir, link, even a dangling one) exists at `p`.
pub fn exists_any(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok()
}

/// "name.ext" -> "name (n).ext"
pub fn numbered_name(name: &str, n: u32) -> String {
    match name.rfind('.') {
        Some(i) if i > 0 => format!("{} ({n}){}", &name[..i], &name[i..]),
        _ => format!("{name} ({n})"),
    }
}

/// Resolves the final file path in `dir` for `name` under `policy`.
/// Returns `Ok(None)` to skip, `Err` to fail.
pub fn resolve_target(
    dir: &Path,
    name: &str,
    policy: ConflictPolicy,
    taken: &HashSet<PathBuf>,
) -> io::Result<Option<PathBuf>> {
    let base = dir.join(name);
    let free = |p: &Path| {
        let part = part_path(p);
        !exists_any(p) && !taken.contains(p) && !exists_any(&part) && !taken.contains(&part)
    };
    if free(&base) {
        return Ok(Some(base));
    }
    match policy {
        ConflictPolicy::Skip => Ok(None),
        ConflictPolicy::Fail => Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{} already exists", base.display()),
        )),
        ConflictPolicy::Rename => {
            for n in 1..10_000 {
                let cand = dir.join(numbered_name(name, n));
                if free(&cand) {
                    return Ok(Some(cand));
                }
            }
            Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "too many name collisions",
            ))
        }
    }
}

pub fn part_path(target: &Path) -> PathBuf {
    let mut s = target.as_os_str().to_owned();
    s.push(PART_SUFFIX);
    PathBuf::from(s)
}

/// Applies Mark of the Web (Internet zone) so Windows treats the file as downloaded.
/// Best-effort: non-NTFS volumes don't support alternate data streams.
pub fn mark_of_the_web(p: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        let mut ads = p.as_os_str().to_owned();
        ads.push(":Zone.Identifier");
        std::fs::write(PathBuf::from(ads), b"[ZoneTransfer]\r\nZoneId=3\r\n")
    }
    #[cfg(not(windows))]
    {
        let _ = p;
        Ok(())
    }
}

/// Renames `from` to `to`, failing if `to` already exists (never replaces).
pub fn rename_no_replace(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW};
        let f = verbatim_wide(from)?;
        let t = verbatim_wide(to)?;
        // No MOVEFILE_REPLACE_EXISTING: fails with ERROR_ALREADY_EXISTS if `to` exists.
        let ok = unsafe { MoveFileExW(f.as_ptr(), t.as_ptr(), MOVEFILE_WRITE_THROUGH) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        std::fs::hard_link(from, to)?;
        std::fs::remove_file(from)
    }
}

/// Absolute `\\?\` path as a NUL-terminated wide string (long-path safe).
#[cfg(windows)]
fn verbatim_wide(p: &Path) -> io::Result<Vec<u16>> {
    use std::os::windows::ffi::OsStrExt;
    let abs = std::path::absolute(p)?;
    let s = abs.as_os_str();
    let lossy = s.to_string_lossy();
    let mut w: Vec<u16> = if lossy.starts_with(r"\\?\") {
        s.encode_wide().collect()
    } else if let Some(unc) = lossy.strip_prefix(r"\\") {
        let mut v: Vec<u16> = r"\\?\UNC\".encode_utf16().collect();
        v.extend(std::ffi::OsStr::new(unc).encode_wide());
        v
    } else {
        let mut v: Vec<u16> = r"\\?\".encode_utf16().collect();
        v.extend(s.encode_wide());
        v
    };
    w.push(0);
    Ok(w)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbered() {
        assert_eq!(numbered_name("a.txt", 1), "a (1).txt");
        assert_eq!(numbered_name("archive.tar.gz", 2), "archive.tar (2).gz");
        assert_eq!(numbered_name("noext", 3), "noext (3)");
        assert_eq!(numbered_name(".hidden", 1), ".hidden (1)");
    }

    #[test]
    fn rename_never_replaces() {
        let tmp = tempfile::tempdir().unwrap();
        let a = tmp.path().join("a");
        let b = tmp.path().join("b");
        std::fs::write(&a, b"new").unwrap();
        std::fs::write(&b, b"old").unwrap();
        assert!(rename_no_replace(&a, &b).is_err());
        assert_eq!(std::fs::read(&b).unwrap(), b"old");
        let c = tmp.path().join("c");
        rename_no_replace(&a, &c).unwrap();
        assert_eq!(std::fs::read(&c).unwrap(), b"new");
    }

    #[test]
    fn conflict_policies() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::write(tmp.path().join("x.txt"), b"").unwrap();
        let taken = HashSet::new();
        assert_eq!(
            resolve_target(tmp.path(), "x.txt", ConflictPolicy::Rename, &taken).unwrap(),
            Some(tmp.path().join("x (1).txt"))
        );
        assert_eq!(
            resolve_target(tmp.path(), "x.txt", ConflictPolicy::Skip, &taken).unwrap(),
            None
        );
        assert!(resolve_target(tmp.path(), "x.txt", ConflictPolicy::Fail, &taken).is_err());
        assert_eq!(
            resolve_target(tmp.path(), "y.txt", ConflictPolicy::Fail, &taken).unwrap(),
            Some(tmp.path().join("y.txt"))
        );
    }

    #[cfg(windows)]
    #[test]
    fn refuses_junction_in_destination() {
        let tmp = tempfile::tempdir().unwrap();
        let dest = tmp.path().join("dest");
        let outside = tmp.path().join("outside");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        let out = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(dest.join("evil"))
            .arg(&outside)
            .output()
            .unwrap();
        assert!(out.status.success(), "mklink failed");
        let mut dirs = SafeDirs::new(&dest).unwrap();
        let err = dirs.ensure(&["evil".into(), "x".into()]).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
        assert!(!outside.join("x").exists());
        assert!(dirs.ensure(&["ok".into(), "sub".into()]).unwrap().is_dir());
    }

    #[cfg(windows)]
    #[test]
    fn free_space_of_a_folder_that_does_not_exist_yet() {
        let tmp = tempfile::tempdir().unwrap();
        let missing = tmp.path().join("not").join("created");
        assert!(free_space(&missing).unwrap().unwrap() > 0);
        assert!(!missing.exists());
    }

    #[cfg(windows)]
    #[test]
    fn motw_written() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("f.exe");
        std::fs::write(&f, b"x").unwrap();
        mark_of_the_web(&f).unwrap();
        let mut ads = f.as_os_str().to_owned();
        ads.push(":Zone.Identifier");
        let s = std::fs::read_to_string(PathBuf::from(ads)).unwrap();
        assert!(s.contains("ZoneId=3"));
    }
}
