//! Fixed-scope, read-only Manager snapshots. These projections expose stored
//! facts, not current native activity or input authority. No query takes a file
//! lock, creates data, collects receipts, resolves messages or probes a process.

use std::collections::BTreeMap;
use std::fmt;
use std::io::{self, Write};

use muxdock_core::manager::{
    Agent, Delivery, EventId, Goal, GoalId, LocationSnapshot, ManagerLedger, Run, RunId, RunOrigin,
    SessionSnapshot, Task, TaskId, TaskPhase,
};
use muxdock_core::manager_dependencies::{DependencyStatus, ResolvedDependency, TaskDependency};
use muxdock_core::manager_dispatch::InputPhase;
use muxdock_core::manager_messages::{
    Message, MessageAttribution, MessageDirection, MessageId, MessageKind, MessageProcessing,
};
use muxdock_core::manager_workspace::{
    ManagerId, ManagerProject, ManagerWorkspace, NativeLaunchBudget,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::manager_workspace_store::FileManagerWorkspaces;

pub const READ_VIEW_VERSION: u32 = 1;
pub const MAX_PAGE_LIMIT: usize = 32;
pub const MAX_VIEW_BYTES: usize = 512 * 1024;
pub const MAX_PREVIEW_BYTES: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IdPage {
    #[serde(default = "default_limit")]
    pub limit: usize,
    pub after_id: Option<String>,
    pub expected_ledger_revision: Option<u64>,
}
impl Default for IdPage {
    fn default() -> Self {
        Self {
            limit: default_limit(),
            after_id: None,
            expected_ledger_revision: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MessagePage {
    #[serde(default = "default_limit")]
    pub limit: usize,
    pub after_sequence: Option<u64>,
    pub expected_ledger_revision: Option<u64>,
}
impl Default for MessagePage {
    fn default() -> Self {
        Self {
            limit: default_limit(),
            after_sequence: None,
            expected_ledger_revision: None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MessageFilter {
    #[default]
    All,
    PendingInbox,
    UnreceivedOutbox,
    ReceivedOutboxPendingProcessing,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "view", rename_all = "snake_case", deny_unknown_fields)]
pub enum ReadQuery {
    ProjectContext {
        project_id: String,
        query: crate::manager_project_context::ContextQuery,
    },
    Overview {},
    Goals {
        #[serde(default)]
        page: IdPage,
    },
    Goal {
        goal_id: GoalId,
    },
    Tasks {
        goal_id: Option<GoalId>,
        project_id: Option<String>,
        #[serde(default)]
        page: IdPage,
    },
    Task {
        task_id: TaskId,
        spec_revision: Option<u64>,
    },
    Runs {
        task_id: TaskId,
        #[serde(default)]
        page: IdPage,
    },
    Run {
        run_id: RunId,
    },
    Messages {
        task_id: Option<TaskId>,
        run_id: Option<RunId>,
        #[serde(default)]
        filter: MessageFilter,
        #[serde(default)]
        page: MessagePage,
    },
    Message {
        message_id: MessageId,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum ReadCursor {
    Id { after_id: String },
    Message { after_sequence: u64 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReadView {
    pub view_version: u32,
    pub config_revision: u64,
    pub ledger_revision: u64,
    pub snapshot_only: bool,
    pub data: Value,
    pub next_cursor: Option<ReadCursor>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadError {
    InvalidQuery,
    NotFound,
    StaleRevision { expected: u64, actual: u64 },
    Unavailable,
    TooLarge,
}
impl ReadError {
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Self::InvalidQuery => "invalid_query",
            Self::NotFound => "not_found",
            Self::StaleRevision { .. } => "stale_revision",
            Self::Unavailable => "unavailable",
            Self::TooLarge => "too_large",
        }
    }
}
impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidQuery => "Invalid Manager read query or cursor.",
            Self::NotFound => "The requested Manager record was not found.",
            Self::StaleRevision { .. } => "The Manager ledger changed; restart pagination.",
            Self::Unavailable => "The Manager snapshot is unavailable.",
            Self::TooLarge => "The requested Manager view exceeds the output limit.",
        })
    }
}
impl std::error::Error for ReadError {}

/// Host configuration fixes the Manager identity and store for this reader.
/// Neither a query nor a cursor can select another Manager or filesystem root.
#[derive(Debug, Clone)]
pub struct ManagerReader {
    store: FileManagerWorkspaces,
    manager_id: ManagerId,
}
impl ManagerReader {
    #[must_use]
    pub fn new(store: FileManagerWorkspaces, manager_id: ManagerId) -> Self {
        Self { store, manager_id }
    }

    pub fn read(&self, query: ReadQuery) -> Result<ReadView, ReadError> {
        let saved = self
            .store
            .load(&self.manager_id)
            .map_err(|_| ReadError::Unavailable)?;
        let mut output = ProjectionBudget {
            remaining: MAX_VIEW_BYTES,
        };
        let (data, next_cursor) = match query {
            ReadQuery::ProjectContext { project_id, query } => {
                let value =
                    crate::manager_project_context::read(&self.store, &saved, &project_id, query)
                        .map_err(|error| match error {
                        crate::manager_project_context::ContextError::InvalidRequest => {
                            ReadError::InvalidQuery
                        }
                        crate::manager_project_context::ContextError::NotFound
                        | crate::manager_project_context::ContextError::NotLinked => {
                            ReadError::NotFound
                        }
                        crate::manager_project_context::ContextError::TooLarge => {
                            ReadError::TooLarge
                        }
                        _ => ReadError::Unavailable,
                    })?;
                let current = self
                    .store
                    .load(&self.manager_id)
                    .map_err(|_| ReadError::Unavailable)?;
                if current.revision() != saved.revision() {
                    return Err(ReadError::Unavailable);
                }
                (output.value(&value)?, None)
            }
            query => project_query(&saved, query, &mut output)?,
        };
        let view = ReadView {
            view_version: READ_VIEW_VERSION,
            config_revision: saved.revision(),
            ledger_revision: saved.ledger().revision(),
            snapshot_only: true,
            data,
            next_cursor,
        };
        let mut size = CountBytes {
            count: 0,
            exceeded: false,
        };
        serde_json::to_writer(&mut size, &view).map_err(|_| {
            if size.exceeded {
                ReadError::TooLarge
            } else {
                ReadError::Unavailable
            }
        })?;
        Ok(view)
    }
}

fn project_query(
    saved: &ManagerWorkspace,
    query: ReadQuery,
    output: &mut ProjectionBudget,
) -> Result<(Value, Option<ReadCursor>), ReadError> {
    let ledger = saved.ledger();
    match query {
        ReadQuery::ProjectContext { .. } => Err(ReadError::InvalidQuery),
        ReadQuery::Overview {} => Ok((output.value(&Overview::new(saved))?, None)),
        ReadQuery::Goal { goal_id } => {
            let goal = ledger.goals().get(&goal_id).ok_or(ReadError::NotFound)?;
            Ok((output.value(&GoalView::new(&goal_id, goal, true))?, None))
        }
        ReadQuery::Task {
            task_id,
            spec_revision,
        } => {
            let task = ledger.tasks().get(&task_id).ok_or(ReadError::NotFound)?;
            Ok((
                output.value(&TaskView::new(&task_id, task, spec_revision, true, ledger)?)?,
                None,
            ))
        }
        ReadQuery::Run { run_id } => {
            let run = ledger.runs().get(&run_id).ok_or(ReadError::NotFound)?;
            Ok((
                output.value(&RunView::new(&run_id, run, ledger, true)?)?,
                None,
            ))
        }
        ReadQuery::Message { message_id } => {
            let message = ledger
                .messages()
                .messages()
                .get(&message_id)
                .ok_or(ReadError::NotFound)?;
            Ok((output.value(&MessageView::new(message, true))?, None))
        }
        ReadQuery::Goals { page } => page_ids(
            ledger
                .goals()
                .iter()
                .map(|(id, goal)| (&id.0, (id, goal)))
                .collect(),
            &page,
            ledger.revision(),
            output,
            |(id, goal), output| output.value(&GoalView::new(id, goal, false)),
        ),
        ReadQuery::Tasks {
            goal_id,
            project_id,
            page,
        } => page_tasks(
            ledger,
            goal_id.as_ref(),
            project_id.as_deref(),
            &page,
            output,
        ),
        ReadQuery::Runs { task_id, page } => {
            if !ledger.tasks().contains_key(&task_id) {
                return Err(ReadError::NotFound);
            }
            page_ids(
                ledger
                    .runs()
                    .iter()
                    .filter(|(_, run)| run.task_id == task_id)
                    .map(|(id, run)| (&id.0, (id, run)))
                    .collect(),
                &page,
                ledger.revision(),
                output,
                |(id, run), output| output.value(&RunView::new(id, run, ledger, false)?),
            )
        }
        ReadQuery::Messages {
            task_id,
            run_id,
            filter,
            page,
        } => page_messages(
            ledger,
            task_id.as_ref(),
            run_id.as_ref(),
            filter,
            &page,
            output,
        ),
    }
}

fn page_tasks(
    ledger: &ManagerLedger,
    goal_id: Option<&GoalId>,
    project_id: Option<&str>,
    page: &IdPage,
    output: &mut ProjectionBudget,
) -> Result<(Value, Option<ReadCursor>), ReadError> {
    if goal_id.is_some_and(|id| !ledger.goals().contains_key(id)) {
        return Err(ReadError::NotFound);
    }
    let mut tasks = Vec::new();
    for (id, task) in ledger.tasks() {
        if goal_id.is_none_or(|id| task.goal_id.as_ref() == Some(id))
            && project_id.is_none_or(|id| task.project_id == id)
        {
            tasks.push((&id.0, (id, task)));
        }
    }
    page_ids(
        tasks,
        page,
        ledger.revision(),
        output,
        |(id, task), output| output.value(&TaskView::new(id, task, None, false, ledger)?),
    )
}

fn validate_page(
    limit: usize,
    has_cursor: bool,
    expected: Option<u64>,
    revision: u64,
) -> Result<(), ReadError> {
    if !(1..=MAX_PAGE_LIMIT).contains(&limit) || (has_cursor && expected.is_none()) {
        return Err(ReadError::InvalidQuery);
    }
    if let Some(expected) = expected
        && expected != revision
    {
        return Err(ReadError::StaleRevision {
            expected,
            actual: revision,
        });
    }
    Ok(())
}

fn page_ids<T>(
    items: Vec<(&String, T)>,
    page: &IdPage,
    revision: u64,
    output: &mut ProjectionBudget,
    project: impl Fn(T, &mut ProjectionBudget) -> Result<Value, ReadError>,
) -> Result<(Value, Option<ReadCursor>), ReadError> {
    validate_page(
        page.limit,
        page.after_id.is_some(),
        page.expected_ledger_revision,
        revision,
    )?;
    let start = match &page.after_id {
        Some(cursor) => {
            items
                .iter()
                .position(|(id, _)| *id == cursor)
                .ok_or(ReadError::InvalidQuery)?
                + 1
        }
        None => 0,
    };
    let end = (start + page.limit).min(items.len());
    let cursor = (end < items.len()).then(|| ReadCursor::Id {
        after_id: items[end - 1].0.clone(),
    });
    let mut rows = Vec::with_capacity(end - start);
    for (_, item) in items.into_iter().skip(start).take(page.limit) {
        rows.push(project(item, output)?);
    }
    Ok((Value::Array(rows), cursor))
}

fn page_messages(
    ledger: &ManagerLedger,
    task_id: Option<&TaskId>,
    run_id: Option<&RunId>,
    filter: MessageFilter,
    page: &MessagePage,
    output: &mut ProjectionBudget,
) -> Result<(Value, Option<ReadCursor>), ReadError> {
    validate_page(
        page.limit,
        page.after_sequence.is_some(),
        page.expected_ledger_revision,
        ledger.revision(),
    )?;
    if task_id.is_some_and(|id| !ledger.tasks().contains_key(id)) {
        return Err(ReadError::NotFound);
    }
    if let Some(run_id) = run_id {
        let run = ledger.runs().get(run_id).ok_or(ReadError::NotFound)?;
        if task_id.is_some_and(|id| &run.task_id != id) {
            return Err(ReadError::InvalidQuery);
        }
    }
    let mut items: Vec<_> = ledger
        .messages()
        .messages()
        .values()
        .filter(|message| {
            task_id.is_none_or(|id| &message.draft.attribution.task_id == id)
                && run_id.is_none_or(|id| {
                    message
                        .draft
                        .attribution
                        .run
                        .as_ref()
                        .is_some_and(|run| &run.run_id == id)
                })
                && filter.matches(message)
        })
        .collect();
    items.sort_unstable_by_key(|message| message.sequence);
    let start = match page.after_sequence {
        Some(cursor) => {
            items
                .iter()
                .position(|message| message.sequence == cursor)
                .ok_or(ReadError::InvalidQuery)?
                + 1
        }
        None => 0,
    };
    let end = (start + page.limit).min(items.len());
    let mut rows = Vec::with_capacity(end - start);
    for message in &items[start..end] {
        rows.push(output.value(&MessageView::new(message, false))?);
    }
    let cursor = (end < items.len()).then(|| ReadCursor::Message {
        after_sequence: items[end - 1].sequence,
    });
    Ok((Value::Array(rows), cursor))
}

impl MessageFilter {
    fn matches(self, message: &Message) -> bool {
        match self {
            Self::All => true,
            Self::PendingInbox => {
                message.draft.direction == MessageDirection::Inbox
                    && message.processing == MessageProcessing::Pending
            }
            Self::UnreceivedOutbox => {
                message.draft.direction == MessageDirection::Outbox && !message.received
            }
            Self::ReceivedOutboxPendingProcessing => {
                message.draft.direction == MessageDirection::Outbox
                    && message.received
                    && message.processing == MessageProcessing::Pending
            }
        }
    }
}

#[derive(Serialize)]
struct Preview<'a> {
    text: &'a str,
    truncated: bool,
    total_bytes: usize,
}
#[derive(Serialize)]
#[serde(untagged)]
enum TextView<'a> {
    Full(&'a str),
    Preview(Preview<'a>),
}
impl<'a> TextView<'a> {
    fn new(text: &'a str, full: bool) -> Self {
        if full {
            return Self::Full(text);
        }
        let mut end = text.len().min(MAX_PREVIEW_BYTES);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        Self::Preview(Preview {
            text: &text[..end],
            truncated: end < text.len(),
            total_bytes: text.len(),
        })
    }
}

#[derive(Serialize)]
struct Overview<'a> {
    manager_id: &'a ManagerId,
    name: TextView<'a>,
    agent: Agent,
    linked_projects: usize,
    /// Recorded links only; no catalog, directory or native availability claim.
    /// Borrow the map so escaped output is bounded before materializing a view.
    project_memberships: &'a BTreeMap<String, ManagerProject>,
    native_manager_session: Option<ManagerSessionSummary<'a>>,
    native_launch_budget: NativeLaunchBudget,
    local_native_launch_attempts: u64,
    goals: usize,
    tasks: usize,
    runs: usize,
    messages: usize,
    pending_inbox: usize,
    unreceived_outbox: usize,
    received_outbox_pending_processing: usize,
}
impl<'a> Overview<'a> {
    fn new(saved: &'a ManagerWorkspace) -> Self {
        let ledger = saved.ledger();
        let count = |filter: MessageFilter| {
            ledger
                .messages()
                .messages()
                .values()
                .filter(|m| filter.matches(m))
                .count()
        };
        Self {
            manager_id: saved.id(),
            name: TextView::new(&saved.settings().name, false),
            agent: saved.settings().agent,
            linked_projects: saved.projects().len(),
            project_memberships: saved.projects(),
            native_manager_session: ledger.manager_session().map(ManagerSessionSummary::new),
            native_launch_budget: saved.native_launch_budget(),
            local_native_launch_attempts: saved.local_native_launch_attempts(),
            goals: ledger.goals().len(),
            tasks: ledger.tasks().len(),
            runs: ledger.runs().len(),
            messages: ledger.messages().messages().len(),
            pending_inbox: count(MessageFilter::PendingInbox),
            unreceived_outbox: count(MessageFilter::UnreceivedOutbox),
            received_outbox_pending_processing: count(
                MessageFilter::ReceivedOutboxPendingProcessing,
            ),
        }
    }
}

/// Persisted observations only. A past binding/exit does not describe current
/// process liveness or grant input, replacement, or complete-cessation authority.
#[derive(Serialize)]
struct ManagerSessionSummary<'a> {
    session_id: &'a muxdock_core::manager_session::ManagerSessionId,
    agent: Agent,
    launch_id: &'a str,
    native_session_id: &'a str,
    control_generation: u64,
    directory_at_claim: &'a str,
    child_pid: Option<u32>,
    binding_observed: bool,
    child_exit_observed: bool,
    directory_reserved: bool,
}
impl<'a> ManagerSessionSummary<'a> {
    fn new(session: &'a muxdock_core::manager_session::ManagerSession) -> Self {
        Self {
            session_id: &session.launch.session.session_id,
            agent: session.launch.agent,
            launch_id: &session.launch.session.launch_id,
            native_session_id: &session.launch.session.native_session_id,
            control_generation: session.launch.session.control_generation,
            directory_at_claim: &session.launch.directory.canonical_at_claim,
            child_pid: session.child_pid,
            binding_observed: session.binding_observed,
            child_exit_observed: session.exit_observed,
            directory_reserved: true,
        }
    }
}

#[derive(Serialize)]
struct GoalView<'a> {
    id: &'a GoalId,
    objective: TextView<'a>,
    acceptance: TextView<'a>,
}
impl<'a> GoalView<'a> {
    fn new(id: &'a GoalId, goal: &'a Goal, full: bool) -> Self {
        Self {
            id,
            objective: TextView::new(&goal.objective, full),
            acceptance: TextView::new(&goal.acceptance, full),
        }
    }
}

#[derive(Serialize)]
struct TaskView<'a> {
    id: &'a TaskId,
    goal_id: &'a Option<GoalId>,
    project_id: &'a str,
    current_revision: usize,
    selected_revision: u64,
    phase: &'static str,
    latest_run: &'a Option<RunId>,
    acceptance_recorded: bool,
    selected_dependencies: TaskDependencyView<'a>,
    current_dependencies: TaskDependencyView<'a>,
    objective: TextView<'a>,
    scope: TextView<'a>,
    acceptance: TextView<'a>,
}
impl<'a> TaskView<'a> {
    fn new(
        id: &'a TaskId,
        task: &'a Task,
        revision: Option<u64>,
        full: bool,
        ledger: &ManagerLedger,
    ) -> Result<Self, ReadError> {
        let selected_revision = revision.unwrap_or(task.revisions.len() as u64);
        let index = selected_revision
            .checked_sub(1)
            .and_then(|n| usize::try_from(n).ok())
            .ok_or(ReadError::InvalidQuery)?;
        let spec = task.revisions.get(index).ok_or(ReadError::NotFound)?;
        let phase = match task.phase {
            TaskPhase::Ready => "ready",
            TaskPhase::Dispatching => "dispatching",
            TaskPhase::Executing => "executing",
            TaskPhase::AwaitingAcceptance => "awaiting_acceptance",
            TaskPhase::Accepted => "accepted",
        };
        let selected_dependencies = TaskDependencyView::new(id, task, selected_revision, ledger)?;
        let current_dependencies = if selected_revision == task.revisions.len() as u64 {
            selected_dependencies.clone()
        } else {
            TaskDependencyView::new(id, task, task.revisions.len() as u64, ledger)?
        };
        Ok(Self {
            id,
            goal_id: &task.goal_id,
            project_id: &task.project_id,
            current_revision: task.revisions.len(),
            selected_revision,
            phase,
            latest_run: &task.latest_run,
            acceptance_recorded: task.acceptance_evidence.is_some(),
            selected_dependencies,
            current_dependencies,
            objective: TextView::new(&spec.objective, full),
            scope: TextView::new(&spec.scope, full),
            acceptance: TextView::new(&spec.acceptance, full),
        })
    }
}

/// Requirements belong to this exact Task revision. Status is evaluated from
/// the loaded ledger snapshot, never a historical status or an input permit.
#[derive(Clone, Serialize)]
struct TaskDependencyView<'a> {
    task_revision: u64,
    requirements: &'a [TaskDependency],
    status_in_snapshot: DependencyStatus,
}
impl<'a> TaskDependencyView<'a> {
    fn new(
        task_id: &TaskId,
        task: &'a Task,
        task_revision: u64,
        ledger: &ManagerLedger,
    ) -> Result<Self, ReadError> {
        let index = task_revision
            .checked_sub(1)
            .and_then(|revision| usize::try_from(revision).ok())
            .ok_or(ReadError::Unavailable)?;
        Ok(Self {
            task_revision,
            requirements: task.dependencies.get(index).ok_or(ReadError::Unavailable)?,
            status_in_snapshot: ledger
                .dependency_status(task_id, task_revision)
                .map_err(|_| ReadError::Unavailable)?,
        })
    }
}

