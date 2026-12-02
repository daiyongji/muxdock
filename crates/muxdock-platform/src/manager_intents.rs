//! Host-created fresh local Claude plans. Saving an intent allocates identities,
//! not a process, writer, directory reservation, editor permit or native session.

use std::fs;
use std::path::{Path, PathBuf};

use muxdock_core::manager::{
    Agent, Change, DecisionReceipt, DecisionRequest, EventId, ExecutionHost, LedgerError,
    LocationSnapshot, OperationId, RunId, RunRef, RunRequest, SessionSnapshot, TaskId,
};
use muxdock_core::manager_workspace::{ManagerId, ManagerWorkspace, WorkspaceError};
use muxdock_core::project_catalog::{
    CatalogSource, ProjectCatalog, ProjectTargetSpec, generate_catalog_id,
};

use crate::manager_dispatcher::MAX_NATIVE_INPUT_BYTES;
use crate::manager_native_session::fresh_claude_session;
use crate::manager_receipt_directory::ReceiptDirectory;
use crate::manager_store::ManagerStoreError;
use crate::manager_workspace_store::FileManagerWorkspaces;
use muxdock_core::manager_worker_protocol::WorkerReceiptProtocol;

/// The caller names an existing authorized Task and exact saved input. Session,
/// Run and origin declarations deliberately are not accepted as arguments.
#[derive(Debug, Clone)]
pub struct PrepareLocalClaudeIntent {
    pub manager_id: ManagerId,
    pub configuration_revision: u64,
    pub expected_ledger_revision: u64,
    pub task_id: TaskId,
    pub task_revision: u64,
    pub input: String,
    pub source_event: EventId,
    pub operation_id: OperationId,
}

/// Both cases contain saved ledger data only. Historical results must never
/// restart allocation or be interpreted as permission for an external action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IntentPreparation {
    Committed {
        run: RunRef,
        receipt: DecisionReceipt,
    },
    Historical {
        receipt: DecisionReceipt,
    },
}

/// Only this module can construct the store token. Other platform callers cannot
/// use the special persistence entry to label a caller-supplied session as fresh.
pub(crate) struct OwnedLocalIntentCommit(DecisionRequest);
impl OwnedLocalIntentCommit {
    pub(crate) fn into_request(self) -> DecisionRequest {
        self.0
    }
}

struct Allocation {
    run_id: RunId,
    session: SessionSnapshot,
    location_id: String,
}
fn allocate() -> Allocation {
    Allocation {
        run_id: RunId(generate_catalog_id("manager-run")),
        session: fresh_claude_session(),
        location_id: generate_catalog_id("local-location"),
    }
}

/// Under the Manager lock, replay returns before identity allocation or catalog access.
///
/// A fresh plan validates the supplied current catalog and saves one
/// `PrepareOwnedLocalRun` event. Physical creation remains a separate host action.
pub fn prepare_local_claude(
    store: &FileManagerWorkspaces,
    catalog: &ProjectCatalog,
    request: PrepareLocalClaudeIntent,
) -> Result<IntentPreparation, ManagerStoreError> {
    prepare_with_allocator(store, catalog, request, allocate)
}

/// Save a complete original-Run reporting packet. Root inspection is read-only;
/// native registration, launch and every input permit remain separate actions.
pub fn prepare_local_claude_with_receipts(
    store: &FileManagerWorkspaces,
    catalog: &ProjectCatalog,
    request: PrepareLocalClaudeIntent,
    receipt_root: &Path,
) -> Result<IntentPreparation, ManagerStoreError> {
    prepare_with_protocol(store, catalog, request, Some(receipt_root), allocate)
}

fn prepare_with_allocator(
    store: &FileManagerWorkspaces,
    catalog: &ProjectCatalog,
    request: PrepareLocalClaudeIntent,
    allocate: impl FnOnce() -> Allocation,
) -> Result<IntentPreparation, ManagerStoreError> {
    prepare_with_protocol(store, catalog, request, None, allocate)
}

fn prepare_with_protocol(
    store: &FileManagerWorkspaces,
    catalog: &ProjectCatalog,
    request: PrepareLocalClaudeIntent,
    receipt_root: Option<&Path>,
    allocate: impl FnOnce() -> Allocation,
) -> Result<IntentPreparation, ManagerStoreError> {
    let mut saved = store.locked(&request.manager_id)?;
    prepare_locked(
        &mut saved,
        catalog,
        request,
        receipt_root,
        allocate,
        false,
        1,
    )
}

