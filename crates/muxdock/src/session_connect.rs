//! Session Connect in the desktop app (ADR-0267,
//! `docs/superpowers/specs/2026-12-03-session-connect-design.md`).
//!
//! [`SessionConnectRuntime`] is the state machine: the connection graph,
//! queues and loop guard from `muxdock_core::session_connect`, and per tracked
//! session a transcript cursor and a turn phase. Once a second the app hands
//! it a [`SessionSnapshot`] for every tracked session and runs the
//! [`Action`]s it returns: transcript reads in blocking tasks, typing through
//! `write_agent_text`. The runtime never touches `MuxDockApp`, so it is
//! unit-tested with fake snapshots and fake read results.
//!
//! The tick starts no process. Transcript reads happen only as actions: a
//! length probe when a session's transcript binding is first seen or moves,
//! and a read when a session's turn ends (spec 5.1). On SSH a read is one
//! script through the pooled remote shell (ADR-0218).
//!
//! The `impl MuxDockApp` block at the end is the app wiring: snapshots,
//! action execution, the dialog and teardown.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use iced::{Task, window};
use muxdock_core::MutexExt;
use muxdock_core::agent_dock::{ConnectionLine, StatusHint};
use muxdock_core::session_connect::{
    self as core_connect, ConnectError, ConnectionGraph, Lang, LoopGuard,
    MAX_CONNECTIONS_PER_SESSION, NoteKind, OutItem, Outboxes, PeerLabel, SendBlock,
};
use muxdock_core::settings::UiLanguage;
use muxdock_core::tool::ToolKind;
use muxdock_project_proto::api::SessionStatus;
use muxdock_ui::i18n::tr;
use muxdock_ui::{SessionConnectDialogModel, SessionConnectRow};

use crate::relay_transcript::{
    HostTranscriptSource, RelaySource, TranscriptQuery, TranscriptReply, probe_relay_length,
    read_relay_delta,
};
use crate::scheduled_input_runtime::DelayedEnter;
use crate::{CodexBinding, Message, MuxDockApp, config, live_share, session};

/// Most bytes one transcript read takes (spec 5.2); a larger backlog is read
/// in further steps.
pub const READ_CAP: usize = 1024 * 1024;

/// How long an item typed into a session waits for that session to be seen
/// working before the next item may follow (one item per turn, spec 6.2). A
/// turn short enough to fall between two status polls (SSH polls every few
/// seconds) is never seen; after this long the session's transcript is read
/// anyway and the next item goes.
pub const BUSY_WAIT: Duration = Duration::from_secs(15);

/// How long after a failed length probe (not a missing file) it is retried.
pub const PROBE_RETRY: Duration = Duration::from_secs(15);

/// Where a session's transcript is read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TranscriptLocation {
    /// A local file (Claude Code: `~/.claude/projects/<dir>/<id>.jsonl`).
    Local(PathBuf),
    /// A local Codex rollout, looked up by thread id under `codex_dir` when
    /// it is read. The lookup walks Codex's rollout index, so it runs in the
    /// blocking read task, never on the UI thread or per tick.
    LocalCodex {
        codex_dir: PathBuf,
        session_id: String,
    },
    /// A transcript on an SSH host, read through the pooled remote shell.
    Remote {
        host_arg: String,
        port: Option<u16>,
        spec: config::TranscriptSpec,
    },
    /// A relay tab's transcript, read by asking the machine that runs the
    /// Agent over the relay (ADR-0287). Reads name `binding`, so a Host that
    /// moved to another transcript reads nothing. Never read by
    /// [`read_delta`]: the app sends these through `relay_transcript`.
    Relay { binding: String },
}

/// Why a transcript read gave no bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadError {
    /// The transcript does not exist (yet): a fresh session before its first
    /// line, or a rollout not written yet.
    Missing,
    /// Anything else (ssh down, permissions, a malformed reply). The cursor
    /// keeps its place.
    Failed(String),
}

/// Bytes read from a transcript.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeltaRead {
    /// At most [`READ_CAP`] bytes from the requested offset; may end mid-line.
    pub bytes: Vec<u8>,
    /// The file's length when it was read.
    pub file_len: u64,
}

/// What the runtime knows about a session from the moment it was connected:
/// its name base and how an introduction describes it to its peers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionInfo {
    /// The card's project name, with `@<host>` for an SSH session (spec 3.4).
    pub name: String,
    pub tool: ToolKind,
    /// The project name alone.
    pub project: String,
    /// The SSH host without `user@`; `None` for a local session.
    pub host: Option<String>,
}

/// One tracked session as the app sees it on a tick.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionSnapshot {
    pub idx: usize,
    pub tool: ToolKind,
    /// The pane can take input (a running Claude Code or Codex this MuxDock
    /// owns). A tracked session that is not live is removed.
    pub live: bool,
    /// Ready to receive (spec 6.1, `core_connect::is_ready`).
    pub ready: bool,
    /// A turn is running or the Agent waits on a prompt.
    pub working: bool,
    /// Epoch ms of the last human input, 0 = never. A change resets the loop
    /// guard (spec 6.6).
    pub human_input_ms: u64,
    pub location: Option<TranscriptLocation>,
    /// The bound transcript's identity (session or thread id). A change means
    /// `/clear` or `/resume` moved the binding.
    pub binding_key: Option<String>,
}

/// Work the runtime asks the app to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// Measure the transcript; answer with [`SessionConnectRuntime::on_length`].
    ProbeLength {
        idx: usize,
        generation: u64,
        location: TranscriptLocation,
    },
    /// Read from `offset`; answer with [`SessionConnectRuntime::on_delta`].
    ReadDelta {
        idx: usize,
        generation: u64,
        location: TranscriptLocation,
        offset: u64,
    },
    /// Type `text` into session `idx` and submit it. On failure call
    /// [`SessionConnectRuntime::on_delivery_failed`] with `from`.
    Deliver {
        idx: usize,
        text: String,
        /// The sender, when the text is a message from a peer.
        from: Option<usize>,
    },
}

/// Where reading a session's transcript stands.
#[derive(Clone, Debug, Default)]
struct Cursor {
    /// A snapshot of the session has been seen since it was tracked.
    seen: bool,
    binding_key: Option<String>,
    /// The last binding key that was `Some`, so a lost-then-found binding of
    /// the same transcript does not count as a move.
    last_key: Option<String>,
    location: Option<TranscriptLocation>,
    /// Next byte to read; `None` until the length probe answers.
    offset: Option<u64>,
    /// Tags reads; bumped whenever the cursor is reset.
    generation: u64,
    /// A probe or read is in flight.
    inflight: bool,
    /// A turn ended while a read was in flight: read again after it.
    read_again: bool,
    last_probe_at: Option<Instant>,
}

/// Turn tracking for one session.
#[derive(Clone, Debug, Default)]
struct Phase {
    was_working: bool,
    /// When an item was last typed into the session, until it is seen working.
    awaiting_busy_since: Option<Instant>,
    /// The human-input time seen on the last tick; `None` before the first.
    last_human_input_ms: Option<u64>,
    /// When a person last typed into the session, until it is seen working.
    /// A short turn they start can begin and end between two SSH status polls.
    human_turn_since: Option<Instant>,
}

#[derive(Clone, Debug)]
struct Tracked {
    info: SessionInfo,
    cursor: Cursor,
    phase: Phase,
}

/// Session Connect state for the whole app (connections end with `MuxDock`).
///
/// A session is tracked while it has a connection or something queued for it.
#[derive(Debug, Default)]
pub struct SessionConnectRuntime {
    graph: ConnectionGraph,
    outboxes: Outboxes,
    guard: LoopGuard,
    sessions: BTreeMap<usize, Tracked>,
    /// `(sender, target)` pairs whose sender already got a "paused" note in
    /// this pause; cleared on resume and on human input in the sender, so a
    /// paused pair cannot keep two Agents busy with notes.
    paused_noted: BTreeSet<(usize, usize)>,
    next_generation: u64,
}

impl SessionConnectRuntime {
    /// Whether the 1 s tick is needed: a connection exists or something waits.
    #[must_use]
    pub fn has_work(&self) -> bool {
        self.graph.has_any() || !self.sessions.is_empty()
    }

    /// Sessions the app must snapshot on each tick.
    #[must_use]
    pub fn tracked_sessions(&self) -> Vec<usize> {
        self.sessions.keys().copied().collect()
    }

    /// The peers of `idx` with the names `idx` knows them by, in connect order.
    #[must_use]
    pub fn peers_of(&self, idx: usize) -> Vec<(usize, String)> {
        self.graph.peers_of(idx)
    }

    #[must_use]
    pub fn is_connected(&self, a: usize, b: usize) -> bool {
        self.graph.is_connected(a, b)
    }

    #[must_use]
    pub fn is_paused(&self, a: usize, b: usize) -> bool {
        self.guard.is_paused(a, b)
    }

    /// Connect `a` and `b` and queue an introduction of each into the other
    /// (spec 2.3).
    ///
    /// # Errors
    ///
    /// The graph refused: the same session, already connected, or either is
    /// at [`MAX_CONNECTIONS_PER_SESSION`].
    pub fn connect(
        &mut self,
        a: usize,
        a_info: SessionInfo,
        b: usize,
        b_info: SessionInfo,
    ) -> Result<(), ConnectError> {
        self.graph.connect(a, b, &a_info.name, &b_info.name)?;
        self.guard.remove_pair(a, b);
        self.forget_paused_note(a, b);
        self.track(a, a_info);
        self.track(b, b_info);
        // A full queue keeps its items; the user can re-send the introduction.
        let _ = self.outboxes.push(a, OutItem::Intro { peer: b });
        let _ = self.outboxes.push(b, OutItem::Intro { peer: a });
        Ok(())
    }

    /// End the connection of `a` and `b`: drop what is queued between them
    /// and note each sender whose message was dropped (spec 6.2). `false` when
    /// they were not connected.
    pub fn disconnect(&mut self, a: usize, b: usize, lang: Lang) -> bool {
        let a_calls_b = self.graph.name_of(a, b).map(str::to_owned);
        let b_calls_a = self.graph.name_of(b, a).map(str::to_owned);
        if !self.graph.disconnect(a, b) {
            return false;
        }
        let dropped_for_b = self.outboxes.drop_from(a, b);
        let dropped_for_a = self.outboxes.drop_from(b, a);
        self.guard.remove_pair(a, b);
        self.forget_paused_note(a, b);
        if has_message(&dropped_for_b)
            && let Some(name) = a_calls_b
        {
            self.note(a, &NoteKind::Disconnected { name }, lang);
        }
        if has_message(&dropped_for_a)
            && let Some(name) = b_calls_a
        {
            self.note(b, &NoteKind::Disconnected { name }, lang);
        }
        self.forget_idle();
        true
    }

    /// Unpause the connection of `a` and `b` (the user pressed OK).
    pub fn resume(&mut self, a: usize, b: usize) {
        self.guard.resume(a, b);
        self.forget_paused_note(a, b);
    }

    /// Queue the introduction of every peer of `idx` into `idx` again.
    /// Returns how many were queued.
    pub fn resend_intro(&mut self, idx: usize) -> usize {
        self.graph
            .peers_of(idx)
            .into_iter()
            .filter(|&(peer, _)| self.outboxes.push(idx, OutItem::Intro { peer }).is_ok())
            .count()
    }

    /// `idx` closed, exited or was relaunched: end its connections, drop what
    /// is queued for it and from it, and note each live sender whose message
    /// to it was dropped.
    pub fn remove_session(&mut self, idx: usize, lang: Lang) {
        let peers = self.graph.peers_of(idx);
        let seen_as: Vec<(usize, String)> = peers
            .iter()
            .filter_map(|&(peer, _)| {
                self.graph
                    .name_of(peer, idx)
                    .map(|name| (peer, name.to_owned()))
            })
            .collect();
        self.graph.remove_session(idx);
        let dropped = self.outboxes.drop_for(idx);
        for &(peer, _) in &peers {
            self.outboxes.drop_from(idx, peer);
        }
        self.guard.remove_session(idx);
        self.paused_noted
            .retain(|&(sender, target)| sender != idx && target != idx);
        self.sessions.remove(&idx);
        let senders: BTreeSet<usize> = dropped
            .iter()
            .filter_map(|item| match item {
                OutItem::Message { from, .. } => Some(*from),
                OutItem::Intro { .. } | OutItem::Note { .. } => None,
            })
            .collect();
        for sender in senders {
            if !self.sessions.contains_key(&sender) {
                continue;
            }
            if let Some((_, name)) = seen_as.iter().find(|(peer, _)| *peer == sender) {
                let name = name.clone();
                self.note(sender, &NoteKind::Disconnected { name }, lang);
            }
        }
        self.forget_idle();
    }

