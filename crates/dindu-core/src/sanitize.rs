//! Validation of peer-supplied path components.
//!
//! Every path received from a peer is a list of components. Each component must
//! pass [`check_component`] before it is ever joined onto a local directory.
//! The rules are deliberately stricter than NTFS so that the result is safe on
//! every Windows filesystem and cannot escape the destination root.

use thiserror::Error;

/// Maximum path depth accepted from a peer.
pub const MAX_DEPTH: usize = 64;
/// Maximum length of a single component, in UTF-16 code units (NTFS limit).
pub const MAX_COMPONENT_UTF16: usize = 255;
/// Maximum total relative path length, in UTF-16 code units.
pub const MAX_RELATIVE_PATH_UTF16: usize = 4096;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum PathError {
    #[error("path is empty")]
    Empty,
    #[error("path is too deep")]
    TooDeep,
    #[error("path is too long")]
    TooLong,
    #[error("empty path component")]
    EmptyComponent,
    #[error("relative component '.' or '..' is not allowed")]
    DotComponent,
    #[error("component contains a forbidden character")]
    ForbiddenChar,
    #[error("component ends with a dot or space")]
    TrailingDotOrSpace,
    #[error("component is a reserved device name")]
    ReservedName,
    #[error("component is too long")]
    ComponentTooLong,
}

const FORBIDDEN: &[char] = &['<', '>', ':', '"', '/', '\\', '|', '?', '*'];

const RESERVED: &[&str] = &[
    "CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$", "CLOCK$", "COM0", "COM1", "COM2", "COM3",
    "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "COM¹", "COM²", "COM³", "LPT0", "LPT1", "LPT2",
    "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9", "LPT¹", "LPT²", "LPT³",
];

/// Longest device name accepted from the network, in bytes.
pub const MAX_DEVICE_NAME: usize = 63;

/// Checks a device name announced by another PC before it is shown to the user.
pub fn is_device_name(name: &str) -> bool {
    !name.trim().is_empty()
        && name.len() <= MAX_DEVICE_NAME
        && !name.chars().any(|c| c.is_control() || is_bidi_control(c))
}

