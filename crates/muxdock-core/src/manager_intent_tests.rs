use super::*;
use crate::manager::{
    DecisionRequest, EventId, GoalId, LocationSnapshot, OperationId, RunRef, SessionSnapshot,
    TaskId, TaskPhase, TaskSpec,
};
use crate::manager_directory::{LocalDirectoryIdentity, LocalDirectoryObject};
use crate::manager_dispatch::{ControlStamp, InputPhase, NativeInputEvent, NativeInputState};
use crate::manager_messages::{MessageAttribution, MessageDraft, MessageEvent, MessageId};
use crate::manager_observation::ClaudeTurnObservation;

type TestResult = Result<(), Box<dyn std::error::Error>>;
fn reference(id: &str, revision: u64) -> RunRef {
    RunRef {
        run_id: RunId(id.into()),
        task_revision: revision,
        launch_id: format!("launch-{id}"),
    }
}
fn request(id: &str, task: &str, revision: u64, uuid: u64) -> RunRequest {
    RunRequest {
        id: RunId(id.into()),
        task_id: TaskId(task.into()),
        task_revision: revision,
        location: LocationSnapshot {
            location_id: format!("location-{id}"),
            version: 1,
            host: ExecutionHost::Local,
            directory: format!("/original/{task}"),
        },
        session: SessionSnapshot {
            agent: Agent::ClaudeCode,
            launch_id: format!("launch-{id}"),
            native_session_id: Some(format!("00000000-0000-4000-8000-{uuid:012x}")),
        },
        input: format!("  immutable input for {id}\n"),
    }
}
fn apply(ledger: &mut ManagerLedger, event: &str, changes: Vec<Change>) -> Result<(), LedgerError> {
    ledger.transact(DecisionRequest {
        source_event: EventId(event.into()),
        operation_id: OperationId(event.into()),
        expected_revision: ledger.revision(),
        rationale: "fresh intent fixture".into(),
        changes,
    })?;
    Ok(())
}
fn fixture() -> Result<ManagerLedger, LedgerError> {
    let mut ledger = ManagerLedger::default();
    apply(
        &mut ledger,
        "tasks",
        ["a", "b"]
            .into_iter()
            .map(|id| Change::CreateTask {
                id: TaskId(id.into()),
                goal_id: None,
                project_id: format!("project-{id}"),
                spec: TaskSpec {
                    objective: "fixture".into(),
                    scope: "planned".into(),
                    acceptance: "checked".into(),
                },
            })
            .collect(),
    )?;
    Ok(ledger)
}
fn prepared() -> Result<ManagerLedger, LedgerError> {
    let mut ledger = fixture()?;
    apply(
        &mut ledger,
        "owned-prepare",
        vec![Change::PrepareOwnedLocalRun(request("run", "a", 1, 1))],
    )?;
    Ok(ledger)
}
fn retire() -> Change {
    Change::RetireUnattemptedRun {
        run: reference("run", 1),
    }
}
fn identity() -> LocalDirectoryIdentity {
    LocalDirectoryIdentity {
        canonical_at_claim: "/captured/original".into(),
        object: LocalDirectoryObject::Unix {
            device: 5,
            inode: 7,
        },
    }
}
fn bind() -> Change {
    Change::BindLocalDirectory {
        run: reference("run", 1),
        identity: identity(),
    }
}
fn launch() -> Change {
    Change::BeginNativeLaunch {
        run: reference("run", 1),
    }
}
fn control() -> ControlStamp {
    ControlStamp {
        controller_id: "owned-fixture-controller".into(),
        generation: 1,
    }
}
fn input(event: NativeInputEvent) -> Change {
    Change::NativeInput {
        run: reference("run", 1),
        event,
    }
}
fn begin() -> Change {
    input(NativeInputEvent::Begin {
        control: control(),
        readiness_evidence: "fixture editor".into(),
    })
}
fn message(direction: MessageDirection, kind: MessageKind) -> Change {
    Change::Message(MessageEvent::Append(MessageDraft {
        id: MessageId("message".into()),
        attribution: MessageAttribution {
            task_id: TaskId("a".into()),
            task_revision: 1,
            run: Some(reference("run", 1)),
        },
        direction,
        kind,
        body: "retained message".into(),
    }))
}

