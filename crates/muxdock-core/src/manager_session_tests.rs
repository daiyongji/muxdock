use super::*;
use crate::manager::{
    DecisionReceipt, DecisionRequest, Delivery, ExecutionHost, GoalId, LocationSnapshot,
    ManagerLedger, OperationId, RunRef, RunRequest, TaskId, TaskSpec,
};
use crate::manager_directory::LocalDirectoryObject;
use crate::manager_dispatch::{ControlStamp, NativeInputEvent};
use crate::manager_messages::{
    MessageAttribution, MessageDirection, MessageDraft, MessageEvent, MessageId, MessageKind,
};
use crate::manager_workspace::{
    ManagerId, ManagerSettings, ManagerWorkspace, NativeLaunchBudget, WorkspaceChange,
    WorkspaceError,
};
use crate::project_catalog::{ProjectCatalog, parse_catalog};
use serde_json::json;

type TestResult = Result<(), Box<dyn std::error::Error>>;
fn workspace() -> PathBuf {
    std::env::temp_dir().join("manager-session-core")
}
fn directory(path: &std::path::Path, number: u8) -> LocalDirectoryIdentity {
    let path = path.to_string_lossy().into_owned();
    let object = if path.starts_with('/') {
        LocalDirectoryObject::Unix {
            device: 1,
            inode: u64::from(number),
        }
    } else {
        LocalDirectoryObject::Windows {
            volume_serial_number: 1,
            file_id: [number; 16],
        }
    };
    LocalDirectoryIdentity {
        canonical_at_claim: path,
        object,
    }
}
fn launch() -> ManagerSessionLaunch {
    ManagerSessionLaunch {
        session: ManagerSessionRef {
            session_id: ManagerSessionId("manager-session-fixture".into()),
            launch_id: "manager-launch-fixture".into(),
            native_session_id: "abcdef00-0000-4000-8000-000000000001".into(),
            control_generation: 0,
        },
        agent: Agent::ClaudeCode,
        workspace: workspace(),
        directory: directory(&workspace(), 1),
    }
}
fn begin() -> Change {
    Change::BeginManagerSession { launch: launch() }
}
fn child(pid: u32) -> Change {
    Change::RecordManagerSessionChild {
        session: launch().session,
        pid,
    }
}
fn binding(pid: u32) -> Change {
    Change::ObserveManagerSessionBinding {
        session: launch().session,
        pid,
    }
}
fn exit(pid: u32) -> Change {
    Change::ObserveManagerSessionExit {
        session: launch().session,
        pid,
    }
}
fn decision(revision: u64, source: &str, changes: Vec<Change>) -> DecisionRequest {
    DecisionRequest {
        source_event: EventId(source.into()),
        operation_id: OperationId(source.into()),
        expected_revision: revision,
        rationale: "synthetic host lifecycle fact".into(),
        changes,
    }
}
fn commit(
    ledger: &mut ManagerLedger,
    source: &str,
    changes: Vec<Change>,
) -> Result<DecisionReceipt, LedgerError> {
    ledger.transact(decision(ledger.revision(), source, changes))
}
fn catalog() -> Result<ProjectCatalog, crate::project_catalog::CatalogError> {
    parse_catalog(
        "version=2\n[[project]]\nid='project'\nname='worker project'\npath='/worker-original'\ntarget='local'\n",
    )
}
fn manager() -> Result<ManagerWorkspace, Box<dyn std::error::Error>> {
    let mut manager = ManagerWorkspace::new(
        ManagerId::new("manager-session".into())?,
        ManagerSettings {
            name: "Manager lifecycle fixture".into(),
            workspace: workspace(),
            agent: Agent::ClaudeCode,
        },
    )?;
    manager.revise(
        0,
        &[WorkspaceChange::LinkProject {
            project_id: "project".into(),
            agent: None,
        }],
        &catalog()?,
    )?;
    Ok(manager)
}
fn save(
    manager: &mut ManagerWorkspace,
    source: &str,
    changes: Vec<Change>,
) -> Result<DecisionReceipt, WorkspaceError> {
    manager.transact(
        manager.revision(),
        decision(manager.ledger().revision(), source, changes),
    )
}
fn budget(manager: &mut ManagerWorkspace, limit: u64) -> TestResult {
    manager.revise(
        manager.revision(),
        &[WorkspaceChange::SetNativeLaunchBudget {
            budget: NativeLaunchBudget::Limited(limit),
        }],
        &catalog()?,
    )?;
    Ok(())
}
fn worker() -> RunRequest {
    RunRequest {
        id: RunId("worker".into()),
        task_id: TaskId("task".into()),
        task_revision: 1,
        location: LocationSnapshot {
            location_id: "worker-location".into(),
            version: 1,
            host: ExecutionHost::Local,
            directory: std::env::temp_dir()
                .join("worker-session-core")
                .to_string_lossy()
                .into_owned(),
        },
        session: SessionSnapshot {
            agent: Agent::ClaudeCode,
            launch_id: "worker-launch".into(),
            native_session_id: Some("00000000-0000-4000-8000-000000000009".into()),
        },
        input: "  original worker input\r\n\t".into(),
    }
}
fn worker_ref() -> RunRef {
    let worker = worker();
    RunRef {
        run_id: worker.id,
        task_revision: worker.task_revision,
        launch_id: worker.session.launch_id,
    }
}
fn worker_task() -> Change {
    Change::CreateTask {
        id: TaskId("task".into()),
        goal_id: None,
        project_id: "project".into(),
        spec: TaskSpec {
            objective: "worker task".into(),
            scope: "fixture".into(),
            acceptance: "checks".into(),
        },
    }
}
fn worker_claim() -> Change {
    Change::BindLocalDirectory {
        run: worker_ref(),
        identity: directory(std::path::Path::new(&worker().location.directory), 2),
    }
}
fn worker_start() -> Change {
    Change::BeginNativeLaunch { run: worker_ref() }
}

