use super::*;
use crate::manager::{
    Agent, DecisionRequest, EventId, LocationSnapshot, ManagerLedger, OperationId, RunId, RunRef,
    RunRequest, SessionSnapshot, TaskId, TaskSpec,
};
type TestResult = Result<(), Box<dyn std::error::Error>>;

fn reference() -> RunRef {
    RunRef {
        run_id: RunId("run".into()),
        task_revision: 1,
        launch_id: "launch".into(),
    }
}
fn intent() -> ReceiptLocationIntent {
    ReceiptLocationIntent {
        manager_record_path: "/registry/manager-original.json".into(),
        root: LocalDirectoryIdentity {
            canonical_at_claim: "/receipts".into(),
            object: LocalDirectoryObject::Unix {
                device: 1,
                inode: 2,
            },
        },
        leaf_name: format!("run-{}", "a".repeat(64)),
    }
}
fn created() -> LocalDirectoryIdentity {
    LocalDirectoryIdentity {
        canonical_at_claim: format!("/receipts/{}", intent().leaf_name),
        object: LocalDirectoryObject::Unix {
            device: 1,
            inode: 3,
        },
    }
}
fn register_event() -> Change {
    Change::RegisterReceiptLocation {
        run: reference(),
        intent: intent(),
    }
}
fn begin() -> Change {
    Change::BeginNativeLaunch { run: reference() }
}
fn complete() -> Change {
    Change::ConfirmReceiptLocation {
        run: reference(),
        directory: created(),
    }
}
fn apply(ledger: &mut ManagerLedger, changes: Vec<Change>) -> Result<(), LedgerError> {
    let event = format!("event-{}", ledger.revision());
    ledger.transact(DecisionRequest {
        source_event: EventId(event.clone()),
        operation_id: OperationId(event),
        expected_revision: ledger.revision(),
        rationale: "synthetic location fixture".into(),
        changes,
    })?;
    Ok(())
}
fn fixture() -> Result<ManagerLedger, LedgerError> {
    let mut ledger = ManagerLedger::default();
    apply(
        &mut ledger,
        vec![
            Change::CreateTask {
                id: TaskId("task".into()),
                goal_id: None,
                project_id: "project".into(),
                spec: TaskSpec {
                    objective: "fixture".into(),
                    scope: "own files".into(),
                    acceptance: "tests".into(),
                },
            },
            Change::PrepareRun(RunRequest {
                id: reference().run_id,
                task_id: TaskId("task".into()),
                task_revision: 1,
                location: LocationSnapshot {
                    location_id: "local".into(),
                    version: 1,
                    host: ExecutionHost::Local,
                    directory: "/project".into(),
                },
                session: SessionSnapshot {
                    agent: Agent::ClaudeCode,
                    launch_id: "launch".into(),
                    native_session_id: Some("original".into()),
                },
                input: "saved input\n".into(),
            }),
        ],
    )?;
    Ok(ledger)
}
#[test]
fn manager_receipt_location_two_commits_recover_strict_v12_without_input_or_budget_counter()
-> TestResult {
    let mut ledger = fixture()?;
    apply(&mut ledger, vec![register_event(), begin()])?;
    let pending = ledger.clone();
    let run = &ledger.runs()[&reference().run_id];
    assert_eq!(
        run.receipt_location.as_ref().ok_or("location")?.created,
        None
    );
    assert!(run.native_launch_attempted && !run.started && run.native_input.is_none());
    let mut wire = serde_json::to_value(&ledger)?;
    assert_eq!(wire["version"], 12);
    for version in 1..=11 {
        wire["version"] = version.into();
        assert!(serde_json::from_value::<ManagerLedger>(wire.clone()).is_err());
    }
    apply(&mut ledger, vec![complete()])?;
    assert_eq!(ledger.revision(), pending.revision() + 1);
    let mut expected = pending.runs()[&reference().run_id].clone();
    expected
        .receipt_location
        .as_mut()
        .ok_or("location")?
        .created = Some(created());
    assert_eq!(ledger.runs()[&reference().run_id], expected);
    assert!(
        ledger
            .decisions()
            .values()
            .skip(1)
            .all(|r| r.actions.is_empty())
    );
    let encoded = serde_json::to_value(&ledger)?;
    assert_eq!(
        serde_json::from_value::<ManagerLedger>(encoded.clone())?,
        ledger
    );
    let before = ledger.clone();
    let replay = ledger.history().last().ok_or("history")?.clone();
    ledger.transact(replay)?;
    assert_eq!(ledger, before);
    for version in 1..=11 {
        let mut old = encoded.clone();
        old["version"] = version.into();
        assert!(serde_json::from_value::<ManagerLedger>(old).is_err());
    }
    Ok(())
}
#[test]
fn manager_receipt_location_registration_requires_unique_matching_later_begin() -> TestResult {
    let mut foreign = reference();
    foreign.launch_id = "foreign".into();
    for changes in [
        vec![register_event()],
        vec![begin(), register_event()],
        vec![register_event(), begin(), begin()],
        vec![register_event(), register_event(), begin()],
        vec![register_event(), begin(), complete()],
        vec![register_event(), Change::BeginNativeLaunch { run: foreign }],
        vec![
            register_event(),
            Change::RecordDelivery {
                run_id: reference().run_id,
                delivery: Delivery::Sending,
            },
        ],
    ] {
        let mut ledger = fixture()?;
        let before = ledger.clone();
        assert!(apply(&mut ledger, changes).is_err());
        assert_eq!(ledger, before);
    }
    Ok(())
}
#[test]
fn manager_receipt_location_never_backfills_legacy_or_replaces_completed_registration() -> TestResult
{
    let legacy = fixture()?;
    for version in 1..=11 {
        let mut wire = serde_json::to_value(&legacy)?;
        wire["version"] = version.into();
        let restored: ManagerLedger = serde_json::from_value(wire)?;
        assert!(
            restored.runs()[&reference().run_id]
                .receipt_location
                .is_none()
        );
    }
    let mut ledger = legacy;
    assert!(apply(&mut ledger, vec![complete()]).is_err());
    apply(&mut ledger, vec![begin()])?;
    assert!(apply(&mut ledger, vec![register_event(), begin()]).is_err());
    assert!(apply(&mut ledger, vec![complete()]).is_err());
    let mut ledger = fixture()?;
    apply(&mut ledger, vec![register_event(), begin()])?;
    apply(&mut ledger, vec![complete()])?;
    let before = ledger.clone();
    assert!(apply(&mut ledger, vec![complete()]).is_err());
    assert!(apply(&mut ledger, vec![register_event(), begin()]).is_err());
    assert_eq!(ledger, before);
    Ok(())
}
#[test]
fn manager_receipt_location_rejects_foreign_leaf_object_and_bad_shapes() -> TestResult {
    let mut invalid_intents = Vec::new();
    let mut item = intent();
    item.leaf_name = "../elsewhere".into();
    invalid_intents.push(item);
    let mut item = intent();
    item.manager_record_path = "relative.json".into();
    invalid_intents.push(item);
    let mut item = intent();
    item.manager_record_path = "/registry/../copy.json".into();
    invalid_intents.push(item);
    let mut item = intent();
    item.root.canonical_at_claim = "relative".into();
    invalid_intents.push(item);
    for intent in invalid_intents {
        let mut ledger = fixture()?;
        assert!(
            apply(
                &mut ledger,
                vec![
                    Change::RegisterReceiptLocation {
                        run: reference(),
                        intent
                    },
                    begin()
                ]
            )
            .is_err()
        );
    }
    let mut ledger = fixture()?;
    apply(&mut ledger, vec![register_event(), begin()])?;
    let before = ledger.clone();
    for directory in [
        intent().root,
        LocalDirectoryIdentity {
            canonical_at_claim: "/other/leaf".into(),
            ..created()
        },
        LocalDirectoryIdentity {
            object: LocalDirectoryObject::Unix {
                device: 2,
                inode: 3,
            },
            ..created()
        },
    ] {
        assert!(
            apply(
                &mut ledger,
                vec![Change::ConfirmReceiptLocation {
                    run: reference(),
                    directory
                }]
            )
            .is_err()
        );
        assert_eq!(ledger, before);
    }
    let mut wire = serde_json::to_value(&ledger)?;
    wire["decisions"][1]["changes"][0]["RegisterReceiptLocation"]["intent"]["extra"] = true.into();
    assert!(serde_json::from_value::<ManagerLedger>(wire).is_err());
    Ok(())
}
#[test]
fn manager_receipt_location_completion_keeps_original_run_after_task_revision() -> TestResult {
    let mut ledger = fixture()?;
    apply(&mut ledger, vec![register_event(), begin()])?;
    apply(
        &mut ledger,
        vec![Change::ReviseTask {
            id: TaskId("task".into()),
            spec: TaskSpec {
                objective: "new".into(),
                scope: "new".into(),
                acceptance: "new".into(),
            },
        }],
    )?;
    apply(&mut ledger, vec![complete()])?;
    assert_eq!(ledger.runs()[&reference().run_id].task_revision, 1);
    assert_eq!(ledger.tasks()[&TaskId("task".into())].revisions.len(), 2);
    Ok(())
}
