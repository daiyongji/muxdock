//! New request entry composed with the existing controlled writer. All native
//! observations below are existing internal fixture facts, never model permits.
use super::*;
use crate::manager_decisions::ResolveRunRef;
use crate::manager_requests::{
    ManagerRequests, OutboxMessage, OutboxRequest, OutboxResult, RequestError,
};
use muxdock_core::manager::{Delivery, LedgerError, Run, TaskPhase};
use muxdock_core::manager_messages::{MessageKind, MessageProcessing};
use muxdock_core::manager_workspace::{ManagerWorkspace, WorkspaceError};

fn snapshot(f: &Fixture) -> Result<ManagerWorkspace, ManagerStoreError> {
    f.store.load(&f.target.manager_id)
}
fn original_run(f: &Fixture) -> Result<Run, ManagerStoreError> {
    Ok(snapshot(f)?.ledger().runs()[&f.target.run.run_id].clone())
}
fn port(f: &Fixture) -> Result<ManagerRequests, RequestError> {
    ManagerRequests::new(&f.store, f.target.manager_id.clone())
}
fn reference(f: &Fixture) -> ResolveRunRef {
    ResolveRunRef {
        run_id: f.target.run.run_id.clone(),
        task_revision: f.target.run.task_revision,
        launch_id: f.target.run.launch_id.clone(),
    }
}
fn request(
    f: &Fixture,
    id: &str,
    message: OutboxMessage,
) -> Result<OutboxRequest, ManagerStoreError> {
    let saved = snapshot(f)?;
    Ok(OutboxRequest {
        request_id: id.into(),
        expected_configuration_revision: saved.revision(),
        expected_ledger_revision: saved.ledger().revision(),
        message,
    })
}
fn follow_up(f: &Fixture, body: &str) -> OutboxMessage {
    OutboxMessage::FollowUp {
        task_id: TaskId("task".into()),
        task_revision: 1,
        run: Some(reference(f)),
        previous: None,
        body: body.into(),
    }
}
fn cancel(f: &Fixture, id: &str) -> Result<OutboxResult, Box<dyn std::error::Error>> {
    Ok(port(f)?.request(request(
        f,
        id,
        OutboxMessage::CancelRequest {
            run: reference(f),
            body: "Cancel this original Run when safe.".into(),
        },
    )?)?)
}
fn event(f: &Fixture, event: NativeInputEvent) -> Result<(), ManagerStoreError> {
    f.commit(vec![Change::NativeInput {
        run: f.target.run.clone(),
        event,
    }])
}
fn seed_writing(f: &Fixture, stamp: &ControlStamp) -> TestResult {
    let directory = VerifiedLocalDirectory::capture(Path::new(&f.binding.location.directory))?;
    let guard = DirectoryStartGuard::acquire(&f.store, &f.target.manager_id)?;
    let request = input_request(
        guard.manager(),
        &f.target,
        NativeInputEvent::Begin {
            control: stamp.clone(),
            readiness_evidence: "internal fixture saved Writing before a delayed completion".into(),
        },
        generate_catalog_id("fixture-write-start"),
    );
    drop(guard.commit_start(&f.target, &directory, request)?);
    Ok(())
}

#[test]
fn manager_request_dispatch_follow_up_saves_without_io_and_paste_uses_only_original_run_input()
-> TestResult {
    let input = "  original input\r\n\t中文\n";
    let f = Fixture::new(input)?;
    let (writer, trace) = TraceWriter::new(&f, Failure::None);
    let controller = ControlledInput::new(f.binding.clone(), writer);
    let stamp = controller.automatic_stamp()?;
    let before = original_run(&f)?;
    let body = "  follow-up body is queued, never appended to original input\n";
    let result = port(&f)?.request(request(&f, "follow-up", follow_up(&f, body))?)?;
    assert!(!result.historical && !result.delivery_attempted);
    assert_eq!(original_run(&f)?, before);
    assert!(bytes(&trace)?.is_empty());
    assert_eq!(controller.automatic_stamp()?, stamp);
    let saved = snapshot(&f)?;
    let message = &saved.ledger().messages().messages()[&result.message.id];
    assert_eq!(message.draft.body, body);
    assert_eq!(message.draft.kind, MessageKind::FollowUp { previous: None });
    assert!(!message.received && message.processing == MessageProcessing::Pending);
    assert_eq!(
        controller.paste(
            &f.store,
            &f.target,
            &stamp,
            "existing internal readiness",
            PLAIN
        )?,
        InputPhase::Written
    );
    assert_eq!(bytes(&trace)?, input.as_bytes());
    assert_eq!(original_run(&f)?.input, input);
    assert!(original_run(&f)?.stopped_evidence.is_none());
    Ok(())
}

