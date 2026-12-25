//! Saved Live Share host rooms (ADR-0293). Quitting or restarting MuxDock
//! leaves a shared session's room suspended on the relay; when the same
//! Agent session opens again, its tab takes the room back and the link keeps
//! working.
//!
//! The record file holds what finds a room again; the invite and the resume
//! token go to the credential store. Both are written in order on one
//! background thread, so a share's task never waits on them.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, mpsc};

use muxdock_platform::SecretStore;
use muxdock_platform::saved_host_rooms::{
    self as saved, FileSavedHostRooms, SAVED_HOST_ROOMS_CAP, saved_host_room_secret_key,
};
use muxdock_share_proto::ids::{ClientId, HostResumeToken, SessionId};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::live_share::{HostRoomStore, SavedHostRoom};

/// A connected room's record is rewritten at most this often.
const SEEN_WRITE_INTERVAL_MS: i64 = 10 * 60 * 1000;

#[derive(Serialize)]
struct RoomSecretRef<'a> {
    invite: &'a str,
    resume_token: &'a HostResumeToken,
    attachment_credit_chunks: u32,
}

#[derive(Deserialize)]
struct RoomSecret {
    invite: String,
    resume_token: HostResumeToken,
    attachment_credit_chunks: u32,
}

enum Op {
    WriteFile(Vec<saved::SavedHostRoom>),
    WriteSecret(String, Zeroizing<String>),
    DeleteSecret(String),
    #[cfg(test)]
    Flush(mpsc::Sender<()>),
}

#[derive(Default)]
struct State {
    rooms: Vec<saved::SavedHostRoom>,
    /// Each room's secret as last written, so an unchanged one is not
    /// written again.
    written: HashMap<String, Zeroizing<String>>,
    /// Rooms a live share is using now.
    in_use: HashSet<String>,
}

type Clock = Box<dyn Fn() -> i64 + Send + Sync>;

/// The app's saved host rooms. Cheap to query from the UI thread.
pub struct HostRooms {
    state: Mutex<State>,
    ops: mpsc::Sender<Op>,
    secrets: Arc<dyn SecretStore>,
    clock: Clock,
}

impl HostRooms {
    /// Load the saved rooms, dropping those the relay has dropped by now.
    pub fn open(secrets: Arc<dyn SecretStore>) -> Arc<Self> {
        Self::with_file(
            FileSavedHostRooms::new(),
            secrets,
            Box::new(crate::config::epoch_ms),
        )
    }

    fn with_file(
        file: FileSavedHostRooms,
        secrets: Arc<dyn SecretStore>,
        clock: Clock,
    ) -> Arc<Self> {
        let (kept, dropped) = saved::retain_live(file.load(), clock());
        let (ops, receiver) = mpsc::channel();
        let worker_secrets = Arc::clone(&secrets);
        let spawned = std::thread::Builder::new()
            .name("live-share-rooms".to_owned())
            .spawn(move || run_writer(&file, worker_secrets.as_ref(), &receiver));
        if let Err(error) = spawned {
            eprintln!("[muxdock] saved Live Share rooms are not written: {error}");
        }
        if !dropped.is_empty() {
            let _sent = ops.send(Op::WriteFile(kept.clone()));
            for room_id in dropped {
                let _sent = ops.send(Op::DeleteSecret(room_id));
            }
        }
        Arc::new(Self {
            state: Mutex::new(State {
                rooms: kept,
                ..State::default()
            }),
            ops,
            secrets,
            clock,
        })
    }

    /// Whether any room is saved, in use or waiting.
    pub fn has_rooms(&self) -> bool {
        self.state.lock().is_ok_and(|state| !state.rooms.is_empty())
    }

    /// Name the Agent session sharing a room. A session that has no id now
    /// keeps the owner it had: an id lookup can fail for a moment.
    pub fn set_owner(&self, sid: SessionId, owner: Option<String>) {
        let Some(owner) = owner else {
            return;
        };
        let room_id = sid.to_base64url();
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        let Some(room) = state.rooms.iter_mut().find(|room| room.room_id == room_id) else {
            return;
        };
        if room.owner.as_deref() == Some(owner.as_str()) {
            return;
        }
        room.owner = Some(owner);
        self.write_file(&state);
    }

    /// A saved room of `owner` that no share is using, now marked in use.
    /// Owners of the saved rooms no live share is using: the sessions whose
    /// viewers wait for them (ADR-0299 starts those tabs first).
    pub fn waiting_owners(&self) -> HashSet<String> {
        let Ok(state) = self.state.lock() else {
            return HashSet::new();
        };
        state
            .rooms
            .iter()
            .filter(|room| !state.in_use.contains(&room.room_id))
            .filter_map(|room| room.owner.clone())
            .collect()
    }

