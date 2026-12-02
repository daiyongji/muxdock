use super::*;
use crate::manager::{
    EventId, ExecutionHost, GoalId, LocationSnapshot, OperationId, RunId, RunRef, RunRequest,
    SessionSnapshot, TaskId, TaskSpec,
};
use crate::manager_messages::{
    MessageAttribution, MessageDirection, MessageDraft, MessageEvent, MessageId, MessageKind,
};
use crate::project_catalog::{CATALOG_VERSION, ProjectTargetSpec};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn catalog() -> ProjectCatalog {
    ProjectCatalog {
        version: CATALOG_VERSION,
        source: CatalogSource::V2,
        ssh_hosts: vec![],
        projects: vec![ProjectSpec {
            id: "project".into(),
            name: "fixture".into(),
            target: ProjectTargetSpec::Local,
            path: std::env::temp_dir()
                .join("budget-project")
                .to_string_lossy()
                .into(),
        }],
    }
}
fn fixture() -> Result<ManagerWorkspace, WorkspaceError> {
    let mut manager = ManagerWorkspace::new(
        ManagerId::new("manager-budget".into())?,
        ManagerSettings {
            name: "budget fixture".into(),
            workspace: std::env::temp_dir().join("manager-budget"),
            agent: Agent::ClaudeCode,
        },
    )?;
    manager.revise(
        0,
        &[WorkspaceChange::LinkProject {
            project_id: "project".into(),
            agent: None,
        }],
        &catalog(),
    )?;
    Ok(manager)
}
fn budget(manager: &mut ManagerWorkspace, limit: NativeLaunchBudget) -> Result<(), WorkspaceError> {
    manager.revise(
        manager.revision(),
        &[WorkspaceChange::SetNativeLaunchBudget { budget: limit }],
        &catalog(),
    )
}
fn request(manager: &ManagerWorkspace, event: &str, changes: Vec<Change>) -> DecisionRequest {
    DecisionRequest {
        source_event: EventId(event.into()),
        operation_id: OperationId(format!("op-{event}")),
        expected_revision: manager.ledger().revision(),
        rationale: "host budget fixture".into(),
        changes,
    }
}
fn commit(
    manager: &mut ManagerWorkspace,
    event: &str,
    changes: Vec<Change>,
) -> Result<DecisionReceipt, WorkspaceError> {
    manager.transact(manager.revision(), request(manager, event, changes))
}
fn reference(id: &str) -> RunRef {
    RunRef {
        run_id: RunId(id.into()),
        task_revision: 1,
        launch_id: format!("launch-{id}"),
    }
}
fn launch(id: &str) -> Change {
    Change::BeginNativeLaunch { run: reference(id) }
}
fn prepare(
    manager: &mut ManagerWorkspace,
    id: &str,
    host: ExecutionHost,
) -> Result<(), WorkspaceError> {
    commit(
        manager,
        &format!("prepare-{id}"),
        vec![
            Change::CreateTask {
                id: TaskId(id.into()),
                goal_id: None,
                project_id: "project".into(),
                spec: TaskSpec {
                    objective: "deliver".into(),
                    scope: "fixture only".into(),
                    acceptance: "verified".into(),
                },
            },
            Change::PrepareRun(RunRequest {
                id: RunId(id.into()),
                task_id: TaskId(id.into()),
                task_revision: 1,
                location: LocationSnapshot {
                    location_id: "original".into(),
                    version: 1,
                    host,
                    directory: std::env::temp_dir()
                        .join("budget-project")
                        .to_string_lossy()
                        .into(),
                },
                session: SessionSnapshot {
                    agent: Agent::ClaudeCode,
                    launch_id: format!("launch-{id}"),
                    native_session_id: Some(format!("native-{id}")),
                },
                input: "persisted input".into(),
            }),
        ],
    )?;
    Ok(())
}

