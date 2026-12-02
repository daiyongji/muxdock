//! Composition of journal-only notices when original file recovery is unavailable.
//! These are synthetic ledger facts, not native Agent input or cessation evidence.
use super::*;
use muxdock_core::manager::{
    Agent, Change, DecisionRequest, Delivery, EventId, ExecutionHost, LocationSnapshot,
    OperationId, RunId, RunRef, RunRequest, SessionSnapshot, TaskId, TaskSpec,
};
use muxdock_core::manager_workspace::{ManagerSettings, WorkspaceChange};
use muxdock_core::project_catalog::parse_catalog;
use muxdock_platform::manager_dispatcher::DispatchTarget;
use muxdock_platform::manager_receipts::{NativeReceipt, ReceiptPayload, run_inbox_path};

#[test]
fn manager_native_registered_collection_preserves_notifications_when_file_recovery_fails()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let (store, manager_id, reference) = fixture(dir.path())?;
    let root = dir.path().join("must-remain-absent");
    let target = DispatchTarget {
        manager_id: manager_id.clone(),
        configuration_revision: 1,
        run: reference.clone(),
    };
    let path = run_inbox_path(&root, &target);
    let source = format!(
        "native-receipt:{}:1",
        path.file_name().and_then(|n| n.to_str()).ok_or("leaf")?
    );
    let receipt = NativeReceipt {
        version: 1,
        manager_id: manager_id.clone(),
        task_id: TaskId("task".into()),
        run: reference.clone(),
        event_id: "original-started".into(),
        sequence: 1,
        payload: ReceiptPayload::Started,
    };
    store.transact(
        &manager_id,
        1,
        DecisionRequest {
            source_event: EventId(source.clone()),
            operation_id: OperationId(source),
            expected_revision: 1,
            rationale: serde_json::to_string(&receipt)?,
            changes: vec![Change::Started {
                run: reference.clone(),
            }],
        },
    )?;
    let original = store.load(&manager_id)?.ledger().runs()[&reference.run_id].clone();
    let collected = collect_registered(&store, &manager_id, &reference);
    assert!(matches!(
        collected.observations,
        Err(DispatchError::Blocked(
            "native observations unavailable without the original owned runtime"
        ))
    ));
    assert!(collected.receipts.is_err());
    assert!(collected.messages.is_err());
    let notifications = collected.receipt_notifications?;
    assert_eq!(notifications.created, 1);
    assert_eq!(notifications.missing_receipts, 1);
    assert!(!root.exists());
    let before = store.load(&manager_id)?;
    assert_eq!(
        collect_registered(&store, &manager_id, &reference)
            .receipt_notifications?
            .existing,
        1
    );
    let after = store.load(&manager_id)?;
    assert_eq!(after, before);
    assert_eq!(after.ledger().runs()[&reference.run_id], original);
    assert!(after.ledger().manager_session().is_none());
    assert_eq!(after.local_native_launch_attempts(), 1);
    Ok(())
}

fn fixture(
    dir: &std::path::Path,
) -> Result<
    (
        FileManagerWorkspaces,
        muxdock_core::manager_workspace::ManagerId,
        RunRef,
    ),
    Box<dyn std::error::Error>,
> {
    let store = FileManagerWorkspaces::at(dir.join("registry"));
    let manager = store.create(ManagerSettings {
        name: "collection fixture".into(),
        workspace: dir.join("manager"),
        agent: Agent::ClaudeCode,
    })?;
    let catalog = parse_catalog(
        "version=2\n[[project]]\nid='project'\nname='fixture'\npath='/fixture'\ntarget='local'\n",
    )?;
    store.revise(
        manager.id(),
        0,
        &[WorkspaceChange::LinkProject {
            project_id: "project".into(),
            agent: None,
        }],
        &catalog,
    )?;
    let reference = RunRef {
        run_id: RunId("run".into()),
        task_revision: 1,
        launch_id: "launch".into(),
    };
    store.transact(
        manager.id(),
        1,
        DecisionRequest {
            source_event: EventId("setup".into()),
            operation_id: OperationId("setup".into()),
            expected_revision: 0,
            rationale: "synthetic legacy history".into(),
            changes: vec![
                Change::CreateTask {
                    id: TaskId("task".into()),
                    goal_id: None,
                    project_id: "project".into(),
                    spec: TaskSpec {
                        objective: "fixture".into(),
                        scope: "fixture".into(),
                        acceptance: "fixture".into(),
                    },
                },
                Change::PrepareRun(RunRequest {
                    id: reference.run_id.clone(),
                    task_id: TaskId("task".into()),
                    task_revision: 1,
                    location: LocationSnapshot {
                        location_id: "local".into(),
                        version: 1,
                        host: ExecutionHost::Local,
                        directory: "/fixture".into(),
                    },
                    session: SessionSnapshot {
                        agent: Agent::ClaudeCode,
                        launch_id: reference.launch_id.clone(),
                        native_session_id: None,
                    },
                    input: "fixture only".into(),
                }),
                Change::BeginNativeLaunch {
                    run: reference.clone(),
                },
                Change::RecordDelivery {
                    run_id: reference.run_id.clone(),
                    delivery: Delivery::Sending,
                },
                Change::RecordDelivery {
                    run_id: reference.run_id.clone(),
                    delivery: Delivery::Sent,
                },
            ],
        },
    )?;
    Ok((store, manager.id().clone(), reference))
}
