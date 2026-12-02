//! Fixed-scope planning only: explicit Goal/Task operations can atomically
//! resolve original inbox messages and queue answers. No Run or input authority.
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;

use muxdock_core::manager::{
    Change, DecisionRequest, EventId, GoalId, LedgerError, OperationId, RunRef, TaskId, TaskSpec,
};
use muxdock_core::manager_dependencies::TaskDependency;
use muxdock_core::manager_messages::{
    MAX_MESSAGE_BYTES, Message, MessageAttribution, MessageDirection, MessageDraft, MessageEvent,
    MessageKind, MessageProcessing, MessageRef,
};
use muxdock_core::manager_workspace::{ManagerId, ManagerWorkspace, WorkspaceError};
use serde::{Deserialize, Serialize};

use crate::manager_decisions::{ResolveAnswer, ResolveMessageRef};
use crate::manager_store::ManagerStoreError;
use crate::manager_workspace_store::FileManagerWorkspaces;

pub const MAX_PLAN_OPERATIONS: usize = 16;
pub const MAX_PLAN_MESSAGES: usize = 16;
pub const MAX_PLAN_TEXT_BYTES: usize = 64 * 1024;
pub const MAX_PLAN_REQUEST_BYTES: usize = 512 * 1024;
pub const MAX_PLAN_RESULT_BYTES: usize = 512 * 1024;
const MAX_RECORD_BYTES: usize = 16 * 1024;
const SOURCE_PREFIX: &str = "manager-plan:";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanTaskSpec {
    pub objective: String,
    pub scope: String,
    pub acceptance: String,
}
impl PlanTaskSpec {
    fn spec(&self) -> TaskSpec {
        TaskSpec {
            objective: self.objective.clone(),
            scope: self.scope.clone(),
            acceptance: self.acceptance.clone(),
        }
    }
    fn validate(&self) -> Result<(), PlanError> {
        for text in [&self.objective, &self.scope, &self.acceptance] {
            nonempty_bounded(text, MAX_PLAN_TEXT_BYTES)?;
        }
        Ok(())
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PlanDependency {
    AcceptedTaskRevision { task_id: TaskId, task_revision: u64 },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PlanOperation {
    CreateGoal {
        goal_id: GoalId,
        objective: String,
        acceptance: String,
    },
    CreateTask {
        task_id: TaskId,
        goal_id: Option<GoalId>,
        project_id: String,
        spec: PlanTaskSpec,
    },
    ReviseTask {
        task_id: TaskId,
        expected_task_revision: u64,
        spec: PlanTaskSpec,
    },
    ReviseTaskDependencies {
        task_id: TaskId,
        expected_task_revision: u64,
        dependencies: Vec<PlanDependency>,
    },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanRequest {
    pub planning_id: String,
    pub expected_configuration_revision: u64,
    pub expected_ledger_revision: u64,
    pub operations: Vec<PlanOperation>,
    #[serde(default)]
    pub messages: Vec<ResolveMessageRef>,
    #[serde(default)]
    pub answers: Vec<ResolveAnswer>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum PlanOperationResult {
    CreateGoal { goal_id: GoalId },
    CreateTask { task_id: TaskId, task_revision: u64 },
    ReviseTask { task_id: TaskId, task_revision: u64 },
    ReviseTaskDependencies { task_id: TaskId, task_revision: u64 },
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanDisposition {
    Saved,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlanResult {
    pub historical: bool,
    pub configuration_revision: u64,
    pub ledger_revision: u64,
    pub planning_id: String,
    pub operations: Vec<PlanOperationResult>,
    pub resolved: Vec<MessageRef>,
    pub queued_answers: Vec<MessageRef>,
    pub disposition: PlanDisposition,
    /// Always false. This response saves intent and never sends or wakes.
    pub delivery_attempted: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanError {
    InvalidRequest,
    NotFound,
    StaleConfiguration,
    StaleLedger,
    Conflict,
    Busy,
    Unavailable,
    TooLarge,
    ScopeChanged,
}
impl PlanError {
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Self::InvalidRequest => "invalid_request",
            Self::NotFound => "not_found",
            Self::StaleConfiguration => "stale_configuration",
            Self::StaleLedger => "stale_ledger",
            Self::Conflict => "conflict",
            Self::Busy => "busy",
            Self::Unavailable => "unavailable",
            Self::TooLarge => "too_large",
            Self::ScopeChanged => "scope_changed",
        }
    }
}
impl fmt::Display for PlanError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::InvalidRequest => "Invalid Manager planning request.",
            Self::NotFound => "A referenced Manager planning item was not found.",
            Self::StaleConfiguration => "Manager configuration changed; refresh the snapshot.",
            Self::StaleLedger => "Manager ledger changed; refresh the snapshot.",
            Self::Conflict => "The plan conflicts with saved Manager state.",
            Self::Busy => "The Manager record is busy; retry the same planning ID.",
            Self::Unavailable => "The Manager record is unavailable.",
            Self::TooLarge => "The Manager plan exceeds the size limit.",
            Self::ScopeChanged => "The original Manager record scope changed.",
        })
    }
}
impl std::error::Error for PlanError {}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PlanRecord {
    version: u32,
    planning_id: String,
    configuration_revision: u64,
    operations: Vec<PlanOperationResult>,
}

#[derive(Debug, Clone)]
pub struct ManagerPlanning {
    store: FileManagerWorkspaces,
    manager_id: ManagerId,
    record_path: PathBuf,
}
impl ManagerPlanning {
    /// Opens an existing record read-only and fixes its canonical registry scope.
    pub fn new(store: &FileManagerWorkspaces, manager_id: ManagerId) -> Result<Self, PlanError> {
        if !store.root().is_absolute() {
            return Err(PlanError::InvalidRequest);
        }
        let root = fs::canonicalize(store.root()).map_err(|_| PlanError::Unavailable)?;
        if !root.is_dir() {
            return Err(PlanError::Unavailable);
        }
        let store = FileManagerWorkspaces::at(&root);
        let record_path = store.read_record_path(&manager_id).map_err(store_error)?;
        Ok(Self {
            store,
            manager_id,
            record_path,
        })
    }
    /// The original source is recovered before fresh revision/content checks.
    /// New changes and inbox processing validate and commit under one file lock.
    pub fn plan(&self, request: PlanRequest) -> Result<PlanResult, PlanError> {
        validate_planning_id(&request.planning_id)?;
        self.check_scope()?;
        let mut locked = self.store.locked(&self.manager_id).map_err(store_error)?;
        if locked.record_path() != self.record_path {
            return Err(PlanError::ScopeChanged);
        }
        let source = EventId(format!("{SOURCE_PREFIX}{}", request.planning_id));
        if let Some(decision) = locked
            .snapshot()
            .ledger()
            .history()
            .iter()
            .find(|d| d.source_event == source)
        {
            let result = saved_result(locked.snapshot(), decision, &request.planning_id, true)?;
            check_size(&result, MAX_PLAN_RESULT_BYTES)?;
            return Ok(result);
        }
        let decision = prepare_decision(locked.snapshot(), request, source)?;
        let mut candidate = locked.snapshot().clone();
        let receipt = candidate
            .transact(candidate.revision(), decision.clone())
            .map_err(|error| workspace_error(&error))?;
        if !receipt.actions.is_empty() {
            return Err(PlanError::Conflict);
        }
        let record = parse_record(&decision)?;
        let result = saved_result(&candidate, &decision, &record.planning_id, false)?;
        check_size(&result, MAX_PLAN_RESULT_BYTES)?;
        locked
            .transact(candidate.revision(), decision)
            .map_err(store_error)?;
        Ok(result)
    }
    fn check_scope(&self) -> Result<(), PlanError> {
        let root = fs::canonicalize(self.store.root()).map_err(|_| PlanError::ScopeChanged)?;
        if root != self.store.root()
            || self
                .store
                .read_record_path(&self.manager_id)
                .map_err(store_error)?
                != self.record_path
        {
            return Err(PlanError::ScopeChanged);
        }
        Ok(())
    }
}
fn validate_planning_id(id: &str) -> Result<(), PlanError> {
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err(PlanError::InvalidRequest);
    }
    Ok(())
}
fn nonempty_bounded(value: &str, max: usize) -> Result<(), PlanError> {
    if value.trim().is_empty() {
        return Err(PlanError::InvalidRequest);
    }
    if value.len() > max {
        return Err(PlanError::TooLarge);
    }
    Ok(())
}
fn require_linked(saved: &ManagerWorkspace, project: &str) -> Result<(), PlanError> {
    nonempty_bounded(project, 256)?;
    if !saved.projects().contains_key(project) {
        return Err(PlanError::Conflict);
    }
    Ok(())
}

fn prepare_decision(
    saved: &ManagerWorkspace,
    request: PlanRequest,
    source: EventId,
) -> Result<DecisionRequest, PlanError> {
    if request.expected_configuration_revision != saved.revision() {
        return Err(PlanError::StaleConfiguration);
    }
    if request.expected_ledger_revision != saved.ledger().revision() {
        return Err(PlanError::StaleLedger);
    }
    if request.operations.is_empty()
        || request.operations.len() > MAX_PLAN_OPERATIONS
        || request.messages.len() > MAX_PLAN_MESSAGES
        || request.answers.len() > MAX_PLAN_MESSAGES
        || (request.messages.is_empty() && !request.answers.is_empty())
    {
        return Err(PlanError::InvalidRequest);
    }
    check_size(&request, MAX_PLAN_REQUEST_BYTES)?;
    let mut revisions: BTreeMap<_, _> = saved
        .ledger()
        .tasks()
        .iter()
        .map(|(id, task)| (id.clone(), task.revisions.len() as u64))
        .collect();
    let mut projects: BTreeMap<_, _> = saved
        .ledger()
        .tasks()
        .iter()
        .map(|(id, task)| (id.clone(), task.project_id.clone()))
        .collect();
    let mut changes = Vec::new();
    let mut outcomes = Vec::new();
    for operation in request.operations {
        let change = planning_change(saved, operation, &mut revisions, &mut projects)?;
        outcomes.push(operation_result(&change, &revisions)?);
        changes.push(change);
    }
    let references: Vec<_> = request.messages.iter().map(reference).collect();
    let selected = selected_messages(saved, &references)?;
    if selected
        .iter()
        .any(|message| message.processing != MessageProcessing::Pending)
    {
        return Err(PlanError::Conflict);
    }
    changes.extend(answer_changes(saved, &selected, request.answers)?);
    if !references.is_empty() {
        changes.push(Change::Message(MessageEvent::ResolveInbox {
            messages: references,
        }));
    }
    let record = PlanRecord {
        version: 1,
        planning_id: request.planning_id,
        configuration_revision: saved.revision(),
        operations: outcomes,
    };
    let rationale = serde_json::to_string(&record).map_err(|_| PlanError::Unavailable)?;
    if rationale.len() > MAX_RECORD_BYTES {
        return Err(PlanError::TooLarge);
    }
    Ok(DecisionRequest {
        source_event: source.clone(),
        operation_id: OperationId(source.0),
        expected_revision: saved.ledger().revision(),
        rationale,
        changes,
    })
}

fn planning_change(
    saved: &ManagerWorkspace,
    operation: PlanOperation,
    revisions: &mut BTreeMap<TaskId, u64>,
    projects: &mut BTreeMap<TaskId, String>,
) -> Result<Change, PlanError> {
    match operation {
        PlanOperation::CreateGoal {
            goal_id,
            objective,
            acceptance,
        } => {
            nonempty_bounded(&goal_id.0, 256)?;
            nonempty_bounded(&objective, MAX_PLAN_TEXT_BYTES)?;
            nonempty_bounded(&acceptance, MAX_PLAN_TEXT_BYTES)?;
            Ok(Change::CreateGoal {
                id: goal_id,
                objective,
                acceptance,
            })
        }
        PlanOperation::CreateTask {
            task_id,
            goal_id,
            project_id,
            spec,
        } => {
            nonempty_bounded(&task_id.0, 256)?;
            if let Some(goal) = &goal_id {
                nonempty_bounded(&goal.0, 256)?;
            }
            require_linked(saved, &project_id)?;
            spec.validate()?;
            if revisions.insert(task_id.clone(), 1).is_some() {
                return Err(PlanError::Conflict);
            }
            projects.insert(task_id.clone(), project_id.clone());
            Ok(Change::CreateTask {
                id: task_id,
                goal_id,
                project_id,
                spec: spec.spec(),
            })
        }
        PlanOperation::ReviseTask {
            task_id,
            expected_task_revision,
            spec,
        } => {
            advance_task(saved, &task_id, expected_task_revision, revisions, projects)?;
            spec.validate()?;
            Ok(Change::ReviseTask {
                id: task_id,
                spec: spec.spec(),
            })
        }
        PlanOperation::ReviseTaskDependencies {
            task_id,
            expected_task_revision,
            dependencies,
        } => {
            advance_task(saved, &task_id, expected_task_revision, revisions, projects)?;
            if dependencies.len() > MAX_PLAN_OPERATIONS {
                return Err(PlanError::InvalidRequest);
            }
            let mut requirements = Vec::new();
            for PlanDependency::AcceptedTaskRevision {
                task_id,
                task_revision,
            } in dependencies
            {
                nonempty_bounded(&task_id.0, 256)?;
                if task_revision == 0 {
                    return Err(PlanError::InvalidRequest);
                }
                requirements.push(TaskDependency::AcceptedTaskRevision {
                    task_id,
                    task_revision,
                });
            }
            Ok(Change::ReviseTaskDependencies {
                task_id,
                expected_task_revision,
                dependencies: requirements,
            })
        }
    }
}
fn advance_task(
    saved: &ManagerWorkspace,
    task_id: &TaskId,
    expected: u64,
    revisions: &mut BTreeMap<TaskId, u64>,
    projects: &BTreeMap<TaskId, String>,
) -> Result<(), PlanError> {
    nonempty_bounded(&task_id.0, 256)?;
    require_linked(saved, projects.get(task_id).ok_or(PlanError::NotFound)?)?;
    let revision = revisions.get_mut(task_id).ok_or(PlanError::NotFound)?;
    if *revision != expected {
        return Err(PlanError::Conflict);
    }
    *revision = revision.checked_add(1).ok_or(PlanError::Conflict)?;
    Ok(())
}
fn operation_result(
    change: &Change,
    revisions: &BTreeMap<TaskId, u64>,
) -> Result<PlanOperationResult, PlanError> {
    let revision = |id: &TaskId| revisions.get(id).copied().ok_or(PlanError::Conflict);
    match change {
        Change::CreateGoal { id, .. } => Ok(PlanOperationResult::CreateGoal {
            goal_id: id.clone(),
        }),
        Change::CreateTask { id, .. } => Ok(PlanOperationResult::CreateTask {
            task_id: id.clone(),
            task_revision: revision(id)?,
        }),
        Change::ReviseTask { id, .. } => Ok(PlanOperationResult::ReviseTask {
            task_id: id.clone(),
            task_revision: revision(id)?,
        }),
        Change::ReviseTaskDependencies { task_id, .. } => {
            Ok(PlanOperationResult::ReviseTaskDependencies {
                task_id: task_id.clone(),
                task_revision: revision(task_id)?,
            })
        }
        _ => Err(PlanError::Conflict),
    }
}
fn reference(value: &ResolveMessageRef) -> MessageRef {
    MessageRef {
        id: value.id.clone(),
        sequence: value.sequence,
        attribution: MessageAttribution {
            task_id: value.attribution.task_id.clone(),
            task_revision: value.attribution.task_revision,
            run: value.attribution.run.as_ref().map(|run| RunRef {
                run_id: run.run_id.clone(),
                task_revision: run.task_revision,
                launch_id: run.launch_id.clone(),
            }),
        },
    }
}
fn selected_messages<'a>(
    saved: &'a ManagerWorkspace,
    references: &[MessageRef],
) -> Result<Vec<&'a Message>, PlanError> {
    if references.len() > MAX_PLAN_MESSAGES {
        return Err(PlanError::InvalidRequest);
    }
    let mut seen = BTreeSet::new();
    let mut selected = Vec::new();
    for reference in references {
        if !seen.insert(&reference.id) {
            return Err(PlanError::InvalidRequest);
        }
        let message = saved
            .ledger()
            .messages()
            .messages()
            .get(&reference.id)
            .ok_or(PlanError::NotFound)?;
        if message.reference() != *reference || message.draft.direction != MessageDirection::Inbox {
            return Err(PlanError::Conflict);
        }
        selected.push(message);
    }
    Ok(selected)
}
fn answer_changes(
    saved: &ManagerWorkspace,
    selected: &[&Message],
    answers: Vec<ResolveAnswer>,
) -> Result<Vec<Change>, PlanError> {
    let mut questions = BTreeSet::new();
    let mut ids = BTreeSet::new();
    let mut changes = Vec::new();
    for answer in answers {
        nonempty_bounded(&answer.reply_id.0, 256)?;
        nonempty_bounded(&answer.body, MAX_MESSAGE_BYTES)?;
        if !questions.insert(answer.question_id.clone())
            || !ids.insert(answer.reply_id.clone())
            || answer.reply_id.0.starts_with("run-receipt-notification:")
            || answer.reply_id.0.starts_with("manager-request-message:")
        {
            return Err(PlanError::InvalidRequest);
        }
        if saved
            .ledger()
            .messages()
            .messages()
            .contains_key(&answer.reply_id)
        {
            return Err(PlanError::Conflict);
        }
        let question = selected
            .iter()
            .find(|message| message.draft.id == answer.question_id)
            .ok_or(PlanError::InvalidRequest)?;
        if question.draft.kind != MessageKind::Question {
            return Err(PlanError::InvalidRequest);
        }
        changes.push(Change::Message(MessageEvent::Append(MessageDraft {
            id: answer.reply_id,
            attribution: question.draft.attribution.clone(),
            direction: MessageDirection::Outbox,
            kind: MessageKind::Answer {
                question: answer.question_id,
            },
            body: answer.body,
        })));
    }
    Ok(changes)
}
fn parse_record(decision: &DecisionRequest) -> Result<PlanRecord, PlanError> {
    if decision.rationale.len() > MAX_RECORD_BYTES {
        return Err(PlanError::Conflict);
    }
    let record: PlanRecord =
        serde_json::from_str(&decision.rationale).map_err(|_| PlanError::Conflict)?;
    if record.version != 1
        || record.operations.is_empty()
        || record.operations.len() > MAX_PLAN_OPERATIONS
    {
        return Err(PlanError::Conflict);
    }
    validate_planning_id(&record.planning_id).map_err(|_| PlanError::Conflict)?;
    Ok(record)
}

