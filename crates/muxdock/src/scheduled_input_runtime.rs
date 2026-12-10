//! Checked one-shot and recurring delivery against the exact owned transport.

use std::io;
use std::time::Duration;

use iced::Task;
use muxdock_core::MutexExt;
use muxdock_core::agent_dock::AgentStatus;
use muxdock_core::scheduled_input::{
    DeliveryDecision, REPEAT_HISTORY_CAP, ScheduledInputState, trim_repeat_history,
};
use muxdock_ui::scheduled_input::ScheduledResumeTarget;

use crate::{Message, MuxDockApp, config};

/// How long after typing an Agent's text MuxDock presses Enter, as a separate
/// write. Claude Code treats an Enter that arrives with a multi-line paste as
/// part of the paste (Session Connect live test, 2026-12-03: the introduction
/// stayed in the input box). The wait grows a little with the text, up to
/// [`SUBMIT_DELAY_MAX`].
pub const SUBMIT_DELAY_BASE: Duration = Duration::from_millis(400);
pub const SUBMIT_DELAY_MAX: Duration = Duration::from_secs(3);

/// The wait between typing `text` and pressing Enter.
#[must_use]
pub fn submit_delay(text: &str) -> Duration {
    let extra = u64::try_from(text.chars().count() / 50).unwrap_or(u64::MAX);
    (SUBMIT_DELAY_BASE + Duration::from_millis(extra)).min(SUBMIT_DELAY_MAX)
}

/// The Enter for text MuxDock typed into an Agent, pressed after `delay`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DelayedEnter {
    pub idx: usize,
    /// When the text was written; a person typing after it cancels the Enter.
    pub written_ms: u64,
    pub delay: Duration,
}

impl DelayedEnter {
    pub fn task(self) -> Task<Message> {
        let Self {
            idx,
            written_ms,
            delay,
        } = self;
        Task::perform(async move { tokio::time::sleep(delay).await }, move |()| {
            Message::AgentEnter { idx, written_ms }
        })
    }
}

impl MuxDockApp {
    pub(crate) fn scheduled_readiness_targets(&self) -> std::collections::BTreeSet<usize> {
        self.scheduled_inputs
            .iter()
            .filter(|item| {
                item.repeat_origin.is_none()
                    && item.wait_for_ready
                    && matches!(
                        item.state,
                        ScheduledInputState::Scheduled | ScheduledInputState::WaitingForAgent
                    )
            })
            .filter_map(|item| self.scheduled_original_session(item))
            .collect()
    }

