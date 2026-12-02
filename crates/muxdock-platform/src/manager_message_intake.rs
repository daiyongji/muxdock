//! Original-Run message files. These are cooperative reports, not native source
//! attestation, input permission, execution evidence or Manager wakeup delivery.

use std::collections::BTreeSet;
use std::fmt;
use std::path::PathBuf;

use muxdock_core::manager::{
    Change, DecisionRequest, EventId, ManagerLedger, OperationId, RunRef, TaskId,
};
use muxdock_core::manager_messages::{
    CancellationOutcome, MessageAttribution, MessageDirection, MessageDraft, MessageEvent,
    MessageId, MessageKind, MessageRef,
};
use muxdock_core::manager_workspace::ManagerId;
use serde::{Deserialize, Serialize};

use super::{NativeReceiptInbox, invalid};
use crate::manager_receipt_directory::ReceiptDirectory;
use crate::manager_store::ManagerStoreError;
use crate::manager_workspace_store::FileManagerWorkspaces;

pub const MAX_MESSAGES_PER_POLL: usize = 16;
pub const MAX_MESSAGE_AUDITS_PER_POLL: usize = 8;

/// Publish complete JSON by atomically renaming a temporary file within the
/// original inbox's messages directory to its source sequence, e.g. 00000001.json.
/// File size, including this envelope, is bounded to 64 KiB.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeMessage {
    pub version: u32,
    pub manager_id: ManagerId,
    pub task_id: TaskId,
    pub run: RunRef,
    /// Revision discussed by this message, distinct from the original Run revision.
    pub task_revision: u64,
    pub event_id: String,
    /// Contiguous producer sequence within this original Run's messages directory.
    /// This is not the Manager-assigned global message sequence.
    pub sequence: u64,
    pub payload: NativeMessagePayload,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum NativeMessagePayload {
    Question {
        id: MessageId,
        body: String,
    },
    Answer {
        id: MessageId,
        question: MessageId,
        body: String,
    },
    FollowUp {
        id: MessageId,
        previous: Option<MessageId>,
        body: String,
    },
    CancellationReply {
        id: MessageId,
        request: MessageId,
        outcome: CancellationOutcome,
        body: String,
    },
    Received {
        message: MessageRef,
    },
    Processed {
        message: MessageRef,
    },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MessageCollection {
    pub accepted: usize,
    /// Historical slots checked, including missing files; not proof that every
    /// historical file was present or verified in this poll.
    pub audited: usize,
    /// None until the original journal has been checked successfully.
    pub next_sequence: Option<u64>,
}

/// A poll can persist a valid prefix before the next file or save fails. Keep
/// that progress visible, then reopen/reload instead of resending any input.
#[derive(Debug)]
pub struct MessageIntakeError {
    pub progress: MessageCollection,
    pub cause: ManagerStoreError,
}

impl fmt::Display for MessageIntakeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "native messages accepted {}, next source {:?}: {}",
            self.progress.accepted, self.progress.next_sequence, self.cause
        )
    }
}
impl std::error::Error for MessageIntakeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.cause)
    }
}

/// Constructed only from an already owned or strictly reopened original inbox.
/// Keep this object between polls so its bounded historical audit rotates.
/// Its audit cursor is only a read optimization; admission progress is always
/// reconstructed from the durable journal, including after a failed save.
pub struct NativeMessageCollector {
    inbox: NativeReceiptInbox,
    audit_cursor: usize,
}

impl NativeReceiptInbox {
    /// No I/O, launch, controller, directory creation or registration occurs.
    #[must_use]
    pub fn message_collector(&self) -> NativeMessageCollector {
        NativeMessageCollector {
            inbox: Self {
                directory: self.directory.clone(),
                identity: self.identity.clone(),
                registered: self.registered.clone(),
            },
            audit_cursor: 0,
        }
    }
}

impl NativeMessageCollector {
    #[must_use]
    pub fn directory(&self) -> PathBuf {
        self.inbox.directory.join("messages")
    }

