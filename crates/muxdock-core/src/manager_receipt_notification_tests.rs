use super::*;
use crate::manager::{
    Agent, Delivery, ExecutionHost, GoalId, LocationSnapshot, ManagerLedger, OperationId,
    RunRequest, SessionSnapshot, TaskSpec,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn manager_receipt_notifications_frozen_v7_wire_is_readable() -> TestResult {
    // These strings and tags are committed protocol data, not presentation copy.
    for (source, kind, id, body) in [
        (
            "receipt-started",
            "Started",
            "run-receipt-notification:receipt-started",
            "Original Run started receipt recorded.",
        ),
        (
            "receipt-result",
            "Result",
            "run-receipt-notification:receipt-result",
            "Original Run result receipt recorded.",
        ),
    ] {
        let mut wire = serde_json::to_value(recorded()?)?;
        wire["version"] = 7.into();
        wire["decisions"]
            .as_array_mut()
            .ok_or("missing decisions")?
            .push(serde_json::json!({
                "source_event": "frozen-notice",
                "operation_id": "frozen-notice-operation",
                "expected_revision": 3,
                "rationale": "frozen v7 notification",
                "changes": [{"Message": {"Append": {
                    "id": id,
                    "attribution": {
                        "task_id": "task", "task_revision": 1,
                        "run": {"run_id": "run", "task_revision": 1, "launch_id": "launch"}
                    },
                    "direction": "Inbox",
                    "kind": {"RunReceiptNotification": {"receipt_source": source, "kind": kind}},
                    "body": body
                }}}]
            }));
        let restored: ManagerLedger = serde_json::from_value(wire)?;
        assert_eq!(
            restored.messages().messages()[&MessageId(id.into())]
                .draft
                .body,
            body
        );
        assert_eq!(restored.messages().pending_inbox(10).len(), 1);
    }
    Ok(())
}

fn reference() -> RunRef {
    RunRef {
        run_id: RunId("run".into()),
        task_revision: 1,
        launch_id: "launch".into(),
    }
}

fn request(ledger: &ManagerLedger, source: &str, changes: Vec<Change>) -> DecisionRequest {
    DecisionRequest {
        source_event: EventId(source.into()),
        operation_id: OperationId(format!("op-{source}")),
        expected_revision: ledger.revision(),
        rationale: "fixture source text is not receipt authority".into(),
        changes,
    }
}

fn pending() -> Result<ManagerLedger, LedgerError> {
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
                    objective: "fixture".into(),
                    scope: "pure ledger".into(),
                    acceptance: "typed receipts".into(),
                },
            },
            Change::PrepareRun(RunRequest {
                id: reference().run_id,
                task_id: TaskId("task".into()),
                task_revision: 1,
                location: LocationSnapshot {
                    location_id: "location".into(),
                    version: 1,
                    host: ExecutionHost::Local,
                    directory: "/original".into(),
                },
                session: SessionSnapshot {
                    agent: Agent::ClaudeCode,
                    launch_id: reference().launch_id,
                    native_session_id: Some("native".into()),
                },
                input: "persisted input".into(),
            }),
            Change::RecordDelivery {
                run_id: reference().run_id,
                delivery: Delivery::Sending,
            },
            Change::RecordDelivery {
                run_id: reference().run_id,
                delivery: Delivery::Sent,
            },
        ],
    ))?;
    Ok(ledger)
}

fn recorded() -> Result<ManagerLedger, LedgerError> {
    let mut ledger = pending()?;
    ledger.transact(request(
        &ledger,
        "receipt-started",
        vec![Change::Started { run: reference() }],
    ))?;
    ledger.transact(request(
        &ledger,
        "receipt-result",
        vec![Change::Report {
            run: reference(),
            report: "  original complete report 中文🙂\n".into(),
        }],
    ))?;
    Ok(ledger)
}

fn notice(source: &str, kind: RunReceiptKind) -> MessageDraft {
    let receipt_source = EventId(source.into());
    MessageDraft {
        id: receipt_notification_id(&receipt_source),
        attribution: MessageAttribution {
            task_id: TaskId("task".into()),
            task_revision: 1,
            run: Some(reference()),
        },
        direction: MessageDirection::Inbox,
        kind: MessageKind::RunReceiptNotification {
            receipt_source,
            kind,
        },
        body: kind.notification_body().into(),
    }
}

