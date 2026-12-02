//! Durable Manager messages and processing records (ADR-0123).
//!
//! This is an intent/acknowledgment ledger, not a transport. Reading, receiving,
//! resolving, or replaying a message never authorizes PTY input or a wakeup.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::manager::{
    Change, DecisionRequest, EventId, LedgerError, Run, RunId, RunRef, Task, TaskId,
};

pub const MAX_MESSAGE_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct MessageId(pub String);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MessageDirection {
    /// A project/user event durably received by this Manager.
    Inbox,
    /// An intent addressed to the original task/run; no sending permission.
    Outbox,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageAttribution {
    pub task_id: TaskId,
    /// The task revision discussed by the message. It may differ from the
    /// original Run revision for an explicit follow-up to revised requirements.
    pub task_revision: u64,
    /// Original execution identity, never rebound to a task's newest Run.
    pub run: Option<RunRef>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MessageKind {
    Question,
    Answer {
        question: MessageId,
    },
    FollowUp {
        previous: Option<MessageId>,
    },
    /// A notification of one already committed, typed original-Run receipt.
    RunReceiptNotification {
        receipt_source: EventId,
        kind: RunReceiptKind,
    },
    /// An original-Run cancellation intent, never an interrupt key or stop fact.
    CancelRequest,
    CancellationReply {
        request: MessageId,
        outcome: CancellationOutcome,
    },
}

/// Fixed receipt kinds. Notification text never substitutes for the original
/// committed report or supplies input, wakeup, or cessation authority.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RunReceiptKind {
    Started,
    Result,
}

impl RunReceiptKind {
    /// Frozen v7 wire text. Localize views by kind without rewriting this data.
    #[must_use]
    pub fn notification_body(self) -> &'static str {
        match self {
            Self::Started => "Original Run started receipt recorded.",
            Self::Result => "Original Run result receipt recorded.",
        }
    }
}

/// Deterministic, unambiguous identity for a receipt's inbox notification.
///
/// Native receipt source IDs already contain a bounded Run digest. The usual
/// message-ID length check still applies to other host-provided source IDs.
#[must_use]
pub fn receipt_notification_id(receipt_source: &EventId) -> MessageId {
    MessageId(format!("run-receipt-notification:{}", receipt_source.0))
}