#[test]
fn manager_launch_budget_defaults_explicitly_and_counts_attempts_not_preparation() -> TestResult {
    let mut manager = fixture()?;
    assert_eq!(
        manager.native_launch_budget(),
        NativeLaunchBudget::Unspecified
    );
    let wire = serde_json::to_value(&manager)?;
    assert_eq!(wire["version"], 2);
    assert_eq!(wire["native_launch_budget"], "unspecified");
    assert_eq!(wire["ledger"]["version"], 1);
    prepare(&mut manager, "local", ExecutionHost::Local)?;
    assert_eq!(manager.local_native_launch_attempts(), 0);
    commit(&mut manager, "launch", vec![launch("local")])?;
    assert_eq!(manager.local_native_launch_attempts(), 1);
    assert_eq!(serde_json::to_value(&manager)?["ledger"]["version"], 3);
    // No completion is required to consume the count: a spawn failure after its
    // saved barrier must remain charged and unrelaunchable across reopening.
    let restored: ManagerWorkspace = serde_json::from_slice(&serde_json::to_vec(&manager)?)?;
    assert_eq!(restored, manager);
    assert_eq!(restored.local_native_launch_attempts(), 1);
    assert!(
        restored.ledger().runs()[&RunId("local".into())]
            .native_input
            .is_none()
    );
    Ok(())
}

#[test]
fn manager_launch_budget_rejects_over_limit_batch_without_partial_commit() -> TestResult {
    let mut manager = fixture()?;
    budget(&mut manager, NativeLaunchBudget::Limited(1))?;
    prepare(&mut manager, "a", ExecutionHost::Local)?;
    prepare(&mut manager, "b", ExecutionHost::Local)?;
    let before = manager.clone();
    let batch = vec![
        Change::CreateGoal {
            id: GoalId("rollback".into()),
            objective: "batch".into(),
            acceptance: "all or none".into(),
        },
        launch("a"),
        launch("b"),
    ];
    assert_eq!(
        commit(&mut manager, "too-many", batch),
        Err(WorkspaceError::LocalNativeLaunchBudgetExceeded {
            limit: 1,
            attempted: 0,
            requested: 2,
        })
    );
    assert_eq!(manager, before);
    commit(&mut manager, "first", vec![launch("a")])?;
    let before = manager.clone();
    assert_eq!(
        commit(&mut manager, "second", vec![launch("b")]),
        Err(WorkspaceError::LocalNativeLaunchBudgetExceeded {
            limit: 1,
            attempted: 1,
            requested: 1,
        })
    );
    assert_eq!(manager, before);
    assert!(!manager.ledger().runs()[&RunId("b".into())].native_launch_attempted);
    Ok(())
}

