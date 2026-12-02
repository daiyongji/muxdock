use super::*;
use crate::manager_dispatch::{ControlStamp, InputPhase, NativeInputEvent};

fn cancellation() -> MessageDraft {
    let mut message = draft("cancel", MessageDirection::Outbox);
    message.kind = MessageKind::CancelRequest;
    message.body = "Please stop this original execution; receipt is not cessation.".into();
    message
}

fn run_ref() -> RunRef {
    RunRef {
        run_id: RunId("run".into()),
        task_revision: 1,
        launch_id: "launch".into(),
    }
}

fn control() -> ControlStamp {
    ControlStamp {
        controller_id: "owned-controller".into(),
        generation: 1,
    }
}

fn input(event: NativeInputEvent) -> Change {
    Change::NativeInput {
        run: run_ref(),
        event,
    }
}

fn begin() -> Change {
    input(NativeInputEvent::Begin {
        control: control(),
        readiness_evidence: "independent fixture observation".into(),
    })
}

fn consumed() -> Vec<Change> {
    vec![
        begin(),
        input(NativeInputEvent::Written { control: control() }),
        input(NativeInputEvent::Consumed {
            control: control(),
            evidence: "exact fixture input".into(),
        }),
    ]
}

#[test]
fn manager_cancellation_reopens_as_v6_and_blocks_every_new_input_start() -> TestResult {
    let mut ledger = fixture()?;
    let original = cancellation();
    append(&mut ledger, original.clone())?;
    apply(
        &mut ledger,
        "ingestion-retry",
        MessageEvent::Append(original),
    )?;
    let encoded = serde_json::to_value(&ledger)?;
    assert_eq!(encoded["version"], 6);
    let mut restored: ManagerLedger = serde_json::from_value(encoded.clone())?;
    assert!(restored.messages().has_cancellation(&run_ref().run_id));
    for version in 1..6 {
        let mut old = encoded.clone();
        old["version"] = version.into();
        assert!(serde_json::from_value::<ManagerLedger>(old).is_err());
    }
    for start in [
        Change::BeginNativeLaunch { run: run_ref() },
        begin(),
        Change::RecordDelivery {
            run_id: run_ref().run_id,
            delivery: Delivery::Sending,
        },
    ] {
        let before = restored.clone();
        assert!(
            restored
                .transact(request(&restored, "blocked-start", vec![start]))
                .is_err()
        );
        assert_eq!(restored, before);
    }
    let mut duplicate = cancellation();
    duplicate.id = MessageId("second-cancel".into());
    assert!(append(&mut restored, duplicate).is_err());
    assert!(!restored.runs()[&run_ref().run_id].native_launch_attempted);
    Ok(())
}

#[test]
fn manager_cancellation_allows_late_written_consumed_and_original_receipts_but_not_submit()
-> TestResult {
    let mut ledger = fixture()?;
    ledger.transact(request(&ledger, "writing", vec![begin()]))?;
    append(&mut ledger, cancellation())?;
    ledger.transact(request(
        &ledger,
        "completed-write",
        vec![
            input(NativeInputEvent::Written { control: control() }),
            input(NativeInputEvent::Consumed {
                control: control(),
                evidence: "late exact observation".into(),
            }),
        ],
    ))?;
    let before = ledger.clone();
    assert!(
        ledger
            .transact(request(
                &ledger,
                "blocked-submit",
                vec![input(NativeInputEvent::BeginSubmit { control: control() })]
            ))
            .is_err()
    );
    assert_eq!(ledger, before);
    ledger.transact(request(
        &ledger,
        "late-reports",
        vec![
            Change::Started { run: run_ref() },
            Change::Report {
                run: run_ref(),
                report: "original work report".into(),
            },
        ],
    ))?;
    let run = &ledger.runs()[&run_ref().run_id];
    assert_eq!(
        run.native_input.as_ref().ok_or("missing input")?.phase,
        InputPhase::Consumed
    );
    assert!(run.started && run.report.is_some() && run.stopped_evidence.is_none());
    assert_ne!(
        ledger.tasks()[&TaskId("task".into())].phase,
        TaskPhase::Accepted
    );
    Ok(())
}

