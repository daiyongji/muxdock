//! File-backed recent-locations store — persists the last N ad-hoc launch
//! locations to `<data_dir>/muxdock/recent_locations.json`.
//!
//! Powers the Agent Dock "+ New ▾" launcher's "Recent locations" section:
//! Local / WSL / SSH directories the user launched a fresh agent in, without
//! registering a project. Recorded locally as each ad-hoc launch happens.
//! Corrupt / missing / IO-error → empty.
//!
//! Atomic write: `recent_locations.json.tmp` → rename (same as
//! `FileRecentStore::save`).

use muxdock_core::project_view::ProjectTarget;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// How many recent locations to keep. Older entries are evicted.
pub const RECENT_LOCATIONS_CAP: usize = 10;

const FILE_NAME: &str = "recent_locations.json";

/// One ad-hoc location record. Identity for upsert is `(target, path)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentLocation {
    /// Where the launch ran: Local | Wsl{distro} | Ssh{host,user,port}.
    pub target: ProjectTarget,
    /// Absolute path in that target.
    pub path: String,
    /// Agent CLI wire string: "claude" | "codex" | "opencode".
    pub agent: String,
    /// Epoch-ms of the last launch in this location.
    pub ts_ms: i64,
}

impl RecentLocation {
    /// Whether this location is known to be unusable because its local
    /// directory no longer exists. Remote targets are deliberately not probed
    /// here: their availability cannot be established without connecting.
    #[must_use]
    pub fn is_known_missing(&self) -> bool {
        matches!(self.target, ProjectTarget::Local) && !Path::new(&self.path).is_dir()
    }
}

/// File-backed recent-locations list under `<data_dir>/muxdock/`.
pub struct FileRecentLocations {
    /// `None` when `data_dir()` is unavailable — store is a silent sink.
    path: Option<PathBuf>,
}

impl FileRecentLocations {
    #[must_use]
    pub fn new() -> Self {
        let path = super::paths::data_dir().map(|p| {
            if let Err(e) = std::fs::create_dir_all(&p) {
                eprintln!(
                    "[muxdock-platform] failed to create recent-locations dir {}: {e}",
                    p.display()
                );
            }
            p.join(FILE_NAME)
        });
        Self { path }
    }

    /// All entries, newest (`ts_ms` desc) first. Missing / corrupt → empty.
    #[must_use]
    pub fn load(&self) -> Vec<RecentLocation> {
        let Some(path) = &self.path else {
            return Vec::new();
        };
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
            Err(e) => {
                eprintln!(
                    "[muxdock-platform] recent-locations load failed at {}: {e}",
                    path.display()
                );
                return Vec::new();
            }
        };
        let mut v: Vec<RecentLocation> = serde_json::from_str(&text).unwrap_or_default();
        v.sort_by_key(|b| std::cmp::Reverse(b.ts_ms));
        v.truncate(RECENT_LOCATIONS_CAP);
        v
    }

    /// Upsert by `(target, path)`, bump `ts_ms`, re-sort newest-first, cap,
    /// atomic save.
    pub fn record(&self, item: &RecentLocation) {
        let mut all = self.load();
        all.retain(|r| !(r.target == item.target && r.path == item.path));
        all.push(item.clone());
        all.sort_by_key(|b| std::cmp::Reverse(b.ts_ms));
        all.truncate(RECENT_LOCATIONS_CAP);
        self.save(&all);
    }

    /// Drop the entry matching `(target, path)`, if present. Atomic save.
    pub fn remove(&self, target: &ProjectTarget, path: &str) {
        let mut all = self.load();
        let before = all.len();
        all.retain(|r| !(&r.target == target && r.path == path));
        if all.len() != before {
            self.save(&all);
        }
    }

    fn save(&self, entries: &[RecentLocation]) {
        let Some(path) = &self.path else {
            return;
        };
        let body = match serde_json::to_string_pretty(entries) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("[muxdock-platform] recent-locations serialize failed: {e}");
                return;
            }
        };
        let tmp = path.with_extension("json.tmp");
        if let Err(e) = std::fs::write(&tmp, &body) {
            eprintln!(
                "[muxdock-platform] recent-locations save failed: write {} → {e}",
                tmp.display()
            );
            return;
        }
        if let Err(e) = std::fs::rename(&tmp, path) {
            eprintln!(
                "[muxdock-platform] recent-locations save failed: rename {} → {} → {e}",
                tmp.display(),
                path.display()
            );
        }
    }
}

