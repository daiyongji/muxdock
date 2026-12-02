use super::*;

#[path = "manager_cancellation_tests.rs"]
mod cancellation_tests;
use crate::manager::{
    Agent, Change, DecisionRequest, Delivery, ExecutionHost, LocationSnapshot, ManagerLedger,
    OperationId, RunRequest, SessionSnapshot, TaskPhase, TaskSpec,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn request(ledger: &ManagerLedger, event: &str, changes: Vec<Change>) -> DecisionRequest {
    DecisionRequest {
        source_event: EventId(event.into()),
        operation_id: OperationId(format!("op-{event}")),
        expected_revision: ledger.revision(),
        rationale: "message fixture".into(),
        changes,
    }
}

fn fixture() -> Result<ManagerLedger, LedgerError> {
    let mut ledger = ManagerLedger::default();
    ledger.transact(request(
        &ledger,
        "setup",
        vec![
            Change::CreateTask {
                id: TaskId("task".into()),
                goal_id: None,
                project_id: "project".into(),
                spec: TaskSpec {
                    objective: "deliver".into(),
                    scope: "fixture".into(),
                    acceptance: "checks".into(),
                },
            },
            Change::PrepareRun(RunRequest {
                id: RunId("run".into()),
                task_id: TaskId("task".into()),
                task_revision: 1,
                location: LocationSnapshot {
                    location_id: "old".into(),
                    version: 1,
                    host: ExecutionHost::Local,
                    directory: "/original".into(),
                },
                session: SessionSnapshot {
                    agent: Agent::ClaudeCode,
                    launch_id: "launch".into(),
                    native_session_id: Some("native".into()),
                },
                input: "persisted original input".into(),
            }),
        ],
    ))?;
    Ok(ledger)
}

fn draft(id: &str, direction: MessageDirection) -> MessageDraft {
    MessageDraft {
        id: MessageId(id.into()),
        attribution: MessageAttribution {
            task_id: TaskId("task".into()),
            task_revision: 1,
            run: Some(RunRef {
                run_id: RunId("run".into()),
                task_revision: 1,
                launch_id: "launch".into(),
            }),
        },
        direction,
        kind: MessageKind::Question,
        body: "  question 中文 🦀\r\n\tend\n".into(),
    }
}

fn append(ledger: &mut ManagerLedger, message: MessageDraft) -> Result<MessageRef, LedgerError> {
    let id = message.id.clone();
    let event = format!("append-{}", id.0);
    let receipt = ledger.transact(request(
        ledger,
        &event,
        vec![Change::Message(MessageEvent::Append(message))],
    ))?;
    assert!(receipt.actions.is_empty());
    Ok(ledger.messages().messages()[&id].reference())
}

fn apply(
    ledger: &mut ManagerLedger,
    event: &str,
    message: MessageEvent,
) -> Result<(), LedgerError> {
    ledger.transact(request(ledger, event, vec![Change::Message(message)]))?;
    Ok(())
}

#[test]
fn manager_messages_stable_id_preserves_exact_bytes_and_original_sequence() -> TestResult {
    let mut ledger = fixture()?;
    let message = draft("z-first", MessageDirection::Inbox);
    let reference = append(&mut ledger, message.clone())?;
    assert_eq!(reference.sequence, 1);
    apply(
        &mut ledger,
        "retry-new-event",
        MessageEvent::Append(message.clone()),
    )?;
    let second = append(&mut ledger, draft("a-second", MessageDirection::Inbox))?;
    assert_eq!(second.sequence, 2);
    assert_eq!(
        ledger.messages().messages()[&reference.id]
            .draft
            .body
            .as_bytes(),
        message.body.as_bytes()
    );
    assert_eq!(
        ledger
            .messages()
            .read_inbox(0, 10)
            .iter()
            .map(|m| m.sequence)
            .collect::<Vec<_>>(),
        vec![1, 2]
    );
    let before = ledger.clone();
    let mut changed = message;
    changed.body.push('!');
    assert!(apply(&mut ledger, "conflict", MessageEvent::Append(changed)).is_err());
    assert_eq!(ledger, before);
    Ok(())
}

#[test]
fn manager_messages_read_cursors_do_not_resolve_pending_events_or_grant_input() -> TestResult {
    let mut ledger = fixture()?;
    let original_run = ledger.runs()[&RunId("run".into())].clone();
    append(&mut ledger, draft("first", MessageDirection::Inbox))?;
    append(&mut ledger, draft("second", MessageDirection::Inbox))?;
    append(&mut ledger, draft("out", MessageDirection::Outbox))?;
    let before = ledger.clone();
    assert_eq!(ledger.messages().read_inbox(1, 1).len(), 1);
    assert!(ledger.messages().read_inbox(2, 9).is_empty());
    assert_eq!(ledger.messages().pending_inbox(10).len(), 2);
    assert_eq!(ledger.messages().pending_outbox(10).len(), 1);
    assert!(ledger.messages().pending_inbox(0).is_empty());
    assert_eq!(ledger, before);
    assert_eq!(ledger.runs()[&RunId("run".into())], original_run);
    assert_eq!(original_run.delivery, Delivery::Pending);
    assert!(original_run.native_input.is_none());
    Ok(())
}

#[test]
fn manager_messages_reply_and_resolution_commit_together_and_replay_cannot_duplicate() -> TestResult
{
    let mut ledger = fixture()?;
    let question = append(&mut ledger, draft("question", MessageDirection::Inbox))?;
    let mut answer = draft("answer", MessageDirection::Outbox);
    answer.kind = MessageKind::Answer {
        question: question.id.clone(),
    };
    let decision = request(
        &ledger,
        "process",
        vec![
            Change::Message(MessageEvent::Append(answer)),
            Change::Message(MessageEvent::ResolveInbox {
                messages: vec![question.clone()],
            }),
        ],
    );
    let original = ledger.transact(decision.clone())?;
    assert!(original.actions.is_empty());
    assert_eq!(ledger.messages().pending_inbox(10).len(), 0);
    assert_eq!(ledger.messages().pending_outbox(10).len(), 1);
    assert_eq!(
        ledger.messages().messages()[&question.id].processing,
        MessageProcessing::Resolved {
            source_event: EventId("process".into())
        }
    );
    let mut replay = decision;
    replay.operation_id = OperationId("changed-on-replay".into());
    replay.changes = vec![Change::Message(MessageEvent::Append(draft(
        "duplicate",
        MessageDirection::Outbox,
    )))];
    assert_eq!(ledger.transact(replay)?, original);
    let before = ledger.clone();
    let retry = request(
        &ledger,
        "different-processing-id",
        vec![
            Change::Message(MessageEvent::Append(draft(
                "another",
                MessageDirection::Outbox,
            ))),
            Change::Message(MessageEvent::ResolveInbox {
                messages: vec![question],
            }),
        ],
    );
    assert!(ledger.transact(retry).is_err());
    assert_eq!(ledger, before);
    Ok(())
}

#[test]
fn manager_messages_invalid_processing_batch_rolls_back_reply_and_partial_resolution() -> TestResult
{
    let mut ledger = fixture()?;
    let first = append(&mut ledger, draft("first", MessageDirection::Inbox))?;
    let second = append(&mut ledger, draft("second", MessageDirection::Inbox))?;
    for references in [
        vec![first.clone(), first.clone()],
        vec![
            first,
            MessageRef {
                sequence: 99,
                ..second
            },
        ],
    ] {
        let before = ledger.clone();
        let decision = request(
            &ledger,
            "invalid-batch",
            vec![
                Change::Message(MessageEvent::Append(draft(
                    "reply",
                    MessageDirection::Outbox,
                ))),
                Change::Message(MessageEvent::ResolveInbox {
                    messages: references,
                }),
            ],
        );
        assert!(ledger.transact(decision).is_err());
        assert_eq!(ledger, before);
    }
    Ok(())
}

#[test]
fn manager_messages_receipt_and_processing_acknowledgments_are_separate() -> TestResult {
    let mut ledger = fixture()?;
    let reference = append(&mut ledger, draft("out", MessageDirection::Outbox))?;
    assert!(
        apply(
            &mut ledger,
            "premature",
            MessageEvent::AcknowledgeProcessing(reference.clone())
        )
        .is_err()
    );
    apply(
        &mut ledger,
        "receipt",
        MessageEvent::AcknowledgeReceipt(reference.clone()),
    )?;
    assert_eq!(
        ledger.messages().messages()[&reference.id].processing,
        MessageProcessing::Pending
    );
    assert!(ledger.messages().pending_outbox(10).is_empty());
    assert_eq!(ledger.messages().outbox_waiting_processing(10).len(), 1);
    apply(
        &mut ledger,
        "processed",
        MessageEvent::AcknowledgeProcessing(reference.clone()),
    )?;
    let before = ledger.clone();
    assert!(
        apply(
            &mut ledger,
            "duplicate-processed",
            MessageEvent::AcknowledgeProcessing(reference.clone())
        )
        .is_err()
    );
    assert_eq!(ledger, before);
    assert!(ledger.messages().outbox_waiting_processing(10).is_empty());
    assert_eq!(
        ledger.messages().messages()[&reference.id].processing,
        MessageProcessing::Acknowledged {
            source_event: EventId("processed".into())
        }
    );
    let run = &ledger.runs()[&RunId("run".into())];
    assert!(!run.started && run.stopped_evidence.is_none() && run.native_input.is_none());
    assert_eq!(
        ledger.tasks()[&TaskId("task".into())].phase,
        TaskPhase::Dispatching
    );
    Ok(())
}

#[test]
fn manager_messages_acknowledgments_reject_wrong_sequence_task_revision_and_original_run()
-> TestResult {
    let mut ledger = fixture()?;
    let reference = append(&mut ledger, draft("out", MessageDirection::Outbox))?;
    for index in 0..5 {
        let mut invalid = reference.clone();
        match index {
            0 => invalid.sequence += 1,
            1 => invalid.attribution.task_revision += 1,
            2 => invalid.attribution.task_id = TaskId("other".into()),
            3 => {
                invalid
                    .attribution
                    .run
                    .as_mut()
                    .ok_or("missing run")?
                    .launch_id = "foreign".into();
            }
            _ => {
                invalid
                    .attribution
                    .run
                    .as_mut()
                    .ok_or("missing run")?
                    .task_revision += 1;
            }
        }
        let before = ledger.clone();
        assert!(
            apply(
                &mut ledger,
                "invalid-ack",
                MessageEvent::AcknowledgeReceipt(invalid)
            )
            .is_err()
        );
        assert_eq!(ledger, before);
    }
    let inbox = append(&mut ledger, draft("in", MessageDirection::Inbox))?;
    assert!(
        apply(
            &mut ledger,
            "wrong-direction",
            MessageEvent::AcknowledgeReceipt(inbox)
        )
        .is_err()
    );
    assert!(
        apply(
            &mut ledger,
            "wrong-processing",
            MessageEvent::ResolveInbox {
                messages: vec![reference]
            }
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn manager_messages_new_events_reject_unknown_task_revision_run_and_launch() -> TestResult {
    for index in 0..5 {
        let mut ledger = fixture()?;
        let mut invalid = draft("invalid", MessageDirection::Inbox);
        match index {
            0 => invalid.attribution.task_id = TaskId("other".into()),
            1 => invalid.attribution.task_revision = 2,
            2 => {
                invalid
                    .attribution
                    .run
                    .as_mut()
                    .ok_or("missing run")?
                    .run_id = RunId("other".into());
            }
            3 => {
                invalid
                    .attribution
                    .run
                    .as_mut()
                    .ok_or("missing run")?
                    .launch_id = "foreign".into();
            }
            _ => {
                invalid
                    .attribution
                    .run
                    .as_mut()
                    .ok_or("missing run")?
                    .task_revision = 2;
            }
        }
        let before = ledger.clone();
        assert!(append(&mut ledger, invalid).is_err());
        assert_eq!(ledger, before);
    }
    Ok(())
}

#[test]
fn manager_messages_answers_and_followups_cannot_cross_question_or_run_identity() -> TestResult {
    let mut ledger = fixture()?;
    let question = append(&mut ledger, draft("question", MessageDirection::Inbox))?;
    let mut answer = draft("answer", MessageDirection::Inbox);
    answer.kind = MessageKind::Answer {
        question: question.id,
    };
    assert!(append(&mut ledger, answer.clone()).is_err());
    answer.direction = MessageDirection::Outbox;
    answer.attribution.run = None;
    assert!(append(&mut ledger, answer).is_err());
    let mut followup = draft("followup", MessageDirection::Outbox);
    followup.kind = MessageKind::FollowUp {
        previous: Some(MessageId("question".into())),
    };
    followup.attribution.run = None;
    assert!(append(&mut ledger, followup).is_err());
    Ok(())
}

#[test]
fn manager_messages_followups_preserve_original_run_when_task_revision_changes() -> TestResult {
    let mut ledger = fixture()?;
    let original = append(&mut ledger, draft("question", MessageDirection::Inbox))?;
    ledger.transact(request(
        &ledger,
        "revise",
        vec![Change::ReviseTask {
            id: TaskId("task".into()),
            spec: TaskSpec {
                objective: "changed".into(),
                scope: "fixture".into(),
                acceptance: "new checks".into(),
            },
        }],
    ))?;
    let mut followup = draft("followup", MessageDirection::Outbox);
    followup.attribution.task_revision = 2;
    followup.kind = MessageKind::FollowUp {
        previous: Some(original.id.clone()),
    };
    let reference = append(&mut ledger, followup)?;
    assert_eq!(reference.attribution.task_revision, 2);
    assert_eq!(
        reference
            .attribution
            .run
            .as_ref()
            .ok_or("missing run")?
            .task_revision,
        1
    );
    apply(
        &mut ledger,
        "resolve-old",
        MessageEvent::ResolveInbox {
            messages: vec![original],
        },
    )?;
    assert_eq!(ledger.runs()[&RunId("run".into())].task_revision, 1);
    Ok(())
}

#[test]
fn manager_messages_v5_reopen_preserves_pending_and_processed_state_and_rejects_downgrades()
-> TestResult {
    let mut ledger = fixture()?;
    assert_eq!(serde_json::to_value(&ledger)?["version"], 1);
    let first = append(&mut ledger, draft("first", MessageDirection::Inbox))?;
    append(&mut ledger, draft("pending", MessageDirection::Inbox))?;
    append(&mut ledger, draft("out", MessageDirection::Outbox))?;
    apply(
        &mut ledger,
        "resolve",
        MessageEvent::ResolveInbox {
            messages: vec![first],
        },
    )?;
    let encoded = serde_json::to_value(&ledger)?;
    assert_eq!(encoded["version"], 5);
    let restored: ManagerLedger = serde_json::from_value(encoded.clone())?;
    assert_eq!(restored, ledger);
    assert_eq!(restored.messages().pending_inbox(10).len(), 1);
    assert_eq!(restored.messages().pending_outbox(10).len(), 1);
    for version in 1..5 {
        let mut invalid = encoded.clone();
        invalid["version"] = version.into();
        assert!(serde_json::from_value::<ManagerLedger>(invalid).is_err());
    }
    Ok(())
}

#[test]
fn manager_messages_bounds_count_utf8_bytes_and_reject_partial_transaction() -> TestResult {
    let mut ledger = fixture()?;
    let mut maximum = draft("maximum", MessageDirection::Inbox);
    maximum.body = "é".repeat(MAX_MESSAGE_BYTES / 2);
    append(&mut ledger, maximum)?;
    let mut oversized = draft("oversized", MessageDirection::Inbox);
    oversized.body = "é".repeat(MAX_MESSAGE_BYTES / 2 + 1);
    let before = ledger.clone();
    let decision = request(
        &ledger,
        "overflow",
        vec![
            Change::Message(MessageEvent::Append(draft(
                "valid",
                MessageDirection::Inbox,
            ))),
            Change::Message(MessageEvent::Append(oversized)),
        ],
    );
    assert!(ledger.transact(decision).is_err());
    assert_eq!(ledger, before);
    Ok(())
}

#[test]
fn manager_messages_duplicate_receipt_rolls_back_attached_reply_and_replays_original_decision()
-> TestResult {
    let mut ledger = fixture()?;
    let reference = append(&mut ledger, draft("out", MessageDirection::Outbox))?;
    let receipt_request = request(
        &ledger,
        "receipt",
        vec![Change::Message(MessageEvent::AcknowledgeReceipt(
            reference.clone(),
        ))],
    );
    let original = ledger.transact(receipt_request.clone())?;
    let before = ledger.clone();
    let duplicate = request(
        &ledger,
        "duplicate-receipt",
        vec![
            Change::Message(MessageEvent::Append(draft(
                "duplicate-followup",
                MessageDirection::Outbox,
            ))),
            Change::Message(MessageEvent::AcknowledgeReceipt(reference)),
        ],
    );
    assert!(ledger.transact(duplicate.clone()).is_err());
    assert_eq!(ledger, before);
    let mut replay = receipt_request;
    replay.operation_id = OperationId("new-operation-on-original-source".into());
    replay.changes = duplicate.changes;
    assert_eq!(ledger.transact(replay)?, original);
    assert_eq!(ledger, before);
    Ok(())
}
