//! Fixed-scope Manager inbox resolution. This saves decisions and queued answers,
//! not native input or receipt consumption. There is no general Change endpoint.

use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;

use muxdock_core::manager::{
    Change, DecisionReceipt, DecisionRequest, EventId, LedgerError, OperationId, RunId, RunRef,
    TaskId,
};
use muxdock_core::manager_messages::{
    MAX_MESSAGE_BYTES, Message, MessageAttribution, MessageDirection, MessageDraft, MessageEvent,
    MessageId, MessageKind, MessageProcessing, MessageRef,
};
use muxdock_core::manager_workspace::{ManagerId, ManagerWorkspace, WorkspaceError};
use serde::{Deserialize, Serialize};

use crate::manager_store::ManagerStoreError;
use crate::manager_workspace_store::FileManagerWorkspaces;

pub const MAX_RESOLVE_MESSAGES: usize = 16;
pub const MAX_RESOLVE_RESULT_BYTES: usize = 512 * 1024;
const SOURCE_PREFIX: &str = "manager-resolve:";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolveRunRef {
    pub run_id: RunId,
    pub task_revision: u64,
    pub launch_id: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolveAttribution {
    pub task_id: TaskId,
    pub task_revision: u64,
    pub run: Option<ResolveRunRef>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolveMessageRef {
    pub id: MessageId,
    pub sequence: u64,
    pub attribution: ResolveAttribution,
}
impl From<&MessageRef> for ResolveMessageRef {
    fn from(reference: &MessageRef) -> Self {
        Self {
            id: reference.id.clone(),
            sequence: reference.sequence,
            attribution: ResolveAttribution {
                task_id: reference.attribution.task_id.clone(),
                task_revision: reference.attribution.task_revision,
                run: reference.attribution.run.as_ref().map(|run| ResolveRunRef {
                    run_id: run.run_id.clone(),
                    task_revision: run.task_revision,
                    launch_id: run.launch_id.clone(),
                }),
            },
        }
    }
}
impl ResolveMessageRef {
    fn reference(&self) -> MessageRef {
        MessageRef {
            id: self.id.clone(),
            sequence: self.sequence,
            attribution: MessageAttribution {
                task_id: self.attribution.task_id.clone(),
                task_revision: self.attribution.task_revision,
                run: self.attribution.run.as_ref().map(|run| RunRef {
                    run_id: run.run_id.clone(),
                    task_revision: run.task_revision,
                    launch_id: run.launch_id.clone(),
                }),
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolveAnswer {
    pub question_id: MessageId,
    pub reply_id: MessageId,
    pub body: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResolveRequest {
    pub expected_configuration_revision: u64,
    pub expected_ledger_revision: u64,
    pub processing_id: String,
    pub messages: Vec<ResolveMessageRef>,
    #[serde(default)]
    pub answers: Vec<ResolveAnswer>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ResolveDisposition {
    Saved,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResolveResult {
    pub historical: bool,
    pub configuration_revision: u64,
    pub ledger_revision: u64,
    pub processing_id: String,
    pub resolved: Vec<MessageRef>,
    pub queued_answers: Vec<MessageRef>,
    pub disposition: ResolveDisposition,
    /// This operation never sends. Historical replay says nothing about any
    /// later receiver acknowledgment; read current message state separately.
    pub delivery_attempted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecisionError {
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
impl DecisionError {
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
impl fmt::Display for DecisionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidRequest => "Invalid Manager resolution request.",
            Self::NotFound => "The requested Manager message was not found.",
            Self::StaleConfiguration => "Manager configuration changed; refresh the snapshot.",
            Self::StaleLedger => "Manager ledger changed; refresh the snapshot.",
            Self::Conflict => "The resolution conflicts with saved message or processing state.",
            Self::Busy => "The Manager record is busy; retry with the same processing ID.",
            Self::Unavailable => "The Manager record is unavailable.",
            Self::TooLarge => "The Manager resolution exceeds the size limit.",
            Self::ScopeChanged => "The original Manager record scope changed.",
        })
    }
}
impl std::error::Error for DecisionError {}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ResolveRecord {
    version: u32,
    processing_id: String,
    configuration_revision: u64,
}

/// Opening is read-only. Scope is the existing canonical registry record, not
/// a caller-supplied Manager/session identity on each operation.
#[derive(Debug, Clone)]
pub struct ManagerDecisions {
    store: FileManagerWorkspaces,
    manager_id: ManagerId,
    record_path: PathBuf,
}
impl ManagerDecisions {
    pub fn new(
        store: &FileManagerWorkspaces,
        manager_id: ManagerId,
    ) -> Result<Self, DecisionError> {
        if !store.root().is_absolute() {
            return Err(DecisionError::InvalidRequest);
        }
        let root = fs::canonicalize(store.root()).map_err(|_| DecisionError::Unavailable)?;
        if !root.is_dir() {
            return Err(DecisionError::Unavailable);
        }
        let store = FileManagerWorkspaces::at(&root);
        let record_path = store
            .read_record_path(&manager_id)
            .map_err(map_store_error)?;
        Ok(Self {
            store,
            manager_id,
            record_path,
        })
    }

    /// All refs, answers and processing commit under one Manager lock. Source
    /// replay returns the original outcome before new revision/content checks.
    pub fn resolve(&self, request: ResolveRequest) -> Result<ResolveResult, DecisionError> {
        validate_processing_id(&request.processing_id)?;
        self.check_scope()?;
        let mut saved = self
            .store
            .locked(&self.manager_id)
            .map_err(map_store_error)?;
        if saved.record_path() != self.record_path {
            return Err(DecisionError::ScopeChanged);
        }
        let source = EventId(format!("{SOURCE_PREFIX}{}", request.processing_id));
        if let Some(decision) = saved
            .snapshot()
            .ledger()
            .history()
            .iter()
            .find(|d| d.source_event == source)
        {
            let result = saved_result(saved.snapshot(), decision, &request.processing_id, true)?;
            check_result_size(&result)?;
            return Ok(result);
        }
        let decision = prepare_decision(saved.snapshot(), request, source)?;
        // Validate and bound the complete response before committing, so an
        // oversized response never turns a successful save into an unknown error.
        let mut candidate = saved.snapshot().clone();
        candidate
            .transact(candidate.revision(), decision.clone())
            .map_err(|error| map_workspace_error(&error))?;
        let result = saved_result(
            &candidate,
            &decision,
            &parse_record(&decision)?.processing_id,
            false,
        )?;
        check_result_size(&result)?;
        saved
            .transact(candidate.revision(), decision)
            .map_err(map_store_error)?;
        Ok(result)
    }

    fn check_scope(&self) -> Result<(), DecisionError> {
        let root = fs::canonicalize(self.store.root()).map_err(|_| DecisionError::ScopeChanged)?;
        if root != self.store.root()
            || self
                .store
                .read_record_path(&self.manager_id)
                .map_err(map_store_error)?
                != self.record_path
        {
            return Err(DecisionError::ScopeChanged);
        }
        // Avoid creating a new sidecar if the opened record was removed.
        Ok(())
    }
}

fn validate_processing_id(id: &str) -> Result<(), DecisionError> {
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    {
        return Err(DecisionError::InvalidRequest);
    }
    Ok(())
}

fn prepare_decision(
    saved: &ManagerWorkspace,
    request: ResolveRequest,
    source: EventId,
) -> Result<DecisionRequest, DecisionError> {
    if request.expected_configuration_revision != saved.revision() {
        return Err(DecisionError::StaleConfiguration);
    }
    if request.expected_ledger_revision != saved.ledger().revision() {
        return Err(DecisionError::StaleLedger);
    }
    if request.messages.is_empty()
        || request.messages.len() > MAX_RESOLVE_MESSAGES
        || request.answers.len() > MAX_RESOLVE_MESSAGES
    {
        return Err(DecisionError::InvalidRequest);
    }
    if saved
        .ledger()
        .decisions()
        .values()
        .any(|d| d.operation_id.0 == source.0)
    {
        return Err(DecisionError::Conflict);
    }
    let references: Vec<_> = request
        .messages
        .iter()
        .map(ResolveMessageRef::reference)
        .collect();
    let selected = selected_messages(saved, &references)?;
    if selected
        .iter()
        .any(|message| message.processing != MessageProcessing::Pending)
    {
        return Err(DecisionError::Conflict);
    }
    let mut questions = BTreeSet::new();
    let mut reply_ids = BTreeSet::new();
    let mut changes = Vec::new();
    for answer in request.answers {
        if !questions.insert(answer.question_id.clone())
            || !reply_ids.insert(answer.reply_id.clone())
            || answer.reply_id.0.trim().is_empty()
            || answer.reply_id.0.len() > 256
            || answer.reply_id.0.starts_with("run-receipt-notification:")
            || answer.reply_id.0.starts_with("manager-request-message:")
            || answer.body.trim().is_empty()
            || answer.body.len() > MAX_MESSAGE_BYTES
        {
            return Err(DecisionError::InvalidRequest);
        }
        if saved
            .ledger()
            .messages()
            .messages()
            .contains_key(&answer.reply_id)
        {
            return Err(DecisionError::Conflict);
        }
        let question = selected
            .iter()
            .find(|message| message.draft.id == answer.question_id)
            .ok_or(DecisionError::InvalidRequest)?;
        if question.draft.kind != MessageKind::Question {
            return Err(DecisionError::InvalidRequest);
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
    changes.push(Change::Message(MessageEvent::ResolveInbox {
        messages: references,
    }));
    let record = ResolveRecord {
        version: 1,
        processing_id: request.processing_id,
        configuration_revision: saved.revision(),
    };
    Ok(DecisionRequest {
        source_event: source.clone(),
        operation_id: OperationId(source.0),
        expected_revision: saved.ledger().revision(),
        rationale: serde_json::to_string(&record).map_err(|_| DecisionError::Unavailable)?,
        changes,
    })
}

fn selected_messages<'a>(
    saved: &'a ManagerWorkspace,
    references: &[MessageRef],
) -> Result<Vec<&'a Message>, DecisionError> {
    if references.is_empty() || references.len() > MAX_RESOLVE_MESSAGES {
        return Err(DecisionError::InvalidRequest);
    }
    let mut seen = BTreeSet::new();
    let mut messages = Vec::with_capacity(references.len());
    for reference in references {
        if !seen.insert(&reference.id) {
            return Err(DecisionError::InvalidRequest);
        }
        let message = saved
            .ledger()
            .messages()
            .messages()
            .get(&reference.id)
            .ok_or(DecisionError::NotFound)?;
        if message.reference() != *reference || message.draft.direction != MessageDirection::Inbox {
            return Err(DecisionError::Conflict);
        }
        messages.push(message);
    }
    Ok(messages)
}

fn parse_record(decision: &DecisionRequest) -> Result<ResolveRecord, DecisionError> {
    if decision.rationale.len() > 512 {
        return Err(DecisionError::Conflict);
    }
    let record: ResolveRecord =
        serde_json::from_str(&decision.rationale).map_err(|_| DecisionError::Conflict)?;
    if record.version != 1 {
        return Err(DecisionError::Conflict);
    }
    validate_processing_id(&record.processing_id).map_err(|_| DecisionError::Conflict)?;
    Ok(record)
}

fn saved_result(
    saved: &ManagerWorkspace,
    decision: &DecisionRequest,
    processing_id: &str,
    historical: bool,
) -> Result<ResolveResult, DecisionError> {
    let record = parse_record(decision)?;
    let source = EventId(format!("{SOURCE_PREFIX}{processing_id}"));
    if record.processing_id != processing_id
        || decision.source_event != source
        || decision.operation_id.0 != source.0
    {
        return Err(DecisionError::Conflict);
    }
    let (last, answers) = decision
        .changes
        .split_last()
        .ok_or(DecisionError::Conflict)?;
    let Change::Message(MessageEvent::ResolveInbox {
        messages: references,
    }) = last
    else {
        return Err(DecisionError::Conflict);
    };
    if answers.len() > MAX_RESOLVE_MESSAGES {
        return Err(DecisionError::Conflict);
    }
    let selected = selected_messages(saved, references).map_err(|_| DecisionError::Conflict)?;
    if selected.iter().any(|message| {
        message.processing
            != (MessageProcessing::Resolved {
                source_event: source.clone(),
            })
    }) {
        return Err(DecisionError::Conflict);
    }
    let mut queued = Vec::new();
    let mut questions = BTreeSet::new();
    let mut reply_ids = BTreeSet::new();
    for change in answers {
        let Change::Message(MessageEvent::Append(answer)) = change else {
            return Err(DecisionError::Conflict);
        };
        let MessageKind::Answer { question } = &answer.kind else {
            return Err(DecisionError::Conflict);
        };
        let original = selected
            .iter()
            .find(|message| &message.draft.id == question)
            .ok_or(DecisionError::Conflict)?;
        if !questions.insert(question)
            || !reply_ids.insert(&answer.id)
            || original.draft.kind != MessageKind::Question
            || answer.direction != MessageDirection::Outbox
            || answer.attribution != original.draft.attribution
            || answer.id.0.starts_with("run-receipt-notification:")
        {
            return Err(DecisionError::Conflict);
        }
        let message = saved
            .ledger()
            .messages()
            .messages()
            .get(&answer.id)
            .ok_or(DecisionError::Conflict)?;
        if message.draft != *answer {
            return Err(DecisionError::Conflict);
        }
        queued.push(message.reference());
    }
    let DecisionReceipt {
        revision, actions, ..
    } = saved
        .ledger()
        .decision(&source)
        .ok_or(DecisionError::Conflict)?;
    if !actions.is_empty() || decision.expected_revision.checked_add(1) != Some(*revision) {
        return Err(DecisionError::Conflict);
    }
    Ok(ResolveResult {
        historical,
        configuration_revision: record.configuration_revision,
        ledger_revision: *revision,
        processing_id: processing_id.into(),
        resolved: references.clone(),
        queued_answers: queued,
        disposition: ResolveDisposition::Saved,
        delivery_attempted: false,
    })
}

fn map_workspace_error(error: &WorkspaceError) -> DecisionError {
    match error {
        WorkspaceError::StaleRevision { .. } => DecisionError::StaleConfiguration,
        WorkspaceError::Ledger(LedgerError::StaleRevision { .. }) => DecisionError::StaleLedger,
        _ => DecisionError::Conflict,
    }
}
fn map_store_error(error: ManagerStoreError) -> DecisionError {
    match error {
        ManagerStoreError::Busy => DecisionError::Busy,
        ManagerStoreError::TooLarge => DecisionError::TooLarge,
        ManagerStoreError::Workspace(error) => map_workspace_error(&error),
        ManagerStoreError::Ledger(LedgerError::StaleRevision { .. }) => DecisionError::StaleLedger,
        ManagerStoreError::Ledger(_) => DecisionError::Conflict,
        _ => DecisionError::Unavailable,
    }
}
struct CountResult {
    count: usize,
    exceeded: bool,
}
impl Write for CountResult {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.count.saturating_add(bytes.len()) > MAX_RESOLVE_RESULT_BYTES {
            self.exceeded = true;
            return Err(io::Error::other("Manager resolution result limit"));
        }
        self.count += bytes.len();
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
fn check_result_size(result: &ResolveResult) -> Result<(), DecisionError> {
    let mut count = CountResult {
        count: 0,
        exceeded: false,
    };
    serde_json::to_writer(&mut count, result).map_err(|_| {
        if count.exceeded {
            DecisionError::TooLarge
        } else {
            DecisionError::Unavailable
        }
    })
}

#[cfg(test)]
#[path = "manager_decisions_boundary_tests.rs"]
mod boundary_tests;
#[cfg(test)]
#[path = "manager_decisions_tests.rs"]
mod tests;