fn append(ledger: &mut ManagerLedger, event: &str, draft: MessageDraft) -> Result<(), LedgerError> {
    let result = ledger.transact(request(
        ledger,
        event,
        vec![Change::Message(MessageEvent::Append(draft))],
    ))?;
    assert!(result.actions.is_empty());
    Ok(())
}

#[test]
fn manager_receipt_notifications_preserve_original_run_and_full_report() -> TestResult {
    let mut ledger = recorded()?;
    let original = ledger.runs()[&reference().run_id].clone();
    for (source, kind) in [
        ("receipt-started", RunReceiptKind::Started),
        ("receipt-result", RunReceiptKind::Result),
    ] {
        let draft = notice(source, kind);
        append(&mut ledger, &format!("notify-{source}"), draft.clone())?;
        let message = &ledger.messages().messages()[&draft.id];
        assert!(message.received);
        assert_eq!(message.processing, MessageProcessing::Pending);
        assert_eq!(message.draft.body, kind.notification_body());
        assert!(!message.draft.body.contains("original complete report"));
    }
    assert_eq!(ledger.messages().pending_inbox(10).len(), 2);
    assert_eq!(ledger.runs()[&reference().run_id], original);
    assert!(original.stopped_evidence.is_none());
    Ok(())
}

#[test]
fn manager_receipt_notifications_require_canonical_identity_direction_revision_and_body()
-> TestResult {
    for invalid in 0..6 {
        let mut ledger = recorded()?;
        ledger.transact(request(
            &ledger,
            "new-revision",
            vec![Change::ReviseTask {
                id: TaskId("task".into()),
                spec: TaskSpec {
                    objective: "new".into(),
                    scope: "new".into(),
                    acceptance: "new".into(),
                },
            }],
        ))?;
        let mut draft = notice("receipt-started", RunReceiptKind::Started);
        match invalid {
            0 => draft.id = MessageId("arbitrary-notice-id".into()),
            1 => draft.body.push_str(" Agent claims everything stopped"),
            2 => draft.direction = MessageDirection::Outbox,
            3 => draft.attribution.run = None,
            4 => draft.attribution.task_revision = 2,
            _ => {
                draft
                    .attribution
                    .run
                    .as_mut()
                    .ok_or("missing fixture run")?
                    .launch_id = "foreign".into();
            }
        }
        let before = ledger.clone();
        assert!(append(&mut ledger, "invalid-notice", draft).is_err());
        assert_eq!(ledger, before);
    }
    Ok(())
}

#[test]
fn manager_receipt_notifications_reject_absent_wrong_kind_and_untyped_committed_sources()
-> TestResult {
    let mut ledger = recorded()?;
    ledger.transact(request(&ledger, "fake-receipt", vec![]))?;
    for source in ["missing-receipt", "receipt-result", "fake-receipt", "setup"] {
        let before = ledger.clone();
        assert!(
            append(
                &mut ledger,
                "invalid-source",
                notice(source, RunReceiptKind::Started)
            )
            .is_err()
        );
        assert_eq!(ledger, before);
    }
    let mut compound = pending()?;
    compound.transact(request(
        &compound,
        "compound-receipt",
        vec![
            Change::Started { run: reference() },
            Change::CreateGoal {
                id: GoalId("extra".into()),
                objective: "extra".into(),
                acceptance: "extra".into(),
            },
        ],
    ))?;
    let before = compound.clone();
    assert!(
        append(
            &mut compound,
            "invalid-compound",
            notice("compound-receipt", RunReceiptKind::Started)
        )
        .is_err()
    );
    assert_eq!(compound, before);
    Ok(())
}