#[test]
fn manager_session_independent_attempt_child_binding_and_exit_roundtrip_without_worker_or_dispatch()
-> TestResult {
    let mut manager = manager()?;
    let configuration_revision = manager.revision();
    for (source, change) in [
        ("begin", begin()),
        ("child", child(42)),
        ("binding", binding(42)),
        ("exit", exit(42)),
    ] {
        assert!(save(&mut manager, source, vec![change])?.actions.is_empty());
        assert_eq!(manager.revision(), configuration_revision);
    }
    let session = manager
        .ledger()
        .manager_session()
        .ok_or("missing session")?;
    assert_eq!(session.launch, launch());
    assert_eq!(session.attempt_source, EventId("begin".into()));
    assert_eq!(session.child_pid, Some(42));
    assert!(session.binding_observed && session.exit_observed);
    assert!(manager.ledger().tasks().is_empty());
    assert!(manager.ledger().runs().is_empty());
    assert!(manager.ledger().messages().messages().is_empty());
    assert_eq!(manager.local_native_launch_attempts(), 1);
    let wire = serde_json::to_value(&manager)?;
    assert_eq!(wire["version"], 2);
    assert_eq!(wire["ledger"]["version"], 11);
    assert_eq!(serde_json::from_value::<ManagerWorkspace>(wire)?, manager);
    Ok(())
}

#[test]
fn manager_session_launch_attempt_cannot_repeat_or_replace_after_exit_but_source_replay_is_historical()
-> TestResult {
    let mut ledger = ManagerLedger::default();
    let original = commit(&mut ledger, "begin", vec![begin()])?;
    commit(&mut ledger, "child", vec![child(42)])?;
    commit(&mut ledger, "exit", vec![exit(42)])?;
    let saved = ledger.clone();
    let mut next = launch();
    next.session.session_id.0 = "replacement".into();
    next.session.launch_id = "replacement-launch".into();
    assert!(
        commit(
            &mut ledger,
            "again",
            vec![Change::BeginManagerSession {
                launch: next.clone()
            }]
        )
        .is_err()
    );
    assert_eq!(ledger, saved);
    assert_eq!(
        ledger.transact(decision(
            999,
            "begin",
            vec![Change::BeginManagerSession { launch: next }]
        ))?,
        original
    );
    assert_eq!(ledger, saved);
    assert!(ledger.manager_session().ok_or("session")?.exit_observed);
    Ok(())
}

