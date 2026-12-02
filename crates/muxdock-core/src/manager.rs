//! Pure Manager task ledger (ADR-0116).
//!
//! No scheduling, terminal I/O or project
//! memory management. Persist a successful transaction before delivering its
//! actions; a recorded send never proves native execution happened exactly once.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::manager_command::{CommandInputPhase, NativeCommandEvent, NativeCommandState};
use crate::manager_dependencies::{DependencyStatus, ResolvedDependency, TaskDependency};
use crate::manager_directory::LocalDirectoryIdentity;
use crate::manager_dispatch::{NativeInputEvent, NativeInputState};
use crate::manager_messages::{MessageEvent, MessageKind, MessageLedger};
use crate::manager_observation::{ClaudeTurnEvent, ClaudeTurnObservation};
use crate::manager_receipt_location::{ReceiptLocation, ReceiptLocationIntent};
use crate::manager_session::{ManagerSession, ManagerSessionLaunch, ManagerSessionRef};
use crate::manager_worker_protocol::WorkerReceiptProtocol;

macro_rules! ids {
    ($($name:ident),+ $(,)?) => {$ (
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
        pub struct $name(pub String);
    )+};
}
ids!(GoalId, TaskId, RunId, EventId, OperationId);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskSpec {
    pub objective: String,
    pub scope: String,
    pub acceptance: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExecutionHost {
    Local,
    Wsl { distribution: String },
    Ssh { host_id: String },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocationSnapshot {
    pub location_id: String,
    pub version: u64,
    pub host: ExecutionHost,
    pub directory: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Agent {
    ClaudeCode,
    Codex,
    OpenCode,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSnapshot {
    pub agent: Agent,
    /// Stable launch identity, never a terminal arena slot or display name.
    pub launch_id: String,
    pub native_session_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Goal {
    pub objective: String,
    pub acceptance: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskPhase {
    Ready,
    Dispatching,
    Executing,
    AwaitingAcceptance,
    Accepted,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Task {
    pub goal_id: Option<GoalId>,
    pub project_id: String,
    /// One-based revision numbers index this preserved history.
    pub revisions: Vec<TaskSpec>,
    /// Parallel immutable prerequisite lists for each preserved specification.
    pub dependencies: Vec<Vec<TaskDependency>>,
    pub phase: TaskPhase,
    pub latest_run: Option<RunId>,
    pub acceptance_evidence: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Delivery {
    Pending,
    Sending,
    Sent,
}

/// Creation contract, not native process or same-user source attestation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunOrigin {
    LegacyUnknown,
    OwnedFreshLocalClaude,
    OwnedFreshLocalCommand,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Run {
    pub task_id: TaskId,
    pub task_revision: u64,
    pub location: LocationSnapshot,
    pub session: SessionSnapshot,
    pub origin: RunOrigin,
    /// Explicit retirement of an unused managed intent, never `ConfirmStopped`.
    pub retired_by: Option<EventId>,
    pub delivery: Delivery,
    /// Original immutable input, reconstructed from the `PrepareRun` decision.
    pub input: String,
    /// Exact prior committed acceptances resolved when this Run was prepared.
    pub dependencies: Vec<ResolvedDependency>,
    /// Host-captured original directory identity; completion never clears it.
    pub local_directory: Option<LocalDirectoryIdentity>,
    /// Saved before spawning. Missing completion never permits another launch.
    pub native_launch_attempted: bool,
    /// Original routing intent and separate completed directory creation fact.
    pub receipt_location: Option<ReceiptLocation>,
    /// Saved reporting instructions; not a created receipt location or input permit.
    pub worker_protocol: Option<WorkerReceiptProtocol>,
    pub native_input: Option<NativeInputState>,
    pub command: Option<NativeCommandState>,
    pub claude_turn: Option<ClaudeTurnObservation>,
    pub started: bool,
    pub report: Option<String>,
    /// Only independently confirmed cessation of this execution releases it.
    pub stopped_evidence: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRef {
    pub run_id: RunId,
    pub task_revision: u64,
    pub launch_id: String,
}

/// Stable outbox identity is the Run ID; each Run has exactly one initial input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DispatchAction {
    pub run_id: RunId,
    pub input: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRequest {
    pub id: RunId,
    pub task_id: TaskId,
    pub task_revision: u64,
    pub location: LocationSnapshot,
    pub session: SessionSnapshot,
    pub input: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Change {
    PrepareCommandRun {
        request: RunRequest,
        protocol: WorkerReceiptProtocol,
    },
    NativeCommand {
        run: RunRef,
        event: NativeCommandEvent,
    },
    BeginManagerSession {
        launch: ManagerSessionLaunch,
    },
    RecordManagerSessionChild {
        session: ManagerSessionRef,
        pid: u32,
    },
    ObserveManagerSessionBinding {
        session: ManagerSessionRef,
        pid: u32,
    },
    ObserveManagerSessionExit {
        session: ManagerSessionRef,
        pid: u32,
    },
    CreateGoal {
        id: GoalId,
        objective: String,
        acceptance: String,
    },
    CreateTask {
        id: TaskId,
        goal_id: Option<GoalId>,
        project_id: String,
        spec: TaskSpec,
    },
    ReviseTask {
        id: TaskId,
        spec: TaskSpec,
    },
    ReviseTaskDependencies {
        task_id: TaskId,
        expected_task_revision: u64,
        dependencies: Vec<TaskDependency>,
    },
    PrepareRun(RunRequest),
    PrepareOwnedLocalRun(RunRequest),
    PrepareReceiptAwareLocalRun {
        request: RunRequest,
        protocol: WorkerReceiptProtocol,
    },
    RetireUnattemptedRun {
        run: RunRef,
    },
    BindLocalDirectory {
        run: RunRef,
        identity: LocalDirectoryIdentity,
    },
    RegisterReceiptLocation {
        run: RunRef,
        intent: ReceiptLocationIntent,
    },
    ConfirmReceiptLocation {
        run: RunRef,
        directory: LocalDirectoryIdentity,
    },
    BeginNativeLaunch {
        run: RunRef,
    },
    RecordDelivery {
        run_id: RunId,
        delivery: Delivery,
    },
    NativeInput {
        run: RunRef,
        event: NativeInputEvent,
    },
    ObserveClaudeTurn {
        run: RunRef,
        event: ClaudeTurnEvent,
    },
    Message(MessageEvent),
    Started {
        run: RunRef,
    },
    Report {
        run: RunRef,
        report: String,
    },
    ConfirmStopped {
        run: RunRef,
        evidence: String,
    },
    AcceptTask {
        task_id: TaskId,
        run_id: RunId,
        task_revision: u64,
        evidence: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecisionRequest {
    /// Stable inbox event (including the initial user request), scoped to this
    /// Manager. A retry retains it even if the model changes operation ID.
    pub source_event: EventId,
    pub operation_id: OperationId,
    pub expected_revision: u64,
    pub rationale: String,
    pub changes: Vec<Change>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Original committed outcome. Actions on a replay are historical; a dispatcher
/// must inspect each Run's delivery/stop state before attempting external work.
pub struct DecisionReceipt {
    pub source_event: EventId,
    pub operation_id: OperationId,
    pub revision: u64,
    pub actions: Vec<DispatchAction>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LedgerError {
    StaleRevision { expected: u64, actual: u64 },
    Invalid(&'static str),
}

impl fmt::Display for LedgerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::StaleRevision { expected, actual } => write!(
                f,
                "ledger revision {actual} does not match expected {expected}"
            ),
            Self::Invalid(reason) => f.write_str(reason),
        }
    }
}
impl std::error::Error for LedgerError {}

/// Derived state is rebuilt by replay when restoring; serde cannot bypass the
/// same identity and state checks used for new transactions.
///
/// This initial wire
/// format retains committed decisions, not a compacted or bounded history.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "LedgerSnapshot", into = "LedgerSnapshot")]
pub struct ManagerLedger {
    goals: BTreeMap<GoalId, Goal>,
    tasks: BTreeMap<TaskId, Task>,
    runs: BTreeMap<RunId, Run>,
    manager_session: Option<ManagerSession>,
    messages: MessageLedger,
    decisions: BTreeMap<EventId, DecisionReceipt>,
    journal: Vec<DecisionRequest>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LedgerSnapshot {
    version: u32,
    decisions: Vec<DecisionRequest>,
}

impl From<ManagerLedger> for LedgerSnapshot {
    fn from(ledger: ManagerLedger) -> Self {
        Self {
            version: required_format(&ledger.journal),
            decisions: ledger.journal,
        }
    }
}

impl TryFrom<LedgerSnapshot> for ManagerLedger {
    type Error = LedgerError;
    fn try_from(snapshot: LedgerSnapshot) -> Result<Self, Self::Error> {
        require(
            matches!(snapshot.version, 1..=16),
            "unsupported ledger format",
        )?;
        require(
            snapshot.version >= required_format(&snapshot.decisions),
            "events require a newer ledger format",
        )?;
        let mut ledger = Self::default();
        for request in snapshot.decisions {
            require(
                !ledger.decisions.contains_key(&request.source_event),
                "duplicate journal event",
            )?;
            ledger.transact(request)?;
        }
        Ok(ledger)
    }
}

fn required_format(decisions: &[DecisionRequest]) -> u32 {
    decisions
        .iter()
        .flat_map(|d| &d.changes)
        .map(|change| match change {
            Change::PrepareCommandRun { protocol, .. } if protocol.version == 4 => 16,
            Change::PrepareCommandRun { protocol, .. } if protocol.version == 3 => 15,
            Change::NativeCommand {
                event: NativeCommandEvent::BeginLaunchPrompt,
                ..
            } => 15,
            Change::PrepareCommandRun { .. } | Change::NativeCommand { .. } => 14,
            Change::PrepareReceiptAwareLocalRun { .. } => 13,
            Change::RegisterReceiptLocation { .. } | Change::ConfirmReceiptLocation { .. } => 12,
            Change::BeginManagerSession { .. }
            | Change::RecordManagerSessionChild { .. }
            | Change::ObserveManagerSessionBinding { .. }
            | Change::ObserveManagerSessionExit { .. } => 11,
            Change::PrepareOwnedLocalRun(_) | Change::RetireUnattemptedRun { .. } => 10,
            Change::BindLocalDirectory { .. } => 9,
            Change::ReviseTaskDependencies { .. } => 8,
            Change::Message(MessageEvent::Append(message))
                if matches!(message.kind, MessageKind::RunReceiptNotification { .. }) =>
            {
                7
            }
            Change::Message(MessageEvent::Append(message))
                if matches!(
                    message.kind,
                    MessageKind::CancelRequest | MessageKind::CancellationReply { .. }
                ) =>
            {
                6
            }
            Change::Message(_) => 5,
            Change::ObserveClaudeTurn { .. } => 4,
            Change::BeginNativeLaunch { .. } => 3,
            Change::NativeInput { .. } => 2,
            _ => 1,
        })
        .max()
        .unwrap_or(1)
}

fn validate_cancellation_batch(changes: &[Change]) -> Result<(), LedgerError> {
    let cancelled: std::collections::BTreeSet<_> = changes
        .iter()
        .filter_map(|change| {
            if let Change::Message(MessageEvent::Append(message)) = change
                && message.kind == MessageKind::CancelRequest
            {
                message.attribution.run.as_ref().map(|run| &run.run_id)
            } else {
                None
            }
        })
        .collect();
    for change in changes {
        let starting = match change {
            Change::PrepareRun(run)
            | Change::PrepareOwnedLocalRun(run)
            | Change::PrepareReceiptAwareLocalRun { request: run, .. }
            | Change::PrepareCommandRun { request: run, .. } => Some(&run.id),
            Change::BeginNativeLaunch { run }
            | Change::NativeCommand {
                run,
                event: NativeCommandEvent::BeginWrite | NativeCommandEvent::BeginLaunchPrompt,
            } => Some(&run.run_id),
            Change::NativeInput { run, event } if event.starts_write() => Some(&run.run_id),
            Change::RecordDelivery {
                run_id,
                delivery: Delivery::Sending,
            } => Some(run_id),
            _ => None,
        };
        require(
            starting.is_none_or(|run| !cancelled.contains(run)),
            "one decision cannot cancel a run and begin its execution or input",
        )?;
    }
    Ok(())
}

impl ManagerLedger {
    #[must_use]
    pub fn revision(&self) -> u64 {
        self.journal.len() as u64
    }
    #[must_use]
    pub fn goals(&self) -> &BTreeMap<GoalId, Goal> {
        &self.goals
    }
    #[must_use]
    pub fn tasks(&self) -> &BTreeMap<TaskId, Task> {
        &self.tasks
    }
    #[must_use]
    pub fn manager_session(&self) -> Option<&ManagerSession> {
        self.manager_session.as_ref()
    }

    #[must_use]
    pub fn runs(&self) -> &BTreeMap<RunId, Run> {
        &self.runs
    }
    #[must_use]
    pub fn messages(&self) -> &MessageLedger {
        &self.messages
    }
    #[must_use]
    pub fn history(&self) -> &[DecisionRequest] {
        &self.journal
    }
    #[must_use]
    pub fn decisions(&self) -> &BTreeMap<EventId, DecisionReceipt> {
        &self.decisions
    }
    #[must_use]
    pub fn decision(&self, event: &EventId) -> Option<&DecisionReceipt> {
        self.decisions.get(event)
    }

    /// Check a snapshot before storage. No external project/session validation.
    /// # Errors
    /// Returns an error if replay cannot reproduce the derived state.
    pub fn validate(&self) -> Result<(), LedgerError> {
        require(
            Self::try_from(LedgerSnapshot::from(self.clone()))? == *self,
            "ledger state disagrees with committed decisions",
        )
    }

    /// Apply all changes and their outbox records together, or leave self intact.
    /// Source-event replay returns the original receipt before revision checking;
    /// a changed plan requires a new explicit event, never a replayed event.
    /// # Errors
    /// Rejects stale revisions, reused operation IDs and invalid transitions.
    pub fn transact(&mut self, request: DecisionRequest) -> Result<DecisionReceipt, LedgerError> {
        if let Some(receipt) = self.decisions.get(&request.source_event) {
            return Ok(receipt.clone());
        }
        if request.expected_revision != self.revision() {
            return Err(LedgerError::StaleRevision {
                expected: request.expected_revision,
                actual: self.revision(),
            });
        }
        for value in [
            &request.source_event.0,
            &request.operation_id.0,
            &request.rationale,
        ] {
            nonempty(value)?;
        }
        require(
            !self
                .decisions
                .values()
                .any(|d| d.operation_id == request.operation_id),
            "operation ID already belongs to another event",
        )?;
        validate_cancellation_batch(&request.changes)?;
        crate::manager_receipt_location::validate_batch(&request.changes)?;
        crate::manager_directory::validate_binding_batch(&request.changes)?;
        let mut next = self.clone();
        let mut actions = Vec::new();
        for change in &request.changes {
            next.apply(change, &request.source_event, &mut actions)?;
        }
        crate::manager_dependencies::validate_graph(&next.tasks)?;
        crate::manager_intent::validate_retirement_batch(&next, &request.changes)?;
        next.validate_directory_starts(&request.changes)?;
        if self
            .journal
            .iter()
            .chain(std::iter::once(&request))
            .any(|decision| {
                decision
                    .changes
                    .iter()
                    .any(|change| matches!(change, Change::ReviseTaskDependencies { .. }))
            })
        {
            next.validate_dependency_starts(&request.changes)?;
        }
        let receipt = DecisionReceipt {
            source_event: request.source_event.clone(),
            operation_id: request.operation_id.clone(),
            revision: self.revision() + 1,
            actions,
        };
        next.decisions
            .insert(request.source_event.clone(), receipt.clone());
        next.journal.push(request);
        *self = next;
        Ok(receipt)
    }

    fn apply(
        &mut self,
        change: &Change,
        source_event: &EventId,
        actions: &mut Vec<DispatchAction>,
    ) -> Result<(), LedgerError> {
        match change {
            Change::BeginManagerSession { .. }
            | Change::RecordManagerSessionChild { .. }
            | Change::ObserveManagerSessionBinding { .. }
            | Change::ObserveManagerSessionExit { .. } => {
                crate::manager_session::apply(
                    &mut self.manager_session,
                    change,
                    source_event,
                    &self.runs,
                )?;
            }
            Change::Message(event) => {
                self.messages
                    .apply(event, source_event, &self.tasks, &self.runs, &self.journal)?;
            }
            Change::CreateGoal {
                id,
                objective,
                acceptance,
            } => {
                self.create_goal(id, objective, acceptance)?;
            }
            Change::CreateTask {
                id,
                goal_id,
                project_id,
                spec,
            } => self.create_task(id, goal_id.as_ref(), project_id, spec)?,
            Change::ReviseTask { id, spec } => self.revise_task(id, spec, None)?,
            Change::ReviseTaskDependencies {
                task_id,
                expected_task_revision,
                dependencies,
            } => {
                self.revise_task_dependencies(task_id, *expected_task_revision, dependencies)?;
            }
            Change::PrepareCommandRun { request, protocol } => {
                self.prepare_command_run(request, protocol, actions)?;
            }
            Change::NativeCommand { run, event } => self.record_command(run, event)?,
            Change::PrepareRun(request) => {
                self.prepare_run(request, RunOrigin::LegacyUnknown, actions)?;
            }
            Change::PrepareOwnedLocalRun(request) => {
                crate::manager_intent::validate_owned_request(request, &self.runs)?;
                self.prepare_run(request, RunOrigin::OwnedFreshLocalClaude, actions)?;
            }
            Change::PrepareReceiptAwareLocalRun { request, protocol } => {
                self.prepare_receipt_aware(request, protocol, actions)?;
            }
            Change::RetireUnattemptedRun { run } => self.retire_unattempted(run, source_event)?,
            Change::BindLocalDirectory { run, identity } => {
                self.bind_local_directory(run, identity)?;
            }
            Change::RegisterReceiptLocation { run, intent } => {
                crate::manager_receipt_location::register(self.resolve_run(run)?, intent)?;
            }
            Change::ConfirmReceiptLocation { run, directory } => {
                crate::manager_receipt_location::confirm(self.resolve_run(run)?, directory)?;
            }
            Change::BeginNativeLaunch { run } => self.begin_native_launch(run)?,
            Change::RecordDelivery { run_id, delivery } => {
                self.record_delivery(run_id, *delivery)?;
            }
            Change::NativeInput { run, event } => self.record_native_input(run, event)?,
            Change::ObserveClaudeTurn { run, event } => {
                crate::manager_observation::apply(self.resolve_run(run)?, event)?;
            }
            Change::Started { run } => self.record_started(run)?,
            Change::Report { run, report } => self.record_report(run, report)?,
            Change::ConfirmStopped { run, evidence } => self.confirm_stopped(run, evidence)?,
            Change::AcceptTask {
                task_id,
                run_id,
                task_revision,
                evidence,
            } => self.accept_task(task_id, run_id, *task_revision, evidence)?,
        }
        Ok(())
    }

    fn create_task(
        &mut self,
        id: &TaskId,
        goal_id: Option<&GoalId>,
        project_id: &str,
        spec: &TaskSpec,
    ) -> Result<(), LedgerError> {
        nonempty(&id.0)?;
        nonempty(project_id)?;
        validate_spec(spec)?;
        require(!self.tasks.contains_key(id), "duplicate task ID")?;
        require(
            goal_id.is_none_or(|goal| self.goals.contains_key(goal)),
            "unknown goal",
        )?;
        self.tasks.insert(
            id.clone(),
            Task {
                goal_id: goal_id.cloned(),
                project_id: project_id.into(),
                revisions: vec![spec.clone()],
                dependencies: vec![Vec::new()],
                phase: TaskPhase::Ready,
                latest_run: None,
                acceptance_evidence: None,
            },
        );
        Ok(())
    }

    fn create_goal(
        &mut self,
        id: &GoalId,
        objective: &str,
        acceptance: &str,
    ) -> Result<(), LedgerError> {
        for value in [id.0.as_str(), objective, acceptance] {
            nonempty(value)?;
        }
        require(!self.goals.contains_key(id), "duplicate goal ID")?;
        self.goals.insert(
            id.clone(),
            Goal {
                objective: objective.into(),
                acceptance: acceptance.into(),
            },
        );
        Ok(())
    }

    fn record_started(&mut self, reference: &RunRef) -> Result<(), LedgerError> {
        let run = self.resolve_run(reference)?;
        require(
            run.delivery != Delivery::Pending && !run.started && run.stopped_evidence.is_none(),
            "invalid start acknowledgement",
        )?;
        run.started = true;
        let task_id = run.task_id.clone();
        let task = self
            .tasks
            .get_mut(&task_id)
            .ok_or(LedgerError::Invalid("unknown task"))?;
        if task.latest_run.as_ref() == Some(&reference.run_id)
            && task.phase == TaskPhase::Dispatching
        {
            task.phase = TaskPhase::Executing;
        }
        Ok(())
    }

    fn confirm_stopped(&mut self, reference: &RunRef, evidence: &str) -> Result<(), LedgerError> {
        nonempty(evidence)?;
        let run = self.resolve_run(reference)?;
        require(run.stopped_evidence.is_none(), "execution already stopped")?;
        run.stopped_evidence = Some(evidence.to_owned());
        let task_id = run.task_id.clone();
        let task = self
            .tasks
            .get_mut(&task_id)
            .ok_or(LedgerError::Invalid("unknown task"))?;
        if task.latest_run.as_ref() == Some(&reference.run_id)
            && matches!(task.phase, TaskPhase::Dispatching | TaskPhase::Executing)
        {
            task.phase = TaskPhase::Ready;
        }
        Ok(())
    }

    /// Resolve only previously committed Task acceptance, never current file or
    /// process state. Superseded unaccepted revisions remain explicitly blocked.
    /// # Errors
    /// Rejects missing task/revision or inconsistent prerequisite references.
    pub fn dependency_status(
        &self,
        task_id: &TaskId,
        revision: u64,
    ) -> Result<DependencyStatus, LedgerError> {
        crate::manager_dependencies::status(
            &self.tasks,
            &self.runs,
            &self.journal,
            task_id,
            revision,
        )
    }

    fn revise_task_dependencies(
        &mut self,
        task_id: &TaskId,
        expected_task_revision: u64,
        dependencies: &[TaskDependency],
    ) -> Result<(), LedgerError> {
        let task = self
            .tasks
            .get(task_id)
            .ok_or(LedgerError::Invalid("unknown task"))?;
        require(
            task.revisions.len() as u64 == expected_task_revision,
            "stale dependency task revision",
        )?;
        let spec = task
            .revisions
            .last()
            .ok_or(LedgerError::Invalid("task has no revision"))?
            .clone();
        self.revise_task(task_id, &spec, Some(dependencies.to_vec()))
    }

    fn revise_task(
        &mut self,
        id: &TaskId,
        spec: &TaskSpec,
        dependencies: Option<Vec<TaskDependency>>,
    ) -> Result<(), LedgerError> {
        validate_spec(spec)?;
        let active = self.runs.values().find(|run| {
            &run.task_id == id && run.retired_by.is_none() && run.stopped_evidence.is_none()
        });
        let task = self
            .tasks
            .get_mut(id)
            .ok_or(LedgerError::Invalid("unknown task"))?;
        let dependencies = dependencies
            .or_else(|| task.dependencies.last().cloned())
            .ok_or(LedgerError::Invalid("task has no dependency revision"))?;
        task.revisions.push(spec.clone());
        task.dependencies.push(dependencies);
        task.phase = active.map_or(TaskPhase::Ready, |run| {
            if run.started {
                TaskPhase::Executing
            } else {
                TaskPhase::Dispatching
            }
        });
        task.acceptance_evidence = None;
        Ok(())
    }

    fn require_run_dependencies(&self, id: &RunId) -> Result<(), LedgerError> {
        let run = self
            .runs
            .get(id)
            .ok_or(LedgerError::Invalid("unknown dependency Run"))?;
        let task = self
            .tasks
            .get(&run.task_id)
            .ok_or(LedgerError::Invalid("unknown task"))?;
        require(
            task.revisions.len() as u64 == run.task_revision,
            "stale dependency consumer revision",
        )?;
        let status = self.dependency_status(&run.task_id, run.task_revision)?;
        require(
            status.blocked.is_empty() && status.resolved == run.dependencies,
            "Run dependency acceptance does not match its prepared snapshot",
        )
    }

    fn validate_dependency_starts(&self, changes: &[Change]) -> Result<(), LedgerError> {
        for change in changes {
            let starting = match change {
                Change::PrepareRun(run)
                | Change::PrepareOwnedLocalRun(run)
                | Change::PrepareReceiptAwareLocalRun { request: run, .. }
                | Change::PrepareCommandRun { request: run, .. } => Some(&run.id),
                Change::BeginNativeLaunch { run }
                | Change::NativeCommand {
                    run,
                    event: NativeCommandEvent::BeginWrite | NativeCommandEvent::BeginLaunchPrompt,
                } => Some(&run.run_id),
                Change::NativeInput { run, event } if event.starts_write() => Some(&run.run_id),
                Change::RecordDelivery {
                    run_id,
                    delivery: Delivery::Sending,
                } => Some(run_id),
                _ => None,
            };
            if let Some(run) = starting {
                self.require_run_dependencies(run)?;
            }
        }
        Ok(())
    }

    fn prepare_run(
        &mut self,
        request: &RunRequest,
        origin: RunOrigin,
        actions: &mut Vec<DispatchAction>,
    ) -> Result<(), LedgerError> {
        require(
            self.manager_session
                .as_ref()
                .is_none_or(|manager| !manager.conflicts_with_worker(&request.session)),
            "Worker Run cannot reuse the Manager session launch identity",
        )?;
        let RunRequest {
            id,
            task_id,
            task_revision,
            location,
            session,
            input,
        } = request;
        for value in [
            &id.0,
            &location.location_id,
            &location.directory,
            &session.launch_id,
            input,
        ] {
            nonempty(value)?;
        }
        require(location.version > 0, "invalid location version")?;
        match &location.host {
            ExecutionHost::Local => {}
            ExecutionHost::Wsl { distribution } => nonempty(distribution)?,
            ExecutionHost::Ssh { host_id } => nonempty(host_id)?,
        }
        if let Some(id) = &session.native_session_id {
            nonempty(id)?;
        }
        require(!self.runs.contains_key(id), "duplicate run ID")?;
        require(
            !self.runs.values().any(|r| {
                &r.task_id == task_id && r.retired_by.is_none() && r.stopped_evidence.is_none()
            }),
            "task still owns an execution",
        )?;
        let dependency_status = self.dependency_status(task_id, *task_revision)?;
        require(
            dependency_status.blocked.is_empty(),
            "task dependencies are not yet accepted",
        )?;
        let task = self
            .tasks
            .get_mut(task_id)
            .ok_or(LedgerError::Invalid("unknown task"))?;
        require(
            *task_revision == task.revisions.len() as u64,
            "stale task revision",
        )?;
        require(task.phase != TaskPhase::Accepted, "task already accepted")?;
        task.phase = TaskPhase::Dispatching;
        task.latest_run = Some(id.clone());
        self.runs.insert(
            id.clone(),
            Run {
                task_id: task_id.clone(),
                task_revision: *task_revision,
                location: location.clone(),
                session: session.clone(),
                origin,
                retired_by: None,
                delivery: Delivery::Pending,
                input: input.clone(),
                dependencies: dependency_status.resolved,
                local_directory: None,
                native_launch_attempted: false,
                receipt_location: None,
                worker_protocol: None,
                native_input: None,
                command: None,
                claude_turn: None,
                started: false,
                report: None,
                stopped_evidence: None,
            },
        );
        actions.push(DispatchAction {
            run_id: id.clone(),
            input: input.clone(),
        });
        Ok(())
    }

    fn prepare_receipt_aware(
        &mut self,
        request: &RunRequest,
        protocol: &WorkerReceiptProtocol,
        actions: &mut Vec<DispatchAction>,
    ) -> Result<(), LedgerError> {
        require(
            protocol.version == 1,
            "TUI requires its original Worker input protocol",
        )?;
        crate::manager_intent::validate_owned_request(request, &self.runs)?;
        self.prepare_run(request, RunOrigin::OwnedFreshLocalClaude, actions)?;
        let original =
            &self.tasks[&request.task_id].revisions[usize::try_from(request.task_revision - 1)
                .map_err(|_| LedgerError::Invalid("Task revision overflow"))?];
        protocol.validate(request, original)?;
        self.runs
            .get_mut(&request.id)
            .ok_or(LedgerError::Invalid("prepared Worker missing"))?
            .worker_protocol = Some(protocol.clone());
        Ok(())
    }

    fn retire_unattempted(
        &mut self,
        reference: &RunRef,
        source: &EventId,
    ) -> Result<(), LedgerError> {
        let run = self
            .runs
            .get(&reference.run_id)
            .ok_or(LedgerError::Invalid("unknown Run"))?;
        require(
            run.retired_by.is_none(),
            "Run intent already retired; replay its original decision",
        )?;
        crate::manager_intent::validate_unattempted(run, &reference.run_id, &self.messages)?;
        let task_id = run.task_id.clone();
        self.resolve_run(reference)?.retired_by = Some(source.clone());
        let active = self.runs.values().any(|run| {
            run.task_id == task_id && run.retired_by.is_none() && run.stopped_evidence.is_none()
        });
        let task = self
            .tasks
            .get_mut(&task_id)
            .ok_or(LedgerError::Invalid("unknown task"))?;
        if !active
            && task.latest_run.as_ref() == Some(&reference.run_id)
            && task.phase != TaskPhase::Accepted
        {
            task.phase = TaskPhase::Ready;
        }
        Ok(())
    }

    fn require_active_intent(&self, id: &RunId) -> Result<(), LedgerError> {
        let run = self
            .runs
            .get(id)
            .ok_or(LedgerError::Invalid("unknown Run"))?;
        require(
            run.retired_by.is_none(),
            "retired planning intent cannot start execution or input",
        )
    }

    fn bind_local_directory(
        &mut self,
        reference: &RunRef,
        identity: &LocalDirectoryIdentity,
    ) -> Result<(), LedgerError> {
        identity.validate()?;
        let run = self.resolve_run(reference)?;
        require(
            run.location.host == ExecutionHost::Local,
            "directory binding requires an original local Run",
        )?;
        require(
            run.retired_by.is_none()
                && run.local_directory.is_none()
                && !run.native_launch_attempted
                && run.native_input.is_none()
                && run.delivery == Delivery::Pending
                && !run.started
                && run.report.is_none()
                && run.stopped_evidence.is_none(),
            "directory identity cannot be rebound or backfilled after an execution attempt",
        )?;
        run.local_directory = Some(identity.clone());
        Ok(())
    }

    fn directory_policy_active(&self) -> bool {
        self.manager_session.is_some()
            || self.runs.values().any(|run| run.local_directory.is_some())
    }

    fn require_local_directory(&self, id: &RunId) -> Result<(), LedgerError> {
        let run = self
            .runs
            .get(id)
            .ok_or(LedgerError::Invalid("unknown local directory Run"))?;
        if !self.directory_policy_active() && run.origin == RunOrigin::LegacyUnknown {
            return Ok(());
        }
        require(
            run.location.host != ExecutionHost::Local || run.local_directory.is_some(),
            "local native start requires its host-bound directory identity",
        )
    }

    fn validate_directory_starts(&self, changes: &[Change]) -> Result<(), LedgerError> {
        if !self.directory_policy_active() {
            return Ok(());
        }
        for change in changes {
            let starting = match change {
                Change::BeginNativeLaunch { run }
                | Change::NativeCommand {
                    run,
                    event: NativeCommandEvent::BeginWrite | NativeCommandEvent::BeginLaunchPrompt,
                } => Some(&run.run_id),
                Change::NativeInput { run, event } if event.starts_write() => Some(&run.run_id),
                Change::RecordDelivery {
                    run_id,
                    delivery: Delivery::Sending,
                } => Some(run_id),
                _ => None,
            };
            if let Some(id) = starting {
                self.require_local_directory(id)?;
                let run = self
                    .runs
                    .get(id)
                    .ok_or(LedgerError::Invalid("unknown local directory Run"))?;
                if run.location.host == ExecutionHost::Local {
                    require(
                        run.stopped_evidence.is_none(),
                        "local start cannot release its directory in the same decision",
                    )?;
                    self.require_run_dependencies(id)?;
                }
            }
        }
        Ok(())
    }

    fn begin_native_launch(&mut self, reference: &RunRef) -> Result<(), LedgerError> {
        self.require_active_intent(&reference.run_id)?;
        self.require_local_directory(&reference.run_id)?;
        self.require_run_dependencies(&reference.run_id)?;
        require(
            !self.messages.has_cancellation(&reference.run_id),
            "native launch blocked by the original run cancellation request",
        )?;
        let run = self.resolve_run(reference)?;
        require(
            !run.native_launch_attempted
                && run.delivery == Delivery::Pending
                && run.native_input.is_none()
                && !run.started
                && run.report.is_none()
                && run.stopped_evidence.is_none(),
            "native launch already attempted or run is no longer launchable",
        )?;
        require(
            run.worker_protocol.is_none() || run.receipt_location.is_some(),
            "protocol-aware Worker launch requires its original receipt registration",
        )?;
        let task_id = run.task_id.clone();
        let task = &self.tasks[&task_id];
        require(
            task.revisions.len() as u64 == reference.task_revision
                && task.latest_run.as_ref() == Some(&reference.run_id),
            "stale native launch task revision",
        )?;
        require(
            !self.runs.iter().any(|(id, other)| {
                id != &reference.run_id && other.session.launch_id == reference.launch_id
            }),
            "native launch identity has already been used",
        )?;
        self.resolve_run(reference)?.native_launch_attempted = true;
        Ok(())
    }

    fn prepare_command_run(
        &mut self,
        request: &RunRequest,
        protocol: &WorkerReceiptProtocol,
        actions: &mut Vec<DispatchAction>,
    ) -> Result<(), LedgerError> {
        crate::manager_intent::validate_command_request(request, &self.runs)?;
        self.prepare_run(request, RunOrigin::OwnedFreshLocalCommand, actions)?;
        let original =
            &self.tasks[&request.task_id].revisions[usize::try_from(request.task_revision - 1)
                .map_err(|_| LedgerError::Invalid("Task revision overflow"))?];
        require(
            protocol.version == 2
                || (protocol.version == 3 && request.session.agent == Agent::ClaudeCode)
                || (protocol.version == 4 && request.session.agent == Agent::Codex),
            "command requires its command input packet",
        )?;
        protocol.validate(request, original)?;
        let run = self
            .runs
            .get_mut(&request.id)
            .ok_or(LedgerError::Invalid("command Run missing"))?;
        run.worker_protocol = Some(protocol.clone());
        run.command = Some(NativeCommandState::default());
        Ok(())
    }

    fn record_command(
        &mut self,
        reference: &RunRef,
        event: &NativeCommandEvent,
    ) -> Result<(), LedgerError> {
        if matches!(
            event,
            NativeCommandEvent::BeginWrite | NativeCommandEvent::BeginLaunchPrompt
        ) {
            self.validate_command_begin(reference)?;
        }
        {
            let run = self.resolve_run(reference)?;
            require(
                run.origin == RunOrigin::OwnedFreshLocalCommand,
                "command requires its host-created origin",
            )?;
            require(
                matches!(event, NativeCommandEvent::Failed { .. })
                    || (run.native_launch_attempted
                        && run
                            .receipt_location
                            .as_ref()
                            .is_some_and(|location| location.created.is_some())),
                "command requires its owned launch and committed receipt directory",
            )?;
        }
        match event {
            NativeCommandEvent::BeginLaunchPrompt => self.record_startup_prompt(reference),
            NativeCommandEvent::Started => self.record_command_started(reference),
            NativeCommandEvent::Result { report, is_error } => {
                self.record_command_result(reference, report, *is_error)
            }
            _ => self.record_command_state(reference, event),
        }
    }

    fn validate_command_begin(&self, reference: &RunRef) -> Result<(), LedgerError> {
        self.require_active_intent(&reference.run_id)?;
        self.require_local_directory(&reference.run_id)?;
        self.require_run_dependencies(&reference.run_id)?;
        require(
            !self.messages.has_cancellation(&reference.run_id),
            "command input cancelled",
        )?;
        let run = self
            .runs
            .get(&reference.run_id)
            .ok_or(LedgerError::Invalid("unknown Run"))?;
        let task = self
            .tasks
            .get(&run.task_id)
            .ok_or(LedgerError::Invalid("command Task missing"))?;
        require(
            task.revisions.len() as u64 == reference.task_revision
                && task.latest_run.as_ref() == Some(&reference.run_id),
            "stale command task revision",
        )
    }

    fn record_command_started(&mut self, reference: &RunRef) -> Result<(), LedgerError> {
        let run = self.resolve_run(reference)?;
        let state = run
            .command
            .as_ref()
            .ok_or(LedgerError::Invalid("command state missing"))?;
        require(
            state.native_session_id.is_some()
                && state.phase != CommandInputPhase::Prepared
                && !run.started,
            "invalid command start observation",
        )
    }

    fn record_command_result(
        &mut self,
        reference: &RunRef,
        report: &str,
        is_error: bool,
    ) -> Result<(), LedgerError> {
        {
            let run = self.resolve_run(reference)?;
            let state = run
                .command
                .as_mut()
                .ok_or(LedgerError::Invalid("command state missing"))?;
            nonempty(report)?;
            require(
                report.len() <= 64 * 1024
                    && state.native_session_id.is_some()
                    && state.phase != CommandInputPhase::Prepared
                    && run.report.is_none(),
                "invalid command result",
            )?;
            if is_error {
                state.failure = Some("native Agent reported an error or permission denial".into());
            }
        }
        Ok(())
    }

    fn record_startup_prompt(&mut self, reference: &RunRef) -> Result<(), LedgerError> {
        let run = self.resolve_run(reference)?;
        let state = run
            .command
            .as_mut()
            .ok_or(LedgerError::Invalid("command state missing"))?;
        require(
            run.worker_protocol
                .as_ref()
                .is_some_and(|protocol| matches!(protocol.version, 3 | 4))
                && state.pid.is_none()
                && state.phase == CommandInputPhase::Prepared
                && !state.exited,
            "interactive startup prompt already attempted",
        )?;
        state.phase = CommandInputPhase::Writing;
        run.delivery = Delivery::Sending;
        Ok(())
    }

    fn record_command_state(
        &mut self,
        reference: &RunRef,
        event: &NativeCommandEvent,
    ) -> Result<(), LedgerError> {
        let run = self.resolve_run(reference)?;
        let state = run
            .command
            .as_mut()
            .ok_or(LedgerError::Invalid("command state missing"))?;
        match event {
            NativeCommandEvent::ChildSpawned { pid } => {
                require(
                    *pid > 0
                        && state.pid.is_none()
                        && state.phase
                            == if run
                                .worker_protocol
                                .as_ref()
                                .is_some_and(|protocol| matches!(protocol.version, 3 | 4))
                            {
                                CommandInputPhase::Writing
                            } else {
                                CommandInputPhase::Prepared
                            }
                        && !state.exited,
                    "command child already recorded",
                )?;
                state.pid = Some(*pid);
            }
            NativeCommandEvent::BeginWrite => {
                require(
                    state.pid.is_some()
                        && state.phase == CommandInputPhase::Prepared
                        && !state.exited
                        && run.report.is_none(),
                    "command input already attempted",
                )?;
                state.phase = CommandInputPhase::Writing;
                run.delivery = Delivery::Sending;
            }
            NativeCommandEvent::Written => {
                require(
                    state.phase == CommandInputPhase::Writing && !state.exited,
                    "invalid command write completion",
                )?;
                state.phase = CommandInputPhase::Written;
                run.delivery = Delivery::Sent;
            }
            NativeCommandEvent::Uncertain { reason } => {
                nonempty(reason)?;
                require(
                    matches!(
                        state.phase,
                        CommandInputPhase::Writing | CommandInputPhase::Written
                    ),
                    "command has no uncertain write",
                )?;
                state.phase = CommandInputPhase::Uncertain;
                state.failure = Some(reason.clone());
            }
            NativeCommandEvent::SessionBound { session_id } => {
                nonempty(session_id)?;
                require(
                    session_id.len() <= 256
                        && state.pid.is_some()
                        && state.native_session_id.is_none(),
                    "invalid command session binding",
                )?;
                require(
                    run.session
                        .native_session_id
                        .as_ref()
                        .is_none_or(|expected| expected == session_id),
                    "command session differs from original identity",
                )?;
                state.native_session_id = Some(session_id.clone());
            }
            NativeCommandEvent::Failed { reason } => {
                nonempty(reason)?;
                require(
                    reason.len() <= 4096 && state.failure.is_none(),
                    "invalid command failure",
                )?;
                state.failure = Some(reason.clone());
            }
            NativeCommandEvent::Exited { code } => {
                require(
                    state.pid.is_some() && !state.exited,
                    "command exit already observed",
                )?;
                state.exited = true;
                state.exit_code = *code;
            }
            NativeCommandEvent::BeginLaunchPrompt
            | NativeCommandEvent::Started
            | NativeCommandEvent::Result { .. } => {
                return Err(LedgerError::Invalid("invalid command state event"));
            }
        }
        Ok(())
    }

    fn record_native_input(
        &mut self,
        reference: &RunRef,
        event: &NativeInputEvent,
    ) -> Result<(), LedgerError> {
        require(
            self.resolve_run(reference)?.command.is_none(),
            "command transport cannot use TUI input events",
        )?;
        if event.starts_write() {
            self.require_active_intent(&reference.run_id)?;
            let run = self
                .runs
                .get(&reference.run_id)
                .ok_or(LedgerError::Invalid("unknown Run"))?;
            require(
                run.origin != RunOrigin::OwnedFreshLocalClaude || run.native_launch_attempted,
                "owned fresh input requires its recorded owned launch",
            )?;
            require(
                run.worker_protocol.is_none()
                    || run
                        .receipt_location
                        .as_ref()
                        .is_some_and(|location| location.created.is_some()),
                "protocol-aware Worker input requires committed receipt directory creation",
            )?;
            self.require_local_directory(&reference.run_id)?;
            self.require_run_dependencies(&reference.run_id)?;
            require(
                !self.messages.has_cancellation(&reference.run_id),
                "new native input blocked by the original run cancellation request",
            )?;
            let run = self
                .runs
                .get(&reference.run_id)
                .ok_or(LedgerError::Invalid("unknown run"))?;
            let task = self
                .tasks
                .get(&run.task_id)
                .ok_or(LedgerError::Invalid("unknown task"))?;
            require(
                run.task_revision == task.revisions.len() as u64
                    && task.latest_run.as_ref() == Some(&reference.run_id),
                "stale native input task revision",
            )?;
            require(
                !run.started && run.report.is_none() && run.stopped_evidence.is_none(),
                "run no longer permits automatic input",
            )?;
        }
        if matches!(event, NativeInputEvent::Begin { .. }) {
            let launch_id = &reference.launch_id;
            require(
                !self.runs.iter().any(|(id, run)| {
                    id != &reference.run_id
                        && &run.session.launch_id == launch_id
                        && run.stopped_evidence.is_none()
                }),
                "another run still owns this native session",
            )?;
        }
        let run = self.resolve_run(reference)?;
        if let NativeInputEvent::Begin {
            control,
            readiness_evidence,
        } = event
        {
            require(
                run.native_input.is_none() && run.delivery == Delivery::Pending,
                "native input already attempted; reconcile before retry",
            )?;
            run.native_input = Some(NativeInputState::begin(control, readiness_evidence)?);
            run.delivery = Delivery::Sending;
        } else {
            run.native_input
                .as_mut()
                .ok_or(LedgerError::Invalid("native input not begun"))?
                .apply(event)?;
            if matches!(event, NativeInputEvent::Written { .. }) {
                run.delivery = Delivery::Sent;
            }
        }
        Ok(())
    }

    fn record_delivery(&mut self, run_id: &RunId, delivery: Delivery) -> Result<(), LedgerError> {
        if delivery == Delivery::Sending {
            self.require_active_intent(run_id)?;
            self.require_local_directory(run_id)?;
            self.require_run_dependencies(run_id)?;
            require(
                !self.messages.has_cancellation(run_id),
                "sending blocked by the original run cancellation request",
            )?;
        }
        let run = self
            .runs
            .get_mut(run_id)
            .ok_or(LedgerError::Invalid("unknown run"))?;
        require(
            run.native_input.is_none() && run.command.is_none(),
            "native input requires transport-specific staged delivery events",
        )?;
        require(
            matches!(
                (run.delivery, delivery),
                (Delivery::Pending, Delivery::Sending) | (Delivery::Sending, Delivery::Sent)
            ),
            "invalid delivery transition",
        )?;
        if delivery == Delivery::Sending {
            require(run.stopped_evidence.is_none(), "execution already stopped")?;
            require(
                run.task_revision == self.tasks[&run.task_id].revisions.len() as u64,
                "stale dispatch revision",
            )?;
        }
        run.delivery = delivery;
        Ok(())
    }

    fn record_report(&mut self, reference: &RunRef, report: &str) -> Result<(), LedgerError> {
        nonempty(report)?;
        let run = self.resolve_run(reference)?;
        require(
            run.delivery != Delivery::Pending && run.report.is_none(),
            "invalid result receipt",
        )?;
        run.report = Some(report.to_owned());
        let task_id = run.task_id.clone();
        let task = self
            .tasks
            .get_mut(&task_id)
            .ok_or(LedgerError::Invalid("unknown task"))?;
        if task.latest_run.as_ref() == Some(&reference.run_id)
            && task.revisions.len() as u64 == reference.task_revision
        {
            task.phase = TaskPhase::AwaitingAcceptance;
        }
        Ok(())
    }

    fn accept_task(
        &mut self,
        task_id: &TaskId,
        run_id: &RunId,
        revision: u64,
        evidence: &str,
    ) -> Result<(), LedgerError> {
        nonempty(evidence)?;
        let task = self
            .tasks
            .get_mut(task_id)
            .ok_or(LedgerError::Invalid("unknown task"))?;
        let run = self
            .runs
            .get(run_id)
            .ok_or(LedgerError::Invalid("unknown run"))?;
        require(
            &run.task_id == task_id
                && run.task_revision == revision
                && revision == task.revisions.len() as u64
                && task.latest_run.as_ref() == Some(run_id),
            "acceptance does not match current execution revision",
        )?;
        require(
            run.report.is_some()
                && run.stopped_evidence.is_some()
                && task.phase == TaskPhase::AwaitingAcceptance,
            "acceptance requires result and confirmed stop",
        )?;
        task.phase = TaskPhase::Accepted;
        task.acceptance_evidence = Some(evidence.to_owned());
        Ok(())
    }

    fn resolve_run(&mut self, reference: &RunRef) -> Result<&mut Run, LedgerError> {
        let run = self
            .runs
            .get_mut(&reference.run_id)
            .ok_or(LedgerError::Invalid("unknown run"))?;
        require(
            run.task_revision == reference.task_revision
                && run.session.launch_id == reference.launch_id,
            "receipt identity does not match execution",
        )?;
        Ok(run)
    }
}

fn require(condition: bool, reason: &'static str) -> Result<(), LedgerError> {
    if condition {
        Ok(())
    } else {
        Err(LedgerError::Invalid(reason))
    }
}
fn nonempty(value: &str) -> Result<(), LedgerError> {
    require(!value.trim().is_empty(), "empty required field")
}
fn validate_spec(spec: &TaskSpec) -> Result<(), LedgerError> {
    nonempty(&spec.objective)?;
    nonempty(&spec.scope)?;
    nonempty(&spec.acceptance)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn spec() -> TaskSpec {
        TaskSpec {
            objective: "Implement login".into(),
            scope: "Source only".into(),
            acceptance: "Compatibility checked".into(),
        }
    }
    fn task(id: &str, project: &str, goal: Option<GoalId>) -> Change {
        Change::CreateTask {
            id: TaskId(id.into()),
            goal_id: goal,
            project_id: project.into(),
            spec: spec(),
        }
    }
    fn request(ledger: &ManagerLedger, changes: Vec<Change>) -> DecisionRequest {
        let id = ledger.revision().to_string();
        DecisionRequest {
            source_event: EventId(format!("event-{id}")),
            operation_id: OperationId(format!("operation-{id}")),
            expected_revision: ledger.revision(),
            rationale: "Verified next step".into(),
            changes,
        }
    }
    fn commit(ledger: &mut ManagerLedger, changes: Vec<Change>) -> DecisionReceipt {
        ledger.transact(request(ledger, changes)).unwrap()
    }
    fn run_request() -> RunRequest {
        RunRequest {
            id: RunId("run-1".into()),
            task_id: TaskId("task".into()),
            task_revision: 1,
            location: LocationSnapshot {
                location_id: "location".into(),
                version: 1,
                host: ExecutionHost::Ssh {
                    host_id: "servera".into(),
                },
                directory: "/git/api".into(),
            },
            session: SessionSnapshot {
                agent: Agent::ClaudeCode,
                launch_id: "launch-1".into(),
                native_session_id: Some("native-session".into()),
            },
            input: "Implement login; return attributed report".into(),
        }
    }
    fn reference() -> RunRef {
        RunRef {
            run_id: RunId("run-1".into()),
            task_revision: 1,
            launch_id: "launch-1".into(),
        }
    }
    fn delivery(delivery: Delivery) -> Change {
        Change::RecordDelivery {
            run_id: RunId("run-1".into()),
            delivery,
        }
    }
    fn report() -> Change {
        Change::Report {
            run: reference(),
            report: "artifact: commit abc; checks passed".into(),
        }
    }
    fn stop() -> Change {
        Change::ConfirmStopped {
            run: reference(),
            evidence: "Verified native turn cessation".into(),
        }
    }
    fn accept() -> Change {
        Change::AcceptTask {
            task_id: TaskId("task".into()),
            run_id: RunId("run-1".into()),
            task_revision: 1,
            evidence: "Independent compatibility evidence".into(),
        }
    }
    fn prepared() -> ManagerLedger {
        let mut ledger = ManagerLedger::default();
        commit(
            &mut ledger,
            vec![task("task", "api", None), Change::PrepareRun(run_request())],
        );
        ledger
    }
    fn rejects(ledger: &mut ManagerLedger, changes: Vec<Change>) {
        let before = ledger.clone();
        assert!(ledger.transact(request(ledger, changes)).is_err());
        assert_eq!(*ledger, before);
    }

    #[test]
    fn cross_project_goal_and_pending_actions_restore_together() {
        let mut ledger = ManagerLedger::default();
        let goal = GoalId("goal".into());
        let receipt = commit(
            &mut ledger,
            vec![
                Change::CreateGoal {
                    id: goal.clone(),
                    objective: "Joint login delivery".into(),
                    acceptance: "End to end evidence".into(),
                },
                task("task", "api", Some(goal.clone())),
                task("client", "desktop", Some(goal.clone())),
                Change::PrepareRun(run_request()),
            ],
        );
        assert_eq!(ledger.goals().len(), 1);
        assert!(
            ledger
                .tasks()
                .values()
                .all(|task| task.goal_id.as_ref() == Some(&goal))
        );
        assert_ne!(
            ledger.tasks()[&TaskId("task".into())].project_id,
            ledger.tasks()[&TaskId("client".into())].project_id
        );
        assert_eq!(receipt.actions.len(), 1);
        let restored: ManagerLedger =
            serde_json::from_str(&serde_json::to_string(&ledger).unwrap()).unwrap();
        assert_eq!(restored, ledger);
        restored.validate().unwrap();
        assert_eq!(
            restored.decision(&receipt.source_event).unwrap().actions,
            receipt.actions
        );
    }

    #[test]
    fn source_event_replay_with_new_operation_and_plan_returns_original_decision() {
        let mut ledger = prepared();
        let original = ledger.decision(&EventId("event-0".into())).unwrap().clone();
        let before = ledger.clone();
        let replay = DecisionRequest {
            source_event: original.source_event.clone(),
            operation_id: OperationId("model-generated-new-operation".into()),
            expected_revision: 0,
            rationale: "Replayed after context reset".into(),
            changes: vec![task("duplicate-child", "api", None)],
        };
        assert_eq!(ledger.transact(replay).unwrap(), original);
        assert_eq!(ledger, before);
    }

    #[test]
    fn stale_operation_and_partial_transaction_fail_without_mutation() {
        let mut ledger = prepared();
        let before = ledger.clone();
        let mut stale = request(&ledger, vec![task("child", "client", None)]);
        stale.expected_revision = 0;
        assert!(matches!(
            ledger.transact(stale),
            Err(LedgerError::StaleRevision {
                expected: 0,
                actual: 1
            })
        ));
        assert_eq!(ledger, before);
        let mut reused = request(&ledger, vec![]);
        reused.operation_id = OperationId("operation-0".into());
        assert!(ledger.transact(reused).is_err());
        assert_eq!(ledger, before);
        rejects(
            &mut ledger,
            vec![task("child", "client", None), task("task", "other", None)],
        );
        assert!(!ledger.tasks().contains_key(&TaskId("child".into())));
    }

    #[test]
    fn sending_survives_restore_and_sent_proves_neither_start_nor_stop() {
        let mut ledger = prepared();
        assert_eq!(
            ledger.tasks()[&TaskId("task".into())].phase,
            TaskPhase::Dispatching
        );
        rejects(&mut ledger, vec![delivery(Delivery::Sent)]);
        commit(&mut ledger, vec![delivery(Delivery::Sending)]);
        assert_eq!(
            ledger.tasks()[&TaskId("task".into())].phase,
            TaskPhase::Dispatching
        );
        let mut ledger: ManagerLedger =
            serde_json::from_str(&serde_json::to_string(&ledger).unwrap()).unwrap();
        let mut retry = run_request();
        retry.id = RunId("retry".into());
        rejects(&mut ledger, vec![Change::PrepareRun(retry)]);
        commit(&mut ledger, vec![delivery(Delivery::Sent)]);
        assert_eq!(
            ledger.tasks()[&TaskId("task".into())].phase,
            TaskPhase::Dispatching
        );
        let run = &ledger.runs()[&reference().run_id];
        assert!(!run.started && run.report.is_none() && run.stopped_evidence.is_none());
        commit(&mut ledger, vec![Change::Started { run: reference() }]);
        assert!(ledger.runs()[&reference().run_id].started);
        assert_eq!(
            ledger.tasks()[&TaskId("task".into())].phase,
            TaskPhase::Executing
        );
    }

    #[test]
    fn result_and_confirmed_stop_are_both_required_in_either_arrival_order() {
        for result_first in [true, false] {
            let mut ledger = prepared();
            commit(&mut ledger, vec![delivery(Delivery::Sending)]);
            commit(
                &mut ledger,
                vec![if result_first { report() } else { stop() }],
            );
            rejects(&mut ledger, vec![accept()]);
            if result_first {
                let mut retry = run_request();
                retry.id = RunId("retry".into());
                rejects(&mut ledger, vec![Change::PrepareRun(retry)]);
                assert!(
                    ledger.runs()[&reference().run_id]
                        .stopped_evidence
                        .is_none()
                );
            }
            commit(
                &mut ledger,
                vec![if result_first { stop() } else { report() }, accept()],
            );
            assert_eq!(
                ledger.tasks()[&TaskId("task".into())].phase,
                TaskPhase::Accepted
            );
        }
    }

    #[test]
    fn revised_task_keeps_original_execution_but_rejects_old_acceptance() {
        let mut ledger = prepared();
        commit(&mut ledger, vec![delivery(Delivery::Sending)]);
        let mut revised = spec();
        revised.objective = "Different login requirement".into();
        commit(
            &mut ledger,
            vec![
                Change::ReviseTask {
                    id: TaskId("task".into()),
                    spec: revised,
                },
                report(),
                stop(),
            ],
        );
        assert_eq!(ledger.runs()[&reference().run_id].task_revision, 1);
        assert_eq!(ledger.tasks()[&TaskId("task".into())].revisions.len(), 2);
        rejects(&mut ledger, vec![accept()]);
        let mut retry = run_request();
        retry.id = RunId("revision-2".into());
        rejects(&mut ledger, vec![Change::PrepareRun(retry.clone())]);
        retry.task_revision = 2;
        commit(&mut ledger, vec![Change::PrepareRun(retry)]);
    }

    #[test]
    fn location_and_session_snapshots_survive_project_migration() {
        let mut ledger = prepared();
        let original = ledger.runs()[&reference().run_id].clone();
        let mut new_location = run_request();
        new_location.id = RunId("run-2".into());
        new_location.location.version = 2;
        new_location.location.host = ExecutionHost::Ssh {
            host_id: "serverb".into(),
        };
        new_location.location.directory = "/data/api".into();
        new_location.session.launch_id = "launch-2".into();
        new_location.session.agent = Agent::Codex;
        commit(
            &mut ledger,
            vec![
                delivery(Delivery::Sending),
                stop(),
                Change::PrepareRun(new_location.clone()),
            ],
        );
        // An old-location report remains valid history but cannot advance the new run.
        commit(&mut ledger, vec![report()]);
        let old = &ledger.runs()[&reference().run_id];
        assert_eq!(old.location, original.location);
        assert_eq!(old.session, original.session);
        assert_eq!(
            ledger.runs()[&new_location.id].location,
            new_location.location
        );
        assert_eq!(
            ledger.tasks()[&TaskId("task".into())].phase,
            TaskPhase::Dispatching
        );
        rejects(&mut ledger, vec![accept()]);
    }

    #[test]
    fn mismatched_receipts_and_dispatch_of_old_revision_are_rejected() {
        let mut ledger = prepared();
        rejects(
            &mut ledger,
            vec![report(), Change::Started { run: reference() }],
        );
        commit(&mut ledger, vec![delivery(Delivery::Sending)]);
        let mut wrong = reference();
        wrong.launch_id = "recycled-terminal-slot".into();
        rejects(
            &mut ledger,
            vec![Change::Report {
                run: wrong,
                report: "wrong session".into(),
            }],
        );
        let mut wrong = reference();
        wrong.task_revision = 2;
        rejects(
            &mut ledger,
            vec![Change::ConfirmStopped {
                run: wrong,
                evidence: "wrong revision".into(),
            }],
        );
        let mut ledger = prepared();
        commit(
            &mut ledger,
            vec![Change::ReviseTask {
                id: TaskId("task".into()),
                spec: spec(),
            }],
        );
        rejects(&mut ledger, vec![delivery(Delivery::Sending)]);
    }

    #[test]
    fn confirmed_stop_before_start_releases_dispatching_execution() {
        for state in [Delivery::Pending, Delivery::Sending, Delivery::Sent] {
            let mut ledger = prepared();
            if state != Delivery::Pending {
                commit(&mut ledger, vec![delivery(Delivery::Sending)]);
            }
            if state == Delivery::Sent {
                commit(&mut ledger, vec![delivery(Delivery::Sent)]);
            }
            commit(&mut ledger, vec![stop()]);
            assert_eq!(
                ledger.tasks()[&TaskId("task".into())].phase,
                TaskPhase::Ready
            );
            assert!(!ledger.runs()[&reference().run_id].started);
            let mut next = run_request();
            next.id = RunId("next".into());
            commit(&mut ledger, vec![Change::PrepareRun(next)]);
            assert_eq!(
                ledger.tasks()[&TaskId("task".into())].phase,
                TaskPhase::Dispatching
            );
        }
    }

    #[test]
    fn revision_preserves_observed_start_and_stop_returns_to_ready() {
        for started in [false, true] {
            let mut ledger = prepared();
            commit(&mut ledger, vec![delivery(Delivery::Sending)]);
            if started {
                commit(&mut ledger, vec![Change::Started { run: reference() }]);
            }
            commit(
                &mut ledger,
                vec![Change::ReviseTask {
                    id: TaskId("task".into()),
                    spec: spec(),
                }],
            );
            assert_eq!(
                ledger.tasks()[&TaskId("task".into())].phase,
                if started {
                    TaskPhase::Executing
                } else {
                    TaskPhase::Dispatching
                }
            );
            commit(&mut ledger, vec![stop()]);
            assert_eq!(
                ledger.tasks()[&TaskId("task".into())].phase,
                TaskPhase::Ready
            );
        }
    }

    #[test]
    fn late_started_receipt_does_not_regress_report_phase() {
        let mut ledger = prepared();
        commit(
            &mut ledger,
            vec![
                delivery(Delivery::Sending),
                report(),
                Change::Started { run: reference() },
            ],
        );
        assert_eq!(
            ledger.tasks()[&TaskId("task".into())].phase,
            TaskPhase::AwaitingAcceptance
        );
    }

    #[test]
    fn corrupt_or_duplicate_journal_is_rejected_during_deserialization() {
        let ledger = prepared();
        let mut value = serde_json::to_value(&ledger).unwrap();
        value["version"] = 999.into();
        assert!(serde_json::from_value::<ManagerLedger>(value).is_err());
        let mut value = serde_json::to_value(&ledger).unwrap();
        value["decisions"][0]["expected_revision"] = 1.into();
        assert!(serde_json::from_value::<ManagerLedger>(value).is_err());
        let mut value = serde_json::to_value(&ledger).unwrap();
        let duplicate = value["decisions"][0].clone();
        value["decisions"].as_array_mut().unwrap().push(duplicate);
        assert!(serde_json::from_value::<ManagerLedger>(value).is_err());
        let mut snapshot = LedgerSnapshot::from(ledger);
        snapshot.decisions[0].changes.push(accept());
        assert!(ManagerLedger::try_from(snapshot).is_err());
    }

    fn control() -> crate::manager_dispatch::ControlStamp {
        crate::manager_dispatch::ControlStamp {
            controller_id: "owned-controller".into(),
            generation: 1,
        }
    }
    fn native(event: NativeInputEvent) -> Change {
        Change::NativeInput {
            run: reference(),
            event,
        }
    }
    fn begin_input() -> Change {
        native(NativeInputEvent::Begin {
            control: control(),
            readiness_evidence: "verified owned editor".into(),
        })
    }
    fn consumed() -> ManagerLedger {
        let mut ledger = prepared();
        commit(
            &mut ledger,
            vec![
                begin_input(),
                native(NativeInputEvent::Written { control: control() }),
                native(NativeInputEvent::Consumed {
                    control: control(),
                    evidence: "exact run input observed".into(),
                }),
            ],
        );
        ledger
    }

    #[test]
    fn native_input_requires_consumption_and_separates_submit_from_started() {
        use crate::manager_dispatch::InputPhase;
        let mut ledger = prepared();
        commit(&mut ledger, vec![begin_input()]);
        assert_eq!(
            ledger.runs()[&reference().run_id].delivery,
            Delivery::Sending
        );
        rejects(
            &mut ledger,
            vec![native(NativeInputEvent::BeginSubmit { control: control() })],
        );
        commit(
            &mut ledger,
            vec![native(NativeInputEvent::Written { control: control() })],
        );
        assert_eq!(ledger.runs()[&reference().run_id].delivery, Delivery::Sent);
        rejects(
            &mut ledger,
            vec![native(NativeInputEvent::BeginSubmit { control: control() })],
        );
        commit(
            &mut ledger,
            vec![
                native(NativeInputEvent::Consumed {
                    control: control(),
                    evidence: "input identity observed".into(),
                }),
                native(NativeInputEvent::BeginSubmit { control: control() }),
                native(NativeInputEvent::Submitted { control: control() }),
            ],
        );
        assert_eq!(
            ledger.runs()[&reference().run_id]
                .native_input
                .as_ref()
                .unwrap()
                .phase,
            InputPhase::Submitted
        );
        assert_eq!(
            ledger.tasks()[&TaskId("task".into())].phase,
            TaskPhase::Dispatching
        );
        rejects(
            &mut ledger,
            vec![native(NativeInputEvent::BeginSubmit { control: control() })],
        );
        commit(&mut ledger, vec![Change::Started { run: reference() }]);
        assert_eq!(
            ledger.tasks()[&TaskId("task".into())].phase,
            TaskPhase::Executing
        );
        let restored: ManagerLedger =
            serde_json::from_slice(&serde_json::to_vec(&ledger).unwrap()).unwrap();
        assert_eq!(restored, ledger);
        assert_eq!(
            restored.runs()[&reference().run_id].input,
            run_request().input
        );
    }

    #[test]
    fn native_input_rejects_changed_control_and_stale_task_revision() {
        let mut ledger = consumed();
        let mut changed = control();
        changed.generation += 1;
        rejects(
            &mut ledger,
            vec![native(NativeInputEvent::BeginSubmit {
                control: changed.clone(),
            })],
        );
        changed = control();
        changed.controller_id = "restarted-controller".into();
        rejects(
            &mut ledger,
            vec![native(NativeInputEvent::BeginSubmit { control: changed })],
        );
        commit(
            &mut ledger,
            vec![Change::ReviseTask {
                id: TaskId("task".into()),
                spec: spec(),
            }],
        );
        rejects(
            &mut ledger,
            vec![native(NativeInputEvent::BeginSubmit { control: control() })],
        );
    }

    #[test]
    fn native_uncertainty_survives_restore_without_resend_and_keeps_old_receipts() {
        for submitting in [false, true] {
            let mut ledger = consumed();
            if submitting {
                commit(
                    &mut ledger,
                    vec![native(NativeInputEvent::BeginSubmit { control: control() })],
                );
            }
            let old = ledger.runs()[&reference().run_id].clone();
            commit(
                &mut ledger,
                vec![native(NativeInputEvent::Uncertain {
                    reason: "partial transport failure".into(),
                })],
            );
            let mut restored: ManagerLedger =
                serde_json::from_slice(&serde_json::to_vec(&ledger).unwrap()).unwrap();
            for event in [
                begin_input(),
                native(NativeInputEvent::Written { control: control() }),
                native(NativeInputEvent::BeginSubmit { control: control() }),
                native(NativeInputEvent::Submitted { control: control() }),
            ] {
                rejects(&mut restored, vec![event]);
            }
            commit(&mut restored, vec![report(), stop(), accept()]);
            assert_eq!(restored.runs()[&reference().run_id].location, old.location);
            assert_eq!(restored.runs()[&reference().run_id].session, old.session);
            assert_eq!(
                restored.tasks()[&TaskId("task".into())].phase,
                TaskPhase::Accepted
            );
        }
    }

    #[test]
    fn native_input_never_submits_after_started_reported_or_stopped() {
        for observed in [Change::Started { run: reference() }, report(), stop()] {
            let mut ledger = consumed();
            commit(&mut ledger, vec![observed]);
            rejects(
                &mut ledger,
                vec![native(NativeInputEvent::BeginSubmit { control: control() })],
            );
        }
    }

    #[test]
    fn native_stages_require_version_two_and_cannot_bypass_with_legacy_delivery() {
        let mut ledger = prepared();
        assert_eq!(serde_json::to_value(&ledger).unwrap()["version"], 1);
        let mut invalid = control();
        invalid.generation = 0;
        rejects(
            &mut ledger,
            vec![native(NativeInputEvent::Begin {
                control: invalid,
                readiness_evidence: "observed".into(),
            })],
        );
        rejects(
            &mut ledger,
            vec![native(NativeInputEvent::Begin {
                control: control(),
                readiness_evidence: " ".into(),
            })],
        );
        commit(&mut ledger, vec![begin_input()]);
        rejects(&mut ledger, vec![delivery(Delivery::Sent)]);
        let mut saved = serde_json::to_value(&ledger).unwrap();
        assert_eq!(saved["version"], 2);
        saved["version"] = 1.into();
        assert!(serde_json::from_value::<ManagerLedger>(saved).is_err());
    }

    #[test]
    fn native_session_cannot_be_claimed_by_two_unstopped_runs() {
        let mut ledger = prepared();
        let mut other = run_request();
        other.id = RunId("other-run".into());
        other.task_id = TaskId("other-task".into());
        commit(
            &mut ledger,
            vec![task("other-task", "api", None), Change::PrepareRun(other)],
        );
        rejects(&mut ledger, vec![begin_input()]);
        commit(
            &mut ledger,
            vec![Change::ConfirmStopped {
                run: RunRef {
                    run_id: RunId("other-run".into()),
                    task_revision: 1,
                    launch_id: "launch-1".into(),
                },
                evidence: "verified other execution stopped".into(),
            }],
        );
        commit(&mut ledger, vec![begin_input()]);
    }
}