/// Explicit host selection of Claude for this Run may override a project's
/// preferred Agent. The original raw/receipt preparation ports keep their policy.
pub(crate) fn prepare_selected_claude(
    saved: &mut crate::manager_workspace_store::LockedManagerWorkspace,
    catalog: &ProjectCatalog,
    request: PrepareLocalClaudeIntent,
    receipt_root: &Path,
) -> Result<IntentPreparation, ManagerStoreError> {
    prepare_locked(
        saved,
        catalog,
        request,
        Some(receipt_root),
        allocate,
        true,
        1,
    )
}

pub(crate) fn prepare_selected_interactive(
    saved: &mut crate::manager_workspace_store::LockedManagerWorkspace,
    catalog: &ProjectCatalog,
    request: PrepareLocalClaudeIntent,
    receipt_root: &Path,
    agent: Agent,
) -> Result<IntentPreparation, ManagerStoreError> {
    prepare_locked(
        saved,
        catalog,
        request,
        Some(receipt_root),
        || allocate_agent(agent),
        true,
        if agent == Agent::Codex { 4 } else { 3 },
    )
}

pub(crate) fn prepare_selected_command(
    saved: &mut crate::manager_workspace_store::LockedManagerWorkspace,
    catalog: &ProjectCatalog,
    request: PrepareLocalClaudeIntent,
    receipt_root: &Path,
    agent: Agent,
) -> Result<IntentPreparation, ManagerStoreError> {
    prepare_locked(
        saved,
        catalog,
        request,
        Some(receipt_root),
        || allocate_agent(agent),
        true,
        2,
    )
}

fn allocate_agent(agent: Agent) -> Allocation {
    let mut created = allocate();
    created.session.agent = agent;
    if agent != Agent::ClaudeCode {
        created.session.native_session_id = None;
    }
    created
}

fn prepare_locked(
    saved: &mut crate::manager_workspace_store::LockedManagerWorkspace,
    catalog: &ProjectCatalog,
    request: PrepareLocalClaudeIntent,
    receipt_root: Option<&Path>,
    allocate: impl FnOnce() -> Allocation,
    explicit_selection: bool,
    protocol_version: u32,
) -> Result<IntentPreparation, ManagerStoreError> {
    if let Some(receipt) = saved.snapshot().ledger().decision(&request.source_event) {
        return Ok(IntentPreparation::Historical {
            receipt: receipt.clone(),
        });
    }
    let directory = validate_new(saved.snapshot(), catalog, &request, explicit_selection)?;
    let receipt_directory = receipt_root.map(ReceiptDirectory::capture).transpose()?;
    let allocated = allocate();
    let run = RunRequest {
        id: allocated.run_id,
        task_id: request.task_id,
        task_revision: request.task_revision,
        // This is a new immutable location snapshot, not a catalog location
        // migration/version claim. Physical identity is captured only at start.
        location: LocationSnapshot {
            location_id: allocated.location_id,
            version: 1,
            host: ExecutionHost::Local,
            directory: directory
                .to_str()
                .ok_or_else(|| invalid("local project path is not UTF-8"))?
                .into(),
        },
        session: allocated.session,
        input: request.input,
    };
    let reference = RunRef {
        run_id: run.id.clone(),
        task_revision: run.task_revision,
        launch_id: run.session.launch_id.clone(),
    };
    let change = preparation_change(
        saved,
        receipt_directory.as_deref(),
        run,
        &reference,
        protocol_version,
    )?;
    let before = saved.snapshot().ledger().revision();
    let decision = DecisionRequest {
        source_event: request.source_event,
        operation_id: request.operation_id,
        expected_revision: request.expected_ledger_revision,
        rationale: "host allocated a fresh local Claude intent; no external execution".into(),
        changes: vec![change],
    };
    let receipt = saved.transact_owned_local_intent(
        request.configuration_revision,
        OwnedLocalIntentCommit(decision),
    )?;
    if receipt.revision != before + 1 || saved.snapshot().ledger().revision() != before + 1 {
        return Err(invalid("fresh local intent was not newly committed"));
    }
    Ok(IntentPreparation::Committed {
        run: reference,
        receipt,
    })
}