    pub(crate) fn maintain_scheduled_inputs_at(&mut self, now_ms: i64) {
        let count = self.scheduled_inputs.len();
        let mut changed = false;
        for index in 0..count {
            if self.scheduled_inputs[index].complete_ended_pause(now_ms) {
                changed = true;
                continue;
            }
            let item = &self.scheduled_inputs[index];
            if item.repeat_origin.is_some() || !item.state.is_active() {
                continue;
            }
            let available = self.scheduled_original_session(item).is_some();
            if item.repeat.is_some() && !available {
                changed |= self.scheduled_inputs[index].pause_repeat(Some(
                    "The target session closed. Choose a session to resume this plan.",
                ));
                continue;
            }
            let ready = matches!(
                self.dock_polling.live_status.get(&item.session_idx),
                Some(AgentStatus::Idle | AgentStatus::WaitingForInput)
            );
            // A Live Share viewer whose relay is reconnecting waits even when
            // the plan sends while busy: the relay would refuse the write.
            let connected = self
                .sessions
                .get(item.session_idx)
                .and_then(Option::as_ref)
                .is_none_or(Self::scheduled_transport_connected);
            let decision = match item.delivery_decision(now_ms, available, ready && connected) {
                DeliveryDecision::Send if !connected => DeliveryDecision::Wait,
                decision => decision,
            };
            match decision {
                DeliveryDecision::NotDue => {}
                DeliveryDecision::Unavailable => {
                    self.scheduled_delivery_failed(index, None, "Session is no longer available");
                    changed = true;
                }
                DeliveryDecision::Wait => {
                    let item = &mut self.scheduled_inputs[index];
                    let old = (item.state, item.ready_deadline_ms);
                    item.ready_deadline_ms = Some(item.ready_deadline());
                    if now_ms >= item.ready_deadline_ms.unwrap_or(now_ms) {
                        item.state = ScheduledInputState::NeedsAttention;
                        item.last_error = Some(if connected {
                            "Agent did not become ready".into()
                        } else {
                            "Live Share did not reconnect in time".into()
                        });
                    } else {
                        item.state = ScheduledInputState::WaitingForAgent;
                    }
                    changed |= old != (item.state, item.ready_deadline_ms);
                }
                DeliveryDecision::Skip => {
                    let ended = item
                        .repeat
                        .as_ref()
                        .is_some_and(|repeat| repeat.has_ended(now_ms));
                    self.finish_scheduled_repeat(
                        index,
                        None,
                        now_ms,
                        false,
                        Some(if ended {
                            "The end time passed before the Agent was ready"
                        } else {
                            "This round expired while waiting; missed rounds were skipped"
                        }),
                    );
                    changed = true;
                }
                DeliveryDecision::Send => {
                    self.deliver_due_scheduled_input(index, now_ms);
                    changed = true;
                }
            }
        }
        if changed {
            trim_repeat_history(&mut self.scheduled_inputs, REPEAT_HISTORY_CAP);
            if self
                .scheduled_input_store
                .try_replace(&self.scheduled_inputs)
                .is_err()
            {
                for item in &mut self.scheduled_inputs {
                    item.pause_repeat(Some(
                        "The last update could not be saved. Review the Agent before resuming.",
                    ));
                }
                self.scheduled_input_project_error = Some("Could not save scheduled tasks".into());
            }
        }
    }

    fn deliver_due_scheduled_input(&mut self, index: usize, now_ms: i64) {
        let item = &mut self.scheduled_inputs[index];
        item.state = ScheduledInputState::Sending;
        let (session_idx, text, submit) = (item.session_idx, item.text.clone(), item.submit);
        let history = if item.repeat.is_some() {
            let mut intent = item.clone();
            intent.id = format!("{}-round-{}", item.id, item.due_at_ms);
            intent.repeat_origin = Some(item.id.clone());
            intent.repeat = None;
            intent.created_at_ms = now_ms;
            intent.sent_at_ms = None;
            intent.last_error = None;
            let slot = self.scheduled_inputs.len();
            self.scheduled_inputs.push(intent);
            Some(slot)
        } else {
            None
        };
        // A crash after this point has an unconfirmed intent, never a replay permit.
        if self
            .scheduled_input_store
            .try_replace(&self.scheduled_inputs)
            .is_err()
        {
            self.scheduled_delivery_failed(
                index,
                history,
                "Could not save the schedule; nothing was sent.",
            );
            return;
        }
        match self.type_agent_text(session_idx, &text, submit) {
            Ok(enter) => self.delayed_agent_enters.extend(enter),
            Err(error) => {
                eprintln!("[muxdock] scheduled-input write failed: {error}");
                self.scheduled_delivery_failed(
                    index,
                    history,
                    "Delivery failed or was incomplete. Review the Agent before resuming.",
                );
                return;
            }
        }
        if self.scheduled_inputs[index].repeat.is_some() {
            self.finish_scheduled_repeat(index, history, now_ms, true, None);
        } else {
            let item = &mut self.scheduled_inputs[index];
            item.state = ScheduledInputState::Sent;
            item.sent_at_ms = Some(now_ms);
            item.last_error = None;
        }
        // The last round of a bounded plan already announced its completion.
        if !self.scheduled_inputs[index].is_completed_plan() {
            self.flash("scheduled input sent");
        }
    }

