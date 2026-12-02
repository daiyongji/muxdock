//! Durable one-shot input, recurring plans, and per-round delivery history.

use crate::project_view::{Project, ProjectTarget};
use serde::{Deserialize, Serialize};

/// Saved project context for displaying a schedule and explicitly opening its
/// project later. This is separate from the original PTY delivery identity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduledProject {
    #[serde(default)]
    pub project_id: Option<String>,
    pub name: String,
    pub path: String,
    pub target: ProjectTarget,
}

impl ScheduledProject {
    #[must_use]
    pub fn from_project(project_id: Option<String>, project: &Project) -> Self {
        Self {
            project_id,
            name: project.name.clone(),
            path: project.path.clone(),
            target: project.target.clone(),
        }
    }

    #[must_use]
    pub fn as_project(&self) -> Project {
        Project {
            name: self.name.clone(),
            path: self.path.clone(),
            target: self.target.clone(),
        }
    }

    /// Names and catalog IDs never substitute for the actual launch location.
    #[must_use]
    pub fn matches_project(&self, project: &Project) -> bool {
        self.target == project.target && same_project_path(&self.path, &project.path, &self.target)
    }

    #[must_use]
    pub fn location_label(&self) -> String {
        match &self.target {
            ProjectTarget::Local => "Local".to_owned(),
            ProjectTarget::Wsl { distro } => format!("WSL · {distro}"),
            ProjectTarget::Ssh { host, user, port } => {
                let host = if user.is_empty() {
                    host.clone()
                } else {
                    format!("{user}@{host}")
                };
                port.map_or_else(
                    || format!("SSH · {host}"),
                    |port| format!("SSH · {host}:{port}"),
                )
            }
        }
    }
}

fn same_project_path(left: &str, right: &str, target: &ProjectTarget) -> bool {
    let clean = |path: &str| {
        let path = if *target == ProjectTarget::Local {
            path.replace('\\', "/")
        } else {
            path.to_owned()
        };
        let drive_root =
            path.len() == 3 && path.as_bytes().get(1) == Some(&b':') && path.ends_with('/');
        let mut path = if path.len() > 1 && !drive_root {
            path.trim_end_matches('/').to_owned()
        } else {
            path
        };
        // Drive/UNC paths are Windows paths even when the model is tested on
        // another platform. Unix/SSH/WSL names retain case sensitivity.
        if *target == ProjectTarget::Local
            && (path.as_bytes().get(1) == Some(&b':') || path.starts_with("//"))
        {
            path.make_ascii_lowercase();
        }
        path
    };
    clean(left) == clean(right)
}

/// The maximum time a ready-gated schedule waits after its due time.
pub const READY_GRACE_MS: i64 = 30 * 60 * 1000;

pub const MIN_REPEAT_INTERVAL_MS: i64 = 60_000;
pub const MAX_REPEAT_INTERVAL_MS: i64 = 10_080 * 3_600_000;
pub const REPEAT_HISTORY_CAP: usize = 256;
pub const MAX_REPEAT_SENDS: u64 = 999;

/// A user's change to an editable task (ADR-0251).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScheduledEdit {
    pub text: String,
    pub submit: bool,
    pub wait_for_ready: bool,
    /// The new (next) send time; `None` keeps the current one.
    pub due_at_ms: Option<i64>,
    /// The plan's cadence and end; `None` makes or keeps a one-shot.
    pub repeat: Option<RepeatEdit>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RepeatEdit {
    pub interval_ms: i64,
    pub max_sends: Option<u64>,
    pub until_ms: Option<i64>,
}

/// A fixed cadence bound to an explicitly selected owned transport.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepeatSchedule {
    pub interval_ms: i64,
    pub anchor_at_ms: i64,
    pub bound_at_ms: i64,
    #[serde(default)]
    pub sent_count: u64,
    #[serde(default)]
    pub skipped_count: u64,
    /// The plan completes after this many successful sends. Skipped rounds
    /// do not count: nothing reached the Agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_sends: Option<u64>,
    /// Nothing is sent after this UTC time; the plan completes instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until_ms: Option<i64>,
}

impl RepeatSchedule {
    /// Whether a plan whose next slot is `next_due_ms` has nothing left to send.
    #[must_use]
    pub fn is_exhausted(&self, next_due_ms: i64) -> bool {
        self.max_sends.is_some_and(|max| self.sent_count >= max)
            || self.until_ms.is_some_and(|until| next_due_ms > until)
    }

    /// The end time has passed, so no round may be sent any more.
    #[must_use]
    pub fn has_ended(&self, now_ms: i64) -> bool {
        self.until_ms.is_some_and(|until| now_ms > until)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryDecision {
    NotDue,
    Wait,
    Send,
    Skip,
    Unavailable,
}

/// Lifecycle state persisted with a scheduled input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScheduledInputState {
    Scheduled,
    WaitingForAgent,
    Sending,
    Sent,
    Cancelled,
    NeedsAttention,
    Paused,
    Skipped,
}

impl ScheduledInputState {
    #[must_use]
    pub const fn is_active(self) -> bool {
        matches!(
            self,
            Self::Scheduled | Self::WaitingForAgent | Self::Sending
        )
    }