#[test]
fn manager_intent_fresh_unused_retirement_preserves_run_and_allows_only_explicit_replacement()
-> TestResult {
    let mut ledger = prepared()?;
    assert_eq!(
        ledger.runs()[&RunId("run".into())].origin,
        RunOrigin::OwnedFreshLocalClaude
    );
    apply(
        &mut ledger,
        "new-dependency-plan",
        vec![Change::ReviseTaskDependencies {
            task_id: TaskId("a".into()),
            expected_task_revision: 1,
            dependencies: vec![],
        }],
    )?;
    let original = ledger.runs()[&RunId("run".into())].clone();
    apply(&mut ledger, "retire", vec![retire()])?;
    let mut expected = original;
    expected.retired_by = Some(EventId("retire".into()));
    assert_eq!(ledger.runs()[&RunId("run".into())], expected);
    assert_eq!(ledger.runs().len(), 1);
    let task = &ledger.tasks()[&TaskId("a".into())];
    assert_eq!(task.phase, TaskPhase::Ready);
    assert_eq!(task.latest_run, Some(RunId("run".into())));
    assert!(
        ledger
            .decision(&EventId("retire".into()))
            .ok_or("missing decision")?
            .actions
            .is_empty()
    );
    apply(
        &mut ledger,
        "prepare-replacement",
        vec![Change::PrepareOwnedLocalRun(request("new", "a", 2, 2))],
    )?;
    assert_eq!(ledger.runs().len(), 2);
    assert_eq!(
        ledger.tasks()[&TaskId("a".into())].latest_run,
        Some(RunId("new".into()))
    );
    assert!(
        ledger.runs()[&RunId("run".into())]
            .stopped_evidence
            .is_none()
    );
    Ok(())
}

#[test]
fn manager_intent_every_attempt_observation_and_claim_blocks_retirement() -> TestResult {
    let ledger = prepared()?;
    let original = &ledger.runs()[&RunId("run".into())];
    for index in 0..9 {
        let mut run = original.clone();
        match index {
            0 => run.native_launch_attempted = true,
            1 => run.delivery = crate::manager::Delivery::Sending,
            2 => {
                run.native_input = Some(NativeInputState {
                    control: control(),
                    phase: InputPhase::Writing,
                    readiness_evidence: "recorded".into(),
                    consumption_evidence: None,
                    uncertainty: None,
                });
            }
            3 => {
                run.claude_turn = Some(ClaudeTurnObservation {
                    control: control(),
                    prompt: "recorded".into(),
                    stop_hook_active: None,
                });
            }
            4 => run.report = Some("recorded result".into()),
            5 => run.stopped_evidence = Some("recorded stop".into()),
            6 => run.local_directory = Some(identity()),
            7 => run.started = true,
            _ => run.delivery = crate::manager::Delivery::Sent,
        }
        assert!(
            validate_unattempted(&run, &RunId("run".into()), ledger.messages()).is_err(),
            "accepted used state {index}"
        );
    }
    Ok(())
}

#[test]
fn manager_intent_existing_inbox_cancel_and_delivery_ack_signals_block_retirement() -> TestResult {
    for mode in 0..4 {
        let mut ledger = prepared()?;
        let direction = if mode == 0 {
            MessageDirection::Inbox
        } else {
            MessageDirection::Outbox
        };
        let kind = if mode == 1 {
            MessageKind::CancelRequest
        } else {
            MessageKind::Question
        };
        apply(&mut ledger, "message", vec![message(direction, kind)])?;
        if mode >= 2 {
            let reference = ledger.messages().messages()[&MessageId("message".into())].reference();
            let mut changes = vec![Change::Message(MessageEvent::AcknowledgeReceipt(
                reference.clone(),
            ))];
            if mode == 3 {
                changes.push(Change::Message(MessageEvent::AcknowledgeProcessing(
                    reference,
                )));
            }
            apply(&mut ledger, "acknowledged", changes)?;
        }
        let before = ledger.clone();
        assert!(apply(&mut ledger, "retire", vec![retire()]).is_err());
        assert_eq!(ledger, before);
    }
    Ok(())
}

#[test]
fn manager_intent_retirement_and_new_external_signals_reject_both_transaction_orders() -> TestResult
{
    for mode in 0..4 {
        for first in [true, false] {
            let mut ledger = prepared()?;
            let signals = if mode < 2 {
                vec![message(
                    if mode == 0 {
                        MessageDirection::Inbox
                    } else {
                        MessageDirection::Outbox
                    },
                    if mode == 0 {
                        MessageKind::Question
                    } else {
                        MessageKind::CancelRequest
                    },
                )]
            } else {
                apply(
                    &mut ledger,
                    "pending-outbox",
                    vec![message(MessageDirection::Outbox, MessageKind::Question)],
                )?;
                let reference =
                    ledger.messages().messages()[&MessageId("message".into())].reference();
                let mut signals = vec![Change::Message(MessageEvent::AcknowledgeReceipt(
                    reference.clone(),
                ))];
                if mode == 3 {
                    signals.push(Change::Message(MessageEvent::AcknowledgeProcessing(
                        reference,
                    )));
                }
                signals
            };
            let before = ledger.clone();
            let mut changes = signals;
            if first {
                changes.insert(0, retire());
            } else {
                changes.push(retire());
            }
            assert!(apply(&mut ledger, "mixed-retirement", changes).is_err());
            assert_eq!(ledger, before);
        }
    }
    Ok(())
}

