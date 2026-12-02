//! Live Share rooms saved across a broker restart (ADR-0254).
//!
//! The file holds room identities, openers and token digests, never a token,
//! a room key or relayed content. It is written once on graceful shutdown and
//! deleted as soon as the next process reads it.

use std::{
    fs,
    io::{self, Read, Write},
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

use crate::core::SavedRoom;

const FORMAT_VERSION: u32 = 1;
/// 1024 rooms take well under 1 MiB; refuse anything far larger.
const MAX_STATE_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedState {
    version: u32,
    saved_at_unix_ms: u64,
    rooms: Vec<SavedRoom>,
}

/// Write `rooms` to `path` through a temporary sibling and a rename, so a
/// crash mid-write never leaves a half file behind.
///
/// # Errors
///
/// Returns the I/O error of creating, writing, syncing or renaming the file.
pub fn save(path: &Path, rooms: Vec<SavedRoom>, now: SystemTime) -> io::Result<()> {
    let state = SavedState {
        version: FORMAT_VERSION,
        saved_at_unix_ms: unix_ms(now),
        rooms,
    };
    let encoded = serde_json::to_vec(&state).map_err(io::Error::other)?;
    let temporary = path.with_extension("tmp");
    {
        let mut file = fs::File::create(&temporary)?;
        file.write_all(&encoded)?;
        file.sync_all()?;
    }
    fs::rename(&temporary, path)
}

/// Read and delete the saved rooms, returning them with the time since they
/// were saved. `Ok(None)` means there is nothing to restore.
///
/// The file is deleted before it is parsed: the rooms now live in memory, and
/// a stale or damaged copy must never come back on a later start.
///
/// # Errors
///
/// Returns an I/O error when the file cannot be read or deleted, or
/// `InvalidData` when it is too large, malformed or of another version.
pub fn take(path: &Path, now: SystemTime) -> io::Result<Option<(Vec<SavedRoom>, Duration)>> {
    let mut bytes = Vec::new();
    match fs::File::open(path) {
        Ok(file) => {
            file.take(MAX_STATE_BYTES + 1).read_to_end(&mut bytes)?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    }
    fs::remove_file(path)?;
    if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > MAX_STATE_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "saved room state is too large",
        ));
    }
    let state: SavedState = serde_json::from_slice(&bytes)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if state.version != FORMAT_VERSION {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "saved room state has an unsupported version",
        ));
    }
    let saved_at = UNIX_EPOCH + Duration::from_millis(state.saved_at_unix_ms);
    let offline = now.duration_since(saved_at).unwrap_or_default();
    Ok(Some((state.rooms, offline)))
}

fn unix_ms(now: SystemTime) -> u64 {
    now.duration_since(UNIX_EPOCH).map_or(0, |elapsed| {
        u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use muxdock_share_proto::{ids::SessionId, payload::TerminalSeq};
    use std::{
        net::{IpAddr, Ipv4Addr},
        path::PathBuf,
    };

    fn scratch_file(name: &str) -> PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "muxdock-broker-state-{}-{name}",
            std::process::id()
        ));
        fs::create_dir_all(&directory).unwrap();
        directory.join("rooms.json")
    }

    fn room(byte: u8) -> SavedRoom {
        SavedRoom {
            sid: SessionId::from_bytes([byte; 16]),
            opened_by: IpAddr::V4(Ipv4Addr::new(203, 0, 113, byte)),
            join_token_digest: [byte; 32],
            host_resume_token_digest: [byte.wrapping_add(1); 32],
            invite_generation: 2,
            last_terminal_seq: TerminalSeq::ZERO,
            allow_input: true,
            age_ms: 60_000,
            host_offline_ms: None,
        }
    }

    #[test]
    fn saved_rooms_come_back_once_with_the_time_they_were_away() {
        let path = scratch_file("round-trip");
        let saved_at = UNIX_EPOCH + Duration::from_hours(500_000);
        save(&path, vec![room(1), room(2)], saved_at).unwrap();
        assert!(!path.with_extension("tmp").exists());

        let (rooms, offline) = take(&path, saved_at + Duration::from_secs(3))
            .unwrap()
            .unwrap();
        assert_eq!(rooms, vec![room(1), room(2)]);
        assert_eq!(offline, Duration::from_secs(3));
        assert!(!path.exists());
        assert!(take(&path, saved_at).unwrap().is_none());
    }

    #[test]
    fn a_damaged_file_is_removed_and_reported() {
        let path = scratch_file("damaged");
        fs::write(&path, b"{not json").unwrap();
        let error = take(&path, SystemTime::now()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert!(!path.exists());

        fs::write(&path, br#"{"version":99,"saved_at_unix_ms":0,"rooms":[]}"#).unwrap();
        let error = take(&path, SystemTime::now()).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn a_clock_that_went_back_counts_as_no_downtime() {
        let path = scratch_file("clock");
        let saved_at = UNIX_EPOCH + Duration::from_hours(500_000);
        save(&path, vec![room(3)], saved_at).unwrap();
        let (_, offline) = take(&path, saved_at - Duration::from_mins(1))
            .unwrap()
            .unwrap();
        assert_eq!(offline, Duration::ZERO);
    }

    #[test]
    fn the_file_holds_digests_but_no_secret_names() {
        let path = scratch_file("contents");
        save(&path, vec![room(4)], SystemTime::now()).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("join_token_digest"));
        assert!(!text.contains("\"token\""));
        assert!(!text.contains("room_key"));
        fs::remove_file(&path).unwrap();
    }
}