    /// One pass of the 1 s tick (spec 5.1, 6.1–6.6).
    pub fn tick(&mut self, now: Instant, snapshots: &[SessionSnapshot], lang: Lang) -> Vec<Action> {
        let gone: Vec<usize> = self
            .sessions
            .keys()
            .copied()
            .filter(|&idx| !snapshots.iter().any(|snap| snap.idx == idx && snap.live))
            .collect();
        for idx in gone {
            self.remove_session(idx, lang);
        }
        let mut actions = Vec::new();
        for snap in snapshots {
            if !self.sessions.contains_key(&snap.idx) {
                continue;
            }
            self.observe_human_input(snap, now);
            self.observe_binding(snap, now, &mut actions);
            self.observe_turn(snap, now, &mut actions);
            self.deliver_one(snap, now, lang, &mut actions);
        }
        self.forget_idle();
        actions
    }

    /// The length probe for `idx` answered. A missing file starts at 0 (a
    /// fresh session); a failed probe is retried after [`PROBE_RETRY`].
    pub fn on_length(&mut self, idx: usize, generation: u64, result: Result<u64, ReadError>) {
        let Some(cursor) = self.current_cursor(idx, generation) else {
            return;
        };
        cursor.inflight = false;
        cursor.read_again = false;
        // The probe only runs while the offset is unknown, so a failure
        // leaves it unknown and the next tick retries.
        cursor.offset =
            result.map_or_else(|error| (error == ReadError::Missing).then_some(0), Some);
    }

    /// A read of `idx`'s transcript answered: advance the cursor over the
    /// complete lines and route the send blocks in them (spec 4, 5.2).
    pub fn on_delta(
        &mut self,
        idx: usize,
        generation: u64,
        result: Result<DeltaRead, ReadError>,
        lang: Lang,
    ) -> Vec<Action> {
        let Some(tool) = self.sessions.get(&idx).map(|tracked| tracked.info.tool) else {
            return Vec::new();
        };
        let Some(cursor) = self.current_cursor(idx, generation) else {
            return Vec::new();
        };
        cursor.inflight = false;
        let again = std::mem::take(&mut cursor.read_again);
        let Some(offset) = cursor.offset else {
            return Vec::new();
        };
        let mut actions = Vec::new();
        let Ok(read) = result else {
            if again {
                Self::request_read(idx, cursor, &mut actions);
            }
            return actions;
        };
        if read.file_len < offset {
            // Truncated or replaced: start over at its end, never replay.
            cursor.offset = Some(read.file_len);
            return actions;
        }
        let complete = core_connect::complete_prefix(&read.bytes);
        let full = read.bytes.len() >= READ_CAP;
        // A single line longer than the cap would stall the cursor; skip the
        // chunk. Its tail then reads as a malformed line and is ignored.
        let advance = if complete == 0 && full {
            read.bytes.len()
        } else {
            complete
        };
        cursor.offset = Some(offset + advance as u64);
        if full || again {
            Self::request_read(idx, cursor, &mut actions);
        }
        for text in core_connect::assistant_texts(tool, &read.bytes[..complete]) {
            for block in core_connect::parse_send_blocks(&text) {
                self.route_block(idx, block, lang);
            }
        }
        actions
    }

    /// Typing an item into `idx` failed; tell the sender of a message.
    pub fn on_delivery_failed(&mut self, idx: usize, from: Option<usize>, lang: Lang) {
        let Some(from) = from else {
            return;
        };
        if !self.sessions.contains_key(&from) {
            return;
        }
        if let Some(name) = self.graph.name_of(from, idx).map(str::to_owned) {
            self.note(from, &NoteKind::Disconnected { name }, lang);
        }
    }

    /// What `idx`'s Agent Dock card shows; `None` without connections.
    #[must_use]
    pub fn card_line(&self, idx: usize) -> Option<ConnectionLine> {
        let peers = self.graph.peers_of(idx);
        if peers.is_empty() {
            return None;
        }
        let paused = peers
            .iter()
            .filter(|&&(peer, _)| self.guard.is_paused(idx, peer))
            .map(|(_, name)| name.clone())
            .collect();
        Some(ConnectionLine {
            peers: peers.into_iter().map(|(_, name)| name).collect(),
            waiting: self.outboxes.len(idx),
            paused,
        })
    }

    fn track(&mut self, idx: usize, info: SessionInfo) {
        match self.sessions.get_mut(&idx) {
            Some(tracked) => tracked.info = info,
            None => {
                self.sessions.insert(
                    idx,
                    Tracked {
                        info,
                        cursor: Cursor::default(),
                        phase: Phase::default(),
                    },
                );
            }
        }
    }

    /// Stop tracking sessions with no connection and nothing queued.
    fn forget_idle(&mut self) {
        let graph = &self.graph;
        let outboxes = &self.outboxes;
        self.sessions
            .retain(|&idx, _| !graph.peers_of(idx).is_empty() || outboxes.len(idx) > 0);
    }

    fn forget_paused_note(&mut self, a: usize, b: usize) {
        self.paused_noted.remove(&(a, b));
        self.paused_noted.remove(&(b, a));
    }

    fn current_cursor(&mut self, idx: usize, generation: u64) -> Option<&mut Cursor> {
        self.sessions
            .get_mut(&idx)
            .map(|tracked| &mut tracked.cursor)
            .filter(|cursor| cursor.generation == generation)
    }

    fn observe_human_input(&mut self, snap: &SessionSnapshot, now: Instant) {
        let Some(tracked) = self.sessions.get_mut(&snap.idx) else {
            return;
        };
        let previous = tracked
            .phase
            .last_human_input_ms
            .replace(snap.human_input_ms);
        if previous.is_some_and(|previous| previous != snap.human_input_ms) {
            tracked.phase.human_turn_since = Some(now);
            self.guard.note_human_input(snap.idx);
            self.paused_noted.retain(|&(sender, _)| sender != snap.idx);
        }
    }

    /// Follow the transcript binding: a new or moved binding starts at the
    /// file's current length (probe); a move re-introduces the peers, because
    /// the Agent's context changed (spec 5.2).
    fn observe_binding(&mut self, snap: &SessionSnapshot, now: Instant, actions: &mut Vec<Action>) {
        let Some(tracked) = self.sessions.get_mut(&snap.idx) else {
            return;
        };
        let cursor = &mut tracked.cursor;
        let mut reintroduce = false;
        if !cursor.seen
            || cursor.binding_key != snap.binding_key
            || cursor.location != snap.location
        {
            let mut last_key = cursor.last_key.take();
            if let Some(key) = &snap.binding_key {
                reintroduce = last_key.as_ref().is_some_and(|last| last != key);
                last_key = Some(key.clone());
            }
            self.next_generation += 1;
            *cursor = Cursor {
                seen: true,
                binding_key: snap.binding_key.clone(),
                last_key,
                location: snap.location.clone(),
                generation: self.next_generation,
                ..Cursor::default()
            };
        }
        if cursor.offset.is_none()
            && !cursor.inflight
            && cursor
                .last_probe_at
                .is_none_or(|at| now.saturating_duration_since(at) >= PROBE_RETRY)
            && let Some(location) = cursor.location.clone()
        {
            cursor.inflight = true;
            cursor.last_probe_at = Some(now);
            actions.push(Action::ProbeLength {
                idx: snap.idx,
                generation: cursor.generation,
                location,
            });
        }
        if reintroduce {
            self.resend_intro(snap.idx);
        }
    }

    /// A ready session that was working has ended its turn: read what it
    /// wrote (spec 5.1). So has one that never showed working within
    /// [`BUSY_WAIT`] after an item was typed into it, or after a person typed
    /// into it: the first SSH live test (2026-12-03) lost a block from a 3 s
    /// turn that started and ended between two status polls.
    fn observe_turn(&mut self, snap: &SessionSnapshot, now: Instant, actions: &mut Vec<Action>) {
        let Some(tracked) = self.sessions.get_mut(&snap.idx) else {
            return;
        };
        let phase = &mut tracked.phase;
        if snap.working {
            phase.was_working = true;
            phase.awaiting_busy_since = None;
            phase.human_turn_since = None;
            return;
        }
        if !snap.ready {
            return;
        }
        let waited = |since: Option<Instant>| {
            since.is_some_and(|since| now.saturating_duration_since(since) >= BUSY_WAIT)
        };
        let unseen_turn = waited(phase.awaiting_busy_since);
        let unseen_human_turn = waited(phase.human_turn_since);
        if phase.was_working || unseen_turn || unseen_human_turn {
            phase.was_working = false;
            if unseen_turn {
                phase.awaiting_busy_since = None;
            }
            if unseen_human_turn {
                phase.human_turn_since = None;
            }
            Self::request_read(snap.idx, &mut tracked.cursor, actions);
        }
    }

    fn request_read(idx: usize, cursor: &mut Cursor, actions: &mut Vec<Action>) {
        let (Some(offset), Some(location)) = (cursor.offset, cursor.location.as_ref()) else {
            return;
        };
        if cursor.inflight {
            cursor.read_again = true;
            return;
        }
        cursor.inflight = true;
        actions.push(Action::ReadDelta {
            idx,
            generation: cursor.generation,
            location: location.clone(),
            offset,
        });
    }

    /// Type at most one queued item into a ready session (spec 6.1, 6.2).
    fn deliver_one(
        &mut self,
        snap: &SessionSnapshot,
        now: Instant,
        lang: Lang,
        actions: &mut Vec<Action>,
    ) {
        if !snap.ready
            || self
                .sessions
                .get(&snap.idx)
                .is_none_or(|tracked| tracked.phase.awaiting_busy_since.is_some())
        {
            return;
        }
        while let Some(item) = self.outboxes.pop(snap.idx) {
            let Some((text, from)) = self.format_item(snap.idx, item, lang) else {
                continue;
            };
            if let Some(from) = from {
                self.guard.record_delivery(from, snap.idx);
            }
            if let Some(tracked) = self.sessions.get_mut(&snap.idx) {
                tracked.phase.awaiting_busy_since = Some(now);
            }
            actions.push(Action::Deliver {
                idx: snap.idx,
                text,
                from,
            });
            return;
        }
    }

    /// The text typed for `item` into `target`, with the sender of a message.
    /// `None` for an introduction of a peer that is no longer connected.
    fn format_item(
        &self,
        target: usize,
        item: OutItem,
        lang: Lang,
    ) -> Option<(String, Option<usize>)> {
        match item {
            OutItem::Intro { peer } => {
                let name = self.graph.name_of(target, peer)?.to_owned();
                let info = self.sessions.get(&peer).map(|tracked| &tracked.info);
                let label = PeerLabel {
                    name,
                    agent: info
                        .map_or_else(String::new, |info| info.tool.display_name().to_owned()),
                    location: info.map_or_else(String::new, |info| location_text(lang, info)),
                };
                Some((core_connect::intro_text(lang, &label), None))
            }
            OutItem::Message {
                from,
                from_name,
                body,
            } => Some((
                core_connect::message_text(lang, &from_name, &body),
                Some(from),
            )),
            OutItem::Note { text } => Some((text, None)),
        }
    }