#[derive(Serialize)]
struct StoredRunState {
    delivery: Delivery,
    native_launch_attempted: bool,
    local_directory_recorded: bool,
    input_phase: Option<InputPhase>,
    #[serde(flatten)]
    execution: StoredExecutionFacts,
    #[serde(flatten)]
    claude: StoredClaudeObservationFacts,
    cancellation_requested: bool,
}
#[derive(Serialize)]
struct StoredExecutionFacts {
    started: bool,
    report_recorded: bool,
    stopped_evidence_recorded: bool,
}
#[derive(Serialize)]
struct StoredClaudeObservationFacts {
    claude_prompt_observation_recorded: bool,
    claude_stop_observation_recorded: bool,
}
#[derive(Serialize)]
struct RunView<'a> {
    id: &'a RunId,
    task_id: &'a TaskId,
    origin: RunOrigin,
    command: Option<&'a muxdock_core::manager_command::NativeCommandState>,
    /// A durable retired-intent source, never a cessation or acceptance receipt.
    retired_by: Option<&'a EventId>,
    task_revision: u64,
    current_task_revision: u64,
    dependencies_at_prepare: &'a [ResolvedDependency],
    dependency_status_in_snapshot: DependencyStatus,
    location: &'a LocationSnapshot,
    session: &'a SessionSnapshot,
    stored: StoredRunState,
    input: TextView<'a>,
    report: Option<TextView<'a>>,
}
impl<'a> RunView<'a> {
    fn new(
        id: &'a RunId,
        run: &'a Run,
        ledger: &ManagerLedger,
        full: bool,
    ) -> Result<Self, ReadError> {
        let task = ledger
            .tasks()
            .get(&run.task_id)
            .ok_or(ReadError::Unavailable)?;
        Ok(Self {
            id,
            task_id: &run.task_id,
            origin: run.origin,
            command: run.command.as_ref(),
            retired_by: run.retired_by.as_ref(),
            task_revision: run.task_revision,
            current_task_revision: task.revisions.len() as u64,
            dependencies_at_prepare: &run.dependencies,
            dependency_status_in_snapshot: ledger
                .dependency_status(&run.task_id, run.task_revision)
                .map_err(|_| ReadError::Unavailable)?,
            location: &run.location,
            session: &run.session,
            stored: StoredRunState {
                delivery: run.delivery,
                native_launch_attempted: run.native_launch_attempted,
                local_directory_recorded: run.local_directory.is_some(),
                input_phase: run.native_input.as_ref().map(|state| state.phase),
                execution: StoredExecutionFacts {
                    started: run.started,
                    report_recorded: run.report.is_some(),
                    stopped_evidence_recorded: run.stopped_evidence.is_some(),
                },
                claude: StoredClaudeObservationFacts {
                    claude_prompt_observation_recorded: run.claude_turn.is_some(),
                    claude_stop_observation_recorded: run
                        .claude_turn
                        .as_ref()
                        .is_some_and(|turn| turn.stop_hook_active.is_some()),
                },
                cancellation_requested: ledger.messages().has_cancellation(id),
            },
            input: TextView::new(&run.input, full),
            report: run.report.as_deref().map(|text| TextView::new(text, full)),
        })
    }
}