impl Default for FileRecentLocations {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn isolated(tag: &str) -> (FileRecentLocations, PathBuf) {
        let tmp =
            std::env::temp_dir().join(format!("muxdock-recentloc-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let store = FileRecentLocations {
            path: Some(tmp.join(FILE_NAME)),
        };
        (store, tmp)
    }

    fn loc(path: &str, agent: &str, ts: i64) -> RecentLocation {
        RecentLocation {
            target: ProjectTarget::Local,
            path: path.to_string(),
            agent: agent.to_string(),
            ts_ms: ts,
        }
    }

    #[test]
    fn record_round_trips_target() {
        let r = RecentLocation {
            target: ProjectTarget::Ssh {
                host: "box".to_owned(),
                user: "me".to_owned(),
                port: Some(2222),
            },
            path: "/srv/app".to_owned(),
            agent: "claude".to_owned(),
            ts_ms: 1_716_840_123_456,
        };
        let json = serde_json::to_string(&r).unwrap();
        let back: RecentLocation = serde_json::from_str(&json).unwrap();
        assert_eq!(r, back);
    }

    #[test]
    fn load_missing_returns_empty() {
        let (store, _d) = isolated("missing");
        assert!(store.load().is_empty());
    }

    #[test]
    fn deleted_local_directory_is_known_missing() {
        let (_store, d) = isolated("deleted-local");
        let path = d.join("project");
        std::fs::create_dir_all(&path).unwrap();
        let item = loc(path.to_str().unwrap(), "claude", 100);
        assert!(!item.is_known_missing());

        std::fs::remove_dir_all(&path).unwrap();
        assert!(item.is_known_missing());
    }

    #[test]
    fn remote_location_is_not_locally_marked_missing() {
        let item = RecentLocation {
            target: ProjectTarget::Ssh {
                host: "box".to_owned(),
                user: "me".to_owned(),
                port: None,
            },
            path: "/definitely/not/a/local/path".to_owned(),
            agent: "claude".to_owned(),
            ts_ms: 100,
        };
        assert!(!item.is_known_missing());
    }

    #[test]
    fn record_then_load_newest_first() {
        let (store, _d) = isolated("order");
        store.record(&loc("/a", "claude", 100));
        store.record(&loc("/b", "codex", 300));
        store.record(&loc("/c", "opencode", 200));
        let paths: Vec<String> = store.load().into_iter().map(|r| r.path).collect();
        assert_eq!(paths, vec!["/b", "/c", "/a"]); // ts_ms desc
    }

    #[test]
    fn record_upserts_by_target_and_path() {
        let (store, _d) = isolated("upsert");
        store.record(&loc("/a", "claude", 100));
        store.record(&loc("/a", "codex", 500)); // same (target,path), newer ts + agent
        let got = store.load();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].ts_ms, 500);
        assert_eq!(got[0].agent, "codex");
    }

    #[test]
    fn record_caps() {
        let (store, _d) = isolated("cap");
        let cap = i64::try_from(RECENT_LOCATIONS_CAP).unwrap();
        for i in 0..(cap + 5) {
            store.record(&loc(&format!("/p{i}"), "claude", i));
        }
        let got = store.load();
        assert_eq!(got.len(), RECENT_LOCATIONS_CAP);
        assert_eq!(got[0].ts_ms, cap + 4); // newest kept
    }

    #[test]
    fn remove_drops_matching_target_and_path() {
        let (store, _d) = isolated("remove");
        store.record(&loc("/a", "claude", 100));
        store.record(&loc("/b", "claude", 200));
        store.remove(&ProjectTarget::Local, "/a");
        let paths: Vec<String> = store.load().into_iter().map(|r| r.path).collect();
        assert_eq!(paths, vec!["/b"]);
    }

    #[test]
    fn corrupt_file_loads_empty() {
        let (store, _d) = isolated("corrupt");
        std::fs::write(store.path.as_ref().unwrap(), b"{not json").unwrap();
        assert!(store.load().is_empty());
    }
}