#[test]
fn manager_launch_budget_replay_and_lower_limit_keep_old_attempts_and_receipts() -> TestResult {
    let mut manager = fixture()?;
    budget(&mut manager, NativeLaunchBudget::Limited(2))?;
    prepare(&mut manager, "a", ExecutionHost::Local)?;
    prepare(&mut manager, "b", ExecutionHost::Local)?;
    let initial = request(&manager, "initial", vec![launch("a"), launch("b")]);
    let receipt = manager.transact(manager.revision(), initial.clone())?;
    budget(&mut manager, NativeLaunchBudget::Limited(0))?;
    let before = manager.clone();
    assert_eq!(manager.transact(0, initial)?, receipt);
    assert_eq!(manager, before);
    assert_eq!(manager.local_native_launch_attempts(), 2);
    commit(
        &mut manager,
        "original-receipt",
        vec![
            Change::RecordDelivery {
                run_id: RunId("a".into()),
                delivery: Delivery::Sending,
            },
            Change::RecordDelivery {
                run_id: RunId("a".into()),
                delivery: Delivery::Sent,
            },
            Change::Report {
                run: reference("a"),
                report: "original result".into(),
            },
            Change::ConfirmStopped {
                run: reference("a"),
                evidence: "fixture host observation only".into(),
            },
            Change::Message(MessageEvent::Append(MessageDraft {
                id: MessageId("cancel-b".into()),
                attribution: MessageAttribution {
                    task_id: TaskId("b".into()),
                    task_revision: 1,
                    run: Some(reference("b")),
                },
                direction: MessageDirection::Outbox,
                kind: MessageKind::CancelRequest,
                body: "request cancellation; no cessation claim".into(),
            })),
        ],
    )?;
    assert_eq!(manager.local_native_launch_attempts(), 2);
    assert!(manager.ledger().runs()[&RunId("a".into())].report.is_some());
    assert!(
        manager
            .ledger()
            .messages()
            .has_cancellation(&RunId("b".into()))
    );
    let mut restored: ManagerWorkspace = serde_json::from_slice(&serde_json::to_vec(&manager)?)?;
    assert_eq!(restored.local_native_launch_attempts(), 2);
    prepare(&mut restored, "c", ExecutionHost::Local)?;
    assert!(matches!(
        commit(&mut restored, "third", vec![launch("c")]),
        Err(WorkspaceError::LocalNativeLaunchBudgetExceeded { attempted: 2, .. })
    ));
    budget(&mut restored, NativeLaunchBudget::Limited(3))?;
    commit(&mut restored, "third", vec![launch("c")])?;
    assert_eq!(restored.local_native_launch_attempts(), 3);
    budget(&mut restored, NativeLaunchBudget::Unspecified)?;
    assert_eq!(restored.local_native_launch_attempts(), 3);
    Ok(())
}

#[test]
fn manager_launch_budget_zero_does_not_claim_to_limit_ssh_or_wsl() -> TestResult {
    let mut manager = fixture()?;
    budget(&mut manager, NativeLaunchBudget::Limited(0))?;
    prepare(&mut manager, "local", ExecutionHost::Local)?;
    prepare(
        &mut manager,
        "ssh",
        ExecutionHost::Ssh {
            host_id: "fixture".into(),
        },
    )?;
    prepare(
        &mut manager,
        "wsl",
        ExecutionHost::Wsl {
            distribution: "fixture".into(),
        },
    )?;
    commit(&mut manager, "remote", vec![launch("ssh"), launch("wsl")])?;
    assert_eq!(manager.local_native_launch_attempts(), 0);
    assert!(matches!(
        commit(&mut manager, "local", vec![launch("local")]),
        Err(WorkspaceError::LocalNativeLaunchBudgetExceeded { limit: 0, .. })
    ));
    assert_eq!(manager.local_native_launch_attempts(), 0);
    Ok(())
}

#[test]
fn manager_launch_budget_host_revisions_are_atomic_and_can_raise_or_remove_the_limit() -> TestResult
{
    let mut manager = fixture()?;
    budget(&mut manager, NativeLaunchBudget::Limited(0))?;
    let before = manager.clone();
    budget(&mut manager, NativeLaunchBudget::Limited(0))?;
    assert_eq!(manager, before);
    assert!(
        manager
            .revise(
                manager.revision(),
                &[
                    WorkspaceChange::SetNativeLaunchBudget {
                        budget: NativeLaunchBudget::Limited(3)
                    },
                    WorkspaceChange::LinkProject {
                        project_id: "missing".into(),
                        agent: None
                    },
                ],
                &catalog()
            )
            .is_err()
    );
    assert_eq!(manager, before);
    assert!(matches!(
        manager.revise(
            0,
            &[WorkspaceChange::SetNativeLaunchBudget {
                budget: NativeLaunchBudget::Unspecified
            }],
            &catalog()
        ),
        Err(WorkspaceError::StaleRevision { .. })
    ));
    assert_eq!(manager, before);
    budget(&mut manager, NativeLaunchBudget::Limited(u64::MAX))?;
    let restored: ManagerWorkspace = serde_json::from_slice(&serde_json::to_vec(&manager)?)?;
    assert_eq!(
        restored.native_launch_budget(),
        NativeLaunchBudget::Limited(u64::MAX)
    );
    budget(&mut manager, NativeLaunchBudget::Unspecified)?;
    assert_eq!(
        manager.native_launch_budget(),
        NativeLaunchBudget::Unspecified
    );
    Ok(())
}