#[test]
fn manager_request_dispatch_saved_cancel_blocks_launch_paste_and_legacy_sending_atomically()
-> TestResult {
    let f = Fixture::new("must not send")?;
    let (writer, trace) = TraceWriter::new(&f, Failure::None);
    let controller = ControlledInput::new(f.binding.clone(), writer);
    let stamp = controller.automatic_stamp()?;
    let result = cancel(&f, "cancel-before-start")?;
    assert!(!result.delivery_attempted);
    let before = snapshot(&f)?;
    let directory = VerifiedLocalDirectory::capture(Path::new(&f.binding.location.directory))?;
    let guard = DirectoryStartGuard::acquire(&f.store, &f.target.manager_id)?;
    let launch = DecisionRequest {
        source_event: EventId("blocked-launch".into()),
        operation_id: OperationId("blocked-launch".into()),
        expected_revision: guard.snapshot().ledger().revision(),
        rationale: "fixture would start only after this saved barrier".into(),
        changes: vec![Change::BeginNativeLaunch {
            run: f.target.run.clone(),
        }],
    };
    assert!(matches!(
        guard.commit_start(&f.target, &directory, launch),
        Err(DispatchError::Store(ManagerStoreError::Workspace(
            WorkspaceError::Ledger(LedgerError::Invalid(
                "native launch blocked by the original run cancellation request"
            ))
        )))
    ));
    assert!(matches!(
        controller.paste(
            &f.store,
            &f.target,
            &stamp,
            "existing internal readiness",
            PLAIN
        ),
        Err(DispatchError::Store(ManagerStoreError::Workspace(
            WorkspaceError::Ledger(LedgerError::Invalid(
                "new native input blocked by the original run cancellation request"
            ))
        )))
    ));
    assert!(matches!(
        f.commit(vec![Change::RecordDelivery {
            run_id: f.target.run.run_id.clone(),
            delivery: Delivery::Sending
        }]),
        Err(ManagerStoreError::Workspace(WorkspaceError::Ledger(
            LedgerError::Invalid("sending blocked by the original run cancellation request")
        )))
    ));
    assert_eq!(snapshot(&f)?, before);
    assert!(bytes(&trace)?.is_empty());
    assert_eq!(controller.automatic_stamp()?, stamp);
    let run = original_run(&f)?;
    assert!(
        run.local_directory.is_none()
            && !run.native_launch_attempted
            && run.native_input.is_none()
            && run.stopped_evidence.is_none()
    );
    Ok(())
}

#[test]
fn manager_request_dispatch_cancel_after_written_allows_consumption_but_blocks_submit() -> TestResult
{
    let f = Fixture::new("exact original input")?;
    let (writer, trace) = TraceWriter::new(&f, Failure::None);
    let controller = ControlledInput::new(f.binding.clone(), writer);
    let stamp = controller.automatic_stamp()?;
    controller.paste(
        &f.store,
        &f.target,
        &stamp,
        "existing internal readiness",
        PLAIN,
    )?;
    let before = original_run(&f)?;
    cancel(&f, "cancel-after-paste")?;
    assert_eq!(original_run(&f)?, before);
    controller.confirm_consumed(
        &f.store,
        &f.target,
        &stamp,
        "existing fixture independently observes consumption",
    )?;
    assert_eq!(f.phase()?, Some(InputPhase::Consumed));
    assert!(matches!(
        controller.submit(&f.store, &f.target, &stamp, || Ok(vec![b'\r'])),
        Err(DispatchError::Store(ManagerStoreError::Workspace(
            WorkspaceError::Ledger(LedgerError::Invalid(
                "new native input blocked by the original run cancellation request"
            ))
        )))
    ));
    assert_eq!(bytes(&trace)?, b"exact original input");
    assert_eq!(original_run(&f)?.local_directory, before.local_directory);
    assert!(original_run(&f)?.stopped_evidence.is_none());
    Ok(())
}