#[derive(Serialize)]
struct ProcessingView<'a> {
    state: &'static str,
    source_event: Option<&'a EventId>,
}
#[derive(Serialize)]
struct MessageView<'a> {
    id: &'a MessageId,
    sequence: u64,
    attribution: &'a MessageAttribution,
    direction: MessageDirection,
    kind: &'a MessageKind,
    received: bool,
    processing: ProcessingView<'a>,
    body: TextView<'a>,
}
impl<'a> MessageView<'a> {
    fn new(message: &'a Message, full: bool) -> Self {
        let processing = match &message.processing {
            MessageProcessing::Pending => ProcessingView {
                state: "pending",
                source_event: None,
            },
            MessageProcessing::Resolved { source_event } => ProcessingView {
                state: "resolved",
                source_event: Some(source_event),
            },
            MessageProcessing::Acknowledged { source_event } => ProcessingView {
                state: "acknowledged",
                source_event: Some(source_event),
            },
        };
        Self {
            id: &message.draft.id,
            sequence: message.sequence,
            attribution: &message.draft.attribution,
            direction: message.draft.direction,
            kind: &message.draft.kind,
            received: message.received,
            processing,
            body: TextView::new(&message.draft.body, full),
        }
    }
}

fn default_limit() -> usize {
    16
}