#[test]
fn manager_launch_budget_v1_reopen_and_replay_stay_v1_until_a_real_write() -> TestResult {
    let mut manager = fixture()?;
    prepare(&mut manager, "old", ExecutionHost::Local)?;
    let initial = request(&manager, "old-launch", vec![launch("old")]);
    let receipt = manager.transact(manager.revision(), initial.clone())?;
    let mut legacy = serde_json::to_value(&manager)?;
    legacy["version"] = 1.into();
    legacy
        .as_object_mut()
        .ok_or("snapshot object")?
        .remove("native_launch_budget");
    let mut reopened: ManagerWorkspace = serde_json::from_value(legacy.clone())?;
    reopened.validate()?;
    assert_eq!(
        reopened.native_launch_budget(),
        NativeLaunchBudget::Unspecified
    );
    assert_eq!(reopened.local_native_launch_attempts(), 1);
    assert_eq!(serde_json::to_value(&reopened)?, legacy);
    budget(&mut reopened, NativeLaunchBudget::Unspecified)?;
    assert_eq!(serde_json::to_value(&reopened)?, legacy);
    assert_eq!(reopened.transact(0, initial)?, receipt);
    assert_eq!(serde_json::to_value(&reopened)?, legacy);
    let mut config_write = reopened.clone();
    budget(&mut config_write, NativeLaunchBudget::Limited(0))?;
    assert_eq!(serde_json::to_value(&config_write)?["version"], 2);
    assert_eq!(config_write.local_native_launch_attempts(), 1);
    commit(
        &mut reopened,
        "new-fact",
        vec![Change::CreateGoal {
            id: GoalId("goal".into()),
            objective: "new fact".into(),
            acceptance: "independent".into(),
        }],
    )?;
    let upgraded = serde_json::to_value(reopened)?;
    assert_eq!(upgraded["version"], 2);
    assert_eq!(upgraded["native_launch_budget"], "unspecified");
    assert_eq!(upgraded["ledger"]["version"], 3);
    Ok(())
}

#[test]
fn manager_launch_budget_snapshot_versions_reject_missing_null_and_disguised_fields() -> TestResult
{
    let mut manager = fixture()?;
    budget(&mut manager, NativeLaunchBudget::Limited(1))?;
    let original = serde_json::to_value(manager)?;
    let mut missing = original.clone();
    missing
        .as_object_mut()
        .ok_or("snapshot object")?
        .remove("native_launch_budget");
    assert!(serde_json::from_value::<ManagerWorkspace>(missing).is_err());
    for value in [
        serde_json::Value::Null,
        serde_json::json!({"limited": -1}),
        serde_json::json!({"limited": 1.5}),
        serde_json::json!("unlimited"),
    ] {
        let mut damaged = original.clone();
        damaged["native_launch_budget"] = value;
        assert!(serde_json::from_value::<ManagerWorkspace>(damaged).is_err());
    }
    for value in [
        serde_json::Value::Null,
        serde_json::json!("unspecified"),
        serde_json::json!({"limited": 1}),
    ] {
        let mut disguised = original.clone();
        disguised["version"] = 1.into();
        disguised["native_launch_budget"] = value;
        assert!(serde_json::from_value::<ManagerWorkspace>(disguised).is_err());
    }
    let mut unknown = original;
    unknown["local_budget_alias"] = serde_json::json!({"limited": 0});
    assert!(serde_json::from_value::<ManagerWorkspace>(unknown).is_err());
    Ok(())
}