    #[must_use]
    pub const fn is_finished(self) -> bool {
        matches!(
            self,
            Self::Sent | Self::Cancelled | Self::NeedsAttention | Self::Skipped
        )
    }
}

/// One-shot text delivery bound to one exact `MuxDock` session instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScheduledInput {
    pub id: String,
    /// Arena slot at creation time. The session token is authoritative; the
    /// index is retained for display/debugging and fast lookup.
    pub session_idx: usize,
    /// Process/session start and monotonic screen identity. This must survive
    /// allocator reuse without allowing an old schedule to address a new PTY.
    pub session_token: String,
    /// Provider wire name: `claude`, `codex`, or `opencode`.
    pub tool: String,
    /// Compact target shown in the schedule list.
    pub target_label: String,
    /// Optional for records written before project context was persisted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ScheduledProject>,
    /// Native conversation ID for explicitly reopening this task's session.
    /// This does not grant a new delivery target after PTY closure/restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub text: String,
    pub submit: bool,
    pub wait_for_ready: bool,
    pub due_at_ms: i64,
    /// Set when the due time is first observed while waiting for readiness.
    #[serde(default)]
    pub ready_deadline_ms: Option<i64>,
    pub created_at_ms: i64,
    pub state: ScheduledInputState,
    #[serde(default)]
    pub sent_at_ms: Option<i64>,
    #[serde(default)]
    pub last_error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat: Option<RepeatSchedule>,
    /// Frozen per-round records cannot become delivery targets or retried tasks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat_origin: Option<String>,
    /// One bounded record may summarize several missed cadence slots.
    #[serde(default)]
    pub skipped_rounds: u64,
}

