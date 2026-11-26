//! Device identity: an Ed25519 key stored encrypted with Windows DPAPI.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use iroh::SecretKey;

const MAGIC: &[u8; 8] = b"DINDUID1";
const ENTROPY: &[u8] = b"Dindufiles device identity v1";

/// Default identity location: `%APPDATA%\Dindufiles\identity.key`.
pub fn default_path() -> Result<PathBuf> {
    let base = std::env::var_os("APPDATA").context("APPDATA is not set")?;
    Ok(PathBuf::from(base).join("Dindufiles").join("identity.key"))
}

/// Loads the identity at `path`, creating a new one if it does not exist.
pub fn load_or_create(path: &Path) -> Result<SecretKey> {
    match std::fs::read(path) {
        Ok(blob) => {
            let body = blob
                .strip_prefix(MAGIC.as_slice())
                .context("identity file has unknown format")?;
            let mut raw =
                dpapi::unprotect(body, ENTROPY).context("could not decrypt identity (DPAPI)")?;
            if raw.len() != 32 {
                bail!("identity file has wrong key length");
            }
            let mut arr = [0u8; 32];
            arr.copy_from_slice(&raw);
            raw.fill(0);
            let key = SecretKey::from_bytes(&arr);
            arr.fill(0);
            Ok(key)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let key = SecretKey::generate();
            let mut raw = key.to_bytes();
            let protected =
                dpapi::protect(&raw, ENTROPY).context("could not encrypt identity (DPAPI)")?;
            raw.fill(0);
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            let mut blob = MAGIC.to_vec();
            blob.extend_from_slice(&protected);
            // create_new: never clobber an identity created concurrently.
            use std::io::Write;
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(path)?;
            f.write_all(&blob)?;
            f.sync_all()?;
            Ok(key)
        }
        Err(e) => Err(e.into()),
    }
}

#[cfg(windows)]
mod dpapi {
    use std::{io, ptr};
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::Cryptography::{
            CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
        },
    };

    fn blob(data: &[u8]) -> CRYPT_INTEGER_BLOB {
        CRYPT_INTEGER_BLOB {
            cbData: data.len() as u32,
            pbData: data.as_ptr() as *mut u8,
        }
    }

    unsafe fn take(out: CRYPT_INTEGER_BLOB) -> Vec<u8> {
        let v = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize) }.to_vec();
        unsafe {
            // Wipe the LocalAlloc'd copy before freeing it.
            ptr::write_bytes(out.pbData, 0, out.cbData as usize);
            LocalFree(out.pbData as _);
        }
        v
    }

    pub fn protect(data: &[u8], entropy: &[u8]) -> io::Result<Vec<u8>> {
        let input = blob(data);
        let ent = blob(entropy);
        let mut out = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: ptr::null_mut(),
        };
        let ok = unsafe {
            CryptProtectData(
                &input,
                ptr::null(),
                &ent,
                ptr::null(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { take(out) })
    }

    pub fn unprotect(data: &[u8], entropy: &[u8]) -> io::Result<Vec<u8>> {
        let input = blob(data);
        let ent = blob(entropy);
        let mut out = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: ptr::null_mut(),
        };
        let ok = unsafe {
            CryptUnprotectData(
                &input,
                ptr::null_mut(),
                &ent,
                ptr::null(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(unsafe { take(out) })
    }
}

#[cfg(not(windows))]
mod dpapi {
    // Non-Windows builds exist only for development; the key is stored unencrypted.
    pub fn protect(data: &[u8], _: &[u8]) -> std::io::Result<Vec<u8>> {
        Ok(data.to_vec())
    }
    pub fn unprotect(data: &[u8], _: &[u8]) -> std::io::Result<Vec<u8>> {
        Ok(data.to_vec())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_then_load_same_key() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("sub").join("identity.key");
        let a = load_or_create(&p).unwrap();
        let b = load_or_create(&p).unwrap();
        assert_eq!(a.public(), b.public());
        // Stored blob must not contain the raw key.
        let blob = std::fs::read(&p).unwrap();
        let raw = a.to_bytes();
        assert!(!blob.windows(32).any(|w| w == raw));
    }

    #[test]
    fn corrupted_file_fails_closed() {
        let tmp = tempfile::tempdir().unwrap();
        let p = tmp.path().join("identity.key");
        std::fs::write(&p, b"DINDUID1garbage").unwrap();
        assert!(load_or_create(&p).is_err());
        std::fs::write(&p, b"nope").unwrap();
        assert!(load_or_create(&p).is_err());
    }
}
