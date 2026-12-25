//! Agent tabs come back when MuxDock starts again (ADR-0299).
//!
//! While MuxDock runs, [`SessionRecord`] keeps `open_sessions.json` in step
//! with its local Agent tabs. A sync runs a few seconds after any message, so
//! an idle app never wakes for it, and writes only when a tab opened, closed
//! or changed conversation, or its last use moved by a minute. A crash or a
//! reboot therefore leaves the record a few seconds old at most. Quitting
//! syncs once more and freezes the record before the tabs close.
//!
//! The next start resumes every recorded tab after the saved workbench (the
//! launcher-profile tabs) is back: shared tabs first, then the most recently
//! used, one a second, without taking the tab a person is looking at. A
//! local Claude conversation whose transcript is gone is skipped; any other
//! tab that fails to start shows it in its own tab.

use std::collections::{HashMap, VecDeque};
use std::time::{Duration, SystemTime};

use iced::{Event, Task, keyboard, mouse, window};
use muxdock_core::open_sessions::{OpenSession, needs_write, restore_order};
use muxdock_core::project_view::{AgentTool, Project, ProjectTarget, SessionEntry};
use muxdock_platform::open_sessions::FileOpenSessions;

use crate::session::{DockTarget, TerminalSession};
use crate::{
    Message, MuxDockApp, agent_tool_from_wire, agent_tool_to_wire, config,
    dock_target_from_project, local_claude_transcript_path, terminal_appearance,
};

/// How long after a message the record is checked.
pub const SYNC_DELAY: Duration = Duration::from_secs(5);

/// Gap between two restored tabs.
pub const RESTORE_SPACING: Duration = Duration::from_secs(1);

pub struct SessionRecord {
    store: FileOpenSessions,
    /// The saved record is in [`Self::queue`] or there is nothing to restore.
    /// Until then a sync would overwrite the record with the tabs of a start
    /// that has not restored it yet.
    ready: bool,
    /// Quitting: the record keeps the tabs that were open.
    frozen: bool,
    /// The main window whose first scale event starts the restore.
    pending_window: Option<window::Id>,
    sync_due: bool,
    /// A key or mouse button was pressed since the last sync.
    input_seen: bool,
    /// The focused tab at the last sync; a new one counts as used.
    last_focused: Option<usize>,
    /// Each tab's last use by slot, with the start time of the session the
    /// slot held, so a reused slot does not inherit it.
    last_used: HashMap<usize, (SystemTime, i64)>,
    written: Vec<OpenSession>,
    /// Recorded tabs not started yet; they stay in the record meanwhile.
    queue: VecDeque<OpenSession>,
}

impl SessionRecord {
    pub(crate) fn new(store: FileOpenSessions, restore: bool) -> Self {
        Self {
            store,
            ready: !restore,
            frozen: false,
            pending_window: None,
            sync_due: false,
            input_seen: false,
            last_focused: None,
            last_used: HashMap::new(),
            written: Vec::new(),
            queue: VecDeque::new(),
        }
    }

    /// Called for every message: schedules a sync, and notes a person's input.
    pub(crate) fn note_message(&mut self, message: &Message) {
        if !self.ready || self.frozen {
            return;
        }
        match message {
            Message::SessionRecordSync => return,
            Message::Event(
                Event::Keyboard(keyboard::Event::KeyPressed { .. })
                | Event::Mouse(mouse::Event::ButtonPressed(_)),
            ) => self.input_seen = true,
            _ => {}
        }
        self.sync_due = true;
    }

    pub(crate) const fn wants_sync(&self) -> bool {
        self.sync_due && self.ready && !self.frozen
    }

    pub(crate) fn restoring(&self) -> bool {
        !self.queue.is_empty()
    }
}

fn epoch_ms_of(time: SystemTime) -> i64 {
    time.duration_since(SystemTime::UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| i64::try_from(elapsed.as_millis()).ok())
        .unwrap_or(0)
}

impl MuxDockApp {
    /// The main window `id` opened: restore its tabs once its scale is known
    /// (after the workbench). A diagnostic probe launch restores nothing.
    pub(crate) fn schedule_session_restore(&mut self, id: window::Id, probe_launch: bool) {
        let record = &mut self.session_record;
        if record.ready || record.pending_window.is_some() {
            return;
        }
        if probe_launch {
            record.ready = true;
        } else {
            record.pending_window = Some(id);
        }
    }

