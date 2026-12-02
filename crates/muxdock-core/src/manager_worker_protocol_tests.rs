use super::*;
use crate::manager::{
    Agent, Change, DecisionRequest, EventId, ExecutionHost, LocationSnapshot, ManagerLedger,
    OperationId, RunId, RunRef, SessionSnapshot, TaskId,
};
use crate::manager_directory::{LocalDirectoryIdentity, LocalDirectoryObject};
use crate::manager_dispatch::{ControlStamp, NativeInputEvent};
use crate::manager_receipt_location::ReceiptLocationIntent;
type TestResult = Result<(), Box<dyn std::error::Error>>;
fn spec() -> TaskSpec {
    TaskSpec {
        objective: "original".into(),
        scope: "own files".into(),
        acceptance: "independent checks".into(),
    }
}
fn reference() -> RunRef {
    RunRef {
        run_id: RunId("run".into()),
        task_revision: 1,
        launch_id: "launch".into(),
    }
}
fn request() -> RunRequest {
    RunRequest {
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
            native_session_id: Some("00000000-0000-4000-8000-000000000001".into()),
        },
        input: "platform-rendered complete packet\n".into(),
    }
}
fn protocol() -> Result<WorkerReceiptProtocol, Box<dyn std::error::Error>> {
    Ok(WorkerReceiptProtocol {
        version: 1,
        manager_id: ManagerId::new("manager-fixture".into())?,
        manager_record_path: "/registry/manager-fixture.json".into(),
        receipt_root: "/receipts".into(),
        receipt_leaf: format!("run-{}", "a".repeat(64)),
        task_spec: spec(),
        user_input: "exact input\n".into(),
    })
}
fn apply(ledger: &mut ManagerLedger, changes: Vec<Change>) -> Result<(), LedgerError> {
    let source = format!("event-{}", ledger.revision());
    ledger.transact(DecisionRequest {
        source_event: EventId(source.clone()),
        operation_id: OperationId(source),
        expected_revision: ledger.revision(),
        rationale: "synthetic protocol fixture".into(),
        changes,
    })?;
    Ok(())
}
fn fixture() -> Result<ManagerLedger, LedgerError> {
    let mut ledger = ManagerLedger::default();
    apply(
        &mut ledger,
        vec![Change::CreateTask {
            id: TaskId("task".into()),
            goal_id: None,
            project_id: "project".into(),
            spec: spec(),
        }],
    )?;
    Ok(ledger)
}
fn prepared() -> Result<ManagerLedger, Box<dyn std::error::Error>> {
    let mut ledger = fixture()?;
    apply(
        &mut ledger,
        vec![Change::PrepareReceiptAwareLocalRun {
            request: request(),
            protocol: protocol()?,
        }],
    )?;
    Ok(ledger)
}
fn identity(path: String, inode: u64) -> LocalDirectoryIdentity {
    LocalDirectoryIdentity {
        canonical_at_claim: path,
        object: LocalDirectoryObject::Unix { device: 1, inode },
    }
}
fn start() -> Result<Vec<Change>, Box<dyn std::error::Error>> {
    let protocol = protocol()?;
    Ok(vec![
        Change::BindLocalDirectory {
            run: reference(),
            identity: identity("/project".into(), 1),
        },
        Change::RegisterReceiptLocation {
            run: reference(),
            intent: ReceiptLocationIntent {
                manager_record_path: protocol.manager_record_path,
                root: identity(protocol.receipt_root, 2),
                leaf_name: protocol.receipt_leaf,
            },
        },
        Change::BeginNativeLaunch { run: reference() },
    ])
}

#[test]
fn manager_worker_protocol_v13_restores_without_inventing_native_state_or_old_protocol()
-> TestResult {
    let ledger = prepared()?;
    let run = &ledger.runs()[&reference().run_id];
    assert_eq!(run.worker_protocol, Some(protocol()?));
    assert!(
        run.receipt_location.is_none()
            && run.local_directory.is_none()
            && !run.native_launch_attempted
    );
    assert!(run.native_input.is_none() && !run.started && run.stopped_evidence.is_none());
    let wire = serde_json::to_value(&ledger)?;
    assert_eq!(wire["version"], 13);
    assert_eq!(
        serde_json::from_value::<ManagerLedger>(wire.clone())?,
        ledger
    );
    for version in 1..=12 {
        let mut old = wire.clone();
        old["version"] = version.into();
        assert!(serde_json::from_value::<ManagerLedger>(old).is_err());
    }
    let mut legacy = fixture()?;
    apply(&mut legacy, vec![Change::PrepareOwnedLocalRun(request())])?;
    for version in 10..=12 {
        let mut old = serde_json::to_value(&legacy)?;
        old["version"] = version.into();
        let read: ManagerLedger = serde_json::from_value(old)?;
        assert!(read.runs()[&reference().run_id].worker_protocol.is_none());
    }
    Ok(())
}