    /// Queue one send block from `sender` for its peer, or a note back to the
    /// sender saying why not (spec 2.5).
    fn route_block(&mut self, sender: usize, block: SendBlock, lang: Lang) {
        match block.problem {
            Some(core_connect::BlockProblem::Empty) => {
                self.note(sender, &NoteKind::Empty, lang);
                return;
            }
            Some(core_connect::BlockProblem::TooLong) => {
                self.note(sender, &NoteKind::TooLong, lang);
                return;
            }
            None => {}
        }
        let Some(target) = self.graph.resolve(sender, &block.to) else {
            let connected = self
                .graph
                .peers_of(sender)
                .into_iter()
                .map(|(_, name)| name)
                .collect();
            self.note(
                sender,
                &NoteKind::UnknownName {
                    name: block.to,
                    connected,
                },
                lang,
            );
            return;
        };
        let target_name = self
            .graph
            .name_of(sender, target)
            .unwrap_or_default()
            .to_owned();
        if self.guard.is_paused(sender, target) {
            if self.paused_noted.insert((sender, target)) {
                self.note(sender, &NoteKind::Paused { name: target_name }, lang);
            }
            return;
        }
        let from_name = self
            .graph
            .name_of(target, sender)
            .unwrap_or_default()
            .to_owned();
        let message = OutItem::Message {
            from: sender,
            from_name,
            body: block.body,
        };
        if self.outboxes.push(target, message).is_err() {
            self.note(sender, &NoteKind::QueueFull { name: target_name }, lang);
        }
    }

    /// Queue a note for `target`, unless the same note already waits there or
    /// the queue is full.
    fn note(&mut self, target: usize, kind: &NoteKind, lang: Lang) {
        let text = core_connect::note_text(lang, kind);
        if self
            .outboxes
            .queued(target)
            .any(|item| matches!(item, OutItem::Note { text: queued } if *queued == text))
        {
            return;
        }
        let _ = self.outboxes.push(target, OutItem::Note { text });
    }
}

fn has_message(items: &[OutItem]) -> bool {
    items
        .iter()
        .any(|item| matches!(item, OutItem::Message { .. }))
}

/// Where a peer runs, for its introduction (spec 2.3).
fn location_text(lang: Lang, info: &SessionInfo) -> String {
    let project = info.project.trim();
    match (lang, info.host.as_deref(), project.is_empty()) {
        (Lang::En, Some(host), false) => format!("project {project} on {host}"),
        (Lang::En, Some(host), true) => format!("on {host}"),
        (Lang::En, None, false) => format!("project {project} (local)"),
        (Lang::En, None, true) => "local".to_owned(),
        (Lang::ZhHans, Some(host), false) => format!("{host} 上的项目 {project}"),
        (Lang::ZhHans, Some(host), true) => format!("在 {host} 上"),
        (Lang::ZhHans, None, false) => format!("本地项目 {project}"),
        (Lang::ZhHans, None, true) => "本地".to_owned(),
    }
}

/// The texts' language: the app's UI language.
pub fn connect_lang() -> Lang {
    match muxdock_ui::i18n::language() {
        UiLanguage::English => Lang::En,
        UiLanguage::SimplifiedChinese => Lang::ZhHans,
    }
}

// ---------------------------------------------------------------------------
// Blocking transcript reads (run in `spawn_blocking`)
// ---------------------------------------------------------------------------

/// The transcript's current length.
pub fn probe_length(location: &TranscriptLocation) -> Result<u64, ReadError> {
    read_range(location, 0, 0).map(|read| read.file_len)
}

/// At most [`READ_CAP`] bytes of the transcript from `offset`.
pub fn read_delta(location: &TranscriptLocation, offset: u64) -> Result<DeltaRead, ReadError> {
    read_range(location, offset, READ_CAP)
}

pub fn read_range(
    location: &TranscriptLocation,
    offset: u64,
    cap: usize,
) -> Result<DeltaRead, ReadError> {
    match location {
        TranscriptLocation::Local(path) => read_local(path, offset, cap),
        TranscriptLocation::LocalCodex {
            codex_dir,
            session_id,
        } => {
            let path =
                muxdock_core::project_view::codex::find_session_file_by_id(codex_dir, session_id)
                    .ok_or(ReadError::Missing)?;
            read_local(&path, offset, cap)
        }
        TranscriptLocation::Relay { .. } => Err(ReadError::Failed(
            "relay transcripts are read over the relay".into(),
        )),
        TranscriptLocation::Remote {
            host_arg,
            port,
            spec,
        } => config::remote_transcript_delta(host_arg, *port, spec, offset, cap)
            .map(|delta| DeltaRead {
                bytes: delta.bytes,
                file_len: delta.file_len,
            })
            .map_err(|error| {
                if error == config::TRANSCRIPT_MISSING_ERROR {
                    ReadError::Missing
                } else {
                    ReadError::Failed(error)
                }
            }),
    }
}

fn read_local(path: &std::path::Path, offset: u64, cap: usize) -> Result<DeltaRead, ReadError> {
    core_connect::read_local_delta(path, offset, cap)
        .map(|delta| DeltaRead {
            bytes: delta.bytes,
            file_len: delta.file_len,
        })
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                ReadError::Missing
            } else {
                ReadError::Failed(error.to_string())
            }
        })
}

// ---------------------------------------------------------------------------
// App wiring
// ---------------------------------------------------------------------------

const ONLY_AGENTS: &str = "Only Claude Code and Codex sessions can be connected";
const NO_TRANSCRIPT: &str = "MuxDock has not found this session's transcript yet";
const CANT_TAKE_INPUT: &str = "This session can't take input";
const LIMIT_REACHED: &str = "Connection limit reached";
const LIVE_SHARE_ENDED: &str = "This Live Share has ended";
const RELAY_RECONNECTING: &str = "The relay is reconnecting";
const HOST_TOO_OLD: &str = "The Host needs a newer MuxDock for Session Connect";
const TAKE_CONTROL: &str = "Take control of this tab to connect it";
const SHARED_SESSION_NOT_RUNNING: &str = "The shared session is not running";
const RELAY_GONE: &str = "the relay tab is gone";

/// `project`'s session as the Host last reported it: its status, and
/// whether it is still this tab's run.
fn project_session(
    project: &crate::shared_project_connection::ProjectTerminal,
) -> Option<(SessionStatus, bool)> {
    project
        .connection
        .snapshot()
        .sessions
        .iter()
        .find(|shared| shared.session_id == project.session_id())
        .map(|shared| (shared.status, shared.run_id == project.run_id()))
}

/// The open Session Connect dialog (spec 2.1).
pub struct SessionConnectDialogState {
    pub window: window::Id,
    /// The session being connected ("A").
    pub session_idx: usize,
    pub checked: BTreeSet<usize>,
    /// The peers connected when the dialog opened; OK applies the difference.
    pub initial: BTreeSet<usize>,
    /// Rebuilt on every change and tick, because the view borrows it.
    pub model: SessionConnectDialogModel,
}

/// The host part of an ssh `host_arg` (`carol@vega` -> `vega`), as the card
/// header shows it.
fn ssh_display_host(host_arg: &str) -> &str {
    let host = host_arg.trim();
    host.rsplit_once('@').map_or(host, |(_, host)| host)
}

impl MuxDockApp {
    /// Whether Session Connect may track and type into `session`: a Claude
    /// Code or Codex session this MuxDock runs itself (not a joined Live
    /// Share) that can take scheduled input (spec 3.2).
    fn session_connect_live(session: &session::TerminalSession) -> bool {
        if session.is_relay() {
            return Self::session_connect_relay_live(session);
        }
        matches!(session.tool, ToolKind::ClaudeCode | ToolKind::Codex)
            && Self::schedule_unavailable_reason(session).is_none()
    }

    /// A relay tab Session Connect may keep following: a Claude Code or
    /// Codex tab whose Live Share has not ended, or whose shared session is
    /// still this tab's run (ADR-0287). A reconnecting relay, or a
    /// shared-project tab without control, stays live; delivery waits
    /// ([`Self::relay_can_type`]).
    fn session_connect_relay_live(session: &session::TerminalSession) -> bool {
        if !matches!(session.tool, ToolKind::ClaudeCode | ToolKind::Codex)
            || session.exit_state.is_some()
        {
            return false;
        }
        if let Some(join) = &session.join_share {
            return !matches!(join.phase(), live_share::JoinSharePhase::Ended(_));
        }
        session
            .project_share
            .as_ref()
            .and_then(project_session)
            .is_some_and(|(status, current)| {
                current && matches!(status, SessionStatus::Starting | SessionStatus::Running)
            })
    }

    /// A relay tab can take typed text now: its Live Share is active, or its
    /// shared session runs and this tab holds control.
    fn relay_can_type(session: &session::TerminalSession) -> bool {
        if let Some(join) = &session.join_share {
            return join.phase() == live_share::JoinSharePhase::Active;
        }
        session.project_share.as_ref().is_some_and(|project| {
            project.can_input()
                && project_session(project)
                    .is_some_and(|(status, current)| current && status == SessionStatus::Running)
        })
    }

    /// Where `session`'s transcript requests go, if it is a relay tab whose
    /// Host can answer them.
    pub(crate) fn relay_source(session: &session::TerminalSession) -> Option<RelaySource> {
        if let Some(join) = &session.join_share {
            return Some(RelaySource::LiveShare(join.clone()));
        }
        let project = session.project_share.as_ref()?;
        project
            .connection
            .transcript_read_supported()
            .then(|| RelaySource::Project {
                connection: Arc::clone(&project.connection),
                session_id: project.session_id().to_owned(),
                run_id: project.run_id().to_owned(),
            })
    }

    /// The Codex thread the card is bound to: the locked id, else the
    /// candidate the last dock poll found.
    fn session_connect_codex_thread(&self, idx: usize) -> Option<String> {
        self.dock_polling
            .codex_bindings
            .get(&idx)
            .and_then(CodexBinding::locked_id)
            .map(str::to_owned)
            .or_else(|| {
                self.dock_polling
                    .stats
                    .get(&idx)
                    .and_then(|stats| stats.codex_candidate.as_ref())
                    .map(|candidate| candidate.session_id.clone())
            })
    }

    /// The bound transcript of `session`: its identity (the binding key) and
    /// where to read it. `(None, None)` until the card has a binding, and for
    /// WSL and other targets.
    fn session_connect_transcript(
        &self,
        idx: usize,
        session: &session::TerminalSession,
    ) -> (Option<String>, Option<TranscriptLocation>) {
        if session.is_relay() {
            let binding = self
                .session_connect_relay
                .view(idx, session.started_at, Instant::now())
                .binding;
            let location = binding
                .clone()
                .map(|binding| TranscriptLocation::Relay { binding });
            return (binding, location);
        }
        match (&session.dock_target, session.tool) {
            (session::DockTarget::Local, ToolKind::ClaudeCode) => {
                let Some(id) = self.live_session_id(session) else {
                    return (None, None);
                };
                // The expected path, before Claude writes its first line too,
                // so a fresh session can be connected (a missing file reads as
                // empty).
                let location = dirs::home_dir().map(|home| {
                    TranscriptLocation::Local(
                        home.join(".claude")
                            .join("projects")
                            .join(muxdock_core::project_view::encode_project_path(
                                &session.cwd,
                            ))
                            .join(format!("{id}.jsonl")),
                    )
                });
                (Some(id), location)
            }
            (session::DockTarget::Local, ToolKind::Codex) => {
                let Some(id) = self.session_connect_codex_thread(idx) else {
                    return (None, None);
                };
                let location =
                    crate::resolved_codex_dir().map(|codex_dir| TranscriptLocation::LocalCodex {
                        codex_dir,
                        session_id: id.clone(),
                    });
                (Some(id), location)
            }
            (
                session::DockTarget::Ssh {
                    host_arg,
                    port,
                    project_path,
                },
                ToolKind::ClaudeCode,
            ) => {
                let Some(id) = self.dock_polling.remote_session_ids.get(&idx).cloned() else {
                    return (None, None);
                };
                let spec = config::TranscriptSpec::Claude {
                    project_path: project_path.clone(),
                    session_id: id.clone(),
                };
                let location = TranscriptLocation::Remote {
                    host_arg: host_arg.clone(),
                    port: *port,
                    spec,
                };
                (Some(id), Some(location))
            }
            (session::DockTarget::Ssh { host_arg, port, .. }, ToolKind::Codex) => {
                let Some(id) = self.session_connect_codex_thread(idx) else {
                    return (None, None);
                };
                let spec = config::TranscriptSpec::Codex {
                    session_id: id.clone(),
                };
                let location = TranscriptLocation::Remote {
                    host_arg: host_arg.clone(),
                    port: *port,
                    spec,
                };
                (Some(id), Some(location))
            }
            _ => (None, None),
        }
    }