    pub(crate) fn restore_sessions_after_scale(&mut self, id: window::Id) -> Task<Message> {
        if self.session_record.pending_window != Some(id) {
            return Task::none();
        }
        self.session_record.pending_window = None;
        let saved = self.session_record.store.load();
        let waiting = self.host_rooms.waiting_owners();
        let order = restore_order(saved, |tab| waiting.contains(&tab.owner()));
        let shared = order
            .iter()
            .filter(|tab| waiting.contains(&tab.owner()))
            .count();
        if !order.is_empty() {
            eprintln!(
                "[muxdock] session restore: {} tab(s), {shared} shared",
                order.len()
            );
        }
        self.session_record.queue = order.into();
        self.session_record.written = self.session_record.queue.iter().cloned().collect();
        self.session_record.ready = true;
        self.restore_next_session()
    }

    /// Start the next recorded tab, skipping those that are open already or
    /// cannot be resumed.
    pub(crate) fn restore_next_session(&mut self) -> Task<Message> {
        while let Some(saved) = self.session_record.queue.pop_front() {
            if self.open_sessions.contains_key(&saved.session_id) {
                continue;
            }
            let now = SystemTime::now();
            let entry = SessionEntry {
                id: saved.session_id.clone(),
                tool: agent_tool_from_wire(&saved.agent),
                title: saved.project.name.clone(),
                started_at: now,
                updated_at: now,
                size_bytes: 0,
            };
            if !self.restorable(&entry, &saved.project) {
                eprintln!(
                    "[muxdock] session restore: {}:{} has no transcript; skipped",
                    saved.agent, saved.session_id
                );
                continue;
            }
            let shown = self.shown_tab();
            let Some(idx) =
                self.launch_session_at(&entry, Some(&saved.project), saved.last_used_ms)
            else {
                eprintln!(
                    "[muxdock] session restore: {}:{} did not start",
                    saved.agent, saved.session_id
                );
                continue;
            };
            if let Some((window_id, leaf, active)) = shown {
                self.select_tab(window_id, leaf, active);
            }
            if let Some(session) = self.sessions.get(idx).and_then(Option::as_ref) {
                self.session_record
                    .last_used
                    .insert(idx, (session.started_at, saved.last_used_ms));
            }
            // Starting a tab is not a person using it.
            self.session_record.last_focused = self.focused_session_idx();
            return self.kick_dock_stats(&dock_target_from_project(Some(&saved.project)));
        }
        Task::none()
    }

    /// A local Claude conversation needs its transcript; other Agents are
    /// left to report a missing conversation in their tab.
    fn restorable(&self, entry: &SessionEntry, project: &Project) -> bool {
        if entry.tool != AgentTool::ClaudeCode {
            return true;
        }
        let command =
            muxdock_platform::launch::command_for_project_session_with_terminal_appearance(
                entry,
                Some(project),
                !self.claude_fullscreen,
                !self.codex_fullscreen,
                terminal_appearance(&self.theme),
            );
        command.cwd.is_some_and(|cwd| {
            local_claude_transcript_path(&cwd.to_string_lossy(), &entry.id).is_some()
        })
    }

    /// The focused pane's active tab, when it has one: a restored tab is
    /// added behind it and must not replace it.
    fn shown_tab(&self) -> Option<(window::Id, muxdock_core::dock::NodeId, usize)> {
        let window_id = self.active_window_id()?;
        let tree = &self.windows.get(&window_id)?.tree;
        let leaf = tree.focused()?;
        let (tabs, active) = tree.tabs_of(leaf)?;
        (!tabs.is_empty()).then_some((window_id, leaf, active))
    }