fn preparation_change(
    saved: &crate::manager_workspace_store::LockedManagerWorkspace,
    root: Option<&ReceiptDirectory>,
    mut run: RunRequest,
    reference: &RunRef,
    protocol_version: u32,
) -> Result<Change, ManagerStoreError> {
    let Some(root) = root else {
        return Ok(Change::PrepareOwnedLocalRun(run));
    };
    let target = crate::manager_dispatcher::DispatchTarget {
        manager_id: saved.snapshot().id().clone(),
        configuration_revision: saved.snapshot().revision(),
        run: reference.clone(),
    };
    let path = crate::manager_receipts::run_inbox_path(root.path(), &target);
    let task_spec = saved.snapshot().ledger().tasks()[&run.task_id]
        .revisions
        .last()
        .cloned()
        .ok_or_else(|| invalid("original Worker Task specification missing"))?;
    let protocol = WorkerReceiptProtocol {
        version: protocol_version,
        manager_id: target.manager_id,
        manager_record_path: saved
            .record_path()
            .to_str()
            .ok_or_else(|| invalid("Manager record is not UTF-8"))?
            .into(),
        receipt_root: root.identity().canonical_at_claim.clone(),
        receipt_leaf: path
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| invalid("invalid Worker receipt leaf"))?
            .into(),
        task_spec,
        user_input: run.input.clone(),
    };
    run.input = crate::manager_worker_protocol::render(&protocol, &run.task_id, reference)?;
    root.revalidate()?;
    Ok(if protocol_version >= 2 {
        Change::PrepareCommandRun {
            request: run,
            protocol,
        }
    } else {
        Change::PrepareReceiptAwareLocalRun {
            request: run,
            protocol,
        }
    })
}

fn validate_new(
    saved: &ManagerWorkspace,
    catalog: &ProjectCatalog,
    request: &PrepareLocalClaudeIntent,
    explicit_selection: bool,
) -> Result<PathBuf, ManagerStoreError> {
    if saved.revision() != request.configuration_revision {
        return Err(WorkspaceError::StaleRevision {
            expected: request.configuration_revision,
            actual: saved.revision(),
        }
        .into());
    }
    if saved.ledger().revision() != request.expected_ledger_revision {
        return Err(ManagerStoreError::Ledger(LedgerError::StaleRevision {
            expected: request.expected_ledger_revision,
            actual: saved.ledger().revision(),
        }));
    }
    if request.input.trim().is_empty()
        || request.input.len() > MAX_NATIVE_INPUT_BYTES
        || request.source_event.0.trim().is_empty()
        || request.operation_id.0.trim().is_empty()
    {
        return Err(invalid("invalid fresh intent input or source identity"));
    }
    if saved
        .ledger()
        .decisions()
        .values()
        .any(|receipt| receipt.operation_id == request.operation_id)
    {
        return Err(invalid(
            "fresh intent operation already belongs to another source",
        ));
    }
    let task = saved
        .ledger()
        .tasks()
        .get(&request.task_id)
        .ok_or_else(|| invalid("fresh intent Task is unavailable"))?;
    if request.task_revision == 0 || task.revisions.len() as u64 != request.task_revision {
        return Err(invalid("fresh intent requires the current Task revision"));
    }
    let project = saved.resolve_project(&task.project_id, catalog)?;
    if catalog.source != CatalogSource::V2
        || project.target != ProjectTargetSpec::Local
        || !Path::new(&project.path).is_absolute()
    {
        return Err(invalid(
            "fresh Claude intent requires an explicit local catalog project",
        ));
    }
    if !explicit_selection
        && saved
            .projects()
            .get(&task.project_id)
            .and_then(|member| member.agent)
            .is_some_and(|agent| agent != Agent::ClaudeCode)
    {
        return Err(invalid("linked project explicitly selects another Agent"));
    }
    let directory = fs::canonicalize(&project.path)?;
    if !directory.is_dir() || directory.to_str().is_none() {
        return Err(invalid(
            "fresh intent requires an existing UTF-8 local directory",
        ));
    }
    Ok(directory)
}

fn invalid(reason: &str) -> ManagerStoreError {
    ManagerStoreError::Format(reason.into())
}

#[cfg(test)]
#[path = "manager_intents_tests.rs"]
mod tests;