    pub fn claim(&self, owner: &str) -> Option<SessionId> {
        let mut state = self.state.lock().ok()?;
        let mut candidates: Vec<_> = state
            .rooms
            .iter()
            .filter(|room| {
                room.owner.as_deref() == Some(owner) && !state.in_use.contains(&room.room_id)
            })
            .map(|room| (room.seen_at_ms, room.room_id.clone()))
            .collect();
        candidates.sort_unstable_by_key(|(seen_at_ms, _)| std::cmp::Reverse(*seen_at_ms));
        let (_, room_id) = candidates.into_iter().next()?;
        let Ok(sid) = SessionId::parse_base64url(&room_id) else {
            self.remove(&mut state, &room_id);
            return None;
        };
        state.in_use.insert(room_id);
        drop(state);
        Some(sid)
    }

    /// Read a claimed room back. Blocks on the credential store, so call it
    /// off the UI thread. A room whose secret is gone is forgotten.
    pub fn load(&self, sid: SessionId) -> Result<SavedHostRoom, String> {
        let room_id = sid.to_base64url();
        let record = self
            .state
            .lock()
            .ok()
            .and_then(|state| {
                state
                    .rooms
                    .iter()
                    .find(|room| room.room_id == room_id)
                    .cloned()
            })
            .ok_or_else(|| "the saved Live Share room is gone".to_owned())?;
        let secret = match self.secrets.get(&saved_host_room_secret_key(&room_id)) {
            Ok(Some(secret)) => Zeroizing::new(secret),
            Ok(None) => {
                self.forget(sid);
                return Err("the saved Live Share link is missing".to_owned());
            }
            Err(error) => return Err(format!("the saved Live Share link is unreadable: {error}")),
        };
        let Ok(parsed) = serde_json::from_str::<RoomSecret>(&secret) else {
            self.forget(sid);
            return Err("the saved Live Share link is damaged".to_owned());
        };
        let viewers = record
            .viewers
            .iter()
            .map(|viewer| ClientId::parse_base64url(viewer))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| {
                self.forget(sid);
                "the saved Live Share room is damaged".to_owned()
            })?;
        if let Ok(mut state) = self.state.lock() {
            state.written.insert(room_id, secret);
        }
        Ok(SavedHostRoom {
            sid,
            invite: Zeroizing::new(parsed.invite),
            resume_token: parsed.resume_token,
            attachment_credit_chunks: parsed.attachment_credit_chunks,
            sequence_base: record.sequence_base,
            viewers,
        })
    }

    fn write_file(&self, state: &State) {
        let _sent = self.ops.send(Op::WriteFile(state.rooms.clone()));
    }

    fn remove(&self, state: &mut State, room_id: &str) {
        state.rooms.retain(|room| room.room_id != room_id);
        state.in_use.remove(room_id);
        state.written.remove(room_id);
        self.write_file(state);
        let _sent = self.ops.send(Op::DeleteSecret(room_id.to_owned()));
    }

    /// Wait until every write so far has landed.
    #[cfg(test)]
    fn flush(&self) {
        let (done, wait) = mpsc::channel();
        if self.ops.send(Op::Flush(done)).is_ok() {
            let _done = wait.recv();
        }
    }
}

impl HostRoomStore for HostRooms {
    fn save(&self, room: &SavedHostRoom) {
        let room_id = room.sid.to_base64url();
        let Ok(secret) = serde_json::to_string(&RoomSecretRef {
            invite: room.invite.as_str(),
            resume_token: &room.resume_token,
            attachment_credit_chunks: room.attachment_credit_chunks,
        }) else {
            return;
        };
        let secret = Zeroizing::new(secret);
        let now = (self.clock)();
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        let viewers = room
            .viewers
            .iter()
            .map(|viewer| viewer.to_base64url())
            .collect();
        if let Some(existing) = state
            .rooms
            .iter_mut()
            .find(|entry| entry.room_id == room_id)
        {
            existing.seen_at_ms = now;
            existing.sequence_base = room.sequence_base;
            existing.viewers = viewers;
        } else {
            state.rooms.push(saved::SavedHostRoom {
                room_id: room_id.clone(),
                owner: None,
                seen_at_ms: now,
                sequence_base: room.sequence_base,
                viewers,
            });
        }
        state.in_use.insert(room_id.clone());
        if state.written.get(&room_id) != Some(&secret) {
            let _sent = self
                .ops
                .send(Op::WriteSecret(room_id.clone(), secret.clone()));
            state.written.insert(room_id, secret);
        }
        // Past the cap the least recently seen idle room goes.
        while state.rooms.len() > SAVED_HOST_ROOMS_CAP {
            let Some(oldest) = state
                .rooms
                .iter()
                .filter(|entry| !state.in_use.contains(&entry.room_id))
                .min_by_key(|entry| entry.seen_at_ms)
                .map(|entry| entry.room_id.clone())
            else {
                break;
            };
            self.remove(&mut state, &oldest);
        }
        self.write_file(&state);
    }