    /// Write the record if the tabs changed since it was last written.
    pub(crate) fn sync_session_record(&mut self) {
        self.session_record.sync_due = false;
        if !self.session_record.ready || self.session_record.frozen {
            return;
        }
        let now = config::epoch_ms();
        let focused = self
            .focused_window
            .or(self.main_window)
            .and_then(|id| self.window_focused_session_idx(id));
        let used = focused.filter(|idx| {
            self.session_record.input_seen || self.session_record.last_focused != Some(*idx)
        });
        if let Some(idx) = used
            && let Some(session) = self.sessions.get(idx).and_then(Option::as_ref)
        {
            self.session_record
                .last_used
                .insert(idx, (session.started_at, now));
        }
        self.session_record.last_focused = focused;
        self.session_record.input_seen = false;
        let sessions = &self.sessions;
        self.session_record.last_used.retain(|idx, (started, _)| {
            sessions
                .get(*idx)
                .and_then(Option::as_ref)
                .is_some_and(|session| session.started_at == *started)
        });

        let mut current: Vec<OpenSession> = self
            .sessions
            .iter()
            .enumerate()
            .filter_map(|(idx, slot)| self.open_session_entry(idx, slot.as_ref()?))
            .collect();
        current.extend(self.session_record.queue.iter().cloned());
        if needs_write(&self.session_record.written, &current)
            && self.session_record.store.save(&current)
        {
            self.session_record.written = current;
        }
    }

    /// Quitting: record the tabs as they are, then keep the record while
    /// they close.
    pub(crate) fn freeze_session_record(&mut self) {
        self.sync_session_record();
        self.session_record.frozen = true;
    }

    /// The record entry for a local Agent tab opened on a project, with the
    /// conversation it would resume. Launcher-profile tabs come back with
    /// the workbench; shells, remote, relay and shared-project tabs and a
    /// Claude tab without a transcript have none.
    fn open_session_entry(&self, idx: usize, session: &TerminalSession) -> Option<OpenSession> {
        if !session.profile_id.is_empty()
            || session.is_relay()
            || session.join_share.is_some()
            || session.project_share.is_some()
            || !matches!(session.dock_target, DockTarget::Local)
        {
            return None;
        }
        let relaunch = session.relaunch.as_ref()?;
        let project = relaunch
            .project
            .as_ref()
            .filter(|project| matches!(project.target, ProjectTarget::Local))?;
        let session_id = if relaunch.tool == AgentTool::ClaudeCode {
            let confirmed = self.relaunch_confirmed_id(idx, session);
            relaunch
                .resume_target(confirmed.as_deref())
                .filter(|id| local_claude_transcript_path(&session.cwd, id).is_some())?
        } else {
            self.agent_session_id(idx)?
        };
        let last_used_ms = match self.session_record.last_used.get(&idx) {
            Some((started, used)) if *started == session.started_at => *used,
            _ => epoch_ms_of(session.started_at),
        };
        Some(OpenSession {
            agent: agent_tool_to_wire(&relaunch.tool).to_owned(),
            session_id,
            project: project.clone(),
            last_used_ms,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record() -> SessionRecord {
        SessionRecord::new(FileOpenSessions::disabled(), false)
    }

    #[test]
    fn any_message_schedules_a_sync_but_the_sync_itself_does_not() {
        let mut record = record();
        record.note_message(&Message::SessionRecordSync);
        assert!(!record.wants_sync());
        record.note_message(&Message::Noop);
        assert!(record.wants_sync());
        assert!(!record.input_seen);
    }

    #[test]
    fn key_and_button_presses_count_as_use() {
        let mut record = record();
        record.note_message(&Message::Event(Event::Mouse(mouse::Event::ButtonPressed(
            mouse::Button::Left,
        ))));
        assert!(record.input_seen);
    }

    #[test]
    fn nothing_is_scheduled_before_the_restore_or_after_quitting() {
        let mut waiting = SessionRecord::new(FileOpenSessions::disabled(), true);
        waiting.note_message(&Message::Noop);
        assert!(!waiting.wants_sync(), "the saved record is not loaded yet");

        let mut quitting = record();
        quitting.frozen = true;
        quitting.note_message(&Message::Noop);
        assert!(!quitting.wants_sync());
    }

    #[test]
    fn epoch_ms_of_counts_from_the_unix_epoch() {
        let time = SystemTime::UNIX_EPOCH + Duration::from_millis(1_234);
        assert_eq!(epoch_ms_of(time), 1_234);
        assert_eq!(epoch_ms_of(SystemTime::UNIX_EPOCH), 0);
    }
}