#[test]
fn manager_request_dispatch_writer_lock_returns_busy_without_recording_or_queuing_cancel()
-> TestResult {
    let f = Fixture::new("held actual writer")?;
    let pending = request(
        &f,
        "held-cancel",
        OutboxMessage::CancelRequest {
            run: reference(&f),
            body: "cancel after writer finishes".into(),
        },
    )?;
    let endpoint = port(&f)?;
    let observed = Arc::new(TraceMutex::new(None));
    let result_slot = Arc::clone(&observed);
    let attempted = pending.clone();
    let (mut writer, trace) = TraceWriter::new(&f, Failure::None);
    writer.after_write = Some(Box::new(move || {
        let result = endpoint.request(attempted.clone()).map(|_| ());
        *result_slot
            .lock()
            .map_err(|_| io::Error::other("request result poisoned"))? = Some(result);
        Ok(())
    }));
    let controller = ControlledInput::new(f.binding.clone(), writer);
    let stamp = controller.automatic_stamp()?;
    assert_eq!(
        controller.paste(
            &f.store,
            &f.target,
            &stamp,
            "existing internal readiness",
            PLAIN
        )?,
        InputPhase::Written
    );
    assert_eq!(
        *observed.lock().map_err(|_| "request result poisoned")?,
        Some(Err(RequestError::Busy))
    );
    assert!(snapshot(&f)?.ledger().messages().messages().is_empty());
    assert_eq!(
        trace.lock().map_err(|_| "trace poisoned")?.phases,
        vec![InputPhase::Writing]
    );
    assert_eq!(bytes(&trace)?, b"held actual writer");
    let endpoint = port(&f)?;
    assert!(matches!(
        endpoint.request(pending),
        Err(RequestError::StaleLedger)
    ));
    assert!(snapshot(&f)?.ledger().messages().messages().is_empty());
    let saved = endpoint.request(request(
        &f,
        "held-cancel",
        OutboxMessage::CancelRequest {
            run: reference(&f),
            body: "cancel after writer finishes".into(),
        },
    )?)?;
    assert!(!saved.historical && !saved.delivery_attempted);
    assert!(
        snapshot(&f)?
            .ledger()
            .messages()
            .has_cancellation(&f.target.run.run_id)
    );
    assert_eq!(f.phase()?, Some(InputPhase::Written));
    assert_eq!(bytes(&trace)?, b"held actual writer");
    assert_eq!(controller.automatic_stamp()?, stamp);
    Ok(())
}

#[test]
fn manager_request_dispatch_cancel_keeps_independent_completion_events_recordable() -> TestResult {
    for phase in [
        InputPhase::Written,
        InputPhase::Consumed,
        InputPhase::Submitted,
        InputPhase::Uncertain,
    ] {
        let f = Fixture::new("delayed completion original input")?;
        let (writer, trace) = TraceWriter::new(&f, Failure::None);
        let controller = ControlledInput::new(f.binding.clone(), writer);
        let stamp = controller.automatic_stamp()?;
        // Existing trusted-host fixture facts model a delayed completion. No
        // real write/consume/submit observation or new production permit is claimed.
        seed_writing(&f, &stamp)?;
        if phase != InputPhase::Written {
            event(
                &f,
                NativeInputEvent::Written {
                    control: stamp.clone(),
                },
            )?;
        }
        if phase == InputPhase::Submitted {
            event(
                &f,
                NativeInputEvent::Consumed {
                    control: stamp.clone(),
                    evidence: "existing internal consumption fixture".into(),
                },
            )?;
            event(
                &f,
                NativeInputEvent::BeginSubmit {
                    control: stamp.clone(),
                },
            )?;
        }
        let before = original_run(&f)?;
        cancel(&f, "cancel-before-completion")?;
        assert_eq!(original_run(&f)?, before);
        let completion = match phase {
            InputPhase::Written => NativeInputEvent::Written {
                control: stamp.clone(),
            },
            InputPhase::Consumed => NativeInputEvent::Consumed {
                control: stamp.clone(),
                evidence: "delayed independent fixture consumption".into(),
            },
            InputPhase::Submitted => NativeInputEvent::Submitted {
                control: stamp.clone(),
            },
            _ => NativeInputEvent::Uncertain {
                reason: "late independent transport uncertainty".into(),
            },
        };
        event(&f, completion)?;
        assert_eq!(f.phase()?, Some(phase));
        assert!(
            controller
                .paste(&f.store, &f.target, &stamp, "no retry", PLAIN)
                .is_err()
        );
        assert!(
            controller
                .submit(&f.store, &f.target, &stamp, || Ok(vec![b'\r']))
                .is_err()
        );
        assert!(bytes(&trace)?.is_empty());
        let after = original_run(&f)?;
        assert_eq!(after.input, before.input);
        assert_eq!(after.local_directory, before.local_directory);
        assert!(after.stopped_evidence.is_none() && !after.started);
        assert_ne!(
            snapshot(&f)?.ledger().tasks()[&TaskId("task".into())].phase,
            TaskPhase::Accepted
        );
    }
    Ok(())
}