impl ScheduledInput {
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        id: String,
        session_idx: usize,
        session_token: String,
        tool: String,
        target_label: String,
        text: String,
        submit: bool,
        wait_for_ready: bool,
        due_at_ms: i64,
        created_at_ms: i64,
    ) -> Self {
        Self {
            id,
            session_idx,
            session_token,
            tool,
            target_label,
            project: None,
            session_id: None,
            text,
            submit,
            wait_for_ready,
            due_at_ms,
            ready_deadline_ms: None,
            created_at_ms,
            state: ScheduledInputState::Scheduled,
            sent_at_ms: None,
            last_error: None,
            repeat: None,
            repeat_origin: None,
            skipped_rounds: 0,
        }
    }

    /// Configure a recurring plan at the current first due time.
    ///
    /// # Errors
    /// Rejects out-of-range intervals and immutable delivery records.
    pub fn set_repeat(&mut self, interval_ms: i64) -> Result<(), &'static str> {
        if !(MIN_REPEAT_INTERVAL_MS..=MAX_REPEAT_INTERVAL_MS).contains(&interval_ms) {
            return Err("Choose a repeat interval between 1 minute and 10080 hours");
        }
        if self.repeat_origin.is_some() {
            return Err("A delivery record cannot become a repeat plan");
        }
        self.repeat = Some(RepeatSchedule {
            interval_ms,
            anchor_at_ms: self.due_at_ms,
            bound_at_ms: self.created_at_ms,
            sent_count: 0,
            skipped_count: 0,
            max_sends: None,
            until_ms: None,
        });
        Ok(())
    }

    /// Bound a new plan by a number of successful sends and/or an end time.
    ///
    /// # Errors
    /// Rejects non-plans, a count outside `1..=MAX_REPEAT_SENDS`, and an end
    /// time before the first send (the plan would never send anything).
    pub fn limit_repeat(
        &mut self,
        max_sends: Option<u64>,
        until_ms: Option<i64>,
    ) -> Result<(), &'static str> {
        let due_at_ms = self.due_at_ms;
        let repeat = self.repeat.as_mut().ok_or("This is not a repeat plan")?;
        if max_sends.is_some_and(|max| !(1..=MAX_REPEAT_SENDS).contains(&max)) {
            return Err("Enter a number of sends between 1 and 999");
        }
        if until_ms.is_some_and(|until| until < due_at_ms) {
            return Err("The end time must be after the first send");
        }
        repeat.max_sends = max_sends;
        repeat.until_ms = until_ms;
        Ok(())
    }

    /// A plan that ran out of sends or time. It is finished history, never a
    /// delivery target, and stays distinguishable from a user stop.
    #[must_use]
    pub fn is_completed_plan(&self) -> bool {
        self.repeat.is_some() && self.state == ScheduledInputState::Sent
    }

    #[must_use]
    pub fn is_removable(&self) -> bool {
        self.state.is_finished()
            && (self.repeat.is_none()
                || matches!(
                    self.state,
                    ScheduledInputState::Cancelled | ScheduledInputState::Sent
                ))
    }

    #[must_use]
    pub fn delivery_decision(&self, now_ms: i64, available: bool, ready: bool) -> DeliveryDecision {
        if self.repeat_origin.is_some()
            || !matches!(
                self.state,
                ScheduledInputState::Scheduled | ScheduledInputState::WaitingForAgent
            )
            || self.due_at_ms > now_ms
        {
            return DeliveryDecision::NotDue;
        }
        if !available {
            return DeliveryDecision::Unavailable;
        }
        if let Some(repeat) = &self.repeat {
            if !(MIN_REPEAT_INTERVAL_MS..=MAX_REPEAT_INTERVAL_MS).contains(&repeat.interval_ms) {
                return DeliveryDecision::Unavailable;
            }
            let window = repeat.interval_ms.min(READY_GRACE_MS);
            if i128::from(now_ms) >= i128::from(self.due_at_ms) + i128::from(window)
                || repeat.has_ended(now_ms)
            {
                return DeliveryDecision::Skip;
            }
        }
        if self.wait_for_ready && !ready {
            DeliveryDecision::Wait
        } else {
            DeliveryDecision::Send
        }
    }

    /// Advance from the existing cadence, never from actual delivery time.
    /// Arithmetic uses a wider domain so wall-clock gaps cannot overflow.
    fn repeat_future(&self, now_ms: i64) -> Result<(i64, u64), &'static str> {
        let repeat = self.repeat.as_ref().ok_or("This is not a repeat plan")?;
        if !(MIN_REPEAT_INTERVAL_MS..=MAX_REPEAT_INTERVAL_MS).contains(&repeat.interval_ms) {
            return Err("Choose a repeat interval between 1 minute and 10080 hours");
        }
        if self.due_at_ms > now_ms {
            return Ok((self.due_at_ms, 0));
        }
        let steps =
            (i128::from(now_ms) - i128::from(self.due_at_ms)) / i128::from(repeat.interval_ms) + 1;
        let due = i128::from(self.due_at_ms) + steps * i128::from(repeat.interval_ms);
        Ok((
            i64::try_from(due).map_err(|_| "The schedule reached its time limit")?,
            u64::try_from(steps).map_err(|_| "The schedule reached its time limit")?,
        ))
    }

    /// Produce a separate frozen result; the live plan keeps its own identity.
    ///
    /// # Errors
    /// Rejects missing/invalid intervals, rounds not yet due and timestamp overflow.
    pub fn finish_repeat_round(
        &mut self,
        now_ms: i64,
        sent: bool,
        reason: Option<&str>,
    ) -> Result<Self, &'static str> {
        let (next, steps) = self.repeat_future(now_ms)?;
        if steps == 0 {
            return Err("This round is not due");
        }
        // Slots after the end time never existed, so they are not "skipped".
        let steps = match self.repeat.as_ref() {
            Some(RepeatSchedule {
                interval_ms,
                until_ms: Some(until),
                ..
            }) if *until >= self.due_at_ms => {
                let in_window = (i128::from(*until) - i128::from(self.due_at_ms))
                    / i128::from(*interval_ms)
                    + 1;
                steps.min(u64::try_from(in_window).unwrap_or(u64::MAX))
            }
            _ => steps,
        };
        let mut record = self.clone();
        record.id = format!("{}-round-{}", self.id, self.due_at_ms);
        record.repeat = None;
        record.repeat_origin = Some(self.id.clone());
        record.created_at_ms = now_ms;
        record.ready_deadline_ms = None;
        record.state = if sent {
            ScheduledInputState::Sent
        } else {
            ScheduledInputState::Skipped
        };
        record.sent_at_ms = sent.then_some(now_ms);
        record.last_error = reason.map(str::to_owned);
        record.skipped_rounds = steps.saturating_sub(u64::from(sent));
        let exhausted = self.repeat.as_mut().is_some_and(|repeat| {
            repeat.sent_count = repeat.sent_count.saturating_add(u64::from(sent));
            repeat.skipped_count = repeat.skipped_count.saturating_add(record.skipped_rounds);
            repeat.is_exhausted(next)
        });
        if sent {
            self.sent_at_ms = Some(now_ms);
        }
        self.ready_deadline_ms = None;
        self.last_error = None;
        if exhausted {
            // Completed plans keep their completion time, like a user stop.
            self.due_at_ms = now_ms;
            self.state = ScheduledInputState::Sent;
        } else {
            self.due_at_ms = next;
            self.state = ScheduledInputState::Scheduled;
        }
        Ok(record)
    }

    /// Finish a paused plan whose end time has passed; resuming it could
    /// never send anything again.
    pub fn complete_ended_pause(&mut self, now_ms: i64) -> bool {
        let Some(until) = self.repeat.as_ref().and_then(|repeat| repeat.until_ms) else {
            return false;
        };
        if self.state != ScheduledInputState::Paused
            || self.repeat_origin.is_some()
            || now_ms <= until
        {
            return false;
        }
        self.state = ScheduledInputState::Sent;
        self.due_at_ms = until;
        self.ready_deadline_ms = None;
        self.last_error = Some("The end time passed while the plan was paused".into());
        true
    }

    pub fn pause_repeat(&mut self, reason: Option<&str>) -> bool {
        if self.repeat.is_none()
            || self.repeat_origin.is_some()
            || self.state.is_finished()
            || self.state == ScheduledInputState::Paused
        {
            return false;
        }
        self.state = ScheduledInputState::Paused;
        self.ready_deadline_ms = None;
        self.last_error = reason.map(str::to_owned);
        true
    }

    /// Whether the user may still change this task (ADR-0251): an unsent
    /// one-shot or plan that is not being delivered right now. Per-round
    /// records, sent, stopped and in-flight tasks are fixed history.
    #[must_use]
    pub fn is_editable(&self) -> bool {
        self.repeat_origin.is_none()
            && match self.state {
                ScheduledInputState::Scheduled
                | ScheduledInputState::WaitingForAgent
                | ScheduledInputState::Paused => true,
                // A one-shot that failed can be given a new time; a plan
                // that fails is paused instead.
                ScheduledInputState::NeedsAttention => self.repeat.is_none(),
                ScheduledInputState::Sending
                | ScheduledInputState::Sent
                | ScheduledInputState::Cancelled
                | ScheduledInputState::Skipped => false,
            }
    }

    /// Replace what an editable task sends and when (ADR-0251). Everything
    /// is checked first; on an error the task is unchanged. A plan keeps
    /// its sent and skipped counts. A paused plan stays paused; anything
    /// else becomes scheduled again.
    ///
    /// # Errors
    /// Rejects tasks that are no longer editable, intervals and counts out of
    /// range, an end that would already be reached, and turning a plan that
    /// has run into a one-shot.
    pub fn apply_edit(&mut self, edit: ScheduledEdit) -> Result<(), &'static str> {
        if !self.is_editable() {
            return Err("This task can no longer be edited");
        }
        let mut next = self.clone();
        next.text = edit.text;
        next.submit = edit.submit;
        next.wait_for_ready = edit.wait_for_ready;
        if let Some(due_at_ms) = edit.due_at_ms {
            next.due_at_ms = due_at_ms;
        }
        match (next.repeat.as_mut(), edit.repeat) {
            (Some(plan), Some(change)) => {
                if !(MIN_REPEAT_INTERVAL_MS..=MAX_REPEAT_INTERVAL_MS).contains(&change.interval_ms)
                {
                    return Err("Choose a repeat interval between 1 minute and 10080 hours");
                }
                if change
                    .max_sends
                    .is_some_and(|max| !(1..=MAX_REPEAT_SENDS).contains(&max))
                {
                    return Err("Enter a number of sends between 1 and 999");
                }
                if change.max_sends.is_some_and(|max| max <= plan.sent_count) {
                    return Err("The number of sends must be more than the sends already made");
                }
                if change.until_ms.is_some_and(|until| until < next.due_at_ms) {
                    return Err("The end time must be after the first send");
                }
                plan.interval_ms = change.interval_ms;
                plan.max_sends = change.max_sends;
                plan.until_ms = change.until_ms;
                if edit.due_at_ms.is_some() {
                    plan.anchor_at_ms = next.due_at_ms;
                }
            }
            (Some(plan), None) => {
                if plan.sent_count > 0 || plan.skipped_count > 0 {
                    return Err(
                        "A plan that has already run cannot become a one-time task; stop it and create a new one",
                    );
                }
                next.repeat = None;
            }
            (None, Some(change)) => {
                next.set_repeat(change.interval_ms)?;
                next.limit_repeat(change.max_sends, change.until_ms)?;
            }
            (None, None) => {}
        }
        next.ready_deadline_ms = None;
        next.last_error = None;
        if next.state != ScheduledInputState::Paused {
            next.state = ScheduledInputState::Scheduled;
        }
        *self = next;
        Ok(())
    }

    /// Explicit resume drops missed slots and never makes a stale round due now.
    ///
    /// # Errors
    /// Rejects non-paused plans, invalid intervals and timestamp overflow.
    pub fn resume_repeat(&mut self, now_ms: i64) -> Result<Option<Self>, &'static str> {
        if self.state != ScheduledInputState::Paused || self.repeat_origin.is_some() {
            return Err("Only a paused repeat plan can be resumed");
        }
        let skipped = if self.due_at_ms <= now_ms {
            Some(self.finish_repeat_round(
                now_ms,
                false,
                Some("Missed rounds were skipped while the plan was paused"),
            )?)
        } else {
            self.repeat_future(now_ms)?;
            None
        };
        if self.is_completed_plan() {
            // The end time passed during the pause: nothing is left to resume.
            return Ok(skipped);
        }
        self.state = ScheduledInputState::Scheduled;
        self.ready_deadline_ms = None;
        self.last_error = None;
        Ok(skipped)
    }

    /// The point at which a ready-gated schedule must stop waiting.
    #[must_use]
    pub const fn ready_deadline(&self) -> i64 {
        let grace = match &self.repeat {
            Some(repeat) if repeat.interval_ms < READY_GRACE_MS => repeat.interval_ms,
            _ => READY_GRACE_MS,
        };
        self.due_at_ms.saturating_add(grace)
    }

    /// Short single-line preview for cards and toasts.
    #[must_use]
    pub fn preview(&self, max_chars: usize) -> String {
        let one_line = self.text.split_whitespace().collect::<Vec<_>>().join(" ");
        let mut preview: String = one_line.chars().take(max_chars).collect();
        if one_line.chars().count() > max_chars {
            preview.push('…');
        }
        preview
    }
}