#[test]
fn manager_session_child_and_observations_require_exact_original_ref_pid_and_order() -> TestResult {
    let mut ledger = ManagerLedger::default();
    assert!(commit(&mut ledger, "no-start", vec![child(42)]).is_err());
    commit(&mut ledger, "begin", vec![begin()])?;
    for change in [child(0), binding(42), exit(42)] {
        let before = ledger.clone();
        assert!(commit(&mut ledger, "bad", vec![change]).is_err());
        assert_eq!(ledger, before);
    }
    commit(&mut ledger, "child", vec![child(42)])?;
    for change in [child(42), child(43), binding(43), exit(43)] {
        let before = ledger.clone();
        assert!(commit(&mut ledger, "wrong-pid", vec![change]).is_err());
        assert_eq!(ledger, before);
    }
    let base = launch().session;
    let mut refs = Vec::new();
    let mut changed = base.clone();
    changed.session_id.0 = "other".into();
    refs.push(changed);
    let mut changed = base.clone();
    changed.launch_id = "other".into();
    refs.push(changed);
    let mut changed = base.clone();
    changed.native_session_id.make_ascii_uppercase();
    refs.push(changed);
    let mut changed = base;
    changed.control_generation = 1;
    refs.push(changed);
    for reference in refs {
        let before = ledger.clone();
        assert!(
            commit(
                &mut ledger,
                "wrong-ref",
                vec![Change::ObserveManagerSessionBinding {
                    session: reference,
                    pid: 42
                }]
            )
            .is_err()
        );
        assert_eq!(ledger, before);
    }
    commit(&mut ledger, "bound", vec![binding(42)])?;
    assert!(commit(&mut ledger, "bound-again", vec![binding(42)]).is_err());
    Ok(())
}

#[test]
fn manager_session_exit_before_binding_is_finite_fact_and_blocks_late_binding_without_release()
-> TestResult {
    let mut ledger = ManagerLedger::default();
    commit(&mut ledger, "begin", vec![begin()])?;
    commit(&mut ledger, "child", vec![child(42)])?;
    commit(&mut ledger, "exited", vec![exit(42)])?;
    let before = ledger.clone();
    assert!(commit(&mut ledger, "late-binding", vec![binding(42)]).is_err());
    assert!(commit(&mut ledger, "duplicate-exit", vec![exit(42)]).is_err());
    assert_eq!(ledger, before);
    let session = ledger.manager_session().ok_or("session")?;
    assert!(!session.binding_observed);
    assert_eq!(session.launch.directory, launch().directory);
    Ok(())
}

#[test]
fn manager_session_launch_rejects_invalid_identity_agent_path_uuid_or_generation_atomically() {
    let mut cases = Vec::new();
    let mut changed = launch();
    changed.session.session_id.0.clear();
    cases.push(changed);
    let mut changed = launch();
    changed.session.launch_id = "x".repeat(257);
    cases.push(changed);
    let mut changed = launch();
    changed.session.control_generation = 1;
    cases.push(changed);
    let mut changed = launch();
    changed.session.native_session_id = "not-a-uuid".into();
    cases.push(changed);
    let mut changed = launch();
    changed.agent = Agent::Codex;
    cases.push(changed);
    let mut changed = launch();
    changed.workspace = "relative".into();
    cases.push(changed);
    let mut changed = launch();
    changed.directory.canonical_at_claim = "relative".into();
    cases.push(changed);
    for launch in cases {
        let mut ledger = ManagerLedger::default();
        assert!(
            commit(
                &mut ledger,
                "invalid",
                vec![
                    Change::CreateGoal {
                        id: GoalId("rollback".into()),
                        objective: "fixture".into(),
                        acceptance: "fixture".into()
                    },
                    Change::BeginManagerSession { launch }
                ]
            )
            .is_err()
        );
        assert_eq!(ledger.revision(), 0);
        assert!(ledger.manager_session().is_none());
        assert!(ledger.goals().is_empty());
    }
}

#[test]
fn manager_session_journal_v11_rejects_downgrade_and_old_versions_never_invent_session()
-> TestResult {
    for version in 1..=10 {
        let old: ManagerLedger = serde_json::from_value(json!({"version":version,"decisions":[]}))?;
        assert!(old.manager_session().is_none());
        assert!(old.runs().is_empty());
    }
    let mut ledger = ManagerLedger::default();
    commit(&mut ledger, "begin", vec![begin()])?;
    let wire = serde_json::to_value(&ledger)?;
    for version in 1..=10 {
        let mut lowered = wire.clone();
        lowered["version"] = version.into();
        assert!(serde_json::from_value::<ManagerLedger>(lowered).is_err());
    }
    let mut injected = json!({"version":1,"decisions":[]});
    injected["manager_session"] = serde_json::to_value(ledger.manager_session())?;
    assert!(serde_json::from_value::<ManagerLedger>(injected).is_err());
    let launch_wire = serde_json::to_value(launch())?;
    for pointer in [
        "",
        "/session",
        "/directory",
        "/directory/object/Windows",
        "/directory/object/Unix",
    ] {
        let mut changed = launch_wire.clone();
        if let Some(object) = changed
            .pointer_mut(pointer)
            .and_then(serde_json::Value::as_object_mut)
        {
            object.insert("readiness_evidence".into(), "not authority".into());
            assert!(serde_json::from_value::<ManagerSessionLaunch>(changed).is_err());
        }
    }
    Ok(())
}

