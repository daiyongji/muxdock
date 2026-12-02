//! Translate a Windows absolute path to its WSL `/mnt/<drive>` mount path.
//! Pure string transform — the Windows filesystem is mounted under `/mnt`
//! inside every WSL2 distro, so a host file is reachable without copying.

use std::path::Path;

/// `C:\Users\me\a.png` → `/mnt/c/Users/me/a.png`. Returns `None` if `p` is
/// not a drive-letter absolute path (UNC, relative, etc. are not mountable
/// this way).
#[must_use]
pub fn windows_to_wsl_mount(p: &Path) -> Option<String> {
    let s = p.to_str()?;
    let bytes = s.as_bytes();
    // Expect "X:\..." or "X:/...".
    if bytes.len() < 3 || bytes[1] != b':' || !bytes[0].is_ascii_alphabetic() {
        return None;
    }
    if bytes[2] != b'\\' && bytes[2] != b'/' {
        return None;
    }
    let drive = bytes[0].to_ascii_lowercase() as char;
    let rest: String = s[2..]
        .chars()
        .map(|c| if c == '\\' { '/' } else { c })
        .collect();
    Some(format!("/mnt/{drive}{rest}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn translates_drive_path_with_backslashes() {
        let got = windows_to_wsl_mount(&PathBuf::from(r"C:\Users\me\a.png"));
        assert_eq!(got.as_deref(), Some("/mnt/c/Users/me/a.png"));
    }

    #[test]
    fn lowercases_drive_letter() {
        let got = windows_to_wsl_mount(&PathBuf::from(r"D:\proj\x"));
        assert_eq!(got.as_deref(), Some("/mnt/d/proj/x"));
    }

    #[test]
    fn accepts_forward_slashes() {
        let got = windows_to_wsl_mount(&PathBuf::from("C:/a/b"));
        assert_eq!(got.as_deref(), Some("/mnt/c/a/b"));
    }

    #[test]
    fn rejects_relative_path() {
        assert_eq!(windows_to_wsl_mount(&PathBuf::from(r"a\b")), None);
    }

    #[test]
    fn rejects_unc_path() {
        assert_eq!(
            windows_to_wsl_mount(&PathBuf::from(r"\\server\share\x")),
            None
        );
    }
}
