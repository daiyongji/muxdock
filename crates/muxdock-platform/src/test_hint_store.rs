//! File-backed map of `project-key → launch hint` for the Test Loop's
//! request envelope, at `<data_dir>/muxdock/testloop_hints.json`. Atomic write
//! (`.tmp` → rename); corrupt/missing → empty. Mirrors `FileRecentStore`.
//!
//! The key is the source project identity (cwd for Local, `host:path` for
//! SSH) so the remembered "how to launch/reach the app under test" hint
//! survives across sessions. See
//! `docs/superpowers/specs/2026-06-19-test-loop-design.md`.

use std::collections::BTreeMap;
use std::path::PathBuf;

const FILE_NAME: &str = "testloop_hints.json";

/// File-backed launch-hint map under `<data_dir>/muxdock/`.
pub struct FileTestHintStore {
    /// `None` when `data_dir()` is unavailable — store is a silent sink.
    path: Option<PathBuf>,
}

impl FileTestHintStore {
    /// Resolve the store path under `data_dir()`. Creates the parent
    /// directory if needed; logs but never errors.
    #[must_use]
    pub fn new() -> Self {
        let path = super::paths::data_dir().map(|p| {
            if let Err(e) = std::fs::create_dir_all(&p) {
                eprintln!(
                    "[muxdock-platform] failed to create hint-store dir {}: {e}",
                    p.display()
                );
            }
            p.join(FILE_NAME)
        });
        Self { path }
    }

    fn load_map(&self) -> BTreeMap<String, String> {
        let Some(path) = &self.path else {
            return BTreeMap::new();
        };
        std::fs::read_to_string(path).map_or_else(
            |_| BTreeMap::new(),
            |t| serde_json::from_str(&t).unwrap_or_default(),
        )
    }

    /// The hint stored for `key`, if any. Missing / corrupt → `None`.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<String> {
        self.load_map().get(key).cloned()
    }

    /// Insert/overwrite `key`'s hint and atomically save. Silent sink when
    /// the store path is unavailable or serialization fails.
    pub fn set(&self, key: &str, hint: &str) {
        let mut m = self.load_map();
        m.insert(key.to_string(), hint.to_string());
        let Some(path) = &self.path else {
            return;
        };
        let body = match serde_json::to_string_pretty(&m) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("[muxdock-platform] hint serialize failed: {e}");
                return;
            }
        };
        let tmp = path.with_extension("json.tmp");
        if let Err(e) = std::fs::write(&tmp, &body) {
            eprintln!(
                "[muxdock-platform] hint save failed: write {} → {e}",
                tmp.display()
            );
            return;
        }
        if let Err(e) = std::fs::rename(&tmp, path) {
            eprintln!(
                "[muxdock-platform] hint save failed: rename {} → {} → {e}",
                tmp.display(),
                path.display()
            );
        }
    }
}

impl Default for FileTestHintStore {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn isolated(tag: &str) -> (FileTestHintStore, PathBuf) {
        let tmp = std::env::temp_dir().join(format!("muxdock-hint-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        (
            FileTestHintStore {
                path: Some(tmp.join(FILE_NAME)),
            },
            tmp,
        )
    }

    #[test]
    fn missing_get_is_none() {
        let (s, _d) = isolated("missing");
        assert_eq!(s.get("k"), None);
    }

    #[test]
    fn set_then_get_round_trips() {
        let (s, _d) = isolated("rt");
        s.set("proj-a", "cargo run -p muxdock");
        assert_eq!(s.get("proj-a").as_deref(), Some("cargo run -p muxdock"));
    }

    #[test]
    fn set_overwrites() {
        let (s, _d) = isolated("ow");
        s.set("k", "old");
        s.set("k", "new");
        assert_eq!(s.get("k").as_deref(), Some("new"));
    }

    #[test]
    fn corrupt_file_get_is_none() {
        let (s, _d) = isolated("corrupt");
        std::fs::write(s.path.as_ref().unwrap(), b"{bad").unwrap();
        assert_eq!(s.get("k"), None);
    }
}