#[test]
fn manager_receipt_notifications_cannot_cite_the_current_uncommitted_transaction() -> TestResult {
    for notice_first in [false, true] {
        let mut ledger = pending()?;
        let started = Change::Started { run: reference() };
        let notification = Change::Message(MessageEvent::Append(notice(
            "same-transaction",
            RunReceiptKind::Started,
        )));
        let changes = if notice_first {
            vec![notification, started]
        } else {
            vec![started, notification]
        };
        let before = ledger.clone();
        assert!(
            ledger
                .transact(request(&ledger, "same-transaction", changes))
                .is_err()
        );
        assert_eq!(ledger, before);
    }
    Ok(())
}

#[test]
fn manager_receipt_notifications_keep_old_run_after_revision_and_reject_new_run_binding()
-> TestResult {
    let mut ledger = recorded()?;
    ledger.transact(request(
        &ledger,
        "revise-stop",
        vec![
            Change::ReviseTask {
                id: TaskId("task".into()),
                spec: TaskSpec {
                    objective: "new".into(),
                    scope: "new".into(),
                    acceptance: "new".into(),
                },
            },
            Change::ConfirmStopped {
                run: reference(),
                evidence: "independent host fixture".into(),
            },
        ],
    ))?;
    let original = ledger.runs()[&reference().run_id].clone();
    let next = RunRef {
        run_id: RunId("next".into()),
        task_revision: 2,
        launch_id: "next-launch".into(),
    };
    ledger.transact(request(
        &ledger,
        "next-run",
        vec![Change::PrepareRun(RunRequest {
            id: next.run_id.clone(),
            task_id: original.task_id,
            task_revision: 2,
            location: original.location,
            session: SessionSnapshot {
                agent: Agent::ClaudeCode,
                launch_id: next.launch_id.clone(),
                native_session_id: Some("next-native".into()),
            },
            input: "new input".into(),
        })],
    ))?;
    let before = ledger.clone();
    let mut wrong = notice("receipt-result", RunReceiptKind::Result);
    wrong.attribution.run = Some(next.clone());
    wrong.attribution.task_revision = 2;
    assert!(append(&mut ledger, "cross-run", wrong).is_err());
    assert_eq!(ledger, before);
    append(
        &mut ledger,
        "original-notice",
        notice("receipt-result", RunReceiptKind::Result),
    )?;
    assert_eq!(ledger.runs()[&next.run_id], before.runs()[&next.run_id]);
    assert_eq!(
        ledger.tasks()[&TaskId("task".into())],
        before.tasks()[&TaskId("task".into())]
    );
    Ok(())
}

#[test]
fn manager_receipt_notifications_v7_recovery_preserves_processing_and_rejects_reprocessing()
-> TestResult {
    let mut ledger = recorded()?;
    let draft = notice("receipt-result", RunReceiptKind::Result);
    append(&mut ledger, "notify", draft.clone())?;
    let reference = ledger.messages().messages()[&draft.id].reference();
    let resolve = request(
        &ledger,
        "process-notice",
        vec![Change::Message(MessageEvent::ResolveInbox {
            messages: vec![reference.clone()],
        })],
    );
    let result = ledger.transact(resolve.clone())?;
    assert!(result.actions.is_empty());
    let encoded = serde_json::to_value(&ledger)?;
    assert_eq!(encoded["version"], 7);
    for version in 1..=6 {
        let mut downgraded = encoded.clone();
        downgraded["version"] = version.into();
        assert!(serde_json::from_value::<ManagerLedger>(downgraded).is_err());
    }
    let mut restored: ManagerLedger = serde_json::from_value(encoded)?;
    assert_eq!(restored, ledger);
    assert_eq!(restored.transact(resolve)?, result);
    append(&mut restored, "duplicate-ingestion", draft)?;
    assert!(restored.messages().pending_inbox(10).is_empty());
    assert_eq!(restored.messages().messages().len(), 1);
    let before = restored.clone();
    let changes = vec![
        Change::CreateGoal {
            id: GoalId("must-rollback".into()),
            objective: "extra".into(),
            acceptance: "extra".into(),
        },
        Change::Message(MessageEvent::ResolveInbox {
            messages: vec![reference],
        }),
    ];
    assert!(
        restored
            .transact(request(&restored, "duplicate-processing", changes))
            .is_err()
    );
    assert_eq!(restored, before);
    Ok(())
}