struct ProjectionBudget {
    remaining: usize,
}
impl ProjectionBudget {
    fn value(&mut self, data: &impl Serialize) -> Result<Value, ReadError> {
        let mut encoded = LimitedBytes {
            bytes: Vec::new(),
            limit: self.remaining,
            exceeded: false,
        };
        serde_json::to_writer(&mut encoded, data).map_err(|_| {
            if encoded.exceeded {
                ReadError::TooLarge
            } else {
                ReadError::Unavailable
            }
        })?;
        self.remaining -= encoded.bytes.len();
        serde_json::from_slice(&encoded.bytes).map_err(|_| ReadError::Unavailable)
    }
}
struct LimitedBytes {
    bytes: Vec<u8>,
    limit: usize,
    exceeded: bool,
}
impl Write for LimitedBytes {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.bytes.len().saturating_add(bytes.len()) > self.limit {
            self.exceeded = true;
            return Err(io::Error::other("read view limit"));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
struct CountBytes {
    count: usize,
    exceeded: bool,
}
impl Write for CountBytes {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.count.saturating_add(bytes.len()) > MAX_VIEW_BYTES {
            self.exceeded = true;
            return Err(io::Error::other("read view limit"));
        }
        self.count += bytes.len();
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
#[path = "manager_read_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "manager_retirement_read_tests.rs"]
mod retirement_tests;
