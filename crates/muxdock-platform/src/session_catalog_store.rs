//! File-backed persistence for the user-controlled Session Catalog.

use muxdock_core::session_catalog::SessionCatalogEntry;
use std::path::PathBuf;

const FILE_NAME: &str = "session_catalog.json";

/// File-backed catalog under the per-user MuxDock data directory.
pub struct FileSessionCatalogStore {
    path: Option<PathBuf>,
}

impl FileSessionCatalogStore {
    /// Resolve the store path and create its parent directory best-effort.
    #[must_use]
    pub fn new() -> Self {
        let path = super::paths::data_dir().map(|dir| {
            if let Err(error) = std::fs::create_dir_all(&dir) {
                eprintln!(
                    "[muxdock-platform] failed to create Session Catalog dir {}: {error}",
                    dir.display()
                );
            }
            dir.join(FILE_NAME)
        });
        Self { path }
    }

    /// Load validated entries; missing or corrupt files return an empty list.
    #[must_use]
    pub fn load(&self) -> Vec<SessionCatalogEntry> {
        let Some(path) = &self.path else {
            return Vec::new();
        };
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
            Err(error) => {
                eprintln!(
                    "[muxdock-platform] Session Catalog load failed at {}: {error}",
                    path.display()
                );
                return Vec::new();
            }
        };
        let entries: Vec<SessionCatalogEntry> = match serde_json::from_str(&text) {
            Ok(entries) => entries,
            Err(error) => {
                eprintln!(
                    "[muxdock-platform] Session Catalog JSON is invalid at {}: {error}",
                    path.display()
                );
                return Vec::new();
            }
        };
        entries
            .into_iter()
            .filter(|entry| entry.validate().is_ok())
            .collect()
    }

    /// Atomically replace the catalog contents.
    pub fn save(&self, entries: &[SessionCatalogEntry]) {
        let Some(path) = &self.path else {
            return;
        };
        let body = match serde_json::to_vec_pretty(entries) {
            Ok(body) => body,
            Err(error) => {
                eprintln!("[muxdock-platform] Session Catalog encode failed: {error}");
                return;
            }
        };
        let tmp = path.with_extension("json.tmp");
        if let Err(error) = std::fs::write(&tmp, body) {
            eprintln!(
                "[muxdock-platform] Session Catalog save failed: write {}: {error}",
                tmp.display()
            );
            return;
        }
        if let Err(error) = std::fs::rename(&tmp, path) {
            eprintln!(
                "[muxdock-platform] Session Catalog save failed: rename {} → {}: {error}",
                tmp.display(),
                path.display()
            );
        }
    }
}

impl Default for FileSessionCatalogStore {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn store(tag: &str) -> (FileSessionCatalogStore, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "muxdock-session-catalog-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        (
            FileSessionCatalogStore {
                path: Some(dir.join(FILE_NAME)),
            },
            dir,
        )
    }

    #[test]
    fn round_trip_and_atomic_replace() {
        let (store, _dir) = store("round-trip");
        let entries =
            vec![SessionCatalogEntry::new("session", "run", "backend", "REST API").unwrap()];
        store.save(&entries);
        assert_eq!(store.load(), entries);
    }

    #[test]
    fn corrupt_or_invalid_entries_are_ignored() {
        let (store, _dir) = store("invalid");
        std::fs::write(
            store.path.as_ref().unwrap(),
            r#"[{"session_id":"s","run_id":"r","role":"ok","purpose":""},{"session_id":"","run_id":"r"}]"#,
        )
        .unwrap();
        assert_eq!(store.load().len(), 1);
    }
}
