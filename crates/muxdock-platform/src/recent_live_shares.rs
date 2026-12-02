//! Non-secret recent Live Share metadata.
//!
//! Complete bearer invites belong in [`crate::SecretStore`]. This file keeps
//! only the labels needed to render the reconnect list and the random room ID
//! used to address the corresponding credential.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// How many successful Live Share joins to retain.
pub const RECENT_LIVE_SHARES_CAP: usize = 8;

const FILE_NAME: &str = "recent_live_shares.json";
const SECRET_PREFIX: &str = "live-share-invite:";

/// Display metadata for one successfully joined room.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentLiveShare {
    /// Random protocol session ID, encoded as canonical base64url.
    pub room_id: String,
    pub title: String,
    pub tool: String,
    pub project_path: String,
    pub host_label: String,
    pub broker_host: String,
    /// Epoch milliseconds of the most recent successful bootstrap.
    pub connected_at_ms: i64,
}

/// Credential-store account name for a recent room's complete invite.
#[must_use]
pub fn live_share_invite_secret_key(room_id: &str) -> String {
    format!("{SECRET_PREFIX}{room_id}")
}

/// File-backed recent Live Share metadata under `<data_dir>/muxdock/`.
pub struct FileRecentLiveShares {
    /// `None` when `data_dir()` is unavailable; the store becomes a sink.
    path: Option<PathBuf>,
}

impl FileRecentLiveShares {
    #[must_use]
    pub fn new() -> Self {
        let path = super::paths::data_dir().map(|directory| {
            if let Err(error) = std::fs::create_dir_all(&directory) {
                eprintln!(
                    "[muxdock-platform] failed to create recent-live-shares dir {}: {error}",
                    directory.display()
                );
            }
            directory.join(FILE_NAME)
        });
        Self { path }
    }

    /// All entries, newest first. Missing, corrupt, or unreadable files are
    /// treated as empty history.
    #[must_use]
    pub fn load(&self) -> Vec<RecentLiveShare> {
        let Some(path) = &self.path else {
            return Vec::new();
        };
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
            Err(error) => {
                eprintln!(
                    "[muxdock-platform] recent-live-shares load failed at {}: {error}",
                    path.display()
                );
                return Vec::new();
            }
        };
        let mut entries: Vec<RecentLiveShare> = serde_json::from_str(&text).unwrap_or_default();
        entries.sort_by_key(|entry| std::cmp::Reverse(entry.connected_at_ms));
        entries.truncate(RECENT_LIVE_SHARES_CAP);
        entries
    }

    /// Upsert by room ID, sort newest-first, cap, and atomically save. Returns
    /// room IDs evicted by the cap so the caller can delete their credentials.
    /// `None` means persistence was unavailable or failed.
    #[must_use]
    pub fn record(&self, item: &RecentLiveShare) -> Option<Vec<String>> {
        let mut entries = self.load();
        entries.retain(|entry| entry.room_id != item.room_id);
        entries.push(item.clone());
        entries.sort_by_key(|entry| std::cmp::Reverse(entry.connected_at_ms));
        let evicted = if entries.len() > RECENT_LIVE_SHARES_CAP {
            entries
                .drain(RECENT_LIVE_SHARES_CAP..)
                .map(|entry| entry.room_id)
                .collect()
        } else {
            Vec::new()
        };
        if self.save(&entries) {
            Some(evicted)
        } else {
            None
        }
    }

    /// Remove one room's display metadata, if present.
    #[must_use]
    pub fn remove(&self, room_id: &str) -> bool {
        let mut entries = self.load();
        let before = entries.len();
        entries.retain(|entry| entry.room_id != room_id);
        if entries.len() == before {
            true
        } else {
            self.save(&entries)
        }
    }

    fn save(&self, entries: &[RecentLiveShare]) -> bool {
        let Some(path) = &self.path else {
            return false;
        };
        let body = match serde_json::to_string_pretty(entries) {
            Ok(body) => body,
            Err(error) => {
                eprintln!("[muxdock-platform] recent-live-shares serialize failed: {error}");
                return false;
            }
        };
        let temporary = path.with_extension("json.tmp");
        if let Err(error) = std::fs::write(&temporary, body) {
            eprintln!(
                "[muxdock-platform] recent-live-shares save failed: write {} -> {error}",
                temporary.display()
            );
            return false;
        }
        if let Err(error) = std::fs::rename(&temporary, path) {
            eprintln!(
                "[muxdock-platform] recent-live-shares save failed: rename {} -> {} -> {error}",
                temporary.display(),
                path.display()
            );
            return false;
        }
        true
    }
}

impl Default for FileRecentLiveShares {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn isolated(tag: &str) -> FileRecentLiveShares {
        let directory = std::env::temp_dir().join(format!(
            "muxdock-recent-live-share-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        FileRecentLiveShares {
            path: Some(directory.join(FILE_NAME)),
        }
    }

    fn room(id: &str, connected_at_ms: i64) -> RecentLiveShare {
        RecentLiveShare {
            room_id: id.to_owned(),
            title: format!("Session {id}"),
            tool: "claude".to_owned(),
            project_path: "/git/muxdock".to_owned(),
            host_label: "developer@nova".to_owned(),
            broker_host: "broker.example.com".to_owned(),
            connected_at_ms,
        }
    }

    #[test]
    fn record_loads_newest_first_and_upserts_room() {
        let store = isolated("upsert");
        assert_eq!(store.record(&room("a", 100)), Some(Vec::new()));
        assert_eq!(store.record(&room("b", 200)), Some(Vec::new()));
        assert_eq!(store.record(&room("a", 300)), Some(Vec::new()));
        let loaded = store.load();
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].room_id, "a");
        assert_eq!(loaded[0].connected_at_ms, 300);
        assert_eq!(loaded[1].room_id, "b");
    }

    #[test]
    fn record_caps_old_entries() {
        let store = isolated("cap");
        for index in 0..(RECENT_LIVE_SHARES_CAP + 3) {
            let evicted = store
                .record(&room(
                    &format!("room-{index}"),
                    i64::try_from(index).unwrap(),
                ))
                .unwrap();
            if index < RECENT_LIVE_SHARES_CAP {
                assert!(evicted.is_empty());
            } else {
                assert_eq!(
                    evicted,
                    vec![format!("room-{}", index - RECENT_LIVE_SHARES_CAP)]
                );
            }
        }
        let loaded = store.load();
        assert_eq!(loaded.len(), RECENT_LIVE_SHARES_CAP);
        assert_eq!(loaded[0].room_id, "room-10");
    }

    #[test]
    fn remove_is_idempotent() {
        let store = isolated("remove");
        assert_eq!(store.record(&room("a", 1)), Some(Vec::new()));
        assert_eq!(store.record(&room("b", 2)), Some(Vec::new()));
        assert!(store.remove("a"));
        assert!(store.remove("a"));
        assert_eq!(store.load(), vec![room("b", 2)]);
    }

    #[test]
    fn corrupt_file_loads_empty() {
        let store = isolated("corrupt");
        std::fs::write(store.path.as_ref().unwrap(), b"{not json").unwrap();
        assert!(store.load().is_empty());
    }

    #[test]
    fn serialized_metadata_contains_no_bearer_fields() {
        let serialized = serde_json::to_string(&room("public-room-id", 1)).unwrap();
        assert!(!serialized.contains("invite"));
        assert!(!serialized.contains("token"));
        assert!(!serialized.contains("room_key"));
        assert!(!serialized.contains("rk"));
        assert_eq!(
            live_share_invite_secret_key("public-room-id"),
            "live-share-invite:public-room-id"
        );
    }
}
