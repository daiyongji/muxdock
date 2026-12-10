//! Non-secret records of the Live Share rooms this MuxDock hosts, kept so the
//! same Agent session can take its room back after MuxDock restarts
//! (ADR-0293).
//!
//! The invite and the resume token belong in [`crate::SecretStore`], under
//! [`saved_host_room_secret_key`]. This file holds what is needed to find a
//! room again and to refuse replays of its earlier runs.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Saved rooms kept at most; the least recently seen go first.
pub const SAVED_HOST_ROOMS_CAP: usize = 16;

/// How long a saved room outlives its last connection: the relay keeps a
/// suspended room three days, plus an hour for the host's coarse
/// `seen_at_ms`.
pub const SAVED_HOST_ROOM_RETENTION_MS: i64 = (3 * 24 + 1) * 60 * 60 * 1000;

const FILE_NAME: &str = "saved_host_rooms.json";
const SECRET_PREFIX: &str = "live-share-host-room:";

/// One hosted room.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedHostRoom {
    /// Random protocol session id, canonical base64url.
    pub room_id: String,
    /// `<tool>:<agent session id>` of the session sharing it; `None` until
    /// that session has an id.
    pub owner: Option<String>,
    /// Epoch milliseconds when the host was last connected to the room.
    pub seen_at_ms: i64,
    /// First route and terminal sequence of the run that saved the room.
    pub sequence_base: u64,
    /// Base64url ids of every viewer that joined the room.
    pub viewers: Vec<String>,
}

/// Credential-store account name for a saved room's invite and resume token.
#[must_use]
pub fn saved_host_room_secret_key(room_id: &str) -> String {
    format!("{SECRET_PREFIX}{room_id}")
}

/// Split `entries` into those still worth keeping and the ids of rooms the
/// relay has dropped by now. The kept ones are capped at
/// [`SAVED_HOST_ROOMS_CAP`], most recently seen first; rooms over the cap
/// are returned with the expired ones.
#[must_use]
pub fn retain_live(
    mut entries: Vec<SavedHostRoom>,
    now_ms: i64,
) -> (Vec<SavedHostRoom>, Vec<String>) {
    entries.sort_by_key(|entry| std::cmp::Reverse(entry.seen_at_ms));
    let mut dropped = Vec::new();
    let mut kept = Vec::new();
    for entry in entries {
        let expired = now_ms.saturating_sub(entry.seen_at_ms) > SAVED_HOST_ROOM_RETENTION_MS;
        if expired || kept.len() >= SAVED_HOST_ROOMS_CAP {
            dropped.push(entry.room_id);
        } else {
            kept.push(entry);
        }
    }
    (kept, dropped)
}

/// File-backed saved host rooms under `<data_dir>/muxdock/`.
pub struct FileSavedHostRooms {
    /// `None` when `data_dir()` is unavailable; the store becomes a sink.
    path: Option<PathBuf>,
}

impl FileSavedHostRooms {
    #[must_use]
    pub fn new() -> Self {
        let path = super::paths::data_dir().map(|directory| {
            if let Err(error) = std::fs::create_dir_all(&directory) {
                eprintln!(
                    "[muxdock-platform] failed to create saved-host-rooms dir {}: {error}",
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

    /// Every saved room. A missing, corrupt or unreadable file reads as none.
    #[must_use]
    pub fn load(&self) -> Vec<SavedHostRoom> {
        let Some(path) = &self.path else {
            return Vec::new();
        };
        match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_default(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => {
                eprintln!(
                    "[muxdock-platform] saved-host-rooms load failed at {}: {error}",
                    path.display()
                );
                Vec::new()
            }
        }
    }

    /// Replace the file atomically. `false` when it could not be written.
    #[must_use]
    pub fn save(&self, entries: &[SavedHostRoom]) -> bool {
        let Some(path) = &self.path else {
            return false;
        };
        let body = match serde_json::to_string_pretty(entries) {
            Ok(body) => body,
            Err(error) => {
                eprintln!("[muxdock-platform] saved-host-rooms serialize failed: {error}");
                return false;
            }
        };
        let temporary = path.with_extension("json.tmp");
        if let Err(error) = std::fs::write(&temporary, body) {
            eprintln!(
                "[muxdock-platform] saved-host-rooms save failed: write {} -> {error}",
                temporary.display()
            );
            return false;
        }
        if let Err(error) = std::fs::rename(&temporary, path) {
            eprintln!(
                "[muxdock-platform] saved-host-rooms save failed: rename {} -> {} -> {error}",
                temporary.display(),
                path.display()
            );
            return false;
        }
        true
    }
}

impl Default for FileSavedHostRooms {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn room(id: &str, seen_at_ms: i64) -> SavedHostRoom {
        SavedHostRoom {
            room_id: id.to_owned(),
            owner: Some(format!("claude:{id}")),
            seen_at_ms,
            sequence_base: 0,
            viewers: Vec::new(),
        }
    }

    #[test]
    fn rooms_round_trip_through_the_file() {
        let directory =
            std::env::temp_dir().join(format!("muxdock-saved-host-rooms-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        let store = FileSavedHostRooms::at(directory.join(FILE_NAME));
        assert!(store.load().is_empty());
        let mut saved = room("a", 5);
        saved.sequence_base = 1 << 50;
        saved.viewers = vec!["viewer".to_owned()];
        assert!(store.save(std::slice::from_ref(&saved)));
        assert_eq!(store.load(), vec![saved]);
        std::fs::write(directory.join(FILE_NAME), b"{not json").unwrap();
        assert!(store.load().is_empty());
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn rooms_the_relay_has_dropped_are_not_kept() {
        let now = 10 * SAVED_HOST_ROOM_RETENTION_MS;
        let (kept, dropped) = retain_live(
            vec![
                room("fresh", now - 1000),
                room("old", now - SAVED_HOST_ROOM_RETENTION_MS - 1),
                room("edge", now - SAVED_HOST_ROOM_RETENTION_MS),
            ],
            now,
        );
        let kept: Vec<_> = kept.into_iter().map(|entry| entry.room_id).collect();
        assert_eq!(kept, ["fresh", "edge"]);
        assert_eq!(dropped, ["old"]);
    }

    #[test]
    fn the_least_recently_seen_rooms_go_past_the_cap() {
        let rooms = (0..SAVED_HOST_ROOMS_CAP + 2)
            .map(|index| room(&format!("r{index}"), i64::try_from(index).unwrap()))
            .collect();
        let (kept, dropped) = retain_live(rooms, 100);
        assert_eq!(kept.len(), SAVED_HOST_ROOMS_CAP);
        assert_eq!(dropped, ["r1", "r0"]);
    }

    #[test]
    fn the_file_holds_no_bearer_material() {
        let serialized = serde_json::to_string(&room("public-room-id", 1)).unwrap();
        assert!(!serialized.contains("invite"));
        assert!(!serialized.contains("token"));
        assert!(!serialized.contains("key"));
        assert_eq!(
            saved_host_room_secret_key("public-room-id"),
            "live-share-host-room:public-room-id"
        );
    }
}