#[test]
fn manager_worker_protocol_rejects_invalid_version_spec_paths_and_replay_keeps_original()
-> TestResult {
    for case in 0..6 {
        let mut bad = protocol()?;
        match case {
            0 => bad.version = 2,
            1 => bad.task_spec.scope = "different".into(),
            2 => bad.receipt_root = "relative".into(),
            3 => bad.receipt_leaf = "../outside".into(),
            4 => bad.manager_record_path = "/registry/../other.json".into(),
            _ => bad.user_input = " \n".into(),
        }
        let mut ledger = fixture()?;
        let before = ledger.clone();
        assert!(
            apply(
                &mut ledger,
                vec![Change::PrepareReceiptAwareLocalRun {
                    request: request(),
                    protocol: bad
                }]
            )
            .is_err()
        );
        assert_eq!(ledger, before);
    }
    let mut ledger = prepared()?;
    let before = ledger.clone();
    let mut replay = ledger.history().last().ok_or("history")?.clone();
    replay.expected_revision = 0;
    replay.changes.clear();
    ledger.transact(replay)?;
    assert_eq!(ledger, before);
    Ok(())
}

#[test]
fn manager_worker_protocol_requires_matching_registration_and_separate_creation_before_writing()
-> TestResult {
    let mut ledger = prepared()?;
    let before = ledger.clone();
    let mut bare = start()?;
    bare.remove(1);
    assert!(apply(&mut ledger, bare).is_err());
    assert_eq!(ledger, before);
    for case in 0..3 {
        let mut wrong = start()?;
        if let Change::RegisterReceiptLocation { intent, .. } = &mut wrong[1] {
            match case {
                0 => intent.manager_record_path = "/copy/manager-fixture.json".into(),
                1 => intent.root.canonical_at_claim = "/other".into(),
                _ => intent.leaf_name = format!("run-{}", "b".repeat(64)),
            }
        }
        assert!(apply(&mut ledger, wrong).is_err());
        assert_eq!(ledger, before);
    }
    apply(&mut ledger, start()?)?;
    let writing = Change::NativeInput {
        run: reference(),
        event: NativeInputEvent::Begin {
            control: ControlStamp {
                controller_id: "synthetic".into(),
                generation: 1,
            },
            readiness_evidence: "synthetic fixture only".into(),
        },
    };
    let attempted = ledger.clone();
    assert!(apply(&mut ledger, vec![writing.clone()]).is_err());
    assert_eq!(ledger, attempted);
    let creation = Change::ConfirmReceiptLocation {
        run: reference(),
        directory: identity(format!("/receipts/{}", protocol()?.receipt_leaf), 3),
    };
    assert!(apply(&mut ledger, vec![creation.clone(), writing.clone()]).is_err());
    apply(&mut ledger, vec![creation])?;
    assert!(ledger.runs()[&reference().run_id].native_input.is_none());
    apply(&mut ledger, vec![writing])?;
    Ok(())
}

#[test]
fn manager_worker_protocol_unattempted_retirement_and_original_spec_survive_later_revision()
-> TestResult {
    let mut ledger = prepared()?;
    apply(
        &mut ledger,
        vec![Change::ReviseTask {
            id: TaskId("task".into()),
            spec: TaskSpec {
                objective: "new".into(),
                ..spec()
            },
        }],
    )?;
    assert_eq!(
        ledger.runs()[&reference().run_id]
            .worker_protocol
            .as_ref()
            .ok_or("protocol")?
            .task_spec,
        spec()
    );
    apply(
        &mut ledger,
        vec![Change::RetireUnattemptedRun { run: reference() }],
    )?;
    let run = &ledger.runs()[&reference().run_id];
    assert!(
        run.retired_by.is_some() && run.stopped_evidence.is_none() && run.local_directory.is_none()
    );
    assert_eq!(run.worker_protocol, Some(protocol()?));
    Ok(())
}

#[test]
fn manager_worker_protocol_prepare_cannot_share_a_cancellation_decision() -> TestResult {
    use crate::manager_messages::{
        MessageAttribution, MessageDirection, MessageDraft, MessageEvent, MessageId, MessageKind,
    };
    let mut ledger = fixture()?;
    let before = ledger.clone();
    assert!(
        apply(
            &mut ledger,
            vec![
                Change::PrepareReceiptAwareLocalRun {
                    request: request(),
                    protocol: protocol()?
                },
                Change::Message(MessageEvent::Append(MessageDraft {
                    id: MessageId("cancel".into()),
                    attribution: MessageAttribution {
                        task_id: TaskId("task".into()),
                        task_revision: 1,
                        run: Some(reference())
                    },
                    direction: MessageDirection::Outbox,
                    kind: MessageKind::CancelRequest,
                    body: "cancel".into(),
                })),
            ]
        )
        .is_err()
    );
    assert_eq!(ledger, before);
    Ok(())
}