/// Remove a finished record by ID. Active delivery targets remain untouched.
pub fn remove_finished_record(schedules: &mut Vec<ScheduledInput>, id: &str) -> bool {
    let before = schedules.len();
    schedules.retain(|schedule| schedule.id != id || !schedule.is_removable());
    schedules.len() != before
}

/// Explicitly dismiss finished history, including failures awaiting attention.
/// Return the number removed while preserving all active records verbatim.
pub fn clear_finished_records(schedules: &mut Vec<ScheduledInput>) -> usize {
    let before = schedules.len();
    schedules.retain(|schedule| !schedule.is_removable());
    before - schedules.len()
}

/// Cold startup never renews a process-owned transport or replays sending intent.
pub fn pause_restored_repeats(schedules: &mut [ScheduledInput]) -> bool {
    let mut changed = false;
    for schedule in schedules {
        if schedule.repeat.is_some() && schedule.state != ScheduledInputState::Cancelled {
            changed |= schedule.pause_repeat(Some(
                "MuxDock restarted. Choose a session to resume this plan.",
            ));
        }
        if schedule.state == ScheduledInputState::Sending
            || (schedule.repeat_origin.is_some() && schedule.state.is_active())
        {
            schedule.state = ScheduledInputState::NeedsAttention;
            schedule.last_error =
                Some("Delivery was interrupted; it will not be repeated automatically".into());
            changed = true;
        }
    }
    changed
}