    /// How Session Connect names and describes `session` (spec 3.4): the
    /// project name its card header shows, plus `@<host>` over SSH.
    pub(crate) fn session_connect_info(
        &self,
        idx: usize,
        session: &session::TerminalSession,
    ) -> SessionInfo {
        if let Some(info) = Self::relay_session_info(session) {
            return info;
        }
        let (path, host) = match &session.dock_target {
            session::DockTarget::Ssh {
                host_arg,
                project_path,
                ..
            } => (
                project_path.as_str(),
                Some(ssh_display_host(host_arg).to_owned()),
            ),
            _ => (session.cwd.as_str(), None),
        };
        let project = self
            .dock_polling
            .stats
            .get(&idx)
            .and_then(|stats| stats.git.as_ref())
            .and_then(|git| git.worktree.as_ref())
            .map(|worktree| worktree.repo.clone())
            .filter(|repo| !repo.trim().is_empty())
            .unwrap_or_else(|| muxdock_core::project_view::last_path_segment(path).to_owned());
        let project = if project.trim().is_empty() {
            Self::session_label(session)
        } else {
            project
        };
        let name = host
            .as_deref()
            .map_or_else(|| project.clone(), |host| format!("{project}@{host}"));
        SessionInfo {
            name,
            tool: session.tool,
            project,
            host,
        }
    }

    /// A relay tab's name (spec 2.3): the Host's project and label for a
    /// Live Share, the session title and the project's label for a shared
    /// project.
    fn relay_session_info(session: &session::TerminalSession) -> Option<SessionInfo> {
        let (project, host) = if let Some(join) = &session.join_share {
            let metadata = join.display().metadata;
            (
                muxdock_core::project_view::last_path_segment(&metadata.project_path).to_owned(),
                metadata.host_label,
            )
        } else {
            let project = session.project_share.as_ref()?;
            (
                Self::session_label(session),
                project.connection.recent.label.clone(),
            )
        };
        let project = if project.trim().is_empty() {
            Self::session_label(session)
        } else {
            project
        };
        let host = Some(host.trim().to_owned()).filter(|host| !host.is_empty());
        let name = host
            .as_deref()
            .map_or_else(|| project.clone(), |host| format!("{project}@{host}"));
        Some(SessionInfo {
            name,
            tool: session.tool,
            project,
            host,
        })
    }

    fn session_connect_snapshot(&self, idx: usize, now_ms: u64) -> Option<SessionSnapshot> {
        let session = self.sessions.get(idx)?.as_ref()?;
        if session.is_relay() {
            return Some(self.relay_connect_snapshot(idx, session, now_ms));
        }
        let live = Self::session_connect_live(session);
        let hint = self.status_hint_for(idx, session);
        let codex_busy = session.tool == ToolKind::Codex
            && muxdock_core::agent_dock::capacity_retry::codex_turn_in_progress(
                &session.screen.lock_or_recover(),
            );
        let working = matches!(hint, Some(StatusHint::Running | StatusHint::Waiting)) || codex_busy;
        let ready = core_connect::is_ready(
            session.tool,
            hint,
            codex_busy,
            session.activity.ms_since_human_input(now_ms),
            live,
        );
        let (binding_key, location) = if live {
            self.session_connect_transcript(idx, session)
        } else {
            (None, None)
        };
        Some(SessionSnapshot {
            idx,
            tool: session.tool,
            live,
            ready,
            working,
            human_input_ms: session.activity.last_human_input_ms(),
            location,
            binding_key,
        })
    }

    /// A relay tab as the runtime sees it (spec 3.1): status and binding
    /// from its Host's last answer; a Codex tab whose Host reports no status
    /// falls back to its own copy of the title.
    fn relay_connect_snapshot(
        &self,
        idx: usize,
        session: &session::TerminalSession,
        now_ms: u64,
    ) -> SessionSnapshot {
        let live = Self::session_connect_relay_live(session);
        let view = self
            .session_connect_relay
            .view(idx, session.started_at, Instant::now());
        let hint = view.status.or_else(|| {
            (session.tool == ToolKind::Codex && view.answered)
                .then(|| self.status_hint_for(idx, session))
                .flatten()
        });
        let codex_busy = session.tool == ToolKind::Codex
            && muxdock_core::agent_dock::capacity_retry::codex_turn_in_progress(
                &session.screen.lock_or_recover(),
            );
        let working = matches!(hint, Some(StatusHint::Running | StatusHint::Waiting)) || codex_busy;
        let quiet_ms = match (
            session.activity.ms_since_human_input(now_ms),
            view.input_idle_ms,
        ) {
            (Some(here), Some(there)) => Some(here.min(there)),
            (here, there) => here.or(there),
        };
        let ready = core_connect::is_ready(
            session.tool,
            hint,
            codex_busy,
            quiet_ms,
            live && Self::relay_can_type(session),
        );
        let location = view
            .binding
            .clone()
            .map(|binding| TranscriptLocation::Relay { binding });
        SessionSnapshot {
            idx,
            tool: session.tool,
            live,
            ready,
            working,
            human_input_ms: session.activity.last_human_input_ms(),
            location,
            binding_key: view.binding,
        }
    }

    /// Relay tabs whose Host status Session Connect needs: the tracked ones,
    /// and while the dialog is open every relay Agent tab (its rows).
    fn relay_status_targets(&self) -> Vec<usize> {
        let tracked = self.session_connect.tracked_sessions();
        let dialog_open = self.session_connect_dialog.is_some();
        self.sessions
            .iter()
            .enumerate()
            .filter_map(|(idx, slot)| slot.as_ref().map(|session| (idx, session)))
            .filter(|&(idx, session)| {
                Self::session_connect_relay_live(session) && (dialog_open || tracked.contains(&idx))
            })
            .map(|(idx, _)| idx)
            .collect()
    }

    /// Ask the due relay tabs for their status (spec 3).
    fn poll_relay_statuses(&mut self) -> Vec<Task<Message>> {
        let now = Instant::now();
        let targets = self.relay_status_targets();
        self.session_connect_relay
            .retain(|idx| targets.contains(&idx));
        let mut tasks = Vec::new();
        for idx in targets {
            let Some(session) = self.sessions.get(idx).and_then(Option::as_ref) else {
                continue;
            };
            let Some(source) = Self::relay_source(session) else {
                continue;
            };
            let started_at = session.started_at;
            if !self.session_connect_relay.take_due(idx, started_at, now) {
                continue;
            }
            tasks.push(Task::perform(
                async move { source.request(TranscriptQuery::status()).await },
                move |result| Message::SessionConnectRelayStatus {
                    idx,
                    started_at,
                    result,
                },
            ));
        }
        tasks
    }

    pub(crate) fn session_connect_relay_status(
        &mut self,
        idx: usize,
        started_at: std::time::SystemTime,
        result: Result<TranscriptReply, String>,
    ) {
        self.session_connect_relay
            .record(idx, started_at, Instant::now(), result);
        self.refresh_session_connect_views();
    }

    /// The 1 s Session Connect tick: snapshot the tracked sessions and run
    /// what the runtime asks for. Starts no process itself.
    pub(crate) fn session_connect_tick(&mut self) -> Task<Message> {
        let now_ms = u64::try_from(config::epoch_ms()).unwrap_or(0);
        let snapshots: Vec<SessionSnapshot> = self
            .session_connect
            .tracked_sessions()
            .into_iter()
            .filter_map(|idx| self.session_connect_snapshot(idx, now_ms))
            .collect();
        let actions = self
            .session_connect
            .tick(Instant::now(), &snapshots, connect_lang());
        let mut tasks = self.poll_relay_statuses();
        tasks.push(self.run_session_connect_actions(actions));
        self.refresh_session_connect_views();
        Task::batch(tasks)
    }

    pub(crate) fn session_connect_length(
        &mut self,
        idx: usize,
        generation: u64,
        result: Result<u64, ReadError>,
    ) {
        self.session_connect.on_length(idx, generation, result);
    }

    pub(crate) fn session_connect_delta(
        &mut self,
        idx: usize,
        generation: u64,
        result: Result<DeltaRead, ReadError>,
    ) -> Task<Message> {
        let actions = self
            .session_connect
            .on_delta(idx, generation, result, connect_lang());
        let task = self.run_session_connect_actions(actions);
        self.refresh_session_connect_views();
        task
    }

    fn run_session_connect_actions(&mut self, actions: Vec<Action>) -> Task<Message> {
        let mut tasks = Vec::new();
        for action in actions {
            match action {
                Action::ProbeLength {
                    idx,
                    generation,
                    location: TranscriptLocation::Relay { binding },
                } => {
                    let source = self.relay_source_at(idx);
                    tasks.push(Task::perform(
                        async move {
                            let Some(source) = source else {
                                return Err(ReadError::Failed(RELAY_GONE.into()));
                            };
                            probe_relay_length(&binding, |query| source.request(query)).await
                        },
                        move |result| Message::SessionConnectLength {
                            idx,
                            generation,
                            result,
                        },
                    ));
                }
                Action::ReadDelta {
                    idx,
                    generation,
                    location: TranscriptLocation::Relay { binding },
                    offset,
                } => {
                    let source = self.relay_source_at(idx);
                    tasks.push(Task::perform(
                        async move {
                            let Some(source) = source else {
                                return Err(ReadError::Failed(RELAY_GONE.into()));
                            };
                            let chunk = source.chunk_bytes();
                            read_relay_delta(&binding, offset, chunk, |query| source.request(query))
                                .await
                        },
                        move |result| Message::SessionConnectDelta {
                            idx,
                            generation,
                            result,
                        },
                    ));
                }
                Action::ProbeLength {
                    idx,
                    generation,
                    location,
                } => tasks.push(Task::perform(
                    async move {
                        tokio::task::spawn_blocking(move || probe_length(&location))
                            .await
                            .unwrap_or_else(|error| {
                                Err(ReadError::Failed(format!(
                                    "transcript probe worker failed: {error}"
                                )))
                            })
                    },
                    move |result| Message::SessionConnectLength {
                        idx,
                        generation,
                        result,
                    },
                )),
                Action::ReadDelta {
                    idx,
                    generation,
                    location,
                    offset,
                } => tasks.push(Task::perform(
                    async move {
                        tokio::task::spawn_blocking(move || read_delta(&location, offset))
                            .await
                            .unwrap_or_else(|error| {
                                Err(ReadError::Failed(format!(
                                    "transcript read worker failed: {error}"
                                )))
                            })
                    },
                    move |result| Message::SessionConnectDelta {
                        idx,
                        generation,
                        result,
                    },
                )),
                Action::Deliver { idx, text, from } => {
                    // Text now, Enter as its own write a moment later (spec 6.3).
                    match self.type_agent_text(idx, &text, true) {
                        Ok(enter) => tasks.extend(enter.map(DelayedEnter::task)),
                        Err(_) => {
                            self.session_connect
                                .on_delivery_failed(idx, from, connect_lang());
                        }
                    }
                }
            }
        }
        Task::batch(tasks)
    }

    fn relay_source_at(&self, idx: usize) -> Option<RelaySource> {
        self.sessions
            .get(idx)
            .and_then(Option::as_ref)
            .and_then(Self::relay_source)
    }

    /// Open the dialog for `session_idx` (terminal menu, card menu, card line).
    pub(crate) fn open_session_connect(
        &mut self,
        window: window::Id,
        session_idx: usize,
    ) -> Task<Message> {
        self.dismiss_visible_context_menu_for_session(session_idx);
        let Some(session) = self.sessions.get(session_idx).and_then(Option::as_ref) else {
            self.flash("session not available");
            return Task::none();
        };
        if !matches!(session.tool, ToolKind::ClaudeCode | ToolKind::Codex) {
            self.flash(ONLY_AGENTS);
            return Task::none();
        }
        self.session_actions = None;
        self.migration_transfer = None;
        self.palette = None;
        let initial: BTreeSet<usize> = self
            .session_connect
            .peers_of(session_idx)
            .into_iter()
            .map(|(peer, _)| peer)
            .collect();
        self.session_connect_dialog = Some(SessionConnectDialogState {
            window,
            session_idx,
            checked: initial.clone(),
            initial,
            model: SessionConnectDialogModel::default(),
        });
        self.refresh_session_connect_views();
        Task::none()
    }

