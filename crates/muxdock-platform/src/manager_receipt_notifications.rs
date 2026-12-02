//! Bridge committed original-Run receipts to durable pending Manager messages.
//! Reads only the Manager store: old inbox files, directories and child handles
//! are neither required nor recreated. No Started/Report is applied a second time.

use std::fmt;

use muxdock_core::manager::{
    Change, DecisionRequest, EventId, ManagerLedger, OperationId, RunRef, TaskId,
};
use muxdock_core::manager_messages::{
    MessageAttribution, MessageDirection, MessageDraft, MessageEvent, MessageKind, RunReceiptKind,
    receipt_notification_id,
};
use muxdock_core::manager_workspace::ManagerId;

use super::{
    MAX_RECEIPT_BYTES, NativeReceipt, ReceiptPayload, invalid, receipt_source, validate_receipt,
};
use crate::manager_store::ManagerStoreError;
use crate::manager_workspace_store::{FileManagerWorkspaces, LockedManagerWorkspace};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct NotificationCollection {
    pub created: usize,
    pub existing: usize,
    /// Receipts absent from this validated journal. This does not establish
    /// native execution progress or whether an external acknowledgment was lost.
    pub missing_receipts: usize,
}

#[derive(Debug)]
pub struct NotificationError {
    pub progress: NotificationCollection,
    pub cause: ManagerStoreError,
}

impl fmt::Display for NotificationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "receipt notifications created {}, existing {}: {}",
            self.progress.created, self.progress.existing, self.cause
        )
    }
}
impl std::error::Error for NotificationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.cause)
    }
}

/// Examine only the two canonical sources for an original attempted Run. A saved
/// prefix survives a later invalid receipt or failed save; inspect error.progress.
/// Call on a worker. Missing native files never cause a new inbox, launch or send.
pub fn collect(
    store: &FileManagerWorkspaces,
    manager_id: &ManagerId,
    run: &RunRef,
) -> Result<NotificationCollection, NotificationError> {
    let mut progress = NotificationCollection::default();
    collect_inner(store, manager_id, run, &mut progress)
        .map(|()| progress)
        .map_err(|cause| NotificationError { progress, cause })
}

fn collect_inner(
    store: &FileManagerWorkspaces,
    manager_id: &ManagerId,
    reference: &RunRef,
    progress: &mut NotificationCollection,
) -> Result<(), ManagerStoreError> {
    let mut saved = store.locked(manager_id)?;
    let run = saved
        .snapshot()
        .ledger()
        .runs()
        .get(&reference.run_id)
        .ok_or_else(|| invalid("unknown original receipt notification Run"))?;
    if !run.native_launch_attempted
        || run.task_revision != reference.task_revision
        || run.session.launch_id != reference.launch_id
    {
        return Err(invalid(
            "receipt notification does not match original attempted Run",
        ));
    }
    // Registration fixes record scope independently of receipt file availability.
    // A copied registry cannot become the original owner of its notifications.
    if let Some(location) = &run.receipt_location
        && saved.record_path() != std::path::Path::new(&location.intent.manager_record_path)
    {
        return Err(invalid(
            "receipt notifications belong to another original Manager record",
        ));
    }
    let task_id = run.task_id.clone();
    let mut first_event = None;
    for sequence in 1..=2 {
        let receipt_source = receipt_source(manager_id, reference, sequence);
        let Some(receipt) = committed_receipt(
            saved.snapshot().ledger(),
            manager_id,
            &task_id,
            reference,
            sequence,
        )?
        else {
            progress.missing_receipts += 1;
            continue;
        };
        if sequence == 1 {
            first_event = Some(receipt.event_id);
        } else if first_event
            .as_ref()
            .is_none_or(|first| first == &receipt.event_id)
        {
            return Err(invalid(
                "result notification requires a distinct canonical Started receipt",
            ));
        }
        let kind = if sequence == 1 {
            RunReceiptKind::Started
        } else {
            RunReceiptKind::Result
        };
        let message = MessageDraft {
            id: receipt_notification_id(&receipt_source),
            attribution: MessageAttribution {
                task_id: task_id.clone(),
                task_revision: reference.task_revision,
                run: Some(reference.clone()),
            },
            direction: MessageDirection::Inbox,
            kind: MessageKind::RunReceiptNotification {
                receipt_source: receipt_source.clone(),
                kind,
            },
            body: kind.notification_body().into(),
        };
        if record_notification(&mut saved, &message, &receipt_source)? {
            progress.created += 1;
        } else {
            progress.existing += 1;
        }
    }
    Ok(())
}

fn record_notification(
    saved: &mut LockedManagerWorkspace,
    message: &MessageDraft,
    receipt_source: &EventId,
) -> Result<bool, ManagerStoreError> {
    let source = EventId(message.id.0.clone());
    let change = Change::Message(MessageEvent::Append(message.clone()));
    let rationale = format!(
        "Queue notification for committed receipt {}",
        receipt_source.0
    );
    if let Some(original) = saved
        .snapshot()
        .ledger()
        .history()
        .iter()
        .find(|d| d.source_event == source)
    {
        if original.operation_id.0 != source.0
            || original.changes != [change]
            || original.rationale != rationale
            || saved
                .snapshot()
                .ledger()
                .messages()
                .messages()
                .get(&message.id)
                .is_none_or(|saved| saved.draft != *message)
        {
            return Err(invalid(
                "conflicting receipt notification source or message",
            ));
        }
        return Ok(false);
    }
    if saved
        .snapshot()
        .ledger()
        .messages()
        .messages()
        .contains_key(&message.id)
    {
        return Err(invalid(
            "receipt notification ID already belongs to another source",
        ));
    }
    let revision = saved.snapshot().ledger().revision();
    let configuration_revision = saved.snapshot().revision();
    saved.transact(
        configuration_revision,
        DecisionRequest {
            source_event: source.clone(),
            operation_id: OperationId(source.0),
            expected_revision: revision,
            rationale,
            changes: vec![change],
        },
    )?;
    Ok(true)
}

fn committed_receipt(
    ledger: &ManagerLedger,
    manager_id: &ManagerId,
    task_id: &TaskId,
    run: &RunRef,
    sequence: u32,
) -> Result<Option<NativeReceipt>, ManagerStoreError> {
    let source = receipt_source(manager_id, run, sequence);
    let Some(decision) = ledger.history().iter().find(|d| d.source_event == source) else {
        return Ok(None);
    };
    if decision.operation_id.0 != source.0 || decision.rationale.len() > MAX_RECEIPT_BYTES {
        return Err(invalid(
            "invalid original native receipt decision identity or size",
        ));
    }
    let receipt: NativeReceipt = serde_json::from_str(&decision.rationale)
        .map_err(|e| invalid(&format!("invalid committed native receipt: {e}")))?;
    validate_receipt(&receipt, manager_id, task_id, run, sequence)?;
    let change = match &receipt.payload {
        ReceiptPayload::Started => Change::Started { run: run.clone() },
        ReceiptPayload::Result { report } => Change::Report {
            run: run.clone(),
            report: report.clone(),
        },
    };
    if decision.changes != [change] {
        return Err(invalid(
            "native receipt rationale does not match its exact committed change",
        ));
    }
    Ok(Some(receipt))
}

#[cfg(test)]
#[path = "manager_receipt_notifications_tests.rs"]
mod tests;