#[test]
fn manager_cancellation_does_not_discard_submission_completion_or_uncertainty() -> TestResult {
    for completion in [
        NativeInputEvent::Submitted { control: control() },
        NativeInputEvent::Uncertain {
            reason: "completion unknown".into(),
        },
    ] {
        let mut ledger = fixture()?;
        let mut stages = consumed();
        stages.push(input(NativeInputEvent::BeginSubmit { control: control() }));
        ledger.transact(request(&ledger, "before-cancel", stages))?;
        append(&mut ledger, cancellation())?;
        ledger.transact(request(&ledger, "completion", vec![input(completion)]))?;
        assert!(ledger.messages().has_cancellation(&run_ref().run_id));
        assert!(ledger.runs()[&run_ref().run_id].stopped_evidence.is_none());
        ledger.validate()?;
    }
    Ok(())
}

#[test]
fn manager_cancellation_reply_and_processing_never_release_barrier_or_confirm_stop() -> TestResult {
    let mut ledger = fixture()?;
    let cancel = append(&mut ledger, cancellation())?;
    let mut reply = draft("cancel-reply", MessageDirection::Inbox);
    reply.kind = MessageKind::CancellationReply {
        request: cancel.id.clone(),
        outcome: CancellationOutcome::Acknowledged,
    };
    append(&mut ledger, reply)?;
    let status = ledger
        .messages()
        .cancellation_status(&run_ref().run_id)
        .ok_or("no cancel")?;
    assert!(!status.received);
    assert_eq!(status.processing, MessageProcessing::Pending);
    assert_eq!(
        status.response.ok_or("no reply")?.1,
        CancellationOutcome::Acknowledged
    );
    apply(
        &mut ledger,
        "cancel-received",
        MessageEvent::AcknowledgeReceipt(cancel.clone()),
    )?;
    apply(
        &mut ledger,
        "cancel-processed",
        MessageEvent::AcknowledgeProcessing(cancel),
    )?;
    let status = ledger
        .messages()
        .cancellation_status(&run_ref().run_id)
        .ok_or("no cancel")?;
    assert!(status.received);
    assert!(matches!(
        status.processing,
        MessageProcessing::Acknowledged { .. }
    ));
    assert!(ledger.messages().has_cancellation(&run_ref().run_id));
    assert!(ledger.runs()[&run_ref().run_id].stopped_evidence.is_none());
    assert!(ledger.runs()[&run_ref().run_id].native_input.is_none());
    Ok(())
}

#[test]
fn manager_cancellation_and_input_start_in_one_transaction_fail_in_both_orders() -> TestResult {
    for kind in 0..4 {
        for cancel_first in [false, true] {
            let mut ledger = fixture()?;
            if kind == 3 {
                ledger.transact(request(&ledger, "consumed", consumed()))?;
            }
            let start = match kind {
                0 => Change::BeginNativeLaunch { run: run_ref() },
                1 => begin(),
                2 => Change::RecordDelivery {
                    run_id: run_ref().run_id,
                    delivery: Delivery::Sending,
                },
                _ => input(NativeInputEvent::BeginSubmit { control: control() }),
            };
            let cancel = Change::Message(MessageEvent::Append(cancellation()));
            let changes = if cancel_first {
                vec![cancel, start]
            } else {
                vec![start, cancel]
            };
            let before = ledger.clone();
            assert_eq!(
                ledger.transact(request(&ledger, "ambiguous", changes)),
                Err(LedgerError::Invalid(
                    "one decision cannot cancel a run and begin its execution or input"
                ))
            );
            assert_eq!(ledger, before);
        }
    }
    Ok(())
}