/// Bound routine generated history; failures, plans and user-created tasks survive.
pub fn trim_repeat_history(schedules: &mut Vec<ScheduledInput>, cap: usize) {
    let mut history: Vec<_> = schedules
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            item.repeat_origin.is_some()
                && matches!(
                    item.state,
                    ScheduledInputState::Sent
                        | ScheduledInputState::Skipped
                        | ScheduledInputState::Cancelled
                )
        })
        .map(|(index, item)| (index, item.created_at_ms, item.due_at_ms))
        .collect();
    history.sort_by_key(|&(index, created, due)| (created, due, index));
    let remove: std::collections::BTreeSet<_> = history
        .iter()
        .take(history.len().saturating_sub(cap))
        .map(|&(index, _, _)| index)
        .collect();
    let mut index = 0;
    schedules.retain(|_| {
        let keep = !remove.contains(&index);
        index += 1;
        keep
    });
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn sample() -> ScheduledInput {
        ScheduledInput::new(
            "schedule-1".into(),
            3,
            "session-token".into(),
            "codex".into(),
            "api-server · SSH".into(),
            "continue\nplease retry".into(),
            true,
            true,
            1_000,
            500,
        )
    }

    fn edit(text: &str, due_at_ms: Option<i64>, repeat: Option<RepeatEdit>) -> ScheduledEdit {
        ScheduledEdit {
            text: text.into(),
            submit: false,
            wait_for_ready: false,
            due_at_ms,
            repeat,
        }
    }

    /// 2026-11-29: a defined task could not be changed, only stopped.
    #[test]
    fn an_unsent_one_shot_is_edited_in_place() {
        let mut task = sample();
        task.state = ScheduledInputState::WaitingForAgent;
        task.ready_deadline_ms = Some(9);
        task.apply_edit(edit("new text", Some(5_000), None))
            .unwrap();
        assert_eq!(task.id, "schedule-1", "the same task, not a new one");
        assert_eq!((task.text.as_str(), task.due_at_ms), ("new text", 5_000));
        assert!(!task.submit && !task.wait_for_ready);
        assert_eq!(task.state, ScheduledInputState::Scheduled);
        assert_eq!(task.ready_deadline_ms, None);

        // Keeping the time keeps the old due time.
        task.apply_edit(edit("again", None, None)).unwrap();
        assert_eq!(task.due_at_ms, 5_000);
    }

    #[test]
    fn a_plan_keeps_its_history_and_stays_paused_when_edited() {
        let mut plan = sample();
        plan.set_repeat(600_000).unwrap();
        plan.repeat.as_mut().unwrap().sent_count = 2;
        plan.state = ScheduledInputState::Paused;
        let change = RepeatEdit {
            interval_ms: 1_200_000,
            max_sends: Some(5),
            until_ms: None,
        };
        plan.apply_edit(edit("plan", Some(8_000), Some(change)))
            .unwrap();
        let repeat = plan.repeat.as_ref().unwrap();
        assert_eq!(repeat.sent_count, 2, "history is kept");
        assert_eq!((repeat.interval_ms, repeat.max_sends), (1_200_000, Some(5)));
        assert_eq!(
            repeat.anchor_at_ms, 8_000,
            "the next round counts from the edit"
        );
        assert_eq!(plan.state, ScheduledInputState::Paused);
    }

    #[test]
    fn a_bad_edit_changes_nothing() {
        let mut plan = sample();
        plan.set_repeat(600_000).unwrap();
        plan.repeat.as_mut().unwrap().sent_count = 3;
        let before = plan.clone();
        let too_few = RepeatEdit {
            interval_ms: 600_000,
            max_sends: Some(3),
            until_ms: None,
        };
        assert!(plan.apply_edit(edit("x", None, Some(too_few))).is_err());
        assert!(
            plan.apply_edit(edit("x", None, None)).is_err(),
            "a plan that ran cannot become a one-shot"
        );
        assert_eq!(plan, before);
    }

    #[test]
    fn sent_stopped_in_flight_and_round_records_are_not_editable() {
        for state in [
            ScheduledInputState::Sending,
            ScheduledInputState::Sent,
            ScheduledInputState::Cancelled,
            ScheduledInputState::Skipped,
        ] {
            let mut task = sample();
            task.state = state;
            assert!(!task.is_editable(), "{state:?}");
            assert!(task.apply_edit(edit("x", None, None)).is_err());
        }
        let mut record = sample();
        record.repeat_origin = Some("plan".into());
        assert!(!record.is_editable());
        let mut failed = sample();
        failed.state = ScheduledInputState::NeedsAttention;
        assert!(failed.is_editable(), "a failed one-shot can get a new time");
        failed.set_repeat(600_000).unwrap();
        assert!(!failed.is_editable(), "a failing plan is paused instead");
    }

    #[test]
    fn a_fresh_one_shot_can_become_a_plan() {
        let mut task = sample();
        let change = RepeatEdit {
            interval_ms: 600_000,
            max_sends: Some(2),
            until_ms: None,
        };
        task.apply_edit(edit("plan", Some(2_000), Some(change)))
            .unwrap();
        let repeat = task.repeat.as_ref().unwrap();
        assert_eq!((repeat.interval_ms, repeat.max_sends), (600_000, Some(2)));
        assert_eq!(repeat.anchor_at_ms, 2_000);
    }

    #[test]
    fn ready_deadline_is_thirty_minutes_after_due_time() {
        assert_eq!(sample().ready_deadline(), 1_000 + READY_GRACE_MS);
    }

    #[test]
    fn preview_flattens_newlines_and_bounds_text() {
        assert_eq!(sample().preview(12), "continue ple…");
        assert_eq!(sample().preview(64), "continue please retry");
    }

    #[test]
    fn state_activity_is_explicit() {
        assert!(ScheduledInputState::Scheduled.is_active());
        assert!(ScheduledInputState::WaitingForAgent.is_active());
        assert!(ScheduledInputState::Sending.is_active());
        assert!(!ScheduledInputState::Sent.is_active());
        assert!(ScheduledInputState::NeedsAttention.is_finished());
    }

    #[test]
    fn removing_history_preserves_active_records_and_unrelated_finished_records() {
        for state in [
            ScheduledInputState::Scheduled,
            ScheduledInputState::WaitingForAgent,
            ScheduledInputState::Sending,
            ScheduledInputState::Sent,
            ScheduledInputState::Cancelled,
            ScheduledInputState::NeedsAttention,
        ] {
            let mut target = sample();
            target.state = state;
            target.session_id = Some("original-conversation".into());
            let mut other = sample();
            other.id = "unrelated".into();
            other.state = ScheduledInputState::Sent;
            let original = vec![target, other.clone()];
            let mut schedules = original.clone();
            assert_eq!(
                remove_finished_record(&mut schedules, "schedule-1"),
                state.is_finished()
            );
            if state.is_finished() {
                assert_eq!(schedules, vec![other]);
            } else {
                assert_eq!(schedules, original);
            }
            assert!(!remove_finished_record(&mut schedules, "missing-id"));
            assert!(!remove_finished_record(&mut schedules, "schedule-1"));
        }
    }

    #[test]
    fn clearing_history_preserves_pending_waiting_and_sending_records_verbatim() {
        let mut schedules: Vec<_> = [
            ScheduledInputState::Scheduled,
            ScheduledInputState::Sent,
            ScheduledInputState::WaitingForAgent,
            ScheduledInputState::Cancelled,
            ScheduledInputState::Sending,
            ScheduledInputState::NeedsAttention,
        ]
        .into_iter()
        .enumerate()
        .map(|(index, state)| {
            let mut schedule = sample();
            schedule.id = format!("record-{index}");
            schedule.state = state;
            schedule.session_id = Some(format!("conversation-{index}"));
            schedule.ready_deadline_ms = Some(123_456);
            schedule
        })
        .collect();
        let active = vec![
            schedules[0].clone(),
            schedules[2].clone(),
            schedules[4].clone(),
        ];
        assert_eq!(clear_finished_records(&mut schedules), 3);
        assert_eq!(schedules, active);
        assert_eq!(clear_finished_records(&mut schedules), 0);
    }

    #[test]
    fn legacy_schedule_decodes_without_project_context() -> Result<(), serde_json::Error> {
        let old = serde_json::to_value(sample())?;
        assert!(old.get("project").is_none());
        assert!(old.get("session_id").is_none());
        let decoded: ScheduledInput = serde_json::from_value(old)?;
        assert!(decoded.project.is_none());
        assert!(decoded.session_id.is_none());
        Ok(())
    }

    #[test]
    fn project_context_survives_round_trip_for_local_wsl_and_ssh() -> Result<(), serde_json::Error>
    {
        for target in [
            ProjectTarget::Local,
            ProjectTarget::Wsl {
                distro: "Ubuntu".into(),
            },
            ProjectTarget::Ssh {
                host: "nova".into(),
                user: "carol".into(),
                port: Some(2222),
            },
        ] {
            let mut schedule = sample();
            schedule.session_id = Some("ses_original-123".into());
            schedule.project = Some(ScheduledProject::from_project(
                Some("project-id".into()),
                &Project {
                    name: "install".into(),
                    path: "/git/install".into(),
                    target,
                },
            ));
            let json = serde_json::to_string(&schedule)?;
            assert_eq!(serde_json::from_str::<ScheduledInput>(&json)?, schedule);
        }
        Ok(())
    }

    #[test]
    fn same_name_different_path_host_or_distro_cannot_match() {
        let original = Project {
            name: "install".into(),
            path: "/git/install".into(),
            target: ProjectTarget::Ssh {
                host: "nova".into(),
                user: "carol".into(),
                port: None,
            },
        };
        let snapshot = ScheduledProject::from_project(Some("id".into()), &original);
        let mut other = original.clone();
        other.path = "/other/install".into();
        assert!(!snapshot.matches_project(&other));
        other = original.clone();
        other.target = ProjectTarget::Ssh {
            host: "homebox".into(),
            user: "carol".into(),
            port: None,
        };
        assert!(!snapshot.matches_project(&other));
        other = original;
        other.name = "renamed".into();
        assert!(snapshot.matches_project(&other));
        other.target = ProjectTarget::Wsl {
            distro: "Ubuntu".into(),
        };
        let wsl = ScheduledProject::from_project(None, &other);
        other.target = ProjectTarget::Wsl {
            distro: "Debian".into(),
        };
        assert!(!wsl.matches_project(&other));
    }

    #[test]
    fn windows_paths_normalize_but_unix_case_and_drive_relative_paths_stay_distinct() {
        let original = Project {
            name: "app".into(),
            path: "D:\\Git\\app\\".into(),
            target: ProjectTarget::Local,
        };
        let snapshot = ScheduledProject::from_project(None, &original);
        let mut other = original;
        other.path = "d:/git/app".into();
        assert!(snapshot.matches_project(&other));
        other.path = "D:".into();
        let drive_relative = ScheduledProject::from_project(None, &other);
        other.path = "D:/".into();
        assert!(!drive_relative.matches_project(&other));
        other.path = "/Git/app".into();
        other.target = ProjectTarget::Local;
        let unix = ScheduledProject::from_project(None, &other);
        other.path = "/git/app".into();
        assert!(!unix.matches_project(&other));
    }

    fn repeat_sample(interval_ms: i64) -> ScheduledInput {
        let mut item = sample();
        assert!(item.set_repeat(interval_ms).is_ok());
        item
    }

    #[test]
    fn repeated_delivery_has_frozen_history_and_keeps_fixed_cadence() {
        let mut item = repeat_sample(3_600_000);
        let mut record = item.finish_repeat_round(301_000, true, None).unwrap();
        assert_eq!(item.due_at_ms, 3_601_000);
        assert_eq!(item.state, ScheduledInputState::Scheduled);
        assert_eq!(item.repeat.as_ref().unwrap().sent_count, 1);
        assert_eq!(item.sent_at_ms, Some(301_000));
        assert_eq!(record.due_at_ms, 1_000);
        assert_eq!(record.sent_at_ms, Some(301_000));
        assert_eq!(record.state, ScheduledInputState::Sent);
        assert!(record.repeat.is_none());
        assert_eq!(record.repeat_origin.as_deref(), Some("schedule-1"));
        assert_eq!(record.session_token, item.session_token);
        assert_eq!(
            record.delivery_decision(4_000_000, true, true),
            DeliveryDecision::NotDue
        );
        assert!(record.set_repeat(60_000).is_err());
    }

    #[test]
    fn overdue_repeat_skips_expired_rounds_even_if_agent_is_ready() {
        let mut item = repeat_sample(60_000);
        assert_eq!(item.ready_deadline(), 61_000);
        assert_eq!(
            item.delivery_decision(60_999, true, false),
            DeliveryDecision::Wait
        );
        assert_eq!(
            item.delivery_decision(61_000, true, true),
            DeliveryDecision::Skip
        );
        let record = item
            .finish_repeat_round(185_000, false, Some("busy"))
            .unwrap();
        assert_eq!(item.due_at_ms, 241_000);
        assert_eq!(record.skipped_rounds, 4);
        assert_eq!(item.repeat.as_ref().unwrap().skipped_count, 4);
        assert_eq!(item.repeat.as_ref().unwrap().sent_count, 0);
        assert_eq!(record.state, ScheduledInputState::Skipped);
        assert_eq!(
            item.delivery_decision(185_000, true, true),
            DeliveryDecision::NotDue
        );
    }

    #[test]
    fn repeat_readiness_keeps_thirty_minute_limit_and_busy_override() {
        let mut item = repeat_sample(3 * 3_600_000);
        assert_eq!(
            item.delivery_decision(1_000, true, false),
            DeliveryDecision::Wait
        );
        assert_eq!(
            item.delivery_decision(1_000, false, true),
            DeliveryDecision::Unavailable
        );
        item.wait_for_ready = false;
        assert_eq!(
            item.delivery_decision(1_000, true, false),
            DeliveryDecision::Send
        );
        assert_eq!(
            item.delivery_decision(1_000 + READY_GRACE_MS, true, true),
            DeliveryDecision::Skip
        );
    }

    #[test]
    fn repeat_pause_resume_drops_missed_slots_and_never_rewinds() {
        let mut item = repeat_sample(60_000);
        assert!(item.pause_repeat(None));
        assert_eq!(
            item.delivery_decision(185_000, true, true),
            DeliveryDecision::NotDue
        );
        let skipped = item.resume_repeat(185_000).unwrap().unwrap();
        assert_eq!(skipped.skipped_rounds, 4);
        assert_eq!(item.due_at_ms, 241_000);
        assert!(item.pause_repeat(None));
        assert!(item.resume_repeat(100).unwrap().is_none());
        assert_eq!(item.due_at_ms, 241_000);
        assert!(item.resume_repeat(200).is_err());
    }

    #[test]
    fn cleanup_and_bounded_history_keep_active_and_paused_plans() {
        let mut active = repeat_sample(60_000);
        let first = active.finish_repeat_round(1_000, true, None).unwrap();
        let second = active.finish_repeat_round(61_000, true, None).unwrap();
        let mut paused = active.clone();
        paused.id = "paused-plan".into();
        paused.pause_repeat(None);
        let mut records = vec![
            first,
            active.clone(),
            sample(),
            second.clone(),
            paused.clone(),
        ];
        trim_repeat_history(&mut records, 1);
        assert_eq!(records, [active.clone(), sample(), second, paused.clone()]);
        assert_eq!(clear_finished_records(&mut records), 1);
        assert_eq!(records, [active, sample(), paused]);
        assert!(!remove_finished_record(&mut records, "paused-plan"));
        records[2].state = ScheduledInputState::Cancelled;
        assert!(remove_finished_record(&mut records, "paused-plan"));
    }

    #[test]
    fn restart_pauses_plans_and_seals_unconfirmed_rounds_without_replay() {
        let mut plan = repeat_sample(60_000);
        plan.state = ScheduledInputState::Sending;
        let mut pending = sample();
        pending.repeat_origin = Some(plan.id.clone());
        pending.state = ScheduledInputState::Sending;
        let mut once = sample();
        once.state = ScheduledInputState::Sending;
        let mut records = vec![plan, pending, once];
        assert!(pause_restored_repeats(&mut records));
        assert_eq!(records[0].state, ScheduledInputState::Paused);
        assert_eq!(records[1].state, ScheduledInputState::NeedsAttention);
        assert_eq!(records[2].state, ScheduledInputState::NeedsAttention);
        assert!(
            records
                .iter()
                .all(|item| item.delivery_decision(99_000, true, true) == DeliveryDecision::NotDue)
        );
        assert!(!pause_restored_repeats(&mut records));
    }

    #[test]
    fn legacy_json_stays_one_shot_and_repeat_round_trips() {
        let mut legacy = serde_json::to_value(sample()).unwrap();
        legacy.as_object_mut().unwrap().remove("skipped_rounds");
        let decoded: ScheduledInput = serde_json::from_value(legacy).unwrap();
        assert!(decoded.repeat.is_none());
        assert!(decoded.repeat_origin.is_none());
        let repeat = repeat_sample(3 * 3_600_000);
        let json = serde_json::to_string(&repeat).unwrap();
        assert_eq!(
            serde_json::from_str::<ScheduledInput>(&json).unwrap(),
            repeat
        );
    }

    #[test]
    fn count_limited_plan_completes_after_its_last_successful_send() {
        let mut item = repeat_sample(60_000);
        item.limit_repeat(Some(2), None).unwrap();
        item.finish_repeat_round(1_000, true, None).unwrap();
        assert_eq!(item.state, ScheduledInputState::Scheduled);
        // A skipped round reached nobody, so it does not use up a send.
        item.finish_repeat_round(61_000 + READY_GRACE_MS, false, Some("busy"))
            .unwrap();
        assert_eq!(item.state, ScheduledInputState::Scheduled);
        let due = item.due_at_ms;
        item.finish_repeat_round(due, true, None).unwrap();
        assert_eq!(item.state, ScheduledInputState::Sent);
        assert!(item.is_completed_plan());
        assert_eq!(item.due_at_ms, due);
        assert_eq!(item.repeat.as_ref().unwrap().sent_count, 2);
        assert_eq!(
            item.delivery_decision(i64::MAX / 2, true, true),
            DeliveryDecision::NotDue
        );
        // Finished, not paused: a restart cannot revive it, and it can be removed.
        let mut records = vec![item.clone()];
        assert!(!pause_restored_repeats(&mut records));
        assert_eq!(records[0], item);
        assert!(item.is_removable());
    }

    #[test]
    fn end_time_completes_the_plan_after_its_last_slot() {
        let mut item = repeat_sample(60_000);
        // Slots 1_000, 61_000 and 121_000 fit; 181_000 is after the end.
        item.limit_repeat(None, Some(150_000)).unwrap();
        item.finish_repeat_round(1_000, true, None).unwrap();
        item.finish_repeat_round(61_000, true, None).unwrap();
        assert_eq!(item.state, ScheduledInputState::Scheduled);
        assert_eq!(item.due_at_ms, 121_000);
        item.finish_repeat_round(121_500, true, None).unwrap();
        assert!(item.is_completed_plan());
        assert_eq!(item.due_at_ms, 121_500);
        assert_eq!(item.repeat.as_ref().unwrap().sent_count, 3);
    }

    #[test]
    fn nothing_is_sent_after_the_end_time_even_while_waiting() {
        let mut item = repeat_sample(3 * 3_600_000);
        item.limit_repeat(None, Some(10_000)).unwrap();
        assert_eq!(
            item.delivery_decision(10_000, true, false),
            DeliveryDecision::Wait
        );
        assert_eq!(
            item.delivery_decision(10_001, true, true),
            DeliveryDecision::Skip
        );
        let record = item
            .finish_repeat_round(10_001, false, Some("ended"))
            .unwrap();
        assert!(item.is_completed_plan());
        // Only the one slot inside the window counts as skipped.
        assert_eq!(record.skipped_rounds, 1);
        assert_eq!(item.repeat.as_ref().unwrap().skipped_count, 1);
    }

    #[test]
    fn paused_plan_past_its_end_completes_instead_of_resuming() {
        let mut item = repeat_sample(60_000);
        item.limit_repeat(None, Some(100_000)).unwrap();
        assert!(item.pause_repeat(None));
        assert!(!item.complete_ended_pause(100_000));
        let mut resumed = item.clone();
        assert!(resumed.resume_repeat(500_000).unwrap().is_some());
        assert!(resumed.is_completed_plan());
        assert!(item.complete_ended_pause(100_001));
        assert!(item.is_completed_plan());
        assert_eq!(item.due_at_ms, 100_000);
        assert!(!item.complete_ended_pause(200_000));
        assert!(item.resume_repeat(200_000).is_err());
    }

    #[test]
    fn limits_are_validated_and_old_plans_stay_unbounded() {
        let mut once = sample();
        assert!(once.limit_repeat(Some(3), None).is_err());
        let mut item = repeat_sample(60_000);
        assert!(item.limit_repeat(Some(0), None).is_err());
        assert!(item.limit_repeat(Some(MAX_REPEAT_SENDS + 1), None).is_err());
        assert!(item.limit_repeat(None, Some(999)).is_err());
        assert!(item.limit_repeat(Some(1), Some(1_000)).is_ok());
        let mut legacy = serde_json::to_value(repeat_sample(60_000)).unwrap();
        let repeat = legacy["repeat"].as_object_mut().unwrap();
        assert!(!repeat.contains_key("max_sends"));
        assert!(!repeat.contains_key("until_ms"));
        repeat.remove("sent_count");
        let decoded: ScheduledInput = serde_json::from_value(legacy).unwrap();
        let repeat = decoded.repeat.unwrap();
        assert_eq!((repeat.max_sends, repeat.until_ms), (None, None));
        let json = serde_json::to_string(&item).unwrap();
        assert_eq!(serde_json::from_str::<ScheduledInput>(&json).unwrap(), item);
    }

    #[test]
    fn interval_and_timestamp_overflow_fail_without_mutating_plan() {
        let mut item = sample();
        assert!(item.set_repeat(0).is_err());
        assert!(item.set_repeat(59_999).is_err());
        assert!(item.set_repeat(MAX_REPEAT_INTERVAL_MS + 1).is_err());
        item.due_at_ms = i64::MAX - 10;
        item.set_repeat(60_000).unwrap();
        let before = item.clone();
        assert!(item.finish_repeat_round(i64::MAX, false, None).is_err());
        assert_eq!(item, before);
        assert_eq!(
            item.delivery_decision(i64::MAX - 11, true, true),
            DeliveryDecision::NotDue
        );
    }
}