#[test]
fn manager_session_workspace_profile_checked_only_on_fresh_begin_not_original_observations()
-> TestResult {
    let mut manager = manager()?;
    let before = manager.clone();
    let mut wrong = launch();
    wrong.workspace = std::env::temp_dir().join("other-manager");
    assert!(
        save(
            &mut manager,
            "wrong-workspace",
            vec![Change::BeginManagerSession { launch: wrong }]
        )
        .is_err()
    );
    assert_eq!(manager, before);
    manager.revise(
        manager.revision(),
        &[WorkspaceChange::UpdateProfile {
            name: "Codex preference".into(),
            agent: Agent::Codex,
        }],
        &catalog()?,
    )?;
    assert!(save(&mut manager, "wrong-agent", vec![begin()]).is_err());
    manager.revise(
        manager.revision(),
        &[WorkspaceChange::UpdateProfile {
            name: "Claude preference".into(),
            agent: Agent::ClaudeCode,
        }],
        &catalog()?,
    )?;
    save(&mut manager, "begin", vec![begin()])?;
    manager.revise(
        manager.revision(),
        &[WorkspaceChange::UpdateProfile {
            name: "new preference".into(),
            agent: Agent::OpenCode,
        }],
        &catalog()?,
    )?;
    let configuration_revision = manager.revision();
    for (source, change) in [
        ("child", child(42)),
        ("binding", binding(42)),
        ("exit", exit(42)),
    ] {
        save(&mut manager, source, vec![change])?;
    }
    assert_eq!(manager.revision(), configuration_revision);
    assert_eq!(
        manager
            .ledger()
            .manager_session()
            .ok_or("session")?
            .launch
            .agent,
        Agent::ClaudeCode
    );
    manager.validate()?;
    assert_eq!(
        serde_json::from_str::<ManagerWorkspace>(&serde_json::to_string(&manager)?)?,
        manager
    );
    Ok(())
}

#[test]
fn manager_session_budget_counts_worker_and_manager_attempts_without_refund_or_partial_state()
-> TestResult {
    let mut manager = manager()?;
    budget(&mut manager, 0)?;
    let before = manager.clone();
    assert!(matches!(
        save(&mut manager, "blocked", vec![begin()]),
        Err(WorkspaceError::LocalNativeLaunchBudgetExceeded {
            limit: 0,
            attempted: 0,
            requested: 1
        })
    ));
    assert_eq!(manager, before);
    budget(&mut manager, 1)?;
    save(
        &mut manager,
        "prepare-worker",
        vec![worker_task(), Change::PrepareRun(worker())],
    )?;
    save(
        &mut manager,
        "start-worker",
        vec![worker_claim(), worker_start()],
    )?;
    let before = manager.clone();
    assert!(matches!(
        save(&mut manager, "blocked-manager", vec![begin()]),
        Err(WorkspaceError::LocalNativeLaunchBudgetExceeded {
            limit: 1,
            attempted: 1,
            requested: 1
        })
    ));
    assert_eq!(manager, before);
    budget(&mut manager, 2)?;
    let worker_before = manager.ledger().runs().clone();
    let configuration_revision = manager.revision();
    save(&mut manager, "begin", vec![begin()])?;
    assert_eq!(manager.revision(), configuration_revision);
    assert_eq!(manager.ledger().runs(), &worker_before);
    assert_eq!(manager.local_native_launch_attempts(), 2);
    save(&mut manager, "child", vec![child(42)])?;
    budget(&mut manager, 0)?;
    save(&mut manager, "binding", vec![binding(42)])?;
    save(&mut manager, "exit", vec![exit(42)])?;
    assert_eq!(manager.local_native_launch_attempts(), 2);
    Ok(())
}

#[test]
fn manager_session_claim_enables_worker_directory_gate_and_shared_budget_in_reverse_order()
-> TestResult {
    let mut manager = manager()?;
    budget(&mut manager, 1)?;
    save(&mut manager, "begin", vec![begin()])?;
    save(
        &mut manager,
        "prepare-worker",
        vec![worker_task(), Change::PrepareRun(worker())],
    )?;
    let before = manager.clone();
    assert!(save(&mut manager, "missing-claim", vec![worker_start()]).is_err());
    assert_eq!(manager, before);
    assert!(matches!(
        save(
            &mut manager,
            "exceeds-budget",
            vec![worker_claim(), worker_start()]
        ),
        Err(WorkspaceError::LocalNativeLaunchBudgetExceeded {
            limit: 1,
            attempted: 1,
            requested: 1
        })
    ));
    assert_eq!(manager, before);
    budget(&mut manager, 2)?;
    save(
        &mut manager,
        "claimed-worker",
        vec![worker_claim(), worker_start()],
    )?;
    assert_eq!(manager.local_native_launch_attempts(), 2);
    Ok(())
}