fn saved_result(
    saved: &ManagerWorkspace,
    decision: &DecisionRequest,
    planning_id: &str,
    historical: bool,
) -> Result<PlanResult, PlanError> {
    let record = parse_record(decision)?;
    let source = EventId(format!("{SOURCE_PREFIX}{planning_id}"));
    if record.planning_id != planning_id
        || decision.source_event != source
        || decision.operation_id.0 != source.0
        || record.configuration_revision > saved.revision()
    {
        return Err(PlanError::Conflict);
    }
    let receipt = saved
        .ledger()
        .decision(&source)
        .ok_or(PlanError::Conflict)?;
    if !receipt.actions.is_empty()
        || decision.expected_revision.checked_add(1) != Some(receipt.revision)
    {
        return Err(PlanError::Conflict);
    }
    let operations = historical_operations(saved, decision, record.operations.len())?;
    if operations != record.operations {
        return Err(PlanError::Conflict);
    }
    let remainder = decision
        .changes
        .get(operations.len()..)
        .ok_or(PlanError::Conflict)?;
    let (resolved, queued_answers) = historical_messages(saved, remainder, &source)?;
    Ok(PlanResult {
        historical,
        configuration_revision: record.configuration_revision,
        ledger_revision: receipt.revision,
        planning_id: planning_id.into(),
        operations,
        resolved,
        queued_answers,
        disposition: PlanDisposition::Saved,
        delivery_attempted: false,
    })
}
/// Reconstruct original revision numbers from actual committed changes. The
/// metadata cannot substitute a claimed latest revision or an unrecorded action.
fn historical_operations(
    saved: &ManagerWorkspace,
    decision: &DecisionRequest,
    count: usize,
) -> Result<Vec<PlanOperationResult>, PlanError> {
    let mut revisions = BTreeMap::new();
    let mut found = false;
    for prior in saved.ledger().history() {
        if prior.source_event == decision.source_event {
            if prior != decision {
                return Err(PlanError::Conflict);
            }
            found = true;
            break;
        }
        for change in &prior.changes {
            record_revision(change, &mut revisions)?;
        }
    }
    if !found {
        return Err(PlanError::Conflict);
    }
    let mut operations = Vec::new();
    for change in decision.changes.get(..count).ok_or(PlanError::Conflict)? {
        validate_historical_change(change).map_err(|_| PlanError::Conflict)?;
        record_revision(change, &mut revisions)?;
        operations.push(operation_result(change, &revisions)?);
    }
    Ok(operations)
}
fn validate_historical_change(change: &Change) -> Result<(), PlanError> {
    match change {
        Change::CreateGoal {
            id,
            objective,
            acceptance,
        } => {
            nonempty_bounded(&id.0, 256)?;
            nonempty_bounded(objective, MAX_PLAN_TEXT_BYTES)?;
            nonempty_bounded(acceptance, MAX_PLAN_TEXT_BYTES)?;
        }
        Change::CreateTask {
            id,
            goal_id,
            project_id,
            spec,
        } => {
            nonempty_bounded(&id.0, 256)?;
            nonempty_bounded(project_id, 256)?;
            if let Some(goal) = goal_id {
                nonempty_bounded(&goal.0, 256)?;
            }
            for text in [&spec.objective, &spec.scope, &spec.acceptance] {
                nonempty_bounded(text, MAX_PLAN_TEXT_BYTES)?;
            }
        }
        Change::ReviseTask { id, spec } => {
            nonempty_bounded(&id.0, 256)?;
            for text in [&spec.objective, &spec.scope, &spec.acceptance] {
                nonempty_bounded(text, MAX_PLAN_TEXT_BYTES)?;
            }
        }
        Change::ReviseTaskDependencies {
            task_id,
            dependencies,
            ..
        } => {
            nonempty_bounded(&task_id.0, 256)?;
            if dependencies.len() > MAX_PLAN_OPERATIONS {
                return Err(PlanError::Conflict);
            }
            for TaskDependency::AcceptedTaskRevision {
                task_id,
                task_revision,
            } in dependencies
            {
                nonempty_bounded(&task_id.0, 256)?;
                if *task_revision == 0 {
                    return Err(PlanError::Conflict);
                }
            }
        }
        _ => return Err(PlanError::Conflict),
    }
    Ok(())
}