    /// Poll at most 16 new slots and independently audit at most 8 saved slots.
    /// Missing new files preserve sequence gaps. Missing saved files preserve
    /// committed progress. File I/O belongs on a worker; callers provide bounded
    /// scheduling/backoff/cancellation between calls. No background thread starts.
    pub fn collect(
        &mut self,
        store: &FileManagerWorkspaces,
    ) -> Result<MessageCollection, MessageIntakeError> {
        let mut progress = MessageCollection::default();
        self.collect_inner(store, &mut progress)
            .map(|()| progress)
            .map_err(|cause| MessageIntakeError { progress, cause })
    }

    fn collect_inner(
        &mut self,
        store: &FileManagerWorkspaces,
        progress: &mut MessageCollection,
    ) -> Result<(), ManagerStoreError> {
        let mut saved = store.locked(&self.inbox.identity.manager_id)?;
        self.inbox.check_saved(&saved)?;
        let (committed, mut event_ids) = self.committed(saved.snapshot().ledger())?;
        let mut next_sequence = u64::try_from(committed.len())
            .ok()
            .and_then(|n| n.checked_add(1))
            .ok_or_else(|| invalid("message source sequence overflow"))?;
        progress.next_sequence = Some(next_sequence);
        let Some(directory) = self.inbox.message_directory()? else {
            self.inbox.check_saved(&saved)?;
            return Ok(());
        };
        self.audit(&directory, &committed, progress)?;
        self.inbox.check_saved(&saved)?;
        for _ in 0..MAX_MESSAGES_PER_POLL {
            let sequence = next_sequence;
            let Some(message) = Self::read(&directory, sequence)? else {
                break;
            };
            self.inbox.check_saved(&saved)?;
            self.validate(&message, sequence)?;
            if !event_ids.insert(message.event_id.clone()) {
                return Err(invalid(
                    "native message event ID reused for another sequence",
                ));
            }
            let change = message.change()?;
            if let Change::Message(MessageEvent::Append(draft)) = &change
                && saved
                    .snapshot()
                    .ledger()
                    .messages()
                    .messages()
                    .contains_key(&draft.id)
            {
                return Err(invalid(
                    "native message ID already committed; retry its original source sequence",
                ));
            }
            let source = self.source(sequence)?;
            let revision = saved.snapshot().ledger().revision();
            let configuration_revision = saved.snapshot().revision();
            directory.revalidate()?;
            self.inbox.check_saved(&saved)?;
            saved.transact(
                configuration_revision,
                DecisionRequest {
                    source_event: source.clone(),
                    operation_id: OperationId(source.0),
                    expected_revision: revision,
                    rationale: serde_json::to_string(&message)
                        .map_err(|e| invalid(&e.to_string()))?,
                    changes: vec![change],
                },
            )?;
            progress.accepted += 1;
            next_sequence = sequence
                .checked_add(1)
                .ok_or_else(|| invalid("message source sequence overflow"))?;
            progress.next_sequence = Some(next_sequence);
        }
        directory.revalidate()?;
        self.inbox.check_saved(&saved)?;
        Ok(())
    }

    fn committed(
        &self,
        ledger: &ManagerLedger,
    ) -> Result<(Vec<NativeMessage>, BTreeSet<String>), ManagerStoreError> {
        let prefix = self.source_prefix()?;
        let mut committed = Vec::new();
        let mut event_ids = BTreeSet::new();
        let mut message_ids = BTreeSet::new();
        for decision in ledger.history() {
            let native_source = decision.source_event.0.starts_with(&prefix);
            for change in &decision.changes {
                if let Change::Message(MessageEvent::Append(draft)) = change
                    && !message_ids.insert(&draft.id)
                    && native_source
                {
                    return Err(invalid(
                        "committed native message reused an existing message ID",
                    ));
                }
            }
            let Some(raw_sequence) = decision.source_event.0.strip_prefix(&prefix) else {
                continue;
            };
            let sequence = u64::try_from(committed.len())
                .ok()
                .and_then(|n| n.checked_add(1))
                .ok_or_else(|| invalid("message source sequence overflow"))?;
            if raw_sequence != sequence.to_string()
                || decision.operation_id.0 != decision.source_event.0
            {
                return Err(invalid(
                    "noncontiguous or conflicting committed message source",
                ));
            }
            let message: NativeMessage = serde_json::from_str(&decision.rationale)
                .map_err(|e| invalid(&format!("invalid committed native message: {e}")))?;
            self.validate(&message, sequence)?;
            if decision.changes != [message.change()?]
                || !event_ids.insert(message.event_id.clone())
            {
                return Err(invalid(
                    "committed message decision or event identity mismatch",
                ));
            }
            committed.push(message);
        }
        Ok((committed, event_ids))
    }