#[test]
fn manager_session_does_not_block_late_worker_input_receipts_or_messages() -> TestResult {
    let mut manager = manager()?;
    let control = ControlStamp {
        controller_id: "worker-controller".into(),
        generation: 1,
    };
    let input = |event| Change::NativeInput {
        run: worker_ref(),
        event,
    };
    save(
        &mut manager,
        "worker-submitting",
        vec![
            worker_task(),
            Change::PrepareRun(worker()),
            worker_claim(),
            input(NativeInputEvent::Begin {
                control: control.clone(),
                readiness_evidence: "fixture ready".into(),
            }),
            input(NativeInputEvent::Written {
                control: control.clone(),
            }),
            input(NativeInputEvent::Consumed {
                control: control.clone(),
                evidence: "fixture consumed".into(),
            }),
            input(NativeInputEvent::BeginSubmit {
                control: control.clone(),
            }),
        ],
    )?;
    let worker_before = manager.ledger().runs().clone();
    let configuration_revision = manager.revision();
    save(&mut manager, "begin", vec![begin()])?;
    assert_eq!(manager.revision(), configuration_revision);
    assert_eq!(manager.ledger().runs(), &worker_before);
    save(&mut manager, "child", vec![child(42)])?;
    save(&mut manager, "exited", vec![exit(42)])?;
    budget(&mut manager, 0)?;
    save(
        &mut manager,
        "late-worker-facts",
        vec![
            input(NativeInputEvent::Submitted { control }),
            Change::Started { run: worker_ref() },
            Change::Report {
                run: worker_ref(),
                report: "original late result".into(),
            },
            Change::Message(MessageEvent::Append(MessageDraft {
                id: MessageId("worker-message".into()),
                attribution: MessageAttribution {
                    task_id: TaskId("task".into()),
                    task_revision: 1,
                    run: Some(worker_ref()),
                },
                direction: MessageDirection::Inbox,
                kind: MessageKind::Question,
                body: "original worker question".into(),
            })),
        ],
    )?;
    let run = &manager.ledger().runs()[&RunId("worker".into())];
    assert_eq!(run.input, worker().input);
    assert_eq!(run.delivery, Delivery::Sent);
    assert!(run.started);
    assert!(run.stopped_evidence.is_none());
    assert_eq!(run.report.as_deref(), Some("original late result"));
    assert_eq!(manager.ledger().messages().pending_inbox(16).len(), 1);
    assert!(
        manager
            .ledger()
            .manager_session()
            .ok_or("session")?
            .exit_observed
    );
    Ok(())
}

#[test]
fn manager_session_and_worker_cannot_reuse_launch_or_case_aliased_native_uuid() -> TestResult {
    for same_launch in [false, true] {
        let mut manager = manager()?;
        let mut request = worker();
        if same_launch {
            request
                .session
                .launch_id
                .clone_from(&launch().session.launch_id);
        } else {
            request.session.native_session_id =
                Some(launch().session.native_session_id.to_ascii_uppercase());
        }
        save(
            &mut manager,
            "worker",
            vec![worker_task(), Change::PrepareRun(request.clone())],
        )?;
        let before = manager.clone();
        assert!(save(&mut manager, "manager-conflict", vec![begin()]).is_err());
        assert_eq!(manager, before);
        let mut manager = self::manager()?;
        save(&mut manager, "manager", vec![begin()])?;
        let before = manager.clone();
        assert!(
            save(
                &mut manager,
                "worker-conflict",
                vec![worker_task(), Change::PrepareRun(request)]
            )
            .is_err()
        );
        assert_eq!(manager, before);
    }
    Ok(())
}

#[test]
fn manager_session_invalid_same_batch_child_rolls_back_attempt_claim_budget_and_other_changes()
-> TestResult {
    let mut manager = manager()?;
    let before = manager.clone();
    assert!(
        save(
            &mut manager,
            "bad-batch",
            vec![
                Change::CreateGoal {
                    id: GoalId("rollback".into()),
                    objective: "goal".into(),
                    acceptance: "check".into()
                },
                begin(),
                child(0)
            ]
        )
        .is_err()
    );
    assert_eq!(manager, before);
    assert_eq!(manager.local_native_launch_attempts(), 0);
    assert!(manager.ledger().manager_session().is_none());
    Ok(())
}