#[test]
fn manager_intent_pending_outbox_is_retained_but_retired_run_never_restarts() -> TestResult {
    let mut ledger = prepared()?;
    apply(
        &mut ledger,
        "outbox",
        vec![message(MessageDirection::Outbox, MessageKind::Question)],
    )?;
    apply(&mut ledger, "retire", vec![retire()])?;
    assert_eq!(ledger.messages().pending_outbox(10).len(), 1);
    for changes in [
        vec![bind(), launch()],
        vec![launch()],
        vec![begin()],
        vec![input(NativeInputEvent::BeginSubmit { control: control() })],
        vec![Change::RecordDelivery {
            run_id: RunId("run".into()),
            delivery: crate::manager::Delivery::Sending,
        }],
    ] {
        let before = ledger.clone();
        assert!(apply(&mut ledger, "blocked-old-start", changes).is_err());
        assert_eq!(ledger, before);
    }
    Ok(())
}

#[test]
fn manager_intent_duplicate_retirement_rolls_back_attached_action_and_replay_is_historical()
-> TestResult {
    let mut ledger = prepared()?;
    apply(&mut ledger, "retire", vec![retire()])?;
    let before = ledger.clone();
    let new_work = Change::CreateGoal {
        id: GoalId("new-work".into()),
        objective: "must roll back".into(),
        acceptance: "checks".into(),
    };
    assert!(
        apply(
            &mut ledger,
            "second-retirement",
            vec![new_work.clone(), retire()]
        )
        .is_err()
    );
    assert_eq!(ledger, before);
    let receipt = ledger.transact(DecisionRequest {
        source_event: EventId("retire".into()),
        operation_id: OperationId("changed-replay-op".into()),
        expected_revision: 0,
        rationale: "changed replay plan".into(),
        changes: vec![new_work],
    })?;
    assert!(receipt.actions.is_empty());
    assert_eq!(ledger, before);
    apply(
        &mut ledger,
        "owned-prepare",
        vec![Change::PrepareOwnedLocalRun(request("another", "b", 1, 2))],
    )?;
    assert_eq!(ledger, before);
    assert!(apply(&mut ledger, "replayed-prepare-is-not-start", vec![launch()]).is_err());
    Ok(())
}

#[test]
fn manager_intent_owned_origin_requires_actual_owned_launch_before_first_input() -> TestResult {
    let mut ledger = prepared()?;
    let before = ledger.clone();
    assert!(
        apply(
            &mut ledger,
            "existing-writer-attempt",
            vec![bind(), begin()]
        )
        .is_err()
    );
    assert!(apply(&mut ledger, "unclaimed-owned-launch", vec![launch()]).is_err());
    assert_eq!(ledger, before);
    apply(&mut ledger, "owned-launch-barrier", vec![bind(), launch()])?;
    let attempted = ledger.clone();
    assert!(apply(&mut ledger, "retire-after-barrier", vec![retire()]).is_err());
    assert_eq!(ledger, attempted);
    apply(&mut ledger, "input-after-owned-launch", vec![begin()])?;
    assert_eq!(
        ledger.runs()[&RunId("run".into())]
            .native_input
            .as_ref()
            .ok_or("missing input")?
            .phase,
        InputPhase::Writing
    );
    Ok(())
}

#[test]
fn manager_intent_start_or_stop_and_retire_cannot_publish_a_pure_released_intent() -> TestResult {
    for actions in [
        vec![bind(), launch()],
        vec![Change::ConfirmStopped {
            run: reference("run", 1),
            evidence: "not retirement".into(),
        }],
    ] {
        for first in [true, false] {
            let mut ledger = prepared()?;
            let before = ledger.clone();
            let mut changes = actions.clone();
            if first {
                changes.insert(0, retire());
            } else {
                changes.push(retire());
            }
            assert!(apply(&mut ledger, "mixed-start-stop-retire", changes).is_err());
            assert_eq!(ledger, before);
        }
    }
    Ok(())
}