#[test]
fn manager_request_dispatch_uncertainty_and_request_replay_never_resend_or_release_claim()
-> TestResult {
    let f = Fixture::new("uncertain original input")?;
    let (writer, trace) = TraceWriter::new(&f, Failure::Partial);
    let controller = ControlledInput::new(f.binding.clone(), writer);
    let stamp = controller.automatic_stamp()?;
    assert!(matches!(
        controller.paste(
            &f.store,
            &f.target,
            &stamp,
            "existing internal readiness",
            PLAIN
        ),
        Err(DispatchError::Uncertain(_))
    ));
    assert_eq!(f.phase()?, Some(InputPhase::Uncertain));
    let original = original_run(&f)?;
    let sent = bytes(&trace)?;
    assert_eq!(sent, b"unc");
    let follow = request(
        &f,
        "uncertain-follow",
        follow_up(&f, "queued follow-up after uncertain write"),
    )?;
    port(&f)?.request(follow.clone())?;
    cancel(&f, "uncertain-cancel")?;
    let replay = port(&f)?.request(follow)?;
    assert!(replay.historical && !replay.delivery_attempted);
    assert_eq!(original_run(&f)?, original);
    assert!(
        controller
            .paste(&f.store, &f.target, &stamp, "no retry", PLAIN)
            .is_err()
    );
    assert!(
        controller
            .submit(&f.store, &f.target, &stamp, || Ok(vec![b'\r']))
            .is_err()
    );
    let (writer, reopened_bytes) = TraceWriter::new(&f, Failure::None);
    let reopened = ControlledInput::new(f.binding.clone(), writer);
    let fresh = reopened.automatic_stamp()?;
    assert!(
        reopened
            .paste(
                &f.store,
                &f.target,
                &fresh,
                "reopen is not permission",
                PLAIN
            )
            .is_err()
    );
    assert!(
        reopened
            .submit(&f.store, &f.target, &fresh, || Ok(vec![b'\r']))
            .is_err()
    );
    assert_eq!(bytes(&trace)?, sent);
    assert!(bytes(&reopened_bytes)?.is_empty());
    f.commit(vec![Change::Report {
        run: f.target.run.clone(),
        report: "late original receipt, not stopped".into(),
    }])?;
    assert!(
        f.commit(vec![Change::PrepareRun(RunRequest {
            id: RunId("must-not-replace-occupied-run".into()),
            task_id: TaskId("task".into()),
            task_revision: 1,
            location: f.binding.location.clone(),
            session: f.binding.session.clone(),
            input: "new execution is not authorized by the request".into(),
        })])
        .is_err()
    );
    let after = original_run(&f)?;
    assert_eq!(after.local_directory, original.local_directory);
    assert!(after.stopped_evidence.is_none());
    assert_eq!(
        after.native_input.map(|input| input.phase),
        Some(InputPhase::Uncertain)
    );
    assert_eq!(controller.automatic_stamp()?, stamp);
    Ok(())
}

#[test]
fn manager_request_dispatch_requests_never_take_human_control_or_advance_generation() -> TestResult
{
    let f = Fixture::new("human-owned original input")?;
    let (writer, trace) = TraceWriter::new(&f, Failure::None);
    let controller = ControlledInput::new(f.binding.clone(), writer);
    let old = controller.automatic_stamp()?;
    controller.take_over()?;
    assert!(controller.automatic_stamp().is_err());
    port(&f)?.request(request(
        &f,
        "human-follow",
        follow_up(&f, "a saved follow-up does not reclaim control"),
    )?)?;
    assert!(controller.automatic_stamp().is_err());
    cancel(&f, "human-cancel")?;
    assert!(controller.automatic_stamp().is_err());
    assert!(
        controller
            .paste(&f.store, &f.target, &old, "old generation", PLAIN)
            .is_err()
    );
    let returned =
        controller.reclaim_after_verification("existing host fixture returns human control")?;
    assert_eq!(returned.controller_id, old.controller_id);
    assert_eq!(returned.generation, old.generation + 2); // takeover + host return only
    assert!(
        controller
            .paste(&f.store, &f.target, &returned, "cancel still blocks", PLAIN)
            .is_err()
    );
    assert!(bytes(&trace)?.is_empty());
    let run = original_run(&f)?;
    assert_eq!(run.input, "human-owned original input");
    assert!(
        run.native_input.is_none()
            && !run.native_launch_attempted
            && run.stopped_evidence.is_none()
    );
    Ok(())
}