    /// Why `session` can't be connected (spec 3.2), or `None`.
    fn session_connect_unavailable(
        &self,
        idx: usize,
        session: &session::TerminalSession,
    ) -> Option<&'static str> {
        if !matches!(session.tool, ToolKind::ClaudeCode | ToolKind::Codex) {
            Some(ONLY_AGENTS)
        } else if session.is_relay() {
            self.relay_unavailable(idx, session)
        } else if matches!(session.dock_target, session::DockTarget::Wsl { .. }) {
            Some("WSL sessions can't be connected yet")
        } else if !Self::session_connect_live(session) {
            Some(CANT_TAKE_INPUT)
        } else if self.session_connect_transcript(idx, session).0.is_none() {
            Some(NO_TRANSCRIPT)
        } else {
            None
        }
    }

    /// Why relay tab `session` can't be connected now (spec 2), or `None`.
    fn relay_unavailable(
        &self,
        idx: usize,
        session: &session::TerminalSession,
    ) -> Option<&'static str> {
        if let Some(join) = &session.join_share {
            match join.phase() {
                live_share::JoinSharePhase::Ended(_) => return Some(LIVE_SHARE_ENDED),
                live_share::JoinSharePhase::Reconnecting { .. } => {
                    return Some(RELAY_RECONNECTING);
                }
                live_share::JoinSharePhase::Active => {}
            }
        } else if let Some(project) = &session.project_share {
            if !project.connection.transcript_read_supported() {
                return Some(HOST_TOO_OLD);
            }
            if !Self::session_connect_relay_live(session) || !Self::relay_can_type(session) {
                let running = project_session(project)
                    .is_some_and(|(status, current)| current && status == SessionStatus::Running);
                return Some(if running {
                    TAKE_CONTROL
                } else {
                    SHARED_SESSION_NOT_RUNNING
                });
            }
        }
        if session.exit_state.is_some() {
            return Some(CANT_TAKE_INPUT);
        }
        self.session_connect_transcript(idx, session)
            .0
            .is_none()
            .then_some(NO_TRANSCRIPT)
    }

    fn session_connect_dialog_model(
        &self,
        dialog: &SessionConnectDialogState,
    ) -> SessionConnectDialogModel {
        let opener = dialog.session_idx;
        let Some(opener_session) = self.sessions.get(opener).and_then(Option::as_ref) else {
            return SessionConnectDialogModel::default();
        };
        let sender_note = if opener_session.is_relay() {
            self.relay_unavailable(opener, opener_session)
                .map(|reason| tr(reason).to_owned())
        } else if !Self::session_connect_live(opener_session) {
            Some(tr(CANT_TAKE_INPUT).to_owned())
        } else if self
            .session_connect_transcript(opener, opener_session)
            .0
            .is_none()
        {
            Some(tr("This session can't send: MuxDock has not found its transcript yet").to_owned())
        } else {
            None
        };
        let opener_full = dialog.checked.len() >= MAX_CONNECTIONS_PER_SESSION;
        let rows = self
            .sessions
            .iter()
            .enumerate()
            .filter_map(|(idx, slot)| slot.as_ref().map(|session| (idx, session)))
            .filter(|&(idx, session)| idx != opener && session.tool != ToolKind::Shell)
            .map(|(idx, session)| {
                let info = self.session_connect_info(idx, session);
                let connected = self.session_connect.is_connected(opener, idx);
                let checked = dialog.checked.contains(&idx);
                // A connected row stays enabled so it can be unchecked.
                let reason = if connected {
                    None
                } else {
                    self.session_connect_unavailable(idx, session).or_else(|| {
                        let peer_full =
                            self.session_connect.peers_of(idx).len() >= MAX_CONNECTIONS_PER_SESSION;
                        (peer_full || (opener_full && !checked)).then_some(LIMIT_REACHED)
                    })
                };
                let status = self
                    .dock_polling
                    .live_status
                    .get(&idx)
                    .copied()
                    .unwrap_or(muxdock_core::agent_dock::AgentStatus::Idle);
                let mut status = tr(status.label()).to_owned();
                if connected && self.session_connect.is_paused(opener, idx) {
                    status = format!("{status} · {}", tr("paused"));
                }
                SessionConnectRow {
                    session_idx: idx,
                    name: info.name,
                    agent: session.tool.display_name().to_owned(),
                    location: info.host.unwrap_or_else(|| tr("Local").to_owned()),
                    status,
                    checked,
                    enabled: reason.is_none(),
                    reason: reason.map(|reason| tr(reason).to_owned()),
                }
            })
            .collect();
        SessionConnectDialogModel {
            session_name: self.session_connect_info(opener, opener_session).name,
            sender_note,
            rows,
            can_resend_intro: !self.session_connect.peers_of(opener).is_empty(),
        }
    }

    pub(crate) fn toggle_session_connect_row(&mut self, idx: usize) {
        if let Some(dialog) = self.session_connect_dialog.as_mut()
            && !dialog.checked.remove(&idx)
        {
            dialog.checked.insert(idx);
        }
        self.refresh_session_connect_views();
    }

    /// OK: connect newly checked rows, disconnect unchecked ones, and resume
    /// paused connections that stay checked (spec 2.1, 6.6).
    pub(crate) fn apply_session_connect(&mut self) {
        let Some(dialog) = self.session_connect_dialog.take() else {
            return;
        };
        let lang = connect_lang();
        let opener = dialog.session_idx;
        let mut disconnected = 0_usize;
        for &peer in dialog.initial.difference(&dialog.checked) {
            if self.session_connect.disconnect(opener, peer, lang) {
                disconnected += 1;
            }
        }
        for &peer in dialog.checked.intersection(&dialog.initial) {
            if self.session_connect.is_paused(opener, peer) {
                self.session_connect.resume(opener, peer);
            }
        }
        let wanted: Vec<usize> = dialog
            .checked
            .difference(&dialog.initial)
            .copied()
            .collect();
        let mut connected = 0_usize;
        let mut refusal: Option<&'static str> = None;
        if !wanted.is_empty() {
            let opener_info = self
                .sessions
                .get(opener)
                .and_then(Option::as_ref)
                .filter(|session| Self::session_connect_live(session))
                .map(|session| self.session_connect_info(opener, session));
            match opener_info {
                Some(opener_info) => {
                    for peer in wanted {
                        let Some(peer_session) = self.sessions.get(peer).and_then(Option::as_ref)
                        else {
                            continue;
                        };
                        if let Some(reason) = self.session_connect_unavailable(peer, peer_session) {
                            refusal.get_or_insert(reason);
                            continue;
                        }
                        let peer_info = self.session_connect_info(peer, peer_session);
                        match self.session_connect.connect(
                            opener,
                            opener_info.clone(),
                            peer,
                            peer_info,
                        ) {
                            Ok(()) => connected += 1,
                            Err(ConnectError::LimitReached) => {
                                refusal.get_or_insert(LIMIT_REACHED);
                            }
                            Err(ConnectError::AlreadyConnected | ConnectError::SelfConnection) => {}
                        }
                    }
                }
                None => refusal = Some(CANT_TAKE_INPUT),
            }
        }
        if connected > 0 {
            self.flash("Connected");
        } else if let Some(reason) = refusal {
            self.flash(reason);
        } else if disconnected > 0 {
            self.flash("Disconnected");
        }
        self.refresh_session_connect_views();
    }

    pub(crate) fn cancel_session_connect(&mut self) {
        self.session_connect_dialog = None;
    }

    /// Type the introductions into the dialog's session again (spec 2.1).
    pub(crate) fn resend_session_connect_intro(&mut self) {
        let Some(idx) = self
            .session_connect_dialog
            .as_ref()
            .map(|dialog| dialog.session_idx)
        else {
            return;
        };
        if self.session_connect.resend_intro(idx) > 0 {
            self.flash("Introduction queued");
        }
        self.refresh_session_connect_views();
    }

    /// Bring the dialog model and the cards' connection lines up to date.
    pub(crate) fn refresh_session_connect_views(&mut self) {
        if self.session_connect_dialog.as_ref().is_some_and(|dialog| {
            self.sessions
                .get(dialog.session_idx)
                .and_then(Option::as_ref)
                .is_none()
                || !self.windows.contains_key(&dialog.window)
        }) {
            self.session_connect_dialog = None;
        }
        if let Some(dialog) = self.session_connect_dialog.as_ref() {
            let model = self.session_connect_dialog_model(dialog);
            if let Some(dialog) = self.session_connect_dialog.as_mut() {
                dialog.model = model;
            }
        }
        for entry in &mut self.agent_dock_entries {
            entry.connections = self.session_connect.card_line(entry.session_idx);
        }
    }

    /// Sessions whose status the app keeps polling while no Agent Dock is
    /// visible: scheduled inputs that wait for their Agent, and every session
    /// Session Connect tracks, whose readiness and turn ends drive delivery
    /// and transcript reads (spec 5.1, 6.1).
    pub(crate) fn background_readiness_targets(&self) -> BTreeSet<usize> {
        let mut targets = self.scheduled_readiness_targets();
        targets.extend(self.session_connect.tracked_sessions());
        // A shared session whose viewers ask for its transcript: they wait
        // on its status (ADR-0287).
        targets.extend(self.sessions.iter().enumerate().filter_map(|(idx, slot)| {
            slot.as_ref()?
                .live_share
                .as_ref()?
                .transcript_wanted()
                .then_some(idx)
        }));
        targets
    }

    /// Push each shared session's transcript source into its Live Share, so
    /// the share loop can answer viewers' Session Connect requests
    /// (ADR-0287). Called whenever live statuses are recomputed.
    pub(crate) fn sync_host_transcript_sources(&self) {
        for (idx, slot) in self.sessions.iter().enumerate() {
            let Some(session) = slot.as_ref() else {
                continue;
            };
            let Some(controller) = session.live_share.as_ref() else {
                continue;
            };
            let source = if matches!(session.tool, ToolKind::ClaudeCode | ToolKind::Codex)
                && !session.is_relay()
            {
                let (binding, location) = self.session_connect_transcript(idx, session);
                HostTranscriptSource {
                    binding,
                    location,
                    status: self.status_hint_for(idx, session),
                }
            } else {
                HostTranscriptSource::default()
            };
            controller.set_transcript_source(source);
        }
    }

    /// A session leaves its slot (closed, relaunched, or the slot is reused):
    /// end its connections (spec 3.1).
    pub(crate) fn session_connect_remove_session(&mut self, idx: usize) {
        self.session_connect.remove_session(idx, connect_lang());
        let opener_left = self
            .session_connect_dialog
            .as_ref()
            .is_some_and(|dialog| dialog.session_idx == idx);
        if opener_left {
            self.session_connect_dialog = None;
        } else if let Some(dialog) = self.session_connect_dialog.as_mut() {
            dialog.checked.remove(&idx);
            dialog.initial.remove(&idx);
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    const CLAUDE: usize = 1;
    const CODEX: usize = 2;
    const KESTREL: usize = 3;
    const SEC: Duration = Duration::from_secs(1);

    fn info(project: &str, tool: ToolKind, host: Option<&str>) -> SessionInfo {
        SessionInfo {
            name: host.map_or_else(|| project.to_owned(), |host| format!("{project}@{host}")),
            tool,
            project: project.to_owned(),
            host: host.map(str::to_owned),
        }
    }

    fn snap(idx: usize, tool: ToolKind) -> SessionSnapshot {
        SessionSnapshot {
            idx,
            tool,
            live: true,
            ready: true,
            working: false,
            human_input_ms: 0,
            location: Some(TranscriptLocation::Local(PathBuf::from(format!(
                "/transcripts/{idx}.jsonl"
            )))),
            binding_key: Some(format!("id-{idx}")),
        }
    }

    fn claude() -> SessionSnapshot {
        snap(CLAUDE, ToolKind::ClaudeCode)
    }

    fn codex() -> SessionSnapshot {
        snap(CODEX, ToolKind::Codex)
    }

    fn working(snapshot: SessionSnapshot) -> SessionSnapshot {
        SessionSnapshot {
            ready: false,
            working: true,
            ..snapshot
        }
    }

    /// orchard (local Claude Code) connected to sparrow@vega (SSH Codex).
    fn pair() -> SessionConnectRuntime {
        let mut rt = SessionConnectRuntime::default();
        rt.connect(
            CLAUDE,
            info("orchard", ToolKind::ClaudeCode, None),
            CODEX,
            info("sparrow", ToolKind::Codex, Some("vega")),
        )
        .unwrap();
        rt
    }

    fn probes(actions: &[Action]) -> Vec<(usize, u64)> {
        actions
            .iter()
            .filter_map(|action| match action {
                Action::ProbeLength {
                    idx, generation, ..
                } => Some((*idx, *generation)),
                _ => None,
            })
            .collect()
    }

    fn reads(actions: &[Action]) -> Vec<(usize, u64, u64)> {
        actions
            .iter()
            .filter_map(|action| match action {
                Action::ReadDelta {
                    idx,
                    generation,
                    offset,
                    ..
                } => Some((*idx, *generation, *offset)),
                _ => None,
            })
            .collect()
    }

    fn delivered(actions: &[Action]) -> Vec<(usize, String, Option<usize>)> {
        actions
            .iter()
            .filter_map(|action| match action {
                Action::Deliver { idx, text, from } => Some((*idx, text.clone(), *from)),
                _ => None,
            })
            .collect()
    }

    fn delivered_to(actions: &[Action], target: usize) -> Vec<String> {
        delivered(actions)
            .into_iter()
            .filter(|(idx, _, _)| *idx == target)
            .map(|(_, text, _)| text)
            .collect()
    }

    fn answer_probes(rt: &mut SessionConnectRuntime, actions: &[Action], len: u64) {
        for (idx, generation) in probes(actions) {
            rt.on_length(idx, generation, Ok(len));
        }
    }

    fn answer_reads_empty(rt: &mut SessionConnectRuntime, actions: &[Action]) {
        for (idx, generation, offset) in reads(actions) {
            rt.on_delta(
                idx,
                generation,
                Ok(DeltaRead {
                    bytes: Vec::new(),
                    file_len: offset,
                }),
                Lang::En,
            );
        }
    }

    fn generation(rt: &SessionConnectRuntime, idx: usize) -> u64 {
        rt.sessions[&idx].cursor.generation
    }

    fn offset(rt: &SessionConnectRuntime, idx: usize) -> Option<u64> {
        rt.sessions[&idx].cursor.offset
    }

    fn queued(rt: &SessionConnectRuntime, idx: usize) -> Vec<OutItem> {
        rt.outboxes.queued(idx).cloned().collect()
    }

    fn queued_notes(rt: &SessionConnectRuntime, idx: usize) -> Vec<String> {
        queued(rt, idx)
            .into_iter()
            .filter_map(|item| match item {
                OutItem::Note { text } => Some(text),
                _ => None,
            })
            .collect()
    }

    /// The pair after both introductions were typed and answered, with both
    /// transcripts at offset 100. Returns the time of the last tick.
    fn settled(t0: Instant) -> (SessionConnectRuntime, Instant) {
        let mut rt = pair();
        let actions = rt.tick(t0, &[claude(), codex()], Lang::En);
        answer_probes(&mut rt, &actions, 100);
        rt.tick(t0 + SEC, &[working(claude()), working(codex())], Lang::En);
        let actions = rt.tick(t0 + 2 * SEC, &[claude(), codex()], Lang::En);
        assert_eq!(reads(&actions).len(), 2);
        answer_reads_empty(&mut rt, &actions);
        (rt, t0 + 2 * SEC)
    }

    fn claude_reply(text: &str) -> Vec<u8> {
        let mut line = serde_json::json!({
            "type": "assistant",
            "message": {"role": "assistant", "content": [{"type": "text", "text": text}]},
        })
        .to_string()
        .into_bytes();
        line.push(b'\n');
        line
    }

    fn codex_reply(text: &str) -> Vec<u8> {
        let mut line = serde_json::json!({
            "type": "response_item",
            "payload": {
                "type": "message",
                "role": "assistant",
                "content": [{"type": "output_text", "text": text}],
            },
        })
        .to_string()
        .into_bytes();
        line.push(b'\n');
        line
    }

    /// Feed `bytes` to `idx`'s cursor as the next read.
    fn feed(rt: &mut SessionConnectRuntime, idx: usize, bytes: Vec<u8>) -> Vec<Action> {
        let generation = generation(rt, idx);
        let file_len = offset(rt, idx).unwrap() + bytes.len() as u64;
        rt.on_delta(idx, generation, Ok(DeltaRead { bytes, file_len }), Lang::En)
    }

    const TO_SPARROW: &str =
        "Asking now.\n```muxdock-send to=sparrow@vega\nhello from orchard\n```";

    #[test]
    fn connecting_queues_an_introduction_into_both_sessions() {
        let t0 = Instant::now();
        let mut rt = pair();
        assert!(rt.has_work());
        let actions = rt.tick(t0, &[claude(), codex()], Lang::En);
        assert_eq!(probes(&actions).len(), 2);
        let to_claude = delivered_to(&actions, CLAUDE);
        assert_eq!(to_claude.len(), 1);
        assert!(
            to_claude[0].contains(
                "You are connected to session \"sparrow@vega\" (Codex, project sparrow on vega)."
            ),
            "{}",
            to_claude[0]
        );
        assert!(
            to_claude[0].contains("```muxdock-send to=sparrow@vega\n"),
            "{}",
            to_claude[0]
        );
        let to_codex = delivered_to(&actions, CODEX);
        assert_eq!(to_codex.len(), 1);
        assert!(
            to_codex[0].contains("session \"orchard\" (Claude Code, project orchard (local))."),
            "{}",
            to_codex[0]
        );
        assert_eq!(
            rt.card_line(CLAUDE),
            Some(ConnectionLine {
                peers: vec!["sparrow@vega".to_owned()],
                waiting: 0,
                paused: Vec::new(),
            })
        );
    }

    #[test]
    fn one_item_is_typed_per_turn() {
        let t0 = Instant::now();
        let mut rt = pair();
        rt.connect(
            CLAUDE,
            info("orchard", ToolKind::ClaudeCode, None),
            KESTREL,
            info("kestrel", ToolKind::ClaudeCode, None),
        )
        .unwrap();
        let kestrel = || snap(KESTREL, ToolKind::ClaudeCode);
        let first = rt.tick(t0, &[claude(), codex(), kestrel()], Lang::En);
        assert_eq!(delivered_to(&first, CLAUDE).len(), 1);
        assert_eq!(rt.card_line(CLAUDE).unwrap().waiting, 1);

        // Still idle a second later: the typed item has not started its turn.
        let still_idle = rt.tick(t0 + SEC, &[claude(), codex(), kestrel()], Lang::En);
        assert!(delivered_to(&still_idle, CLAUDE).is_empty());
        let busy = rt.tick(
            t0 + 2 * SEC,
            &[working(claude()), codex(), kestrel()],
            Lang::En,
        );
        assert!(delivered_to(&busy, CLAUDE).is_empty());

        let turn_end = rt.tick(t0 + 3 * SEC, &[claude(), codex(), kestrel()], Lang::En);
        let second = delivered_to(&turn_end, CLAUDE);
        assert_eq!(second.len(), 1);
        assert!(second[0].contains("\"kestrel\""), "{}", second[0]);
        assert_eq!(rt.card_line(CLAUDE).unwrap().waiting, 0);
    }

    #[test]
    fn a_turn_never_seen_releases_the_next_item_after_the_busy_wait() {
        let t0 = Instant::now();
        let mut rt = pair();
        rt.resend_intro(CLAUDE);
        let first = rt.tick(t0, &[claude(), codex()], Lang::En);
        answer_probes(&mut rt, &first, 0);
        assert_eq!(delivered_to(&first, CLAUDE).len(), 1);

        let early = rt.tick(t0 + 5 * SEC, &[claude(), codex()], Lang::En);
        assert!(delivered_to(&early, CLAUDE).is_empty());
        assert!(reads(&early).iter().all(|(idx, _, _)| *idx != CLAUDE));

        let late = rt.tick(t0 + BUSY_WAIT, &[claude(), codex()], Lang::En);
        assert_eq!(delivered_to(&late, CLAUDE).len(), 1);
        // The unseen turn may have written blocks: read them.
        assert!(
            reads(&late)
                .iter()
                .any(|&(idx, _, at)| idx == CLAUDE && at == 0)
        );
    }

    #[test]
    fn a_turn_a_person_started_is_read_even_if_never_seen_working() {
        // SSH status is polled every few seconds; a short turn can start and
        // end between two polls.
        let (mut rt, t) = settled(Instant::now());
        let typed = SessionSnapshot {
            human_input_ms: 5_000,
            ..codex()
        };
        let actions = rt.tick(t + SEC, &[claude(), typed.clone()], Lang::En);
        assert!(reads(&actions).is_empty());
        let early = rt.tick(t + 10 * SEC, &[claude(), typed.clone()], Lang::En);
        assert!(reads(&early).is_empty());
        let late = rt.tick(t + SEC + BUSY_WAIT, &[claude(), typed.clone()], Lang::En);
        assert_eq!(reads(&late), vec![(CODEX, generation(&rt, CODEX), 100)]);
        answer_reads_empty(&mut rt, &late);
        // Once per input.
        let after = rt.tick(t + 2 * SEC + BUSY_WAIT, &[claude(), typed], Lang::En);
        assert!(reads(&after).is_empty());
    }

    #[test]
    fn a_turn_end_reads_from_the_probed_offset() {
        let t0 = Instant::now();
        let mut rt = pair();
        let actions = rt.tick(t0, &[claude(), codex()], Lang::En);
        answer_probes(&mut rt, &actions, 100);

        let busy = rt.tick(t0 + SEC, &[working(claude()), codex()], Lang::En);
        assert!(reads(&busy).is_empty());
        let ended = rt.tick(t0 + 2 * SEC, &[claude(), codex()], Lang::En);
        assert_eq!(reads(&ended), vec![(CLAUDE, generation(&rt, CLAUDE), 100)]);
        // Nothing more until the next turn ends.
        let idle = rt.tick(t0 + 3 * SEC, &[claude(), codex()], Lang::En);
        assert!(reads(&idle).is_empty());
    }

    #[test]
    fn a_send_block_is_typed_into_the_peer_when_it_is_ready() {
        let (mut rt, t) = settled(Instant::now());
        let reply = claude_reply(TO_SPARROW);
        let reply_len = reply.len() as u64;
        assert!(feed(&mut rt, CLAUDE, reply).is_empty());
        assert_eq!(offset(&rt, CLAUDE), Some(100 + reply_len));
        assert_eq!(
            queued(&rt, CODEX),
            vec![OutItem::Message {
                from: CLAUDE,
                from_name: "orchard".to_owned(),
                body: "hello from orchard".to_owned(),
            }]
        );
        assert_eq!(rt.card_line(CODEX).unwrap().waiting, 1);

        // A working peer keeps it waiting (spec 6.5).
        let busy = rt.tick(t + SEC, &[claude(), working(codex())], Lang::En);
        assert!(delivered_to(&busy, CODEX).is_empty());

        let ready = rt.tick(t + 2 * SEC, &[claude(), codex()], Lang::En);
        let sent = delivered(&ready);
        assert_eq!(sent.len(), 1);
        let (target, text, from) = &sent[0];
        assert_eq!((*target, *from), (CODEX, Some(CLAUDE)));
        assert_eq!(
            text,
            "[MuxDock] Message from session \"orchard\":\nhello from orchard\n\
             [MuxDock] To reply, write a ```muxdock-send to=orchard block."
        );
        assert_eq!(rt.guard.count(CLAUDE, CODEX), 1);
    }

    #[test]
    fn codex_replies_are_read_from_assistant_response_items() {
        let (mut rt, _) = settled(Instant::now());
        feed(
            &mut rt,
            CODEX,
            codex_reply("```muxdock-send to=orchard\nping\n```"),
        );
        assert_eq!(
            queued(&rt, CLAUDE),
            vec![OutItem::Message {
                from: CODEX,
                from_name: "sparrow@vega".to_owned(),
                body: "ping".to_owned(),
            }]
        );
    }

    #[test]
    fn unsendable_blocks_get_a_note_to_the_sender() {
        let (mut rt, _) = settled(Instant::now());
        let too_long = "x".repeat(core_connect::MAX_BODY_BYTES + 1);
        let reply = format!(
            "```muxdock-send to=nova\nhi\n```\n\
             ```muxdock-send to=sparrow@vega\n   \n```\n\
             ```muxdock-send to=sparrow@vega\n{too_long}\n```"
        );
        feed(&mut rt, CLAUDE, claude_reply(&reply));
        assert!(queued(&rt, CODEX).is_empty());
        assert_eq!(
            queued_notes(&rt, CLAUDE),
            vec![
                "[MuxDock] Not sent: no connected session is named \"nova\". \
                 Connected: sparrow@vega."
                    .to_owned(),
                "[MuxDock] Not sent: the muxdock-send block is empty.".to_owned(),
                "[MuxDock] Not sent: the message is longer than 16 KiB.".to_owned(),
            ]
        );
    }

    #[test]
    fn a_full_peer_queue_notes_the_sender() {
        let (mut rt, _) = settled(Instant::now());
        for n in 0..core_connect::MAX_QUEUED {
            rt.outboxes
                .push(
                    CODEX,
                    OutItem::Note {
                        text: format!("filler {n}"),
                    },
                )
                .unwrap();
        }
        feed(&mut rt, CLAUDE, claude_reply(TO_SPARROW));
        assert_eq!(rt.outboxes.len(CODEX), core_connect::MAX_QUEUED);
        let notes = queued_notes(&rt, CLAUDE);
        assert_eq!(notes.len(), 1);
        assert!(
            notes[0].contains("already has 20 messages waiting"),
            "{}",
            notes[0]
        );
    }

    #[test]
    fn twenty_deliveries_without_human_input_pause_the_connection() {
        let (mut rt, mut t) = settled(Instant::now());
        for _ in 0..core_connect::LOOP_LIMIT {
            feed(&mut rt, CLAUDE, claude_reply(TO_SPARROW));
            t += SEC;
            let typed = rt.tick(t, &[claude(), codex()], Lang::En);
            assert_eq!(delivered_to(&typed, CODEX).len(), 1);
            t += SEC;
            rt.tick(t, &[claude(), working(codex())], Lang::En);
            t += SEC;
            let ended = rt.tick(t, &[claude(), codex()], Lang::En);
            answer_reads_empty(&mut rt, &ended);
        }
        assert!(rt.is_paused(CLAUDE, CODEX));
        assert_eq!(
            rt.card_line(CLAUDE).unwrap().paused,
            vec!["sparrow@vega".to_owned()]
        );

        // Blocks over a paused connection get one note, not one per block.
        feed(&mut rt, CLAUDE, claude_reply(TO_SPARROW));
        assert!(queued(&rt, CODEX).is_empty());
        let notes = queued_notes(&rt, CLAUDE);
        assert_eq!(notes.len(), 1);
        assert!(
            notes[0].contains("is paused after 20 messages"),
            "{}",
            notes[0]
        );
        t += SEC;
        let typed_note = rt.tick(t, &[claude(), codex()], Lang::En);
        assert_eq!(delivered_to(&typed_note, CLAUDE).len(), 1);
        feed(&mut rt, CLAUDE, claude_reply(TO_SPARROW));
        assert!(queued_notes(&rt, CLAUDE).is_empty());

        // OK in the dialog resumes it.
        rt.resume(CLAUDE, CODEX);
        assert!(!rt.is_paused(CLAUDE, CODEX));
        feed(&mut rt, CLAUDE, claude_reply(TO_SPARROW));
        assert_eq!(queued(&rt, CODEX).len(), 1);
    }

    #[test]
    fn human_input_in_either_session_resets_the_loop_count() {
        let (mut rt, t) = settled(Instant::now());
        for _ in 1..core_connect::LOOP_LIMIT {
            rt.guard.record_delivery(CLAUDE, CODEX);
        }
        // Unchanged input time: nothing resets.
        rt.tick(t + SEC, &[claude(), codex()], Lang::En);
        assert_eq!(rt.guard.count(CLAUDE, CODEX), core_connect::LOOP_LIMIT - 1);

        let typed = SessionSnapshot {
            human_input_ms: 5_000,
            ..codex()
        };
        rt.tick(t + 2 * SEC, &[claude(), typed], Lang::En);
        assert_eq!(rt.guard.count(CLAUDE, CODEX), 0);
    }

    #[test]
    fn a_moved_binding_probes_the_new_transcript_and_introduces_again() {
        let (mut rt, t) = settled(Instant::now());
        let old = generation(&rt, CLAUDE);
        let cleared = SessionSnapshot {
            binding_key: Some("id-after-clear".to_owned()),
            location: Some(TranscriptLocation::Local(PathBuf::from(
                "/transcripts/after-clear.jsonl",
            ))),
            ..claude()
        };
        let actions = rt.tick(t + SEC, &[cleared.clone(), codex()], Lang::En);
        let new = generation(&rt, CLAUDE);
        assert_ne!(new, old);
        assert_eq!(probes(&actions), vec![(CLAUDE, new)]);
        let intro = delivered_to(&actions, CLAUDE);
        assert_eq!(intro.len(), 1);
        assert!(intro[0].contains("\"sparrow@vega\""), "{}", intro[0]);

        // The old transcript's answers are stale.
        rt.on_length(CLAUDE, old, Ok(5));
        assert_eq!(offset(&rt, CLAUDE), None);
        rt.on_length(CLAUDE, new, Ok(7));
        assert_eq!(offset(&rt, CLAUDE), Some(7));

        // Losing and finding the same binding is not a move.
        let lost = SessionSnapshot {
            binding_key: None,
            location: None,
            ..claude()
        };
        rt.tick(t + 2 * SEC, &[working(lost), codex()], Lang::En);
        let found = rt.tick(t + 3 * SEC, &[working(cleared), codex()], Lang::En);
        assert_eq!(probes(&found).len(), 1);
        assert!(queued(&rt, CLAUDE).is_empty());
    }

    #[test]
    fn stale_reads_are_ignored() {
        let (mut rt, t) = settled(Instant::now());
        let old = generation(&rt, CLAUDE);
        let moved = SessionSnapshot {
            binding_key: Some("id-resumed".to_owned()),
            ..claude()
        };
        rt.tick(t + SEC, &[working(moved), codex()], Lang::En);
        let reply = claude_reply(TO_SPARROW);
        let actions = rt.on_delta(
            CLAUDE,
            old,
            Ok(DeltaRead {
                file_len: 100 + reply.len() as u64,
                bytes: reply,
            }),
            Lang::En,
        );
        assert!(actions.is_empty());
        assert!(queued(&rt, CODEX).is_empty());
        assert_eq!(offset(&rt, CLAUDE), None);
    }

    #[test]
    fn a_missing_transcript_starts_at_zero_and_a_failed_probe_is_retried() {
        let t0 = Instant::now();
        let mut rt = pair();
        let actions = rt.tick(t0, &[claude(), codex()], Lang::En);
        rt.on_length(CLAUDE, generation(&rt, CLAUDE), Err(ReadError::Missing));
        rt.on_length(
            CODEX,
            generation(&rt, CODEX),
            Err(ReadError::Failed("ssh vega: timed out".to_owned())),
        );
        assert_eq!(probes(&actions).len(), 2);
        assert_eq!(offset(&rt, CLAUDE), Some(0));
        assert_eq!(offset(&rt, CODEX), None);

        let soon = rt.tick(t0 + SEC, &[working(claude()), working(codex())], Lang::En);
        assert!(probes(&soon).is_empty());
        let retry = rt.tick(t0 + PROBE_RETRY, &[claude(), working(codex())], Lang::En);
        assert_eq!(probes(&retry), vec![(CODEX, generation(&rt, CODEX))]);
        // The fresh Claude transcript is read from its start.
        assert_eq!(reads(&retry), vec![(CLAUDE, generation(&rt, CLAUDE), 0)]);
    }

    #[test]
    fn a_shorter_transcript_restarts_at_its_end_without_replay() {
        let (mut rt, _) = settled(Instant::now());
        let actions = rt.on_delta(
            CLAUDE,
            generation(&rt, CLAUDE),
            Ok(DeltaRead {
                bytes: claude_reply(TO_SPARROW),
                file_len: 40,
            }),
            Lang::En,
        );
        assert!(actions.is_empty());
        assert_eq!(offset(&rt, CLAUDE), Some(40));
        assert!(queued(&rt, CODEX).is_empty());
    }

    #[test]
    fn a_partial_last_line_waits_and_a_full_read_continues() {
        let (mut rt, _) = settled(Instant::now());
        let reply = claude_reply(TO_SPARROW);
        let (head, tail) = reply.split_at(reply.len() / 2);
        feed(&mut rt, CLAUDE, head.to_vec());
        assert_eq!(offset(&rt, CLAUDE), Some(100));
        assert!(queued(&rt, CODEX).is_empty());

        let mut full = vec![b'x'; READ_CAP - 1];
        full.push(b'\n');
        let actions = feed(&mut rt, CLAUDE, full);
        let next = 100 + READ_CAP as u64;
        assert_eq!(offset(&rt, CLAUDE), Some(next));
        assert_eq!(
            reads(&actions),
            vec![(CLAUDE, generation(&rt, CLAUDE), next)]
        );
        let _ = tail;

        // One line longer than the cap is skipped instead of stalling.
        let actions = feed(&mut rt, CLAUDE, vec![b'y'; READ_CAP]);
        assert_eq!(offset(&rt, CLAUDE), Some(next + READ_CAP as u64));
        assert_eq!(reads(&actions).len(), 1);
    }

    #[test]
    fn a_turn_ending_during_a_read_reads_again_after_it() {
        let (mut rt, t) = settled(Instant::now());
        rt.tick(t + SEC, &[working(claude()), codex()], Lang::En);
        let first = rt.tick(t + 2 * SEC, &[claude(), codex()], Lang::En);
        assert_eq!(reads(&first).len(), 1);
        rt.tick(t + 3 * SEC, &[working(claude()), codex()], Lang::En);
        let second = rt.tick(t + 4 * SEC, &[claude(), codex()], Lang::En);
        assert!(reads(&second).is_empty(), "one read at a time");
        let again = feed(&mut rt, CLAUDE, Vec::new());
        assert_eq!(reads(&again), vec![(CLAUDE, generation(&rt, CLAUDE), 100)]);
    }

    #[test]
    fn closing_a_peer_notes_the_senders_of_dropped_messages() {
        let (mut rt, t) = settled(Instant::now());
        feed(&mut rt, CLAUDE, claude_reply(TO_SPARROW));
        rt.tick(t + SEC, &[working(claude()), working(codex())], Lang::En);
        assert_eq!(queued(&rt, CODEX).len(), 1);

        // sparrow closed: no snapshot any more.
        let actions = rt.tick(t + 2 * SEC, &[claude()], Lang::En);
        assert_eq!(rt.card_line(CLAUDE), None);
        let note = delivered_to(&actions, CLAUDE);
        assert_eq!(
            note,
            vec![
                "[MuxDock] Not delivered: session \"sparrow@vega\" was disconnected or closed."
                    .to_owned()
            ]
        );
        assert!(!rt.has_work());
    }

    #[test]
    fn a_session_that_stops_taking_input_is_removed() {
        let (mut rt, t) = settled(Instant::now());
        let held = SessionSnapshot {
            live: false,
            ready: false,
            ..codex()
        };
        rt.tick(t + SEC, &[claude(), held], Lang::En);
        assert!(!rt.is_connected(CLAUDE, CODEX));
        assert!(!rt.has_work());
    }

    #[test]
    fn disconnecting_drops_queued_items_and_notes_the_sender() {
        let (mut rt, _) = settled(Instant::now());
        feed(&mut rt, CLAUDE, claude_reply(TO_SPARROW));
        rt.resend_intro(CODEX);
        assert!(rt.disconnect(CLAUDE, CODEX, Lang::En));
        assert!(queued(&rt, CODEX).is_empty());
        assert_eq!(
            queued_notes(&rt, CLAUDE),
            vec![
                "[MuxDock] Not delivered: session \"sparrow@vega\" was disconnected or closed."
                    .to_owned()
            ]
        );
        assert_eq!(rt.card_line(CLAUDE), None);
        assert!(!rt.disconnect(CLAUDE, CODEX, Lang::En));
    }

    #[test]
    fn a_failed_delivery_notes_the_sender() {
        let (mut rt, t) = settled(Instant::now());
        feed(&mut rt, CLAUDE, claude_reply(TO_SPARROW));
        let typed = rt.tick(t + SEC, &[working(claude()), codex()], Lang::En);
        assert_eq!(delivered_to(&typed, CODEX).len(), 1);
        rt.on_delivery_failed(CODEX, Some(CLAUDE), Lang::En);
        assert_eq!(queued_notes(&rt, CLAUDE).len(), 1);
        rt.on_delivery_failed(CLAUDE, None, Lang::En);
        assert_eq!(queued_notes(&rt, CLAUDE).len(), 1);
    }

    #[test]
    fn introductions_describe_where_the_peer_runs() {
        let remote = info("orchard", ToolKind::Codex, Some("vega"));
        let local = info("sparrow", ToolKind::ClaudeCode, None);
        assert_eq!(location_text(Lang::En, &remote), "project orchard on vega");
        assert_eq!(location_text(Lang::En, &local), "project sparrow (local)");
        assert_eq!(
            location_text(Lang::ZhHans, &remote),
            "vega 上的项目 orchard"
        );
        assert_eq!(location_text(Lang::ZhHans, &local), "本地项目 sparrow");
        assert_eq!(ssh_display_host(" carol@vega "), "vega");
        assert_eq!(ssh_display_host("homebox"), "homebox");
    }

    #[test]
    fn local_reads_measure_read_and_report_a_missing_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("orchard.jsonl");
        std::fs::write(&path, b"line one\nline two\n").unwrap();
        let location = TranscriptLocation::Local(path);
        assert_eq!(probe_length(&location), Ok(18));
        assert_eq!(
            read_delta(&location, 9),
            Ok(DeltaRead {
                bytes: b"line two\n".to_vec(),
                file_len: 18,
            })
        );
        let missing = TranscriptLocation::Local(dir.path().join("absent.jsonl"));
        assert_eq!(probe_length(&missing), Err(ReadError::Missing));
        let codex = TranscriptLocation::LocalCodex {
            codex_dir: dir.path().to_path_buf(),
            session_id: "019ece2b-d4ea-7821-9165-854a02ce4571".to_owned(),
        };
        assert_eq!(read_delta(&codex, 0), Err(ReadError::Missing));
    }
}