fn is_bidi_control(ch: char) -> bool {
    matches!(
        ch,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

/// Validates a single path component received from a peer.
pub fn check_component(c: &str) -> Result<(), PathError> {
    if c.is_empty() {
        return Err(PathError::EmptyComponent);
    }
    if c == "." || c == ".." {
        return Err(PathError::DotComponent);
    }
    if c.chars()
        .any(|ch| (ch as u32) < 0x20 || ch == '\u{7f}' || FORBIDDEN.contains(&ch))
    {
        return Err(PathError::ForbiddenChar);
    }
    // Bidirectional controls can make "photo<RLO>gpj.exe" display as
    // "photoexe.jpg" in an approval dialog.
    if c.chars().any(is_bidi_control) {
        return Err(PathError::ForbiddenChar);
    }
    if c.ends_with('.') || c.ends_with(' ') {
        return Err(PathError::TrailingDotOrSpace);
    }
    if c.encode_utf16().count() > MAX_COMPONENT_UTF16 {
        return Err(PathError::ComponentTooLong);
    }
    // Reserved device names apply regardless of extension and trailing spaces
    // before the extension ("NUL .txt", "con.tar.gz").
    let stem = c.split('.').next().unwrap_or(c).trim_end_matches(' ');
    if RESERVED.iter().any(|r| r.eq_ignore_ascii_case(stem)) {
        return Err(PathError::ReservedName);
    }
    Ok(())
}

/// Validates a full relative path (list of components).
pub fn check_path(components: &[String]) -> Result<(), PathError> {
    if components.is_empty() {
        return Err(PathError::Empty);
    }
    if components.len() > MAX_DEPTH {
        return Err(PathError::TooDeep);
    }
    let mut total = 0usize;
    for c in components {
        check_component(c)?;
        total = total.saturating_add(c.encode_utf16().count() + 1);
    }
    if total > MAX_RELATIVE_PATH_UTF16 {
        return Err(PathError::TooLong);
    }
    Ok(())
}

/// Case-folded key used to detect collisions on case-insensitive filesystems.
pub fn fold_key(components: &[String]) -> String {
    let mut s = String::new();
    for (i, c) in components.iter().enumerate() {
        if i > 0 {
            s.push('/');
        }
        s.push_str(&c.to_uppercase());
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn accepts_normal_names() {
        for ok in [
            "a.txt",
            "Résumé 2026.pdf",
            "日本語",
            "file with spaces.bin",
            ".hidden",
            "con1",
            "console.log",
            "nul_file",
            "COM10",
            "a..b",
        ] {
            assert_eq!(check_component(ok), Ok(()), "{ok}");
        }
        assert!(check_path(&p(&["dir", "sub", "x.bin"])).is_ok());
    }

    #[test]
    fn rejects_traversal_and_absolute() {
        assert_eq!(check_component(".."), Err(PathError::DotComponent));
        assert_eq!(check_component("."), Err(PathError::DotComponent));
        assert_eq!(check_component(""), Err(PathError::EmptyComponent));
        assert_eq!(check_component("..\\x"), Err(PathError::ForbiddenChar));
        assert_eq!(check_component("../x"), Err(PathError::ForbiddenChar));
        assert_eq!(check_component("C:"), Err(PathError::ForbiddenChar));
        assert_eq!(
            check_component("C:\\Windows"),
            Err(PathError::ForbiddenChar)
        );
        assert_eq!(
            check_component("\\\\server\\share"),
            Err(PathError::ForbiddenChar)
        );
        assert_eq!(check_component("/etc"), Err(PathError::ForbiddenChar));
        assert!(check_path(&p(&[])).is_err());
        assert!(check_path(&p(&["a", "..", "b"])).is_err());
    }

    #[test]
    fn rejects_ads_and_wildcards() {
        assert_eq!(
            check_component("file.txt:Zone.Identifier"),
            Err(PathError::ForbiddenChar)
        );
        assert_eq!(
            check_component("file::$DATA"),
            Err(PathError::ForbiddenChar)
        );
        for bad in [
            "a*b", "a?b", "a<b", "a>b", "a|b", "a\"b", "a\u{0}b", "a\nb", "a\u{1f}b",
        ] {
            assert_eq!(
                check_component(bad),
                Err(PathError::ForbiddenChar),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn rejects_bidi_spoofing() {
        for bad in [
            "photo\u{202E}gpj.exe",
            "a\u{2066}b",
            "x\u{200F}.txt",
            "\u{061C}doc",
        ] {
            assert_eq!(
                check_component(bad),
                Err(PathError::ForbiddenChar),
                "{bad:?}"
            );
        }
    }

    #[test]
    fn rejects_trailing_dot_space() {
        assert_eq!(check_component("evil."), Err(PathError::TrailingDotOrSpace));
        assert_eq!(check_component("evil "), Err(PathError::TrailingDotOrSpace));
        assert_eq!(check_component("... "), Err(PathError::TrailingDotOrSpace));
    }

    #[test]
    fn rejects_reserved_names() {
        for bad in [
            "CON",
            "con",
            "Con.txt",
            "nul.tar.gz",
            "COM1",
            "lpt9.log",
            "AUX",
            "PRN.x",
            "CONIN$",
            "conout$",
            "NUL .txt",
            "COM¹",
            "lpt³.txt",
            "COM0",
        ] {
            assert_eq!(check_component(bad), Err(PathError::ReservedName), "{bad}");
        }
    }

    #[test]
    fn rejects_long_and_deep() {
        let long = "a".repeat(256);
        assert_eq!(check_component(&long), Err(PathError::ComponentTooLong));
        assert!(check_component(&"a".repeat(255)).is_ok());
        let deep: Vec<String> = (0..65).map(|i| format!("d{i}")).collect();
        assert_eq!(check_path(&deep), Err(PathError::TooDeep));
        let wide: Vec<String> = (0..30).map(|_| "b".repeat(200)).collect();
        assert_eq!(check_path(&wide), Err(PathError::TooLong));
    }

    #[test]
    fn fold_is_case_insensitive() {
        assert_eq!(
            fold_key(&p(&["Dir", "File.TXT"])),
            fold_key(&p(&["dir", "file.txt"]))
        );
        assert_eq!(fold_key(&p(&["Ä"])), fold_key(&p(&["ä"])));
    }
}