#[test]
fn manager_cancellation_retains_original_revision_and_does_not_bind_a_later_run() -> TestResult {
    let mut ledger = fixture()?;
    ledger.transact(request(
        &ledger,
        "revision",
        vec![Change::ReviseTask {
            id: TaskId("task".into()),
            spec: TaskSpec {
                objective: "new".into(),
                scope: "new scope".into(),
                acceptance: "new checks".into(),
            },
        }],
    ))?;
    let mut wrong = cancellation();
    wrong.attribution.task_revision = 2;
    assert!(append(&mut ledger, wrong).is_err());
    append(&mut ledger, cancellation())?;
    ledger.transact(request(
        &ledger,
        "independent-stop",
        vec![Change::ConfirmStopped {
            run: run_ref(),
            evidence: "independent host fixture cessation".into(),
        }],
    ))?;
    let original = ledger.runs()[&run_ref().run_id].clone();
    let next = RunRef {
        run_id: RunId("next".into()),
        task_revision: 2,
        launch_id: "next-launch".into(),
    };
    ledger.transact(request(
        &ledger,
        "explicit-next",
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
            input: "new committed input".into(),
        })],
    ))?;
    assert!(ledger.messages().has_cancellation(&run_ref().run_id));
    assert!(!ledger.messages().has_cancellation(&next.run_id));
    ledger.transact(request(
        &ledger,
        "launch-next",
        vec![Change::BeginNativeLaunch { run: next }],
    ))?;
    Ok(())
}

#[test]
fn manager_cancellation_cannot_be_inbound_unbound_or_attached_to_another_message_kind() -> TestResult
{
    for unbound in [false, true] {
        let mut ledger = fixture()?;
        let mut invalid = cancellation();
        if unbound {
            invalid.attribution.run = None;
        } else {
            invalid.direction = MessageDirection::Inbox;
        }
        let before = ledger.clone();
        assert!(append(&mut ledger, invalid).is_err());
        assert_eq!(ledger, before);
    }
    let mut ledger = fixture()?;
    let question = append(&mut ledger, draft("question", MessageDirection::Outbox))?;
    let mut invalid = draft("reply", MessageDirection::Inbox);
    invalid.kind = MessageKind::CancellationReply {
        request: question.id,
        outcome: CancellationOutcome::Acknowledged,
    };
    assert!(append(&mut ledger, invalid).is_err());
    ledger.transact(request(
        &ledger,
        "host-stop",
        vec![Change::ConfirmStopped {
            run: run_ref(),
            evidence: "independent host fixture".into(),
        }],
    ))?;
    assert!(append(&mut ledger, cancellation()).is_err());
    Ok(())
}

#[test]
fn manager_cancellation_cannot_prepare_a_new_run_and_cancel_it_in_the_same_decision() -> TestResult
{
    for cancel_first in [false, true] {
        let template = fixture()?;
        let original = template.runs()[&run_ref().run_id].clone();
        let mut ledger = ManagerLedger::default();
        ledger.transact(request(
            &ledger,
            "task",
            vec![Change::CreateTask {
                id: original.task_id.clone(),
                goal_id: None,
                project_id: "project".into(),
                spec: template.tasks()[&original.task_id].revisions[0].clone(),
            }],
        ))?;
        let prepare = Change::PrepareRun(RunRequest {
            id: run_ref().run_id,
            task_id: original.task_id,
            task_revision: 1,
            location: original.location,
            session: original.session,
            input: original.input,
        });
        let cancel = Change::Message(MessageEvent::Append(cancellation()));
        let changes = if cancel_first {
            vec![cancel, prepare]
        } else {
            vec![prepare, cancel]
        };
        let before = ledger.clone();
        assert_eq!(
            ledger.transact(request(&ledger, "ambiguous-prepare", changes)),
            Err(LedgerError::Invalid(
                "one decision cannot cancel a run and begin its execution or input"
            ))
        );
        assert_eq!(ledger, before);
    }
    Ok(())
}