    fn touch(&self, sid: SessionId) {
        let room_id = sid.to_base64url();
        let now = (self.clock)();
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        let Some(room) = state.rooms.iter_mut().find(|room| room.room_id == room_id) else {
            return;
        };
        if now.saturating_sub(room.seen_at_ms) < SEEN_WRITE_INTERVAL_MS {
            return;
        }
        room.seen_at_ms = now;
        self.write_file(&state);
    }

    fn release(&self, sid: SessionId) {
        let room_id = sid.to_base64url();
        let now = (self.clock)();
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        state.in_use.remove(&room_id);
        // The relay's three days start now.
        if let Some(room) = state.rooms.iter_mut().find(|room| room.room_id == room_id) {
            room.seen_at_ms = now;
            self.write_file(&state);
        }
    }

    fn forget(&self, sid: SessionId) {
        let room_id = sid.to_base64url();
        let Ok(mut state) = self.state.lock() else {
            return;
        };
        if state.rooms.iter().any(|room| room.room_id == room_id) {
            self.remove(&mut state, &room_id);
        } else {
            state.in_use.remove(&room_id);
        }
    }
}

fn run_writer(file: &FileSavedHostRooms, secrets: &dyn SecretStore, ops: &mpsc::Receiver<Op>) {
    for op in ops {
        match op {
            Op::WriteFile(rooms) => {
                let _saved = file.save(&rooms);
            }
            Op::WriteSecret(room_id, secret) => {
                if let Err(error) = secrets.set(&saved_host_room_secret_key(&room_id), &secret) {
                    eprintln!("[muxdock] saving a Live Share link failed: {error}");
                }
            }
            Op::DeleteSecret(room_id) => {
                if let Err(error) = secrets.delete(&saved_host_room_secret_key(&room_id)) {
                    eprintln!("[muxdock] removing a saved Live Share link failed: {error}");
                }
            }
            #[cfg(test)]
            Op::Flush(done) => {
                let _sent = done.send(());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::sync::atomic::{AtomicI64, Ordering};

    use muxdock_platform::InMemorySecretStore;
    use muxdock_platform::saved_host_rooms::SAVED_HOST_ROOM_RETENTION_MS;

    use super::*;

    struct Fixture {
        rooms: Arc<HostRooms>,
        secrets: Arc<InMemorySecretStore>,
        path: std::path::PathBuf,
        now: Arc<AtomicI64>,
    }

    fn fixture(tag: &str) -> Fixture {
        let directory =
            std::env::temp_dir().join(format!("muxdock-host-rooms-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("saved_host_rooms.json");
        let secrets = Arc::new(InMemorySecretStore::new());
        let now = Arc::new(AtomicI64::new(1_000_000_000));
        let rooms = reopen(&path, &secrets, &now);
        Fixture {
            rooms,
            secrets,
            path,
            now,
        }
    }

    fn reopen(
        path: &std::path::Path,
        secrets: &Arc<InMemorySecretStore>,
        now: &Arc<AtomicI64>,
    ) -> Arc<HostRooms> {
        let clock_now = Arc::clone(now);
        let store: Arc<dyn SecretStore> = Arc::clone(secrets) as Arc<dyn SecretStore>;
        HostRooms::with_file(
            FileSavedHostRooms::at(path.to_path_buf()),
            store,
            Box::new(move || clock_now.load(Ordering::Relaxed)),
        )
    }

    fn room(byte: u8) -> SavedHostRoom {
        SavedHostRoom {
            sid: SessionId::from_bytes([byte; 16]),
            invite: Zeroizing::new(format!("muxdock://join?room-{byte}")),
            resume_token: HostResumeToken::from_bytes([byte; 32]),
            attachment_credit_chunks: 8,
            sequence_base: u64::from(byte) << 40,
            viewers: vec![ClientId::from_bytes([byte.wrapping_add(1); 16])],
        }
    }

    #[test]
    fn a_room_left_by_its_session_comes_back_after_a_restart() {
        let fixture = fixture("restart");
        let saved = room(3);
        fixture.rooms.save(&saved);
        fixture
            .rooms
            .set_owner(saved.sid, Some("claude:abc".to_owned()));
        // In use: the same session in another tab can't claim it.
        assert_eq!(fixture.rooms.claim("claude:abc"), None);
        fixture.rooms.release(saved.sid);
        fixture.rooms.flush();

        let reopened = reopen(&fixture.path, &fixture.secrets, &fixture.now);
        assert_eq!(reopened.claim("claude:other"), None);
        let sid = reopened.claim("claude:abc").unwrap();
        assert_eq!(sid, saved.sid);
        assert_eq!(reopened.claim("claude:abc"), None, "claimed once");
        let loaded = reopened.load(sid).unwrap();
        assert_eq!(loaded.invite.as_str(), saved.invite.as_str());
        assert_eq!(
            loaded.resume_token.expose_secret(),
            saved.resume_token.expose_secret()
        );
        assert_eq!(loaded.attachment_credit_chunks, 8);
        assert_eq!(loaded.sequence_base, saved.sequence_base);
        assert_eq!(loaded.viewers, saved.viewers);
    }

    #[test]
    fn a_stopped_room_is_forgotten_with_its_secret() {
        let fixture = fixture("forget");
        let saved = room(4);
        fixture.rooms.save(&saved);
        fixture
            .rooms
            .set_owner(saved.sid, Some("codex:t1".to_owned()));
        fixture.rooms.forget(saved.sid);
        fixture.rooms.flush();
        assert!(!fixture.rooms.has_rooms());
        let key = saved_host_room_secret_key(&saved.sid.to_base64url());
        assert_eq!(fixture.secrets.get(&key).unwrap(), None);
        let reopened = reopen(&fixture.path, &fixture.secrets, &fixture.now);
        assert!(!reopened.has_rooms());
    }

    #[test]
    fn rooms_past_the_relays_three_days_are_dropped_on_start() {
        let fixture = fixture("expire");
        let saved = room(5);
        fixture.rooms.save(&saved);
        fixture
            .rooms
            .set_owner(saved.sid, Some("claude:x".to_owned()));
        fixture.rooms.release(saved.sid);
        fixture.rooms.flush();
        fixture
            .now
            .fetch_add(SAVED_HOST_ROOM_RETENTION_MS + 1, Ordering::Relaxed);
        let reopened = reopen(&fixture.path, &fixture.secrets, &fixture.now);
        reopened.flush();
        assert!(!reopened.has_rooms());
        let key = saved_host_room_secret_key(&saved.sid.to_base64url());
        assert_eq!(fixture.secrets.get(&key).unwrap(), None);
    }

    #[test]
    fn a_session_without_an_id_keeps_its_rooms_owner() {
        let fixture = fixture("owner");
        let saved = room(6);
        fixture.rooms.save(&saved);
        fixture
            .rooms
            .set_owner(saved.sid, Some("claude:first".to_owned()));
        fixture.rooms.set_owner(saved.sid, None);
        // `/clear` gives the session a new id; the room follows it.
        fixture
            .rooms
            .set_owner(saved.sid, Some("claude:second".to_owned()));
        fixture.rooms.release(saved.sid);
        assert_eq!(fixture.rooms.claim("claude:first"), None);
        assert_eq!(fixture.rooms.claim("claude:second"), Some(saved.sid));
    }

    #[test]
    fn a_room_whose_secret_is_gone_is_forgotten_on_load() {
        let fixture = fixture("missing");
        let saved = room(7);
        fixture.rooms.save(&saved);
        fixture
            .rooms
            .set_owner(saved.sid, Some("claude:m".to_owned()));
        fixture.rooms.release(saved.sid);
        fixture.rooms.flush();
        fixture
            .secrets
            .delete(&saved_host_room_secret_key(&saved.sid.to_base64url()))
            .unwrap();
        let sid = fixture.rooms.claim("claude:m").unwrap();
        assert!(fixture.rooms.load(sid).is_err());
        assert!(!fixture.rooms.has_rooms());
    }

    #[test]
    fn idle_rooms_past_the_cap_go_least_recently_seen_first() {
        let fixture = fixture("cap");
        for byte in 0..u8::try_from(SAVED_HOST_ROOMS_CAP + 1).unwrap() {
            let saved = room(byte);
            fixture.rooms.save(&saved);
            fixture.rooms.release(saved.sid);
            fixture.now.fetch_add(1, Ordering::Relaxed);
        }
        fixture.rooms.flush();
        let rooms = fixture.rooms.state.lock().unwrap().rooms.clone();
        assert_eq!(rooms.len(), SAVED_HOST_ROOMS_CAP);
        let first = SessionId::from_bytes([0; 16]).to_base64url();
        assert!(rooms.iter().all(|entry| entry.room_id != first));
    }
}