fn record_revision(
    change: &Change,
    revisions: &mut BTreeMap<TaskId, u64>,
) -> Result<(), PlanError> {
    match change {
        Change::CreateTask { id, .. } => {
            revisions.insert(id.clone(), 1);
        }
        Change::ReviseTask { id, .. } | Change::ReviseTaskDependencies { task_id: id, .. } => {
            let revision = revisions.get_mut(id).ok_or(PlanError::Conflict)?;
            *revision = revision.checked_add(1).ok_or(PlanError::Conflict)?;
        }
        _ => {}
    }
    Ok(())
}
fn historical_messages(
    saved: &ManagerWorkspace,
    changes: &[Change],
    source: &EventId,
) -> Result<(Vec<MessageRef>, Vec<MessageRef>), PlanError> {
    if changes.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let (last, answers) = changes.split_last().ok_or(PlanError::Conflict)?;
    let Change::Message(MessageEvent::ResolveInbox {
        messages: references,
    }) = last
    else {
        return Err(PlanError::Conflict);
    };
    if references.is_empty() || answers.len() > MAX_PLAN_MESSAGES {
        return Err(PlanError::Conflict);
    }
    let selected = selected_messages(saved, references).map_err(|_| PlanError::Conflict)?;
    if selected.iter().any(|message| {
        message.processing
            != (MessageProcessing::Resolved {
                source_event: source.clone(),
            })
    }) {
        return Err(PlanError::Conflict);
    }
    let mut drafts = Vec::new();
    let mut queued = Vec::new();
    let mut questions = BTreeSet::new();
    for change in answers {
        let Change::Message(MessageEvent::Append(answer)) = change else {
            return Err(PlanError::Conflict);
        };
        let MessageKind::Answer { question } = &answer.kind else {
            return Err(PlanError::Conflict);
        };
        let original = selected
            .iter()
            .find(|message| &message.draft.id == question)
            .ok_or(PlanError::Conflict)?;
        if !questions.insert(question)
            || drafts.contains(&answer.id)
            || original.draft.kind != MessageKind::Question
            || answer.direction != MessageDirection::Outbox
            || answer.attribution != original.draft.attribution
            || answer.id.0.starts_with("run-receipt-notification:")
        {
            return Err(PlanError::Conflict);
        }
        let message = saved
            .ledger()
            .messages()
            .messages()
            .get(&answer.id)
            .ok_or(PlanError::Conflict)?;
        if message.draft != *answer {
            return Err(PlanError::Conflict);
        }
        drafts.push(answer.id.clone());
        queued.push(message.reference());
    }
    Ok((references.clone(), queued))
}
fn workspace_error(error: &WorkspaceError) -> PlanError {
    match error {
        WorkspaceError::StaleRevision { .. } => PlanError::StaleConfiguration,
        WorkspaceError::Ledger(LedgerError::StaleRevision { .. }) => PlanError::StaleLedger,
        _ => PlanError::Conflict,
    }
}
fn store_error(error: ManagerStoreError) -> PlanError {
    match error {
        ManagerStoreError::Busy => PlanError::Busy,
        ManagerStoreError::TooLarge => PlanError::TooLarge,
        ManagerStoreError::Workspace(error) => workspace_error(&error),
        ManagerStoreError::Ledger(LedgerError::StaleRevision { .. }) => PlanError::StaleLedger,
        ManagerStoreError::Ledger(_) => PlanError::Conflict,
        _ => PlanError::Unavailable,
    }
}
struct CountBytes {
    count: usize,
    limit: usize,
    exceeded: bool,
}
impl Write for CountBytes {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.count.saturating_add(bytes.len()) > self.limit {
            self.exceeded = true;
            return Err(io::Error::other("Manager plan size limit"));
        }
        self.count += bytes.len();
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
fn check_size(value: &impl Serialize, limit: usize) -> Result<(), PlanError> {
    let mut count = CountBytes {
        count: 0,
        limit,
        exceeded: false,
    };
    serde_json::to_writer(&mut count, value).map_err(|_| {
        if count.exceeded {
            PlanError::TooLarge
        } else {
            PlanError::Unavailable
        }
    })
}

#[cfg(test)]
#[path = "manager_planning_tests.rs"]
mod tests;
