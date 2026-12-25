//! File-backed record of the open Agent tabs that come back when MuxDock
//! starts again (ADR-0299): `<data_dir>/muxdock/open_sessions.json`.
//!
//! Written while MuxDock runs, whenever the tabs change, so a crash or a
//! reboot leaves it current. Atomic write: `open_sessions.json.tmp` → rename.

use muxdock_core::open_sessions::OpenSession;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

const FILE_NAME: &str = "open_sessions.json";
const VERSION: u32 = 1;

#[derive(Serialize)]
struct RecordRef<'a> {
    version: u32,
    sessions: &'a [OpenSession],
}

#[derive(Deserialize)]
struct Record {
    version: u32,
    #[serde(default)]
    sessions: Vec<OpenSession>,
}

/// The record file. A missing, corrupt or newer-version file reads as empty.
pub struct FileOpenSessions {
    /// `None` when `data_dir()` is unavailable; the store becomes a sink.
    path: Option<PathBuf>,
}

impl FileOpenSessions {
    #[must_use]
    pub fn new() -> Self {
        let path = super::paths::data_dir().map(|directory| {
            if let Err(error) = std::fs::create_dir_all(&directory) {
                eprintln!(
                    "[muxdock-platform] failed to create open-sessions dir {}: {error}",
                    directory.display()
                );
            }
            directory.join(FILE_NAME)
        });
        Self { path }
    }

    /// A store at `path`, for tests.
    #[must_use]
    pub const fn at(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    /// A store that reads nothing and writes nowhere.
    #[must_use]
    pub const fn disabled() -> Self {
        Self { path: None }
    }

    #[must_use]
    pub fn load(&self) -> Vec<OpenSession> {
        let Some(path) = &self.path else {
            return Vec::new();
        };
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
            Err(error) => {
                eprintln!(
                    "[muxdock-platform] open-sessions load failed at {}: {error}",
                    path.display()
                );
                return Vec::new();
            }
        };
        match serde_json::from_str::<Record>(&text) {
            Ok(record) if record.version == VERSION => record.sessions,
            Ok(record) => {
                eprintln!(
                    "[muxdock-platform] open-sessions version {} is not {VERSION}; ignored",
                    record.version
                );
                Vec::new()
            }
            Err(error) => {
                eprintln!("[muxdock-platform] open-sessions parse failed: {error}");
                Vec::new()
            }
        }
    }

    /// Replace the file atomically. `false` when it could not be written.
    #[must_use]
    pub fn save(&self, sessions: &[OpenSession]) -> bool {
        let Some(path) = &self.path else {
            return false;
        };
        let body = match serde_json::to_string_pretty(&RecordRef {
            version: VERSION,
            sessions,
        }) {
            Ok(body) => body,
            Err(error) => {
                eprintln!("[muxdock-platform] open-sessions serialize failed: {error}");
                return false;
            }
        };
        let temporary = path.with_extension("json.tmp");
        if let Err(error) = std::fs::write(&temporary, body) {
            eprintln!(
                "[muxdock-platform] open-sessions save failed: write {} -> {error}",
                temporary.display()
            );
            return false;
        }
        if let Err(error) = std::fs::rename(&temporary, path) {
            eprintln!(
                "[muxdock-platform] open-sessions save failed: rename {} -> {} -> {error}",
                temporary.display(),
                path.display()
            );
            return false;
        }
        true
    }
}

impl Default for FileOpenSessions {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use muxdock_core::project_view::{Project, ProjectTarget};

    fn tab(id: &str) -> OpenSession {
        OpenSession {
            agent: "codex".to_owned(),
            session_id: id.to_owned(),
            project: Project {
                name: "kestrel".to_owned(),
                path: "~/code/kestrel".to_owned(),
                target: ProjectTarget::Local,
            },
            last_used_ms: 1_700_000_000_000,
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "muxdock-open-sessions-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        directory
    }

    #[test]
    fn record_round_trips_through_the_file() {
        let directory = scratch("round-trip");
        let store = FileOpenSessions::at(directory.join(FILE_NAME));
        assert!(store.load().is_empty(), "a missing file reads as empty");
        assert!(store.save(&[tab("a"), tab("b")]));
        assert_eq!(store.load(), [tab("a"), tab("b")]);
        assert!(store.save(&[]));
        assert!(store.load().is_empty());
        assert!(!directory.join("open_sessions.json.tmp").exists());
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn corrupt_or_newer_records_read_as_empty() {
        let directory = scratch("corrupt");
        let path = directory.join(FILE_NAME);
        let store = FileOpenSessions::at(path.clone());
        std::fs::write(&path, "{not json").unwrap();
        assert!(store.load().is_empty());
        std::fs::write(&path, r#"{"version":2,"sessions":[]}"#).unwrap();
        assert!(store.load().is_empty());
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn disabled_store_neither_reads_nor_writes() {
        let store = FileOpenSessions::disabled();
        assert!(!store.save(&[tab("a")]));
        assert!(store.load().is_empty());
    }
}
