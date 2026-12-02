//! File-backed `SessionStore` — persists `SessionMeta` per profile to
//! `<data_dir>/muxdock/sessions/<profile_id>.txt`.
//!
//! The `SessionStore` trait + wire format (`key=value` lines) live in
//! `muxdock-core::session`. This module is the platform side: filesystem
//! IO, atomic writes, directory creation.
//!
//! # Atomic write
//!
//! `save` writes to `<id>.txt.tmp` then renames to `<id>.txt`. The
//! rename is atomic on every platform we target. Failures (out of disk,
//! permission denied) are silently swallowed — the session resume is
//! a best-effort optimisation, not a hard requirement. We log to
//! stderr so users can debug if it's not happening.

use std::path::PathBuf;

use muxdock_core::session::{
    SessionMeta, SessionStore, parse_session_meta, serialize_session_meta,
};

/// File-backed implementation of `SessionStore`. Resolved once at
/// construction time so the integration doesn't repeatedly re-resolve
/// `data_dir()`.
pub struct FileSessionStore {
    /// Directory holding `<profile_id>.txt` files. None when
    /// `data_dir()` is unavailable on this platform — store is then a
    /// no-op silent sink.
    sessions_dir: Option<PathBuf>,
}

impl FileSessionStore {
    /// Build a store under the platform's `data_dir/muxdock/sessions/`.
    /// Creates the directory if it doesn't exist; logs a warning to
    /// stderr on failure but never returns Err — load/save become
    /// no-ops in that case.
    #[must_use]
    pub fn new() -> Self {
        let dir = super::paths::data_dir().map(|p| p.join("sessions"));
        if let Some(d) = &dir
            && let Err(e) = std::fs::create_dir_all(d)
        {
            eprintln!(
                "[muxdock-platform] failed to create session dir {}: {e}",
                d.display()
            );
        }
        Self { sessions_dir: dir }
    }

    fn path_for(&self, profile_id: &str) -> Option<PathBuf> {
        let dir = self.sessions_dir.as_ref()?;
        // Slugified profile ids from muxdock-core::profile::loader::slugify
        // are URL-safe; still defend in depth — only allow [a-z0-9-_].
        if !is_safe_filename(profile_id) {
            return None;
        }
        Some(dir.join(format!("{profile_id}.txt")))
    }
}

impl Default for FileSessionStore {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionStore for FileSessionStore {
    fn load(&self, profile_id: &str) -> SessionMeta {
        let Some(path) = self.path_for(profile_id) else {
            return SessionMeta::default();
        };
        match std::fs::read_to_string(&path) {
            Ok(text) => parse_session_meta(&text),
            // ENOENT = nothing saved yet; return default. Other I/O
            // errors get logged + default.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => SessionMeta::default(),
            Err(e) => {
                eprintln!(
                    "[muxdock-platform] session load failed for {profile_id} at {}: {e}",
                    path.display()
                );
                SessionMeta::default()
            }
        }
    }

    fn save(&mut self, profile_id: &str, meta: &SessionMeta) {
        // Match in-memory store semantics: never persist an empty id.
        if meta.id.is_empty() {
            return;
        }
        let Some(path) = self.path_for(profile_id) else {
            return;
        };
        let body = serialize_session_meta(meta);
        let tmp = path.with_extension("txt.tmp");
        if let Err(e) = std::fs::write(&tmp, &body) {
            eprintln!(
                "[muxdock-platform] session save failed for {profile_id}: write {} → {e}",
                tmp.display()
            );
            return;
        }
        if let Err(e) = std::fs::rename(&tmp, &path) {
            eprintln!(
                "[muxdock-platform] session save failed for {profile_id}: rename {} → {} → {e}",
                tmp.display(),
                path.display()
            );
            // Best-effort: leave the .tmp behind for inspection.
        }
    }
}

/// Allow only `[a-z0-9_-]` (post-slugify shape). Profile ids that hit
/// this filter aren't going to use traversal sequences (`..`, `/`).
fn is_safe_filename(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn make_isolated_store(tag: &str) -> (FileSessionStore, PathBuf) {
        // Carve a unique temp subdir so tests run in parallel safely.
        let tmp = std::env::temp_dir().join(format!("muxdock-sess-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let store = FileSessionStore {
            sessions_dir: Some(tmp.clone()),
        };
        (store, tmp)
    }

    #[test]
    fn round_trip_persists_to_disk() {
        let (mut store, _dir) = make_isolated_store("round-trip");
        let meta = SessionMeta {
            id: "abc-123".into(),
            cwd: "/work".into(),
            last_active: None,
        };
        store.save("p1", &meta);
        let loaded = store.load("p1");
        assert_eq!(loaded, meta);
    }

    #[test]
    fn load_missing_returns_default() {
        let (store, _dir) = make_isolated_store("missing");
        assert_eq!(store.load("nope"), SessionMeta::default());
    }

    #[test]
    fn save_empty_id_is_noop() {
        let (mut store, dir) = make_isolated_store("empty");
        store.save("p1", &SessionMeta::default());
        // No file should exist.
        assert!(!dir.join("p1.txt").exists());
    }

    #[test]
    fn save_overwrites_previous() {
        let (mut store, _dir) = make_isolated_store("overwrite");
        store.save(
            "p1",
            &SessionMeta {
                id: "old".into(),
                cwd: "/old".into(),
                last_active: None,
            },
        );
        store.save(
            "p1",
            &SessionMeta {
                id: "new".into(),
                cwd: "/new".into(),
                last_active: None,
            },
        );
        assert_eq!(store.load("p1").id, "new");
    }

    #[test]
    fn rejects_unsafe_filenames() {
        let (mut store, dir) = make_isolated_store("unsafe");
        store.save(
            "../escape",
            &SessionMeta {
                id: "x".into(),
                cwd: String::new(),
                last_active: None,
            },
        );
        store.save(
            "with/slash",
            &SessionMeta {
                id: "x".into(),
                cwd: String::new(),
                last_active: None,
            },
        );
        // Nothing got written into the dir.
        let entries: Vec<_> = std::fs::read_dir(&dir).unwrap().collect();
        assert!(entries.is_empty(), "found leaked files: {entries:?}");
    }

    #[test]
    fn safe_filename_filter_accepts_slugs() {
        assert!(is_safe_filename("default-shell"));
        assert!(is_safe_filename("claude_code-local"));
        assert!(is_safe_filename("p1"));
    }

    #[test]
    fn safe_filename_filter_rejects_garbage() {
        assert!(!is_safe_filename(""));
        assert!(!is_safe_filename(".."));
        assert!(!is_safe_filename("a/b"));
        assert!(!is_safe_filename("a\\b"));
        assert!(!is_safe_filename("ABC")); // upper-case fails — slugify lowercases
    }
}