/// App wiring for relay tabs (ADR-0287): rows, readiness and the status book.
#[cfg(test)]
mod relay_tests {
    #![allow(clippy::unwrap_used)]
    use std::sync::Mutex;
    use std::sync::atomic::AtomicBool;

    use super::*;
    use crate::live_share::{JoinShareController, JoinSharePhase};
    use crate::relay_transcript::RelayRead;

    /// A joined Live Share tab running `tool`, with no relay behind it.
    fn relay_tab(tool: ToolKind, join: JoinShareController) -> session::TerminalSession {
        let screen = Arc::new(Mutex::new(muxdock_core::vt::ScreenBuffer::new(
            muxdock_core::vt::ScreenSize { cols: 80, rows: 24 },
        )));
        session::TerminalSession {
            terminal_runtime: session::TerminalRuntime::new(Arc::clone(&screen)),
            screen,
            writer: Arc::new(Mutex::new(Box::new(std::io::sink()))),
            profile_id: String::new(),
            profile_name: "relay".into(),
            tool,
            cwd: String::new(),
            program: String::new(),
            adapter: Arc::new(Mutex::new(muxdock_core::agent::AgentAdapter::Shell)),
            pty: None,
            exited: Arc::new(AtomicBool::new(false)),
            exit_watch_armed: true,
            session_entry_id: None,
            dock_target: session::DockTarget::Unsupported,
            started_at: std::time::SystemTime::UNIX_EPOCH,
            activity: Arc::new(session::SessionActivity::default()),
            exit_state: None,
            relaunch: None,
            live_share: None,
            live_share_connecting: false,
            join_share: Some(join),
            project_share: None,
        }
    }