    fn audit(
        &mut self,
        directory: &ReceiptDirectory,
        committed: &[NativeMessage],
        progress: &mut MessageCollection,
    ) -> Result<(), ManagerStoreError> {
        if committed.is_empty() {
            self.audit_cursor = 0;
            return Ok(());
        }
        for _ in 0..MAX_MESSAGE_AUDITS_PER_POLL.min(committed.len()) {
            self.audit_cursor %= committed.len();
            let original = &committed[self.audit_cursor];
            if let Some(current) = Self::read(directory, original.sequence)?
                && current != *original
            {
                return Err(invalid("published native message changed after acceptance"));
            }
            self.audit_cursor = (self.audit_cursor + 1) % committed.len();
            progress.audited += 1;
        }
        Ok(())
    }

    fn read(
        directory: &ReceiptDirectory,
        sequence: u64,
    ) -> Result<Option<NativeMessage>, ManagerStoreError> {
        directory
            .read(&format!("{sequence:08}.json"), super::MAX_RECEIPT_BYTES)?
            .map(|bytes| serde_json::from_slice(&bytes).map_err(|e| invalid(&e.to_string())))
            .transpose()
    }

    fn validate(&self, message: &NativeMessage, sequence: u64) -> Result<(), ManagerStoreError> {
        if message.version != 1
            || message.manager_id != self.inbox.identity.manager_id
            || message.task_id != self.inbox.identity.task_id
            || message.run != self.inbox.identity.run
            || message.sequence != sequence
            || message.task_revision == 0
            || message.event_id.is_empty()
            || message.event_id.len() > 128
            || !message
                .event_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
        {
            return Err(invalid(
                "foreign or invalid native message identity/version/sequence",
            ));
        }
        Ok(())
    }

    fn source_prefix(&self) -> Result<String, ManagerStoreError> {
        Ok(format!(
            "native-message:{}:",
            self.inbox
                .directory
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or_else(|| invalid("invalid original inbox name"))?
        ))
    }

    fn source(&self, sequence: u64) -> Result<EventId, ManagerStoreError> {
        Ok(EventId(format!("{}{sequence}", self.source_prefix()?)))
    }
}

impl NativeMessage {
    fn attribution(&self) -> MessageAttribution {
        MessageAttribution {
            task_id: self.task_id.clone(),
            task_revision: self.task_revision,
            run: Some(self.run.clone()),
        }
    }

    fn change(&self) -> Result<Change, ManagerStoreError> {
        let (id, kind, body) = match &self.payload {
            NativeMessagePayload::Question { id, body } => (id, MessageKind::Question, body),
            NativeMessagePayload::Answer { id, question, body } => (
                id,
                MessageKind::Answer {
                    question: question.clone(),
                },
                body,
            ),
            NativeMessagePayload::FollowUp { id, previous, body } => (
                id,
                MessageKind::FollowUp {
                    previous: previous.clone(),
                },
                body,
            ),
            NativeMessagePayload::CancellationReply {
                id,
                request,
                outcome,
                body,
            } => (
                id,
                MessageKind::CancellationReply {
                    request: request.clone(),
                    outcome: *outcome,
                },
                body,
            ),
            NativeMessagePayload::Received { message }
            | NativeMessagePayload::Processed { message } => {
                if message.attribution != self.attribution() {
                    return Err(invalid(
                        "native acknowledgment does not match original Run and message revision",
                    ));
                }
                return Ok(Change::Message(
                    if matches!(self.payload, NativeMessagePayload::Received { .. }) {
                        MessageEvent::AcknowledgeReceipt(message.clone())
                    } else {
                        MessageEvent::AcknowledgeProcessing(message.clone())
                    },
                ));
            }
        };
        Ok(Change::Message(MessageEvent::Append(MessageDraft {
            id: id.clone(),
            attribution: self.attribution(),
            direction: MessageDirection::Inbox,
            kind,
            body: body.clone(),
        })))
    }
}

#[cfg(test)]
#[path = "manager_message_intake_tests.rs"]
mod tests;
