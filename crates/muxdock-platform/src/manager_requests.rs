//! Fixed-scope durable outbox requests. A saved cancellation revokes subsequent
//! cooperating starts/input; it does not send, interrupt, wake or prove stopped.
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;

use muxdock_core::manager::{
    Change, DecisionRequest, EventId, LedgerError, OperationId, RunRef, TaskId,
};
use muxdock_core::manager_messages::{
    MAX_MESSAGE_BYTES, MessageAttribution, MessageDirection, MessageDraft, MessageEvent, MessageId,
    MessageKind, MessageRef,
};
use muxdock_core::manager_workspace::{ManagerId, ManagerWorkspace, WorkspaceError};
use serde::{Deserialize, Serialize};

use crate::manager_decisions::{ResolveMessageRef, ResolveRunRef};
use crate::manager_store::ManagerStoreError;
use crate::manager_workspace_store::FileManagerWorkspaces;

pub const MAX_OUTBOX_REQUEST_BYTES: usize = 512 * 1024;
pub const MAX_OUTBOX_RESULT_BYTES: usize = 512 * 1024;
const SOURCE_PREFIX: &str = "manager-request:";
const MESSAGE_PREFIX: &str = "manager-request-message:";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum OutboxMessage {
    FollowUp {
        task_id: TaskId,
        task_revision: u64,
        run: Option<ResolveRunRef>,
        previous: Option<ResolveMessageRef>,
        body: String,
    },
    CancelRequest {
        run: ResolveRunRef,
        body: String,
    },
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutboxRequest {
    pub request_id: String,
    pub expected_configuration_revision: u64,
    pub expected_ledger_revision: u64,
    pub message: OutboxMessage,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OutboxKind {
    FollowUp,
    CancelRequest,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestDisposition {
    Saved,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct OutboxResult {
    pub historical: bool,
    pub configuration_revision: u64,
    pub ledger_revision: u64,
    pub request_id: String,
    pub message: MessageRef,
    pub kind: OutboxKind,
    pub disposition: RequestDisposition,
    /// Always false, including historical replay after later receiver reports.
    pub delivery_attempted: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestError {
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
impl RequestError {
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
impl fmt::Display for RequestError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::InvalidRequest => "Invalid Manager outbox request.",
            Self::NotFound => "A referenced Manager item was not found.",
            Self::StaleConfiguration => "Manager configuration changed; refresh the snapshot.",
            Self::StaleLedger => "Manager ledger changed; refresh the snapshot.",
            Self::Conflict => "The request conflicts with saved Manager state.",
            Self::Busy => "The Manager record is busy; retry the same request ID.",
            Self::Unavailable => "The Manager record is unavailable.",
            Self::TooLarge => "The Manager request exceeds the size limit.",
            Self::ScopeChanged => "The original Manager record scope changed.",
        })
    }
}
impl std::error::Error for RequestError {}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RequestRecord {
    version: u32,
    request_id: String,
    configuration_revision: u64,
    previous: Option<ResolveMessageRef>,
}

#[derive(Debug, Clone)]
pub struct ManagerRequests {
    store: FileManagerWorkspaces,
    manager_id: ManagerId,
    record_path: PathBuf,
}
impl ManagerRequests {
    /// Read-only opening fixes the existing Manager record and registry.
    pub fn new(store: &FileManagerWorkspaces, manager_id: ManagerId) -> Result<Self, RequestError> {
        if !store.root().is_absolute() {
            return Err(RequestError::InvalidRequest);
        }
        let root = fs::canonicalize(store.root()).map_err(|_| RequestError::Unavailable)?;
        if !root.is_dir() {
            return Err(RequestError::Unavailable);
        }
        let store = FileManagerWorkspaces::at(&root);
        let record_path = store.read_record_path(&manager_id).map_err(store_error)?;
        Ok(Self {
            store,
            manager_id,
            record_path,
        })
    }
    /// Restore a committed request before checking new fields. Fresh requests
    /// validate completely, including the bounded response, before the one save.
    pub fn request(&self, request: OutboxRequest) -> Result<OutboxResult, RequestError> {
        validate_id(&request.request_id)?;
        self.check_scope()?;
        let mut locked = self.store.locked(&self.manager_id).map_err(store_error)?;
        if locked.record_path() != self.record_path {
            return Err(RequestError::ScopeChanged);
        }
        let source = EventId(format!("{SOURCE_PREFIX}{}", request.request_id));
        if let Some(decision) = locked
            .snapshot()
            .ledger()
            .history()
            .iter()
            .find(|decision| decision.source_event == source)
        {
            let result = saved_result(locked.snapshot(), decision, &request.request_id, true)?;
            check_size(&result, MAX_OUTBOX_RESULT_BYTES)?;
            return Ok(result);
        }
        let decision = prepare_decision(locked.snapshot(), request, source)?;
        let mut candidate = locked.snapshot().clone();
        let receipt = candidate
            .transact(candidate.revision(), decision.clone())
            .map_err(|error| workspace_error(&error))?;
        if !receipt.actions.is_empty() {
            return Err(RequestError::Conflict);
        }
        let record = parse_record(&decision)?;
        let result = saved_result(&candidate, &decision, &record.request_id, false)?;
        check_size(&result, MAX_OUTBOX_RESULT_BYTES)?;
        locked
            .transact(candidate.revision(), decision)
            .map_err(store_error)?;
        Ok(result)
    }
    fn check_scope(&self) -> Result<(), RequestError> {
        let root = fs::canonicalize(self.store.root()).map_err(|_| RequestError::ScopeChanged)?;
        if root != self.store.root()
            || self
                .store
                .read_record_path(&self.manager_id)
                .map_err(store_error)?
                != self.record_path
        {
            return Err(RequestError::ScopeChanged);
        }
        // A removed record must not acquire a newly created sidecar.
        Ok(())
    }
}
fn validate_id(id: &str) -> Result<(), RequestError> {
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err(RequestError::InvalidRequest);
    }
    Ok(())
}
fn body_valid(body: &str) -> Result<(), RequestError> {
    if body.trim().is_empty() {
        return Err(RequestError::InvalidRequest);
    }
    if body.len() > MAX_MESSAGE_BYTES {
        return Err(RequestError::TooLarge);
    }
    Ok(())
}
fn run_reference(reference: &ResolveRunRef) -> RunRef {
    RunRef {
        run_id: reference.run_id.clone(),
        task_revision: reference.task_revision,
        launch_id: reference.launch_id.clone(),
    }
}
fn message_reference(reference: &ResolveMessageRef) -> MessageRef {
    MessageRef {
        id: reference.id.clone(),
        sequence: reference.sequence,
        attribution: MessageAttribution {
            task_id: reference.attribution.task_id.clone(),
            task_revision: reference.attribution.task_revision,
            run: reference.attribution.run.as_ref().map(run_reference),
        },
    }
}
fn validate_original_run(saved: &ManagerWorkspace, reference: &RunRef) -> Result<(), RequestError> {
    let run = saved
        .ledger()
        .runs()
        .get(&reference.run_id)
        .ok_or(RequestError::NotFound)?;
    if run.task_revision != reference.task_revision || run.session.launch_id != reference.launch_id
    {
        return Err(RequestError::Conflict);
    }
    Ok(())
}
fn prepare_decision(
    saved: &ManagerWorkspace,
    request: OutboxRequest,
    source: EventId,
) -> Result<DecisionRequest, RequestError> {
    if request.expected_configuration_revision != saved.revision() {
        return Err(RequestError::StaleConfiguration);
    }
    if request.expected_ledger_revision != saved.ledger().revision() {
        return Err(RequestError::StaleLedger);
    }
    check_size(&request, MAX_OUTBOX_REQUEST_BYTES)?;
    let id = MessageId(format!("{MESSAGE_PREFIX}{}", request.request_id));
    // Namespace reservation is not provenance or exclusivity. A native intake
    // or older manual event may already own this ID; never adopt or overwrite it.
    if saved.ledger().messages().messages().contains_key(&id) {
        return Err(RequestError::Conflict);
    }
    let (draft, previous) = prepare_message(saved, request.message, id)?;
    let record = RequestRecord {
        version: 1,
        request_id: request.request_id,
        configuration_revision: saved.revision(),
        previous,
    };
    let rationale = serde_json::to_string(&record).map_err(|_| RequestError::Unavailable)?;
    if rationale.len() > MAX_OUTBOX_REQUEST_BYTES {
        return Err(RequestError::TooLarge);
    }
    Ok(DecisionRequest {
        source_event: source.clone(),
        operation_id: OperationId(source.0),
        expected_revision: saved.ledger().revision(),
        rationale,
        changes: vec![Change::Message(MessageEvent::Append(draft))],
    })
}
fn prepare_message(
    saved: &ManagerWorkspace,
    request: OutboxMessage,
    id: MessageId,
) -> Result<(MessageDraft, Option<ResolveMessageRef>), RequestError> {
    match request {
        OutboxMessage::FollowUp {
            task_id,
            task_revision,
            run,
            previous,
            body,
        } => {
            body_valid(&body)?;
            if task_id.0.trim().is_empty() || task_revision == 0 {
                return Err(RequestError::InvalidRequest);
            }
            if task_id.0.len() > 256 {
                return Err(RequestError::TooLarge);
            }
            let task = saved
                .ledger()
                .tasks()
                .get(&task_id)
                .ok_or(RequestError::NotFound)?;
            if !saved.projects().contains_key(&task.project_id) {
                return Err(RequestError::Conflict);
            }
            let attribution = MessageAttribution {
                task_id,
                task_revision,
                run: run.as_ref().map(run_reference),
            };
            if let Some(reference) = &attribution.run {
                validate_original_run(saved, reference)?;
            }
            let kind = MessageKind::FollowUp {
                previous: previous.as_ref().map(|reference| reference.id.clone()),
            };
            let draft = MessageDraft {
                id,
                attribution,
                direction: MessageDirection::Outbox,
                kind,
                body,
            };
            validate_previous(saved, &draft, previous.as_ref())?;
            Ok((draft, previous))
        }
        OutboxMessage::CancelRequest { run, body } => {
            body_valid(&body)?;
            let reference = run_reference(&run);
            validate_original_run(saved, &reference)?;
            let original = saved
                .ledger()
                .runs()
                .get(&reference.run_id)
                .ok_or(RequestError::NotFound)?;
            if original.stopped_evidence.is_some()
                || original.retired_by.is_some()
                || saved
                    .ledger()
                    .messages()
                    .has_cancellation(&reference.run_id)
            {
                return Err(RequestError::Conflict);
            }
            let attribution = MessageAttribution {
                task_id: original.task_id.clone(),
                task_revision: original.task_revision,
                run: Some(reference),
            };
            Ok((
                MessageDraft {
                    id,
                    attribution,
                    direction: MessageDirection::Outbox,
                    kind: MessageKind::CancelRequest,
                    body,
                },
                None,
            ))
        }
    }
}
fn validate_previous(
    saved: &ManagerWorkspace,
    draft: &MessageDraft,
    previous: Option<&ResolveMessageRef>,
) -> Result<(), RequestError> {
    let MessageKind::FollowUp {
        previous: previous_id,
    } = &draft.kind
    else {
        return if previous.is_none() {
            Ok(())
        } else {
            Err(RequestError::Conflict)
        };
    };
    match (previous_id, previous) {
        (None, None) => Ok(()),
        (Some(id), Some(reference)) if id == &reference.id => {
            let original = saved
                .ledger()
                .messages()
                .messages()
                .get(id)
                .ok_or(RequestError::NotFound)?;
            if original.reference() != message_reference(reference)
                || original.draft.attribution.task_id != draft.attribution.task_id
                || original.draft.attribution.run != draft.attribution.run
            {
                return Err(RequestError::Conflict);
            }
            Ok(())
        }
        _ => Err(RequestError::Conflict),
    }
}
fn parse_record(decision: &DecisionRequest) -> Result<RequestRecord, RequestError> {
    if decision.rationale.len() > MAX_OUTBOX_REQUEST_BYTES {
        return Err(RequestError::Conflict);
    }
    let record: RequestRecord =
        serde_json::from_str(&decision.rationale).map_err(|_| RequestError::Conflict)?;
    if record.version != 1 {
        return Err(RequestError::Conflict);
    }
    validate_id(&record.request_id).map_err(|_| RequestError::Conflict)?;
    Ok(record)
}
fn saved_result(
    saved: &ManagerWorkspace,
    decision: &DecisionRequest,
    request_id: &str,
    historical: bool,
) -> Result<OutboxResult, RequestError> {
    let record = parse_record(decision)?;
    let source = EventId(format!("{SOURCE_PREFIX}{request_id}"));
    let id = MessageId(format!("{MESSAGE_PREFIX}{request_id}"));
    if record.request_id != request_id
        || decision.source_event != source
        || decision.operation_id.0 != source.0
        || record.configuration_revision > saved.revision()
    {
        return Err(RequestError::Conflict);
    }
    let [Change::Message(MessageEvent::Append(draft))] = decision.changes.as_slice() else {
        return Err(RequestError::Conflict);
    };
    if draft.id != id || draft.direction != MessageDirection::Outbox {
        return Err(RequestError::Conflict);
    }
    body_valid(&draft.body).map_err(|_| RequestError::Conflict)?;
    let kind = match draft.kind {
        MessageKind::FollowUp { .. } => {
            if draft.attribution.task_id.0.len() > 256 {
                return Err(RequestError::Conflict);
            }
            OutboxKind::FollowUp
        }
        MessageKind::CancelRequest if record.previous.is_none() => OutboxKind::CancelRequest,
        _ => return Err(RequestError::Conflict),
    };
    validate_previous(saved, draft, record.previous.as_ref())
        .map_err(|_| RequestError::Conflict)?;
    validate_origin(saved, decision, draft, kind)?;
    let message = saved
        .ledger()
        .messages()
        .messages()
        .get(&id)
        .ok_or(RequestError::Conflict)?;
    if message.draft != *draft {
        return Err(RequestError::Conflict);
    }
    let receipt = saved
        .ledger()
        .decision(&source)
        .ok_or(RequestError::Conflict)?;
    if !receipt.actions.is_empty()
        || decision.expected_revision.checked_add(1) != Some(receipt.revision)
    {
        return Err(RequestError::Conflict);
    }
    Ok(OutboxResult {
        historical,
        configuration_revision: record.configuration_revision,
        ledger_revision: receipt.revision,
        request_id: request_id.into(),
        message: message.reference(),
        kind,
        disposition: RequestDisposition::Saved,
        delivery_attempted: false,
    })
}
/// A first append belongs to this exact source. Later receipt/processing/Stop
/// events do not change the original result. Retirement before cancellation is
/// rejected even though legacy internal message ingestion permits discussion.
fn validate_origin(
    saved: &ManagerWorkspace,
    decision: &DecisionRequest,
    draft: &MessageDraft,
    kind: OutboxKind,
) -> Result<(), RequestError> {
    for prior in saved.ledger().history() {
        if prior.source_event == decision.source_event {
            return if prior == decision {
                Ok(())
            } else {
                Err(RequestError::Conflict)
            };
        }
        for change in &prior.changes {
            if let Change::Message(MessageEvent::Append(existing)) = change
                && existing.id == draft.id
            {
                return Err(RequestError::Conflict);
            }
            if kind == OutboxKind::CancelRequest {
                let reference = draft
                    .attribution
                    .run
                    .as_ref()
                    .ok_or(RequestError::Conflict)?;
                if matches!(change, Change::RetireUnattemptedRun { run } | Change::ConfirmStopped { run, .. } if run == reference)
                {
                    return Err(RequestError::Conflict);
                }
            }
        }
    }
    Err(RequestError::Conflict)
}
fn workspace_error(error: &WorkspaceError) -> RequestError {
    match error {
        WorkspaceError::StaleRevision { .. } => RequestError::StaleConfiguration,
        WorkspaceError::Ledger(LedgerError::StaleRevision { .. }) => RequestError::StaleLedger,
        _ => RequestError::Conflict,
    }
}
fn store_error(error: ManagerStoreError) -> RequestError {
    match error {
        ManagerStoreError::Busy => RequestError::Busy,
        ManagerStoreError::TooLarge => RequestError::TooLarge,
        ManagerStoreError::Workspace(error) => workspace_error(&error),
        ManagerStoreError::Ledger(LedgerError::StaleRevision { .. }) => RequestError::StaleLedger,
        ManagerStoreError::Ledger(_) => RequestError::Conflict,
        _ => RequestError::Unavailable,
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
            return Err(io::Error::other("Manager outbox size limit"));
        }
        self.count += bytes.len();
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
fn check_size(value: &impl Serialize, limit: usize) -> Result<(), RequestError> {
    let mut count = CountBytes {
        count: 0,
        limit,
        exceeded: false,
    };
    serde_json::to_writer(&mut count, value).map_err(|_| {
        if count.exceeded {
            RequestError::TooLarge
        } else {
            RequestError::Unavailable
        }
    })
}

#[cfg(test)]
#[path = "manager_requests_tests.rs"]
mod tests;