    fn answer(
        app: &mut MuxDockApp,
        idx: usize,
        at: Instant,
        binding: Option<&str>,
        status: StatusHint,
        input_idle_ms: u64,
    ) {
        let started_at = app.sessions[idx].as_ref().unwrap().started_at;
        assert!(app.session_connect_relay.take_due(idx, started_at, at));
        app.session_connect_relay.record(
            idx,
            started_at,
            at,
            Ok(TranscriptReply {
                binding: binding.map(str::to_owned),
                status: Some(status),
                input_idle_ms: Some(input_idle_ms),
                read: RelayRead::Bytes {
                    file_len: 0,
                    bytes: Vec::new(),
                },
            }),
        );
    }

    fn app_with_relay(tool: ToolKind) -> (MuxDockApp, JoinShareController) {
        let mut app = MuxDockApp::new_inner();
        app.sessions.clear();
        let join = JoinShareController::detached_for_test();
        app.sessions.push(Some(relay_tab(tool, join.clone())));
        (app, join)
    }

    fn reason(app: &MuxDockApp) -> Option<&'static str> {
        app.session_connect_unavailable(0, app.sessions[0].as_ref().unwrap())
    }

    /// Before ADR-0287 every relay tab read "This session can't take input".
    #[test]
    fn a_joined_live_share_row_is_enabled_once_its_host_reports_a_transcript() {
        for tool in [ToolKind::ClaudeCode, ToolKind::Codex] {
            let (mut app, join) = app_with_relay(tool);
            assert_eq!(reason(&app), Some(NO_TRANSCRIPT));
            answer(
                &mut app,
                0,
                Instant::now(),
                Some("abc"),
                StatusHint::Idle,
                60_000,
            );
            assert_eq!(reason(&app), None, "{tool:?}");
            join.set_phase_for_test(JoinSharePhase::Reconnecting {
                attempt: 1,
                reason: "network changed".into(),
            });
            assert_eq!(reason(&app), Some(RELAY_RECONNECTING));
            join.set_phase_for_test(JoinSharePhase::Ended("host left".into()));
            assert_eq!(reason(&app), Some(LIVE_SHARE_ENDED));
        }
    }

    fn host_metadata(
        project_path: &str,
        host_label: &str,
        target_kind: muxdock_core::profile::TargetKind,
    ) -> live_share::LiveShareSessionMetadata {
        live_share::LiveShareSessionMetadata {
            project_path: project_path.into(),
            host_label: host_label.into(),
            target_kind,
            ..live_share::LiveShareSessionMetadata::default()
        }
    }

    /// Spec 2.3: a joined Live Share is named after the Host's project and
    /// label, and introduced as running there.
    #[test]
    fn a_joined_live_share_is_named_after_the_hosts_project() {
        let (app, join) = app_with_relay(ToolKind::ClaudeCode);
        join.set_metadata_for_test(host_metadata(
            "/git/orchard",
            "vega",
            muxdock_core::profile::TargetKind::Ssh,
        ));
        let info = app.session_connect_info(0, app.sessions[0].as_ref().unwrap());
        assert_eq!(info.name, "orchard@vega");
        assert_eq!(info.project, "orchard");
        assert_eq!(info.host.as_deref(), Some("vega"));
    }

    /// Spec 3.2: on a Live Share of an SSH session, DEC mode 9001 belongs to
    /// the host's `ssh.exe`, so a multi-line message goes as a forwarded
    /// bracketed paste, as on a local SSH tab; a local share keeps the plain
    /// key burst.
    #[test]
    fn a_live_share_of_an_ssh_session_gets_a_forwarded_bracketed_paste() {
        use muxdock_core::vt::parser::VtSink;
        let (app, join) = app_with_relay(ToolKind::ClaudeCode);
        app.sessions[0]
            .as_ref()
            .unwrap()
            .screen
            .lock()
            .unwrap()
            .csi_dispatch(b'h', &[9001], b"?");
        join.set_metadata_for_test(host_metadata(
            "/git/orchard",
            "vega",
            muxdock_core::profile::TargetKind::Ssh,
        ));
        assert_eq!(
            app.encoded_text_for_session(
                0, "a
b"
            ),
            Some(muxdock_core::vt::paste::forwarded_bracketed_paste_bytes(
                "a
b", true
            ))
        );
        join.set_metadata_for_test(host_metadata(
            "/git/orchard",
            "laptop",
            muxdock_core::profile::TargetKind::Local,
        ));
        assert_eq!(
            app.encoded_text_for_session(
                0, "a
b"
            ),
            Some(crate::terminal_handler::terminal_paste_bytes(
                "a
b", false, true, true
            ))
        );
    }

    #[test]
    fn a_relay_shell_is_not_an_agent() {
        let (app, _join) = app_with_relay(ToolKind::Shell);
        assert_eq!(reason(&app), Some(ONLY_AGENTS));
    }

    #[test]
    fn a_relay_tab_is_ready_only_on_a_fresh_idle_status_with_nobody_typing_at_the_host() {
        let (mut app, join) = app_with_relay(ToolKind::ClaudeCode);
        let now_ms = u64::try_from(config::epoch_ms()).unwrap();
        let t0 = Instant::now();

        // No answer yet: live (stays connected) but nothing is known.
        let snap = app.session_connect_snapshot(0, now_ms).unwrap();
        assert!(snap.live);
        assert!(!snap.ready);
        assert_eq!(snap.binding_key, None);

        answer(&mut app, 0, t0, Some("abc"), StatusHint::Idle, 60_000);
        let snap = app.session_connect_snapshot(0, now_ms).unwrap();
        assert!(snap.ready);
        assert!(!snap.working);
        assert_eq!(snap.binding_key.as_deref(), Some("abc"));
        assert_eq!(
            snap.location,
            Some(TranscriptLocation::Relay {
                binding: "abc".into()
            })
        );

        // Someone typed at the Host a moment ago: wait.
        answer(
            &mut app,
            0,
            t0 + crate::relay_transcript::STATUS_EVERY,
            Some("abc"),
            StatusHint::Idle,
            500,
        );
        assert!(!app.session_connect_snapshot(0, now_ms).unwrap().ready);

        // Working at the Host.
        answer(
            &mut app,
            0,
            t0 + 2 * crate::relay_transcript::STATUS_EVERY,
            Some("abc"),
            StatusHint::Running,
            60_000,
        );
        let snap = app.session_connect_snapshot(0, now_ms).unwrap();
        assert!(snap.working);
        assert!(!snap.ready);

        // Reconnecting: still live (the connection stays), never ready.
        answer(
            &mut app,
            0,
            t0 + 3 * crate::relay_transcript::STATUS_EVERY,
            Some("abc"),
            StatusHint::Idle,
            60_000,
        );
        join.set_phase_for_test(JoinSharePhase::Reconnecting {
            attempt: 1,
            reason: "network changed".into(),
        });
        let snap = app.session_connect_snapshot(0, now_ms).unwrap();
        assert!(snap.live);
        assert!(!snap.ready);

        // Ended: no longer live, so the runtime drops its connections.
        join.set_phase_for_test(JoinSharePhase::Ended("host left".into()));
        assert!(!app.session_connect_snapshot(0, now_ms).unwrap().live);
    }

    #[test]
    fn a_stale_status_keeps_the_binding_but_is_not_ready() {
        let (mut app, _join) = app_with_relay(ToolKind::ClaudeCode);
        let now_ms = u64::try_from(config::epoch_ms()).unwrap();
        let Some(long_ago) = Instant::now()
            .checked_sub(crate::relay_transcript::STATUS_STALE + Duration::from_secs(1))
        else {
            return;
        };
        answer(&mut app, 0, long_ago, Some("abc"), StatusHint::Idle, 60_000);
        let snap = app.session_connect_snapshot(0, now_ms).unwrap();
        assert!(!snap.ready);
        assert_eq!(snap.binding_key.as_deref(), Some("abc"));
    }

    #[test]
    fn relay_tabs_are_polled_only_while_session_connect_needs_them() {
        let (mut app, _join) = app_with_relay(ToolKind::ClaudeCode);
        assert!(app.relay_status_targets().is_empty());
        app.session_connect_dialog = Some(SessionConnectDialogState {
            window: window::Id::unique(),
            session_idx: 0,
            checked: BTreeSet::new(),
            initial: BTreeSet::new(),
            model: SessionConnectDialogModel::default(),
        });
        assert_eq!(app.relay_status_targets(), vec![0]);
        // The first tick asks; the next one, a second later, does not.
        assert_eq!(app.poll_relay_statuses().len(), 1);
        assert!(app.poll_relay_statuses().is_empty());
        app.session_connect_dialog = None;
        assert!(app.relay_status_targets().is_empty());
    }
}