#[test]
fn manager_intent_owned_prepare_rejects_wrong_host_agent_uuid_and_reused_identities() -> TestResult
{
    for mode in 0..5 {
        let mut ledger = fixture()?;
        let mut invalid = request("run", "a", 1, 1);
        match mode {
            0 => {
                invalid.location.host = ExecutionHost::Ssh {
                    host_id: "remote".into(),
                };
            }
            1 => invalid.session.agent = Agent::Codex,
            2 => invalid.session.native_session_id = None,
            3 => invalid.session.native_session_id = Some("not-a-uuid".into()),
            _ => {
                invalid.session.native_session_id =
                    Some("00000000-0000-5000-8000-000000000001".into());
            }
        }
        let before = ledger.clone();
        assert!(
            apply(
                &mut ledger,
                "bad-owned-shape",
                vec![Change::PrepareOwnedLocalRun(invalid)]
            )
            .is_err()
        );
        assert_eq!(ledger, before);
    }
    let mut ledger = prepared()?;
    apply(&mut ledger, "retire", vec![retire()])?;
    let before = ledger.clone();
    assert!(
        apply(
            &mut ledger,
            "reused-uuid",
            vec![Change::PrepareOwnedLocalRun(request("new", "a", 1, 1))]
        )
        .is_err()
    );
    let mut reused_launch = request("new", "a", 1, 2);
    reused_launch.session.launch_id = "launch-run".into();
    assert!(
        apply(
            &mut ledger,
            "reused-launch",
            vec![Change::PrepareOwnedLocalRun(reused_launch)]
        )
        .is_err()
    );
    assert_eq!(ledger, before);
    Ok(())
}

#[test]
fn manager_intent_legacy_v1_to_v9_empty_flags_are_unknown_and_cannot_be_backfilled() -> TestResult {
    let mut ledger = fixture()?;
    apply(
        &mut ledger,
        "legacy-prepare",
        vec![Change::PrepareRun(request("run", "a", 1, 1))],
    )?;
    let value = serde_json::to_value(&ledger)?;
    for version in 1..10 {
        let mut old = value.clone();
        old["version"] = version.into();
        let mut restored: ManagerLedger = serde_json::from_value(old)?;
        let before = restored.clone();
        assert_eq!(
            restored.runs()[&RunId("run".into())].origin,
            RunOrigin::LegacyUnknown
        );
        assert!(apply(&mut restored, "no-legacy-retirement", vec![retire()]).is_err());
        assert_eq!(restored, before);
    }
    let before = ledger.clone();
    apply(
        &mut ledger,
        "legacy-prepare",
        vec![Change::PrepareOwnedLocalRun(request("run", "a", 1, 1))],
    )?;
    assert_eq!(ledger, before);
    assert!(
        apply(
            &mut ledger,
            "no-origin-backfill",
            vec![Change::PrepareOwnedLocalRun(request("run", "a", 1, 2))]
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn manager_intent_v10_reopen_preserves_retirement_and_rejects_downgrades() -> TestResult {
    let mut ledger = prepared()?;
    apply(&mut ledger, "retire", vec![retire()])?;
    let value = serde_json::to_value(&ledger)?;
    assert_eq!(value["version"], 10);
    let mut restored: ManagerLedger = serde_json::from_value(value.clone())?;
    assert_eq!(restored, ledger);
    assert!(apply(&mut restored, "no-restart", vec![bind(), launch()]).is_err());
    for version in 1..10 {
        let mut old = value.clone();
        old["version"] = version.into();
        assert!(serde_json::from_value::<ManagerLedger>(old).is_err());
    }
    Ok(())
}

#[test]
fn manager_intent_later_inbox_fact_does_not_reactivate_or_erase_retirement() -> TestResult {
    let mut ledger = prepared()?;
    apply(&mut ledger, "retire", vec![retire()])?;
    apply(
        &mut ledger,
        "later-report-message",
        vec![message(MessageDirection::Inbox, MessageKind::Question)],
    )?;
    assert_eq!(ledger.messages().pending_inbox(10).len(), 1);
    let run = &ledger.runs()[&RunId("run".into())];
    assert_eq!(run.retired_by, Some(EventId("retire".into())));
    assert!(run.stopped_evidence.is_none() && !run.started);
    assert!(apply(&mut ledger, "no-reactivation", vec![bind(), launch()]).is_err());
    assert_eq!(
        serde_json::from_value::<ManagerLedger>(serde_json::to_value(&ledger)?)?,
        ledger
    );
    Ok(())
}