/// The collaborator's response only; neither outcome proves ceased activity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CancellationOutcome {
    Acknowledged,
    UnableToCancel,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CancellationStatus {
    pub request: MessageRef,
    pub received: bool,
    pub processing: MessageProcessing,
    /// Latest attributed response; separate from receipt and processing facts.
    pub response: Option<(MessageRef, CancellationOutcome)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageDraft {
    /// Caller-generated stable identity, retained across ingestion retries.
    pub id: MessageId,
    pub attribution: MessageAttribution,
    pub direction: MessageDirection,
    pub kind: MessageKind,
    /// Exact text, without trimming or native paste normalization.
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageRef {
    pub id: MessageId,
    /// Contiguous, one-based sequence assigned by the Manager at first append.
    pub sequence: u64,
    pub attribution: MessageAttribution,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MessageProcessing {
    Pending,
    /// Atomic Manager decision that resolved the inbox event. Its associated
    /// tasks/replies are in the same committed transaction.
    Resolved {
        source_event: EventId,
    },
    /// A collaborator's explicit processing acknowledgment for an outbox item.
    /// This is neither independent execution evidence nor Task acceptance.
    Acknowledged {
        source_event: EventId,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub draft: MessageDraft,
    pub sequence: u64,
    /// Inbox append is receipt; outbox receipt requires a distinct event.
    pub received: bool,
    pub processing: MessageProcessing,
}

impl Message {
    #[must_use]
    pub fn reference(&self) -> MessageRef {
        MessageRef {
            id: self.draft.id.clone(),
            sequence: self.sequence,
            attribution: self.draft.attribution.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MessageEvent {
    Append(MessageDraft),
    /// Records a received acknowledgment, never successful Write/flush.
    AcknowledgeReceipt(MessageRef),
    /// Separate from receipt; cannot acknowledge unreceived outbox messages.
    AcknowledgeProcessing(MessageRef),
    /// Include this with replies/task changes in one `DecisionRequest`. A new
    /// decision cannot resolve an already-processed item and duplicate actions.
    ResolveInbox {
        messages: Vec<MessageRef>,
    },
}

/// Derived entirely by strict journal replay; no independently mutable cursors.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MessageLedger {
    messages: BTreeMap<MessageId, Message>,
}

impl MessageLedger {
    #[must_use]
    pub fn messages(&self) -> &BTreeMap<MessageId, Message> {
        &self.messages
    }

    /// Reading is side-effect-free and never acknowledges receipt/processing.
    #[must_use]
    pub fn read_inbox(&self, after_sequence: u64, limit: usize) -> Vec<&Message> {
        self.select(limit, |message| {
            message.draft.direction == MessageDirection::Inbox && message.sequence > after_sequence
        })
    }

    /// Pending events survive read cursors, human takeover and process restart.
    /// A host can display/aggregate these, but needs controlled input to wake a
    /// native Manager. This query deliberately supplies no dispatch action.
    #[must_use]
    pub fn pending_inbox(&self, limit: usize) -> Vec<&Message> {
        self.select(limit, |message| {
            message.draft.direction == MessageDirection::Inbox
                && message.processing == MessageProcessing::Pending
        })
    }

    /// Intent awaiting a receiver acknowledgment. Missing receipt means unknown
    /// transport progress, not evidence that a retry would be safe.
    #[must_use]
    pub fn pending_outbox(&self, limit: usize) -> Vec<&Message> {
        self.select(limit, |message| {
            message.draft.direction == MessageDirection::Outbox && !message.received
        })
    }

    /// Received intents still awaiting the collaborator's processing report.
    #[must_use]
    pub fn outbox_waiting_processing(&self, limit: usize) -> Vec<&Message> {
        self.select(limit, |message| {
            message.draft.direction == MessageDirection::Outbox
                && message.received
                && message.processing == MessageProcessing::Pending
        })
    }

    /// A cancellation barrier never disappears through receipt or processing.
    #[must_use]
    pub fn has_cancellation(&self, run_id: &RunId) -> bool {
        self.messages.values().any(|message| {
            message.draft.kind == MessageKind::CancelRequest
                && message
                    .draft
                    .attribution
                    .run
                    .as_ref()
                    .is_some_and(|run| &run.run_id == run_id)
        })
    }

    /// Restored cancellation facts without inferring delivery, cessation or retry.
    #[must_use]
    pub fn cancellation_status(&self, run_id: &RunId) -> Option<CancellationStatus> {
        let request = self.messages.values().find(|message| {
            message.draft.kind == MessageKind::CancelRequest
                && message
                    .draft
                    .attribution
                    .run
                    .as_ref()
                    .is_some_and(|run| &run.run_id == run_id)
        })?;
        let response = self
            .messages
            .values()
            .filter_map(|message| {
                if let MessageKind::CancellationReply {
                    request: id,
                    outcome,
                } = &message.draft.kind
                    && id == &request.draft.id
                {
                    Some((message.reference(), *outcome))
                } else {
                    None
                }
            })
            .max_by_key(|(reference, _)| reference.sequence);
        Some(CancellationStatus {
            request: request.reference(),
            received: request.received,
            processing: request.processing.clone(),
            response,
        })
    }

    fn select(&self, limit: usize, predicate: impl Fn(&Message) -> bool) -> Vec<&Message> {
        let mut messages: Vec<_> = self.messages.values().filter(|m| predicate(m)).collect();
        messages.sort_unstable_by_key(|message| message.sequence);
        messages.truncate(limit);
        messages
    }

    pub(crate) fn apply(
        &mut self,
        event: &MessageEvent,
        source_event: &EventId,
        tasks: &BTreeMap<TaskId, Task>,
        runs: &BTreeMap<RunId, Run>,
        history: &[DecisionRequest],
    ) -> Result<(), LedgerError> {
        match event {
            MessageEvent::Append(draft) => self.append(draft, tasks, runs, history),
            MessageEvent::AcknowledgeReceipt(reference) => {
                let message = self.resolve_mut(reference)?;
                require(
                    message.draft.direction == MessageDirection::Outbox && !message.received,
                    "message already received; replay its original receipt decision",
                )?;
                message.received = true;
                Ok(())
            }
            MessageEvent::AcknowledgeProcessing(reference) => {
                let message = self.resolve_mut(reference)?;
                require(
                    message.draft.direction == MessageDirection::Outbox && message.received,
                    "processing acknowledgment requires a received outbox message",
                )?;
                require(
                    message.processing == MessageProcessing::Pending,
                    "outbox message already processed; replay its original acknowledgment",
                )?;
                message.processing = MessageProcessing::Acknowledged {
                    source_event: source_event.clone(),
                };
                Ok(())
            }
            MessageEvent::ResolveInbox { messages } => {
                require(!messages.is_empty(), "empty inbox processing batch")?;
                let mut seen = BTreeSet::new();
                for reference in messages {
                    require(
                        seen.insert(&reference.id),
                        "duplicate inbox processing reference",
                    )?;
                    let message = self.resolve_mut(reference)?;
                    require(
                        message.draft.direction == MessageDirection::Inbox
                            && message.received
                            && message.processing == MessageProcessing::Pending,
                        "inbox message is not pending; replay its original decision",
                    )?;
                    message.processing = MessageProcessing::Resolved {
                        source_event: source_event.clone(),
                    };
                }
                Ok(())
            }
        }
    }

    fn append(
        &mut self,
        draft: &MessageDraft,
        tasks: &BTreeMap<TaskId, Task>,
        runs: &BTreeMap<RunId, Run>,
        history: &[DecisionRequest],
    ) -> Result<(), LedgerError> {
        if let Some(existing) = self.messages.get(&draft.id) {
            return require(
                existing.draft == *draft,
                "message ID reused with different content",
            );
        }
        require(
            !draft.id.0.trim().is_empty() && draft.id.0.len() <= 256,
            "invalid message ID",
        )?;
        require(
            !draft.body.trim().is_empty() && draft.body.len() <= MAX_MESSAGE_BYTES,
            "empty or oversized message body",
        )?;
        let attribution = &draft.attribution;
        let task = tasks
            .get(&attribution.task_id)
            .ok_or(LedgerError::Invalid("unknown message task"))?;
        require(
            attribution.task_revision > 0
                && attribution.task_revision <= task.revisions.len() as u64,
            "unknown message task revision",
        )?;
        if let Some(reference) = &attribution.run {
            let run = runs
                .get(&reference.run_id)
                .ok_or(LedgerError::Invalid("unknown message run"))?;
            require(
                run.task_id == attribution.task_id
                    && run.task_revision == reference.task_revision
                    && run.session.launch_id == reference.launch_id,
                "message does not match original run",
            )?;
        }
        self.validate_kind(draft, runs, history)?;
        let sequence = u64::try_from(self.messages.len())
            .ok()
            .and_then(|count| count.checked_add(1))
            .ok_or(LedgerError::Invalid("message sequence overflow"))?;
        self.messages.insert(
            draft.id.clone(),
            Message {
                draft: draft.clone(),
                sequence,
                received: draft.direction == MessageDirection::Inbox,
                processing: MessageProcessing::Pending,
            },
        );
        Ok(())
    }

    fn validate_kind(
        &self,
        draft: &MessageDraft,
        runs: &BTreeMap<RunId, Run>,
        history: &[DecisionRequest],
    ) -> Result<(), LedgerError> {
        let attribution = &draft.attribution;
        match &draft.kind {
            MessageKind::Answer { question } => {
                let original = self
                    .messages
                    .get(question)
                    .ok_or(LedgerError::Invalid("unknown question"))?;
                require(
                    original.draft.kind == MessageKind::Question
                        && original.draft.direction != draft.direction
                        && original.draft.attribution == *attribution,
                    "answer does not match question identity and direction",
                )?;
            }
            MessageKind::FollowUp {
                previous: Some(previous),
            } => {
                let original = self
                    .messages
                    .get(previous)
                    .ok_or(LedgerError::Invalid("unknown preceding message"))?;
                require(
                    original.draft.attribution.task_id == attribution.task_id
                        && original.draft.attribution.run == attribution.run,
                    "follow-up does not match original task/run",
                )?;
            }
            MessageKind::RunReceiptNotification {
                receipt_source,
                kind,
            } => {
                self.validate_receipt_notification(draft, receipt_source, *kind, history)?;
            }
            MessageKind::CancelRequest => {
                let reference = attribution.run.as_ref().ok_or(LedgerError::Invalid(
                    "cancellation requires an original run",
                ))?;
                let run = runs
                    .get(&reference.run_id)
                    .ok_or(LedgerError::Invalid("unknown cancellation run"))?;
                require(
                    draft.direction == MessageDirection::Outbox
                        && attribution.task_revision == reference.task_revision
                        && run.stopped_evidence.is_none(),
                    "cancellation must address the original active run revision",
                )?;
                require(
                    !self.has_cancellation(&reference.run_id),
                    "original run already has a cancellation request",
                )?;
            }
            MessageKind::CancellationReply { request, .. } => {
                let original = self
                    .messages
                    .get(request)
                    .ok_or(LedgerError::Invalid("unknown cancellation request"))?;
                require(
                    draft.direction == MessageDirection::Inbox
                        && original.draft.kind == MessageKind::CancelRequest
                        && original.draft.attribution == *attribution,
                    "cancellation reply does not match the original request",
                )?;
            }
            MessageKind::Question | MessageKind::FollowUp { previous: None } => {}
        }
        Ok(())
    }

    fn validate_receipt_notification(
        &self,
        draft: &MessageDraft,
        receipt_source: &EventId,
        kind: RunReceiptKind,
        history: &[DecisionRequest],
    ) -> Result<(), LedgerError> {
        let reference = draft.attribution.run.as_ref().ok_or(LedgerError::Invalid(
            "receipt notification requires an original run",
        ))?;
        require(
            draft.direction == MessageDirection::Inbox
                && draft.attribution.task_revision == reference.task_revision
                && draft.id == receipt_notification_id(receipt_source)
                && draft.body == kind.notification_body(),
            "receipt notification identity, direction, revision or body is not canonical",
        )?;
        // Only the prior journal is available here. A receipt change earlier in
        // the current transaction has not been committed and cannot be cited.
        let receipt = history
            .iter()
            .find(|decision| &decision.source_event == receipt_source)
            .ok_or(LedgerError::Invalid(
                "receipt notification source is not committed",
            ))?;
        let matches_receipt = match (kind, receipt.changes.as_slice()) {
            (RunReceiptKind::Started, [Change::Started { run }])
            | (RunReceiptKind::Result, [Change::Report { run, .. }]) => run == reference,
            _ => false,
        };
        require(
            matches_receipt,
            "receipt notification source does not match the exact original receipt",
        )?;
        require(
            !self.messages.values().any(|message| {
                matches!(&message.draft.kind,
                    MessageKind::RunReceiptNotification { kind: existing, .. }
                        if existing == &kind && message.draft.attribution.run.as_ref() == Some(reference))
            }),
            "original run receipt already has a notification",
        )
    }

    fn resolve_mut(&mut self, reference: &MessageRef) -> Result<&mut Message, LedgerError> {
        let message = self
            .messages
            .get_mut(&reference.id)
            .ok_or(LedgerError::Invalid("unknown message acknowledgment"))?;
        require(
            message.sequence == reference.sequence
                && message.draft.attribution == reference.attribution,
            "message acknowledgment identity or sequence mismatch",
        )?;
        Ok(message)
    }
}

fn require(condition: bool, reason: &'static str) -> Result<(), LedgerError> {
    if condition {
        Ok(())
    } else {
        Err(LedgerError::Invalid(reason))
    }
}

#[cfg(test)]
#[path = "manager_messages_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "manager_receipt_notification_tests.rs"]
mod receipt_notification_tests;
