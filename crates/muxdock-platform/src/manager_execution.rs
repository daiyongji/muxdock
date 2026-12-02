//! Host task-context preparation, never launch, input, acceptance or stop evidence.
use std::fs;
use std::path::PathBuf;

use muxdock_core::manager::{
    Agent, Change, DecisionRequest, EventId, OperationId, RunRef, TaskId, TaskPhase, TaskSpec,
};
use muxdock_core::manager_directory::LocalDirectoryIdentity;
use muxdock_core::manager_workspace::ManagerId;
use muxdock_core::project_catalog::{ProjectTargetSpec, generate_catalog_id};
use serde::{Deserialize, Serialize};

use crate::manager_intents::{IntentPreparation, PrepareLocalClaudeIntent};
use crate::manager_receipt_directory::ReceiptDirectory;
use crate::manager_receipts::messages::MessageCollection;
use crate::manager_setup::VerifiedProjectCatalog;
use crate::manager_store::ManagerStoreError;
use crate::manager_workspace_store::{FileManagerWorkspaces, LockedManagerWorkspace};

#[path = "manager_execution_context.rs"]
mod context;

const PREPARE_PREFIX: &str = "manager-execution:";
const RETIRE_PREFIX: &str = "manager-execution-retire:";
const STOP_PREFIX: &str = "manager-execution-stop:";
const CONTEXT_FORMAT: &str = "muxdock-task-context-v1";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExecutionError(&'static str);
impl ExecutionError {
    #[must_use]
    pub fn code(self) -> &'static str {
        self.0
    }
}
impl std::fmt::Display for ExecutionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for ExecutionError {}
type Result<T> = std::result::Result<T, ExecutionError>;
fn store_error(error: &ManagerStoreError) -> ExecutionError {
    ExecutionError(match error {
        ManagerStoreError::Busy => "busy",
        ManagerStoreError::TooLarge => "too_large",
        ManagerStoreError::Ledger(_) | ManagerStoreError::Workspace(_) => "conflict",
        _ => "unavailable",
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutionPreviewRequest {
    #[serde(default)]
    pub transport: Option<ExecutionTransport>,
    pub task_id: TaskId,
    pub task_revision: u64,
    pub expected_configuration_revision: u64,
    pub expected_ledger_revision: u64,
    pub agent: Option<Agent>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionTransport {
    Tui,
    Interactive,
    NativeCommand,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceSnippet {
    pub source_id: String,
    pub root: PathBuf,
    pub path: String,
    pub source_sha256: String,
    pub source_bytes: usize,
    pub excerpt_start_byte: usize,
    pub excerpt_end_byte: usize,
    pub complete: bool,
    pub content: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GoalContext {
    pub id: String,
    pub objective: String,
    pub acceptance: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TaskContext {
    pub project_id: String,
    pub context_revision: u64,
    pub imported_at_ms: Option<u64>,
    pub goal: Option<GoalContext>,
    pub sources: Vec<SourceSnippet>,
    pub omitted_sources: usize,
    pub unavailable_sources: usize,
    pub discovery_limited: bool,
    pub usage: String,
}
#[derive(Debug, Clone, Serialize)]
pub struct ExecutionPreview {
    pub ticket: String,
    pub request_id: String,
    pub task: TaskSpec,
    pub agent: Agent,
    pub context: TaskContext,
    pub can_prepare: bool,
    pub transport: ExecutionTransport,
    pub delivery_blocker: &'static str,
}
/// Immutable host-owned preview; callers cannot provide Run IDs, packet text,
/// catalog witnesses or directory identities. Saving does not consume this token.
#[derive(Debug, Clone)]
pub struct PreparedExecution {
    preview: ExecutionPreview,
    request: ExecutionPreviewRequest,
    manager_id: ManagerId,
    record_path: PathBuf,
    catalog: VerifiedProjectCatalog,
    project_directory: LocalDirectoryIdentity,
    receipt_root: LocalDirectoryIdentity,
}
impl PreparedExecution {
    #[must_use]
    pub fn preview(&self) -> &ExecutionPreview {
        &self.preview
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedContext {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    transport: Option<ExecutionTransport>,
    format: String,
    request_id: String,
    configuration_revision: u64,
    previous_ledger_revision: u64,
    task_id: TaskId,
    task_revision: u64,
    agent: Agent,
    context: TaskContext,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExecutionResult {
    pub request_id: String,
    pub run: RunRef,
    pub ledger_revision: u64,
    pub historical: bool,
    pub delivery_attempted: bool,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetirePreparationRequest {
    pub request_id: String,
    pub expected_configuration_revision: u64,
    pub expected_ledger_revision: u64,
    pub run: RunRef,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfirmStoppedRequest {
    pub request_id: String,
    pub expected_configuration_revision: u64,
    pub expected_ledger_revision: u64,
    pub run: RunRef,
    pub evidence: String,
}

#[derive(Debug, Serialize)]
pub struct CollectionLane {
    pub available: bool,
    pub committed: Option<usize>,
    pub error: Option<&'static str>,
}
impl CollectionLane {
    fn success(committed: usize) -> Self {
        Self {
            available: true,
            committed: Some(committed),
            error: None,
        }
    }
}
#[derive(Debug, Serialize)]
pub struct ExecutionCollection {
    pub observations: CollectionLane,
    pub receipts: CollectionLane,
    pub messages: CollectionLane,
    pub notifications: CollectionLane,
}

pub struct ManagerExecution {
    store: FileManagerWorkspaces,
    manager_id: ManagerId,
    record_path: PathBuf,
}
impl ManagerExecution {
    pub fn new(store: &FileManagerWorkspaces, manager_id: ManagerId) -> Result<Self> {
        if !store.root().is_absolute() {
            return Err(ExecutionError("invalid_request"));
        }
        let store = FileManagerWorkspaces::at(
            fs::canonicalize(store.root()).map_err(|_| ExecutionError("unavailable"))?,
        );
        let record_path = store
            .read_record_path(&manager_id)
            .map_err(|error| store_error(&error))?;
        Ok(Self {
            store,
            manager_id,
            record_path,
        })
    }
    fn locked(&self) -> Result<LockedManagerWorkspace> {
        if fs::canonicalize(self.store.root()).map_err(|_| ExecutionError("scope_changed"))?
            != self.store.root()
            || self
                .store
                .read_record_path(&self.manager_id)
                .map_err(|error| store_error(&error))?
                != self.record_path
        {
            return Err(ExecutionError("scope_changed"));
        }
        let saved = self
            .store
            .locked(&self.manager_id)
            .map_err(|error| store_error(&error))?;
        if saved.record_path() != self.record_path {
            return Err(ExecutionError("scope_changed"));
        }
        Ok(saved)
    }
    pub fn preview(
        &self,
        mut request: ExecutionPreviewRequest,
        catalog: &VerifiedProjectCatalog,
    ) -> Result<PreparedExecution> {
        let saved = self.locked()?;
        context::check_task(saved.snapshot(), &request)?;
        catalog.revalidate().map_err(|e| ExecutionError(e.code()))?;
        let task = &saved.snapshot().ledger().tasks()[&request.task_id];
        let project = saved
            .snapshot()
            .resolve_project(&task.project_id, catalog.catalog())
            .map_err(|_| ExecutionError("missing_project"))?;
        if project.target != ProjectTargetSpec::Local {
            return Err(ExecutionError("execution_local_only"));
        }
        let directory = ReceiptDirectory::capture(PathBuf::from(&project.path).as_path())
            .map_err(|_| ExecutionError("execution_project_unavailable"))?;
        let owner = ReceiptDirectory::capture(&saved.snapshot().settings().workspace)
            .map_err(|_| ExecutionError("scope_changed"))?;
        // Prefer the existing private folder in a new home. A legacy workspace
        // with no such folder uses its existing root; preview creates neither.
        let root = match owner.child(".muxdock".as_ref()) {
            Ok(root) => root,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => owner,
            Err(_) => return Err(ExecutionError("scope_changed")),
        };
        let agent = request
            .agent
            .or_else(|| saved.snapshot().projects()[&task.project_id].agent)
            .unwrap_or_else(|| saved.snapshot().settings().agent);
        let agent = if request.agent.is_none()
            && request.transport == Some(ExecutionTransport::NativeCommand)
        {
            crate::manager_native_command::automatic_agent(agent)
        } else {
            agent
        };
        // Supported tasks use their ordinary PTY interface. Legacy clients
        // requesting the old command mode are upgraded before a Run is saved.
        if matches!(agent, Agent::ClaudeCode | Agent::Codex)
            && request.transport == Some(ExecutionTransport::NativeCommand)
        {
            request.transport = Some(ExecutionTransport::Interactive);
        }
        let context = context::assemble(&self.store, saved.snapshot(), &request.task_id)?;
        directory
            .revalidate()
            .map_err(|_| ExecutionError("execution_project_unavailable"))?;
        root.revalidate()
            .map_err(|_| ExecutionError("scope_changed"))?;
        catalog.revalidate().map_err(|e| ExecutionError(e.code()))?;
        saved
            .revalidate_location()
            .map_err(|error| store_error(&error))?;
        Ok(PreparedExecution {
            preview: ExecutionPreview {
                ticket: generate_catalog_id("execution-preview"),
                request_id: generate_catalog_id("execution-request"),
                task: task
                    .revisions
                    .last()
                    .ok_or(ExecutionError("not_found"))?
                    .clone(),
                agent,
                context,
                can_prepare: if matches!(
                    request.transport,
                    Some(ExecutionTransport::NativeCommand | ExecutionTransport::Interactive)
                ) {
                    matches!(agent, Agent::ClaudeCode | Agent::Codex)
                } else {
                    agent == Agent::ClaudeCode
                },
                transport: request.transport.unwrap_or(ExecutionTransport::Tui),
                delivery_blocker: if request.transport == Some(ExecutionTransport::Interactive)
                    && matches!(agent, Agent::ClaudeCode | Agent::Codex)
                {
                    "none"
                } else if agent == Agent::ClaudeCode {
                    "native_editor_confirmation_unavailable"
                } else {
                    "native_agent_not_integrated"
                },
            },
            request,
            manager_id: self.manager_id.clone(),
            record_path: self.record_path.clone(),
            catalog: catalog.clone(),
            project_directory: directory.identity().clone(),
            receipt_root: root.identity().clone(),
        })
    }
    /// Historical recovery precedes catalog, preview and current-context access.
    #[allow(clippy::too_many_lines)] // Validation, source pinning and the two-save factory are one ordered operation.
    pub fn prepare(
        &self,
        request_id: &str,
        prepared: Option<&PreparedExecution>,
    ) -> Result<ExecutionResult> {
        valid_id(request_id)?;
        let mut saved = self.locked()?;
        if let Some(result) = context::historical_preparation(&saved, request_id)? {
            return Ok(result);
        }
        let prepared = prepared.ok_or(ExecutionError("execution_ticket_expired"))?;
        if prepared.manager_id != self.manager_id
            || prepared.record_path != self.record_path
            || prepared.preview.request_id != request_id
        {
            return Err(ExecutionError("scope_changed"));
        }
        if !prepared.preview.can_prepare {
            return Err(ExecutionError("execution_agent_unavailable"));
        }
        context::check_task(saved.snapshot(), &prepared.request)?;
        prepared
            .catalog
            .revalidate()
            .map_err(|e| ExecutionError(e.code()))?;
        let current = context::assemble(&self.store, saved.snapshot(), &prepared.request.task_id)?;
        if current != prepared.preview.context {
            return Err(ExecutionError("execution_context_changed"));
        }
        let task = &saved.snapshot().ledger().tasks()[&prepared.request.task_id];
        let project = saved
            .snapshot()
            .resolve_project(&task.project_id, prepared.catalog.catalog())
            .map_err(|_| ExecutionError("missing_project"))?;
        let directory = ReceiptDirectory::capture(PathBuf::from(&project.path).as_path())
            .map_err(|_| ExecutionError("execution_project_unavailable"))?;
        let root = ReceiptDirectory::capture(
            PathBuf::from(&prepared.receipt_root.canonical_at_claim).as_path(),
        )
        .map_err(|_| ExecutionError("scope_changed"))?;
        if directory.identity() != &prepared.project_directory
            || root.identity() != &prepared.receipt_root
        {
            return Err(ExecutionError("scope_changed"));
        }
        let input = SavedContext {
            transport: prepared.request.transport,
            format: CONTEXT_FORMAT.into(),
            request_id: request_id.into(),
            configuration_revision: prepared.request.expected_configuration_revision,
            previous_ledger_revision: prepared.request.expected_ledger_revision,
            task_id: prepared.request.task_id.clone(),
            task_revision: prepared.request.task_revision,
            agent: prepared.preview.agent,
            context: current,
        };
        let input = serde_json::to_string(&input).map_err(|_| ExecutionError("too_large"))?;
        directory
            .revalidate()
            .map_err(|_| ExecutionError("execution_project_unavailable"))?;
        root.revalidate()
            .map_err(|_| ExecutionError("scope_changed"))?;
        prepared
            .catalog
            .revalidate()
            .map_err(|e| ExecutionError(e.code()))?;
        saved
            .revalidate_location()
            .map_err(|error| store_error(&error))?;
        let request = PrepareLocalClaudeIntent {
            manager_id: self.manager_id.clone(),
            configuration_revision: prepared.request.expected_configuration_revision,
            expected_ledger_revision: prepared.request.expected_ledger_revision,
            task_id: prepared.request.task_id.clone(),
            task_revision: prepared.request.task_revision,
            input,
            source_event: EventId(format!("{PREPARE_PREFIX}{request_id}")),
            operation_id: OperationId(format!("{PREPARE_PREFIX}{request_id}")),
        };
        let result = if prepared.request.transport == Some(ExecutionTransport::Interactive) {
            crate::manager_intents::prepare_selected_interactive(
                &mut saved,
                prepared.catalog.catalog(),
                request,
                root.path(),
                prepared.preview.agent,
            )
        } else if prepared.request.transport == Some(ExecutionTransport::NativeCommand) {
            crate::manager_intents::prepare_selected_command(
                &mut saved,
                prepared.catalog.catalog(),
                request,
                root.path(),
                prepared.preview.agent,
            )
        } else {
            crate::manager_intents::prepare_selected_claude(
                &mut saved,
                prepared.catalog.catalog(),
                request,
                root.path(),
            )
        }
        .map_err(|error| store_error(&error))?;
        match result {
            IntentPreparation::Committed { run, receipt } => Ok(ExecutionResult {
                request_id: request_id.into(),
                run,
                ledger_revision: receipt.revision,
                historical: false,
                delivery_attempted: false,
            }),
            IntentPreparation::Historical { .. } => Err(ExecutionError("conflict")),
        }
    }
    pub fn record_capacity_block(&self, result: &ExecutionResult, prepared: &PreparedExecution) {
        if !result.historical
            && prepared.manager_id == self.manager_id
            && prepared.preview.request_id == result.request_id
        {
            crate::manager_native_command::record_not_started(
                &self.store,
                &crate::manager_dispatcher::DispatchTarget {
                    manager_id: self.manager_id.clone(),
                    configuration_revision: prepared.request.expected_configuration_revision,
                    run: result.run.clone(),
                },
                "本机执行数量已达上限，本次任务未启动",
            );
        }
    }

    pub fn launch_fresh(
        &self,
        result: &ExecutionResult,
        prepared: &PreparedExecution,
    ) -> std::result::Result<
        crate::manager_native_command::NativeCommandRuntime,
        crate::manager_dispatcher::DispatchError,
    > {
        if result.historical
            || prepared.request.transport != Some(ExecutionTransport::NativeCommand)
            || prepared.preview.request_id != result.request_id
            || prepared.manager_id != self.manager_id
            || prepared.record_path != self.record_path
        {
            return Err(crate::manager_dispatcher::DispatchError::Blocked(
                "only this fresh command preparation authorizes a first launch",
            ));
        }
        crate::manager_native_command::NativeCommandRuntime::launch(
            &self.store,
            &crate::manager_dispatcher::DispatchTarget {
                manager_id: self.manager_id.clone(),
                configuration_revision: prepared.request.expected_configuration_revision,
                run: result.run.clone(),
            },
            &prepared.catalog,
        )
    }

    fn check_original_run(&self, saved: &LockedManagerWorkspace, run: &RunRef) -> Result<()> {
        let original = saved
            .snapshot()
            .ledger()
            .runs()
            .get(&run.run_id)
            .ok_or(ExecutionError("not_found"))?;
        if original.task_revision != run.task_revision
            || original.session.launch_id != run.launch_id
        {
            return Err(ExecutionError("conflict"));
        }
        crate::manager_worker_protocol::validate_saved(
            &self.manager_id,
            &self.record_path,
            run,
            original,
        )
        .map_err(|_| ExecutionError("scope_changed"))?;
        if original.receipt_location.as_ref().is_some_and(|location| {
            std::path::Path::new(&location.intent.manager_record_path) != self.record_path
        }) {
            return Err(ExecutionError("scope_changed"));
        }
        Ok(())
    }

    /// Each intake lane runs independently. No owned runtime is reconstructed.
    pub fn collect(&self, run: &RunRef) -> Result<ExecutionCollection> {
        let saved = self.locked()?;
        self.check_original_run(&saved, run)?;
        drop(saved);
        let receipts = crate::manager_receipts::NativeReceiptInbox::reopen_registered(
            &self.store,
            &self.manager_id,
            run,
        )
        .and_then(|inbox| inbox.collect(&self.store));
        let messages = crate::manager_receipts::NativeReceiptInbox::reopen_registered(
            &self.store,
            &self.manager_id,
            run,
        )
        .map_err(
            |cause| crate::manager_receipts::messages::MessageIntakeError {
                progress: MessageCollection::default(),
                cause,
            },
        )
        .and_then(|inbox| inbox.message_collector().collect(&self.store));
        let notifications =
            crate::manager_receipts::notifications::collect(&self.store, &self.manager_id, run);
        Ok(ExecutionCollection {
            observations: CollectionLane {
                available: false,
                committed: None,
                error: Some("owned_runtime_unavailable"),
            },
            receipts: receipts.map_or(
                CollectionLane {
                    available: false,
                    committed: None,
                    error: Some("receipt_intake_unavailable"),
                },
                CollectionLane::success,
            ),
            messages: match messages {
                Ok(progress) => CollectionLane::success(progress.accepted),
                Err(error) => CollectionLane {
                    available: false,
                    committed: Some(error.progress.accepted),
                    error: Some("message_intake_unavailable"),
                },
            },
            notifications: match notifications {
                Ok(progress) => CollectionLane::success(progress.created),
                Err(error) => CollectionLane {
                    available: false,
                    committed: Some(error.progress.created),
                    error: Some("notification_intake_unavailable"),
                },
            },
        })
    }
    /// Cancels only an unused owned preparation. Existing core rules reject a
    /// launch attempt, input, report or native activity; this is not cessation.
    pub fn retire(&self, request: RetirePreparationRequest) -> Result<ExecutionResult> {
        valid_id(&request.request_id)?;
        let mut saved = self.locked()?;
        let source = EventId(format!("{RETIRE_PREFIX}{}", request.request_id));
        if let Some(decision) = saved
            .snapshot()
            .ledger()
            .history()
            .iter()
            .find(|d| d.source_event == source)
        {
            let [Change::RetireUnattemptedRun { run }] = decision.changes.as_slice() else {
                return Err(ExecutionError("conflict"));
            };
            if decision.operation_id.0 != source.0 {
                return Err(ExecutionError("conflict"));
            }
            self.check_original_run(&saved, run)?;
            let receipt = saved
                .snapshot()
                .ledger()
                .decision(&source)
                .ok_or(ExecutionError("conflict"))?;
            return Ok(ExecutionResult {
                request_id: request.request_id,
                run: run.clone(),
                ledger_revision: receipt.revision,
                historical: true,
                delivery_attempted: false,
            });
        }
        if saved.snapshot().revision() != request.expected_configuration_revision {
            return Err(ExecutionError("stale_configuration"));
        }
        if saved.snapshot().ledger().revision() != request.expected_ledger_revision {
            return Err(ExecutionError("stale_ledger"));
        }
        self.check_original_run(&saved, &request.run)?;
        let receipt = saved
            .transact(
                request.expected_configuration_revision,
                DecisionRequest {
                    source_event: source.clone(),
                    operation_id: OperationId(source.0),
                    expected_revision: request.expected_ledger_revision,
                    rationale:
                        "user cancelled an unused execution preparation; no native stop or input"
                            .into(),
                    changes: vec![Change::RetireUnattemptedRun {
                        run: request.run.clone(),
                    }],
                },
            )
            .map_err(|error| store_error(&error))?;
        Ok(ExecutionResult {
            request_id: request.request_id,
            run: request.run,
            ledger_revision: receipt.revision,
            historical: false,
            delivery_attempted: false,
        })
    }

    /// Explicit user confirmation releases an exited native task's directory
    /// reservation. A child exit is only eligible for this action; the host
    /// never infers complete cessation from it on its own.
    pub fn confirm_stopped(&self, request: ConfirmStoppedRequest) -> Result<ExecutionResult> {
        valid_id(&request.request_id)?;
        if request.evidence.trim().is_empty() || request.evidence.len() > 4096 {
            return Err(ExecutionError("invalid_request"));
        }
        let mut saved = self.locked()?;
        let source = EventId(format!("{STOP_PREFIX}{}", request.request_id));
        if let Some(decision) = saved
            .snapshot()
            .ledger()
            .history()
            .iter()
            .find(|d| d.source_event == source)
        {
            let [Change::ConfirmStopped { run, .. }] = decision.changes.as_slice() else {
                return Err(ExecutionError("conflict"));
            };
            self.check_original_run(&saved, run)?;
            let receipt = saved
                .snapshot()
                .ledger()
                .decision(&source)
                .ok_or(ExecutionError("conflict"))?;
            return Ok(ExecutionResult {
                request_id: request.request_id,
                run: run.clone(),
                ledger_revision: receipt.revision,
                historical: true,
                delivery_attempted: false,
            });
        }
        if saved.snapshot().revision() != request.expected_configuration_revision {
            return Err(ExecutionError("stale_configuration"));
        }
        if saved.snapshot().ledger().revision() != request.expected_ledger_revision {
            return Err(ExecutionError("stale_ledger"));
        }
        self.check_original_run(&saved, &request.run)?;
        let run = saved
            .snapshot()
            .ledger()
            .runs()
            .get(&request.run.run_id)
            .ok_or(ExecutionError("not_found"))?;
        if !run.command.as_ref().is_some_and(|state| state.exited) {
            return Err(ExecutionError("execution_not_stopped"));
        }
        let receipt = saved
            .transact(
                request.expected_configuration_revision,
                muxdock_core::manager::DecisionRequest {
                    source_event: source.clone(),
                    operation_id: muxdock_core::manager::OperationId(source.0),
                    expected_revision: request.expected_ledger_revision,
                    rationale: "user confirmed the native task and its known child have stopped"
                        .into(),
                    changes: vec![Change::ConfirmStopped {
                        run: request.run.clone(),
                        evidence: request.evidence,
                    }],
                },
            )
            .map_err(|error| store_error(&error))?;
        Ok(ExecutionResult {
            request_id: request.request_id,
            run: request.run,
            ledger_revision: receipt.revision,
            historical: false,
            delivery_attempted: false,
        })
    }
}
fn valid_id(id: &str) -> Result<()> {
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(ExecutionError("invalid_request"));
    }
    Ok(())
}
#[cfg(test)]
#[path = "manager_execution_tests.rs"]
mod tests;
