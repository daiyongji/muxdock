//! Read file paths from the OS clipboard (the `CF_HDROP` / file-URL flavor
//! that Explorer/Finder put there on "Copy"). `arboard` covers text and
//! images but not path lists, so this fills the gap. Platform `#[cfg]` lives
//! here per the crate's charter.

use std::path::PathBuf;

/// Result of probing the clipboard for file paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipboardFiles {
    /// One or more file paths were present.
    Paths(Vec<PathBuf>),
    /// No file-path flavor on the clipboard (caller falls back to text/image).
    None,
}

/// Read file paths copied to the clipboard. Never errors — any failure or
/// absence yields `None` so the caller degrades to text/image paste.
#[must_use]
pub fn read_file_paths() -> ClipboardFiles {
    imp::read_file_paths()
}

#[cfg(windows)]
mod imp {
    use super::{ClipboardFiles, PathBuf};

    pub fn read_file_paths() -> ClipboardFiles {
        use clipboard_win::formats::FileList;
        use clipboard_win::get_clipboard;

        // `get_clipboard` opens the clipboard (with retries) and reads the
        // CF_HDROP file list into a Vec<PathBuf>. Any failure → None.
        match get_clipboard::<Vec<PathBuf>, _>(FileList) {
            Ok(paths) if !paths.is_empty() => ClipboardFiles::Paths(paths),
            _ => ClipboardFiles::None,
        }
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use super::{ClipboardFiles, PathBuf};

    pub fn read_file_paths() -> ClipboardFiles {
        // Read `public.file-url` items from the general NSPasteboard via
        // objc2-app-kit. Untested from the Windows dev box — verified at
        // macOS release time per the Tier-1 manual-verification caveat.
        use objc2_app_kit::NSPasteboard;
        use objc2_foundation::NSString;

        let mut out = Vec::new();
        let file_url_type = NSString::from_str("public.file-url");
        let pb = NSPasteboard::generalPasteboard();
        if let Some(items) = pb.pasteboardItems() {
            for item in &items {
                if let Some(s) = item.stringForType(&file_url_type)
                    && let Some(p) = file_url_to_path(&s.to_string())
                {
                    out.push(p);
                }
            }
        }
        if out.is_empty() {
            ClipboardFiles::None
        } else {
            ClipboardFiles::Paths(out)
        }
    }

    pub(super) fn file_url_to_path(url: &str) -> Option<PathBuf> {
        let rest = url.strip_prefix("file://")?;
        // Percent-decode minimally (%20 → space); good enough for paths.
        let decoded = rest.replace("%20", " ");
        Some(PathBuf::from(decoded))
    }
}

#[cfg(not(any(windows, target_os = "macos")))]
mod imp {
    use super::ClipboardFiles;

    pub fn read_file_paths() -> ClipboardFiles {
        // Linux is dev-only for clipboard file-paste; drop still works.
        ClipboardFiles::None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_never_panics() {
        // Whatever's on the clipboard, this returns without panicking.
        let _ = read_file_paths();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn file_url_decodes_space() {
        assert_eq!(
            imp::file_url_to_path("file:///Users/me/a%20b.txt"),
            Some(PathBuf::from("/Users/me/a b.txt"))
        );
    }
}