    fn finish_scheduled_repeat(
        &mut self,
        index: usize,
        history: Option<usize>,
        now_ms: i64,
        sent: bool,
        reason: Option<&str>,
    ) {
        match self.scheduled_inputs[index].finish_repeat_round(now_ms, sent, reason) {
            Ok(record) => {
                if let Some(slot) = history {
                    self.scheduled_inputs[slot] = record;
                } else {
                    self.scheduled_inputs.push(record);
                }
                if self.scheduled_inputs[index].is_completed_plan() {
                    self.flash("scheduled plan completed");
                }
            }
            Err(error) => {
                // A successful PTY write stays a sent fact even if no next timestamp fits.
                if sent {
                    self.scheduled_inputs[index].sent_at_ms = Some(now_ms);
                    if let Some(repeat) = self.scheduled_inputs[index].repeat.as_mut() {
                        repeat.sent_count = repeat.sent_count.saturating_add(1);
                    }
                    if let Some(slot) = history {
                        self.scheduled_inputs[slot].state = ScheduledInputState::Sent;
                        self.scheduled_inputs[slot].sent_at_ms = Some(now_ms);
                    }
                }
                self.scheduled_inputs[index].pause_repeat(Some(error));
            }
        }
    }

    fn scheduled_delivery_failed(&mut self, index: usize, history: Option<usize>, reason: &str) {
        let item = &mut self.scheduled_inputs[index];
        if item.repeat.is_some() {
            item.pause_repeat(Some(reason));
        } else {
            item.state = ScheduledInputState::NeedsAttention;
            item.last_error = Some(reason.into());
        }
        if let Some(slot) = history {
            self.scheduled_inputs[slot].state = ScheduledInputState::NeedsAttention;
            self.scheduled_inputs[slot].last_error = Some(reason.into());
        }
    }

    /// Type `text` into session `index`; with `submit`, return the Enter to
    /// press a moment later as its own write. Shared by scheduled input and
    /// Session Connect (ADR-0267, spec 6.3).
    pub(crate) fn type_agent_text(
        &mut self,
        index: usize,
        text: &str,
        submit: bool,
    ) -> io::Result<Option<DelayedEnter>> {
        self.write_agent_text(index, text)?;
        Ok(submit.then(|| DelayedEnter {
            idx: index,
            written_ms: u64::try_from(config::epoch_ms()).unwrap_or(0),
            delay: submit_delay(text),
        }))
    }

    /// Type `text` into session `index` as one paste (`encoded_text_for_session`).
    ///
    /// The text is automatic: it clears "needs input" like user input but does
    /// not record human input, so it never delays Session Connect delivery.
    pub(crate) fn write_agent_text(&mut self, index: usize, text: &str) -> io::Result<()> {
        let bytes = self.encoded_text_for_session(index, text).ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, "Session is no longer available")
        })?;
        self.write_agent_bytes(index, &bytes)
    }

    /// Press the Enter for text typed at `written_ms`, unless a person typed
    /// into the session since then: the Enter would send their text too, so
    /// the text stays in the input box for them (Session Connect spec 6.3,
    /// 6.4).
    pub(crate) fn press_agent_enter(&mut self, idx: usize, written_ms: u64) {
        let Some(session) = self.sessions.get(idx).and_then(Option::as_ref) else {
            return;
        };
        if session.activity.last_human_input_ms() > written_ms {
            return;
        }
        // A failed Enter shows up as a turn that never starts: Session
        // Connect moves on after `BUSY_WAIT`; a scheduled item was already
        // recorded as sent with its text.
        if let Ok(bytes) = self.agent_enter_bytes(idx) {
            let _ = self.write_agent_bytes(idx, &bytes);
        }
    }

    pub(crate) fn agent_enter_bytes(&self, index: usize) -> io::Result<Vec<u8>> {
        let session = self
            .sessions
            .get(index)
            .and_then(Option::as_ref)
            .ok_or_else(|| {
                io::Error::new(io::ErrorKind::NotFound, "Session is no longer available")
            })?;
        let win32 = session.screen.lock_or_recover().modes().win32_input_mode;
        // The Unicode encoder maps newline to real VK_RETURN events;
        // a carriage-return character alone has virtual key zero.
        Ok(crate::terminal_handler::terminal_text_bytes(
            if win32 { "\n" } else { "\r" },
            win32,
        ))
    }

    /// Whether MuxDock may type into `session` itself: what scheduled input
    /// targets, plus a shared-project Agent tab holding control, which
    /// Session Connect types into (ADR-0287). Scheduled input still refuses
    /// shared-project tabs in its own checks.
    pub(crate) fn agent_text_writable(session: &crate::session::TerminalSession) -> bool {
        Self::schedule_capable(session)
            || (session.tool != muxdock_core::tool::ToolKind::Shell
                && session.exit_state.is_none()
                && session
                    .project_share
                    .as_ref()
                    .is_some_and(crate::shared_project_connection::ProjectTerminal::can_input))
    }

    fn write_agent_bytes(&mut self, index: usize, bytes: &[u8]) -> io::Result<()> {
        if let Some(handle) = self.terminal_states.get(&index) {
            handle.lock_or_recover().clear_selection_for_user_input();
        }
        {
            let session = self
                .sessions
                .get(index)
                .and_then(Option::as_ref)
                .filter(|session| Self::agent_text_writable(session))
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::NotFound, "Session is no longer available")
                })?;
            let mut writer = session
                .writer
                .lock()
                .map_err(|_| io::Error::other("Terminal writer is unavailable"))?;
            writer.write_all(bytes)?;
            writer.flush()?;
            drop(writer);
            session.activity.note_user_input();
        }
        self.observe_codex_pty_input(index, bytes);
        Ok(())
    }

    pub(crate) fn pause_scheduled_repeat(&mut self, id: &str) {
        if let Some(item) = self.scheduled_inputs.iter_mut().find(|item| item.id == id)
            && item.state.is_active()
            && item.state != ScheduledInputState::Sending
            && item.pause_repeat(None)
            && self
                .scheduled_input_store
                .try_replace(&self.scheduled_inputs)
                .is_err()
        {
            self.scheduled_input_project_error = Some("Could not save scheduled tasks".into());
        }
    }

    pub(crate) fn resume_scheduled_repeat(&mut self, id: &str, target: &ScheduledResumeTarget) {
        let Some(session) = self
            .sessions
            .get(target.session_idx)
            .and_then(Option::as_ref)
            .filter(|session| {
                Self::schedule_capable(session)
                    && Self::scheduled_session_token(session) == target.session_token
            })
        else {
            self.scheduled_input_project_error =
                Some("That session is no longer available. Choose another session.".into());
            return;
        };
        if self.locate_terminal(target.session_idx).is_none() {
            return;
        }
        let Some(index) = self.scheduled_inputs.iter().position(|item| {
            item.id == id
                && item.repeat.is_some()
                && item.repeat_origin.is_none()
                && item.state == ScheduledInputState::Paused
        }) else {
            return;
        };
        let mut resumed = self.scheduled_inputs[index].clone();
        let now_ms = config::epoch_ms();
        let skipped = match resumed.resume_repeat(now_ms) {
            Ok(skipped) => skipped,
            Err(error) => {
                self.scheduled_input_project_error = Some(error.into());
                return;
            }
        };
        resumed.session_idx = target.session_idx;
        resumed.session_token.clone_from(&target.session_token);
        resumed.tool = Self::scheduled_tool_wire(session.tool).into();
        resumed.target_label = self.scheduled_target_label(session);
        resumed.project = self.scheduled_project_snapshot(target.session_idx);
        resumed.session_id = self.scheduled_native_session_id(target.session_idx);
        if let Some(repeat) = resumed.repeat.as_mut() {
            repeat.bound_at_ms = now_ms;
        }
        let mut records = self.scheduled_inputs.clone();
        records[index] = resumed;
        if let Some(skipped) = skipped {
            records.push(skipped);
        }
        trim_repeat_history(&mut records, REPEAT_HISTORY_CAP);
        if self.scheduled_input_store.try_replace(&records).is_err() {
            self.scheduled_input_project_error = Some("Could not save scheduled tasks".into());
            return;
        }
        self.scheduled_inputs = records;
        self.scheduled_input_project_error = None;
    }
}
