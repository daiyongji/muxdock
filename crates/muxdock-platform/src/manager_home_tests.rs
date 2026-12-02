//! Single-directory data/index regression fixtures. No Agent or GUI operations.
use super::*;
use crate::manager_setup::{create_manager, prepare_create};
use crate::manager_store::ManagerStoreError;
use muxdock_core::manager::{
    Agent, Change, DecisionRequest, EventId, OperationId, TaskId, TaskSpec,
};
use muxdock_core::manager_workspace::{CreationProject, ManagerSettings, WorkspaceChange};
use std::cell::Cell;
use std::fmt::Write as _;
use std::path::PathBuf;

type TestResult = Result<(), Box<dyn std::error::Error>>;
struct Fixture {
    root: tempfile::TempDir,
    store: FileManagerWorkspaces,
    intent: PreparedCreateIntent,
    catalog: VerifiedProjectCatalog,
}
impl Fixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let catalog_file = root.path().join("projects.toml");
        let mut text = String::from("version = 2\n");
        for id in ["alpha", "beta"] {
            let path = root.path().join(id);
            fs::create_dir(&path)?;
            let path = serde_json::to_string(path.to_str().ok_or("fixture path")?)?;
            write!(
                text,
                "\n[[project]]\nid=\"{id}\"\nname=\"{id}\"\ntarget=\"local\"\npath={path}\n"
            )?;
        }
        fs::write(&catalog_file, text)?;
        let catalog = VerifiedProjectCatalog::load(&catalog_file)?;
        let store = FileManagerWorkspaces::at(root.path().join("index"));
        let intent = prepare_create(
            ManagerSettings {
                name: "manager home".into(),
                workspace: root.path().join("manager"),
                agent: Agent::ClaudeCode,
            },
            vec![
                CreationProject {
                    project_id: "alpha".into(),
                    agent: Some(Agent::Codex),
                },
                CreationProject {
                    project_id: "beta".into(),
                    agent: None,
                },
            ],
            Some(&catalog),
        )?;
        Ok(Self {
            root,
            store,
            intent,
            catalog,
        })
    }
    fn state(&self) -> PathBuf {
        self.intent.request.settings.workspace.join(STATE_DIRECTORY)
    }
    fn record(&self) -> PathBuf {
        self.state().join(crate::manager_home::RECORD_NAME)
    }
    fn anchor(&self) -> PathBuf {
        self.state().join(ANCHOR_NAME)
    }
    fn index(&self, id: &ManagerId) -> PathBuf {
        self.store.root().join(format!("{}.json", id.as_str()))
    }
}

#[test]
fn manager_home_owns_authoritative_state_and_index_stays_location_only() -> TestResult {
    let f = Fixture::new()?;
    let result = create(&f.store, &f.intent)?;
    let index = fs::read(f.index(&result.manager_id))?;
    let value: serde_json::Value = serde_json::from_slice(&index)?;
    assert!(value.get("ledger").is_none());
    assert!(value.get("manager_directory").is_some());
    let before = f.store.load(&result.manager_id)?;
    assert_eq!(before.projects().len(), 2);
    let locked = f.store.locked(&result.manager_id)?;
    assert_eq!(locked.record_path(), fs::canonicalize(f.record())?);
    assert_eq!(locked.registry_root(), fs::canonicalize(f.store.root())?);
    assert!(matches!(
        acquire_lock(&f.record()),
        Err(ManagerStoreError::Busy)
    ));
    drop(locked);
    f.store.transact(
        &result.manager_id,
        0,
        DecisionRequest {
            source_event: EventId("home-task".into()),
            operation_id: OperationId("home-task".into()),
            expected_revision: 0,
            rationale: "own directory test".into(),
            changes: vec![Change::CreateTask {
                id: TaskId("task".into()),
                goal_id: None,
                project_id: "alpha".into(),
                spec: TaskSpec {
                    objective: "work".into(),
                    scope: "own fixture".into(),
                    acceptance: "tests".into(),
                },
            }],
        },
    )?;
    assert_eq!(fs::read(f.index(&result.manager_id))?, index);
    let persisted: ManagerWorkspace = read_document(&f.record())?;
    assert_eq!(persisted.ledger().tasks().len(), 1);
    assert_eq!(f.store.load(&result.manager_id)?, persisted);
    assert!(create(&f.store, &f.intent)?.historical);
    Ok(())
}

#[test]
fn manager_home_index_publication_failure_recovers_only_complete_original_record() -> TestResult {
    let f = Fixture::new()?;
    assert!(
        create_with_phase(&f.store, &f.intent, |phase| if phase == SavePhase::Index {
            Err(SetupError::Unavailable)
        } else {
            Ok(())
        })
        .is_err()
    );
    let anchor: HomeAnchor = read_document(&f.anchor())?;
    assert!(!f.index(&anchor.location.manager_id).exists());
    let before = fs::read(f.record())?;
    let recovered = create(&f.store, &f.intent)?;
    assert!(recovered.historical);
    assert_eq!(recovered.manager_id, anchor.location.manager_id);
    assert_eq!(fs::read(f.record())?, before);
    assert_eq!(
        f.store
            .load(&recovered.manager_id)?
            .local_native_launch_attempts(),
        0
    );
    Ok(())
}

#[test]
fn manager_home_anchor_without_record_never_rebuilds_on_retry() -> TestResult {
    let f = Fixture::new()?;
    assert!(
        create_with_phase(&f.store, &f.intent, |phase| if phase == SavePhase::Record {
            Err(SetupError::Unavailable)
        } else {
            Ok(())
        })
        .is_err()
    );
    let anchor = fs::read(f.anchor())?;
    assert!(!f.record().exists());
    assert!(create(&f.store, &f.intent).is_err());
    assert_eq!(fs::read(f.anchor())?, anchor);
    assert!(!f.record().exists());
    Ok(())
}

#[test]
fn manager_home_missing_data_and_copied_index_reject_without_recreation() -> TestResult {
    let f = Fixture::new()?;
    let created = create(&f.store, &f.intent)?;
    let copy = f.root.path().join("copied-index");
    fs::create_dir(&copy)?;
    fs::copy(
        f.index(&created.manager_id),
        copy.join(format!("{}.json", created.manager_id.as_str())),
    )?;
    let copied = FileManagerWorkspaces::at(copy);
    assert!(copied.load(&created.manager_id).is_err());
    assert!(copied.locked(&created.manager_id).is_err());
    fs::remove_file(f.record())?;
    assert!(f.store.load(&created.manager_id).is_err());
    assert!(f.store.locked(&created.manager_id).is_err());
    assert!(create(&f.store, &f.intent).is_err());
    assert!(!f.record().exists());
    Ok(())
}

#[test]
fn manager_home_changed_index_or_anchor_blocks_an_already_locked_save() -> TestResult {
    for change_anchor in [false, true] {
        let f = Fixture::new()?;
        let created = create(&f.store, &f.intent)?;
        let mut locked = f.store.locked(&created.manager_id)?;
        let before = fs::read(f.record())?;
        let path = if change_anchor {
            f.anchor()
        } else {
            f.index(&created.manager_id)
        };
        fs::write(path, b"{}")?;
        assert!(
            locked
                .revise(
                    0,
                    &[WorkspaceChange::UpdateProfile {
                        name: "must not save".into(),
                        agent: Agent::ClaudeCode,
                    }],
                    f.catalog.catalog()
                )
                .is_err()
        );
        assert_eq!(fs::read(f.record())?, before);
    }
    Ok(())
}

#[test]
fn manager_home_and_legacy_records_share_registry_and_unique_workspace_checks() -> TestResult {
    let f = Fixture::new()?;
    let home = create(&f.store, &f.intent)?;
    let legacy = f.store.create(ManagerSettings {
        name: "legacy".into(),
        workspace: f.root.path().join("legacy"),
        agent: Agent::Codex,
    })?;
    assert_eq!(f.store.list()?.len(), 2);
    assert_eq!(f.store.load(legacy.id())?, legacy);
    assert!(
        f.store
            .create(ManagerSettings {
                name: "duplicate".into(),
                workspace: home.receipt.resolved_workspace,
                agent: Agent::ClaudeCode
            })
            .is_err()
    );
    assert!(f.record().is_file());
    Ok(())
}

#[test]
fn manager_home_strict_index_and_legacy_duplicate_fields_are_rejected() -> TestResult {
    let f = Fixture::new()?;
    let home = create(&f.store, &f.intent)?;
    let original = fs::read(f.index(&home.manager_id))?;
    let location: HomeIndex = serde_json::from_slice(&original)?;
    let duplicate = format!(
        "{{\"manager_directory\":{},\"manager_directory\":{}}}",
        serde_json::to_string(&location.manager_directory)?,
        serde_json::to_string(&location.manager_directory)?
    );
    fs::write(f.index(&home.manager_id), duplicate)?;
    assert!(f.store.load(&home.manager_id).is_err());
    fs::write(f.index(&home.manager_id), original)?;
    let legacy = f.store.create(ManagerSettings {
        name: "legacy".into(),
        workspace: f.root.path().join("legacy"),
        agent: Agent::Codex,
    })?;
    let path = f.index(legacy.id());
    let text = fs::read_to_string(&path)?;
    let version = serde_json::from_str::<serde_json::Value>(&text)?["version"].clone();
    let duplicate = format!("{{\"version\":{version},{}", &text[1..]);
    fs::write(path, duplicate)?;
    assert!(f.store.load(legacy.id()).is_err());
    Ok(())
}

#[test]
fn manager_home_replay_does_not_call_any_save_phase() -> TestResult {
    let f = Fixture::new()?;
    let initial = create(&f.store, &f.intent)?;
    let before = fs::read(f.record())?;
    let called = Cell::new(false);
    let replay = create_with_phase(&f.store, &f.intent, |_| {
        called.set(true);
        Ok(())
    })?;
    assert!(replay.historical);
    assert_eq!(replay.manager_id, initial.manager_id);
    assert!(!called.get());
    assert_eq!(fs::read(f.record())?, before);
    Ok(())
}

#[test]
fn manager_home_unpublished_data_cannot_be_overridden_by_legacy_creator() -> TestResult {
    let f = Fixture::new()?;
    assert!(
        create_with_phase(&f.store, &f.intent, |phase| if phase == SavePhase::Index {
            Err(SetupError::Unavailable)
        } else {
            Ok(())
        })
        .is_err()
    );
    let before = fs::read(f.record())?;
    let settings = ManagerSettings {
        name: "legacy conflict".into(),
        workspace: f.intent.request.settings.workspace.clone(),
        agent: Agent::ClaudeCode,
    };
    assert!(f.store.create(settings.clone()).is_err());
    let legacy = prepare_create(settings, vec![], None)?;
    assert!(create_manager(&f.store, &legacy).is_err());
    assert_eq!(fs::read(f.record())?, before);
    assert!(create(&f.store, &f.intent)?.historical);
    Ok(())
}

#[test]
fn manager_home_records_multiple_agents_for_one_project_without_launch() -> TestResult {
    use muxdock_core::manager::{
        ExecutionHost, LocationSnapshot, RunId, RunRequest, SessionSnapshot,
    };
    let f = Fixture::new()?;
    let created = create(&f.store, &f.intent)?;
    let mut changes = Vec::new();
    for (label, agent) in [
        ("claude", Agent::ClaudeCode),
        ("codex", Agent::Codex),
        ("opencode", Agent::OpenCode),
    ] {
        let task_id = TaskId(format!("task-{label}"));
        changes.push(Change::CreateTask {
            id: task_id.clone(),
            goal_id: None,
            project_id: "alpha".into(),
            spec: TaskSpec {
                objective: label.into(),
                scope: "fixture intent only".into(),
                acceptance: "no native launch".into(),
            },
        });
        changes.push(Change::PrepareRun(RunRequest {
            id: RunId(format!("run-{label}")),
            task_id,
            task_revision: 1,
            location: LocationSnapshot {
                location_id: "alpha-local".into(),
                version: 1,
                host: ExecutionHost::Local,
                directory: f.root.path().join("alpha").to_string_lossy().into(),
            },
            session: SessionSnapshot {
                agent,
                launch_id: format!("launch-{label}"),
                native_session_id: None,
            },
            input: format!("saved {label} task"),
        }));
    }
    f.store.transact(
        &created.manager_id,
        0,
        DecisionRequest {
            source_event: EventId("multiple-agents".into()),
            operation_id: OperationId("multiple-agents".into()),
            expected_revision: 0,
            rationale: "independent Agent choices for one project".into(),
            changes,
        },
    )?;
    let saved = f.store.load(&created.manager_id)?;
    assert_eq!(saved.projects().len(), 2);
    assert_eq!(saved.ledger().runs().len(), 3);
    assert_eq!(saved.ledger().tasks().len(), 3);
    assert_eq!(saved.local_native_launch_attempts(), 0);
    assert!(
        saved
            .ledger()
            .runs()
            .values()
            .all(|run| !run.native_launch_attempted && run.native_input.is_none())
    );
    Ok(())
}

#[test]
fn manager_home_opens_by_its_own_directory_and_keeps_original_index_scope() -> TestResult {
    let f = Fixture::new()?;
    let created = create(&f.store, &f.intent)?;
    let before = fs::read(f.record())?;
    let (store, summary) =
        FileManagerWorkspaces::open_manager_directory(&f.intent.request.settings.workspace)?
            .ok_or("Manager directory not recognized")?;
    assert_eq!(store.root(), fs::canonicalize(f.store.root())?);
    assert_eq!(summary.id, created.manager_id);
    assert_eq!(summary.settings.name, "manager home");
    assert_eq!(fs::read(f.record())?, before);
    fs::remove_file(f.index(&created.manager_id))?;
    assert!(
        FileManagerWorkspaces::open_manager_directory(&f.intent.request.settings.workspace)
            .is_err()
    );
    assert_eq!(fs::read(f.record())?, before);
    Ok(())
}

fn prepare_home_worker(
    f: &Fixture,
    manager: &ManagerId,
) -> Result<crate::manager_dispatcher::DispatchTarget, Box<dyn std::error::Error>> {
    use crate::manager_intents::{
        IntentPreparation, PrepareLocalClaudeIntent, prepare_local_claude_with_receipts,
    };
    use muxdock_core::manager_workspace::NativeLaunchBudget;
    f.store.revise(
        manager,
        0,
        &[WorkspaceChange::SetNativeLaunchBudget {
            budget: NativeLaunchBudget::Limited(2),
        }],
        f.catalog.catalog(),
    )?;
    f.store.transact(
        manager,
        1,
        DecisionRequest {
            source_event: EventId("worker-task".into()),
            operation_id: OperationId("worker-task".into()),
            expected_revision: 0,
            rationale: "synthetic Worker setup".into(),
            changes: vec![Change::CreateTask {
                id: TaskId("worker".into()),
                goal_id: None,
                project_id: "beta".into(),
                spec: TaskSpec {
                    objective: "Worker".into(),
                    scope: "own fixture".into(),
                    acceptance: "records only".into(),
                },
            }],
        },
    )?;
    fs::create_dir(f.state().join("receipts"))?;
    let prepared = prepare_local_claude_with_receipts(
        &f.store,
        f.catalog.catalog(),
        PrepareLocalClaudeIntent {
            manager_id: manager.clone(),
            configuration_revision: 1,
            expected_ledger_revision: 1,
            task_id: TaskId("worker".into()),
            task_revision: 1,
            input: "stored input".into(),
            source_event: EventId("worker-intent".into()),
            operation_id: OperationId("worker-intent".into()),
        },
        &f.state().join("receipts"),
    )?;
    let IntentPreparation::Committed { run, .. } = prepared else {
        return Err("fresh worker was history".into());
    };
    Ok(crate::manager_dispatcher::DispatchTarget {
        manager_id: manager.clone(),
        configuration_revision: 1,
        run,
    })
}

#[test]
fn manager_home_original_receipts_reopen_from_actual_record_without_runtime() -> TestResult {
    use crate::manager_directory_coordinator::DirectoryStartGuard;
    use crate::manager_local_directory::VerifiedLocalDirectory;
    use crate::manager_receipts::{NativeReceipt, NativeReceiptInbox, ReceiptPayload};
    use muxdock_core::manager::Delivery;
    let f = Fixture::new()?;
    let created = create(&f.store, &f.intent)?;
    let target = prepare_home_worker(&f, &created.manager_id)?;
    let start = DirectoryStartGuard::acquire(&f.store, &created.manager_id)?;
    let directory = VerifiedLocalDirectory::capture(&f.root.path().join("beta"))?;
    let (mut saved, pending) = start.commit_registered_launch(
        &target,
        &directory,
        &f.state().join("receipts"),
        DecisionRequest {
            source_event: EventId("synthetic-launch".into()),
            operation_id: OperationId("synthetic-launch".into()),
            expected_revision: 2,
            rationale: "registration without a child".into(),
            changes: vec![Change::BeginNativeLaunch {
                run: target.run.clone(),
            }],
        },
    )?;
    let inbox = pending.create_and_commit(&mut saved, |_| Ok(()))?;
    let location = saved.snapshot().ledger().runs()[&target.run.run_id]
        .receipt_location
        .as_ref()
        .ok_or("receipt location")?;
    assert_eq!(
        Path::new(&location.intent.manager_record_path),
        fs::canonicalize(f.record())?
    );
    drop(saved);
    let saved = f.store.load(&created.manager_id)?;
    f.store.transact(
        &created.manager_id,
        1,
        DecisionRequest {
            source_event: EventId("synthetic-delivery".into()),
            operation_id: OperationId("synthetic-delivery".into()),
            expected_revision: saved.ledger().revision(),
            rationale: "fixture delivery only, no native bytes".into(),
            changes: vec![
                Change::RecordDelivery {
                    run_id: target.run.run_id.clone(),
                    delivery: Delivery::Sending,
                },
                Change::RecordDelivery {
                    run_id: target.run.run_id.clone(),
                    delivery: Delivery::Sent,
                },
            ],
        },
    )?;
    let receipt = NativeReceipt {
        version: 1,
        manager_id: created.manager_id.clone(),
        task_id: TaskId("worker".into()),
        run: target.run.clone(),
        event_id: "original-started".into(),
        sequence: 1,
        payload: ReceiptPayload::Started,
    };
    fs::write(
        inbox.directory().join("00000001.json"),
        serde_json::to_vec(&receipt)?,
    )?;
    drop(inbox);
    let reopened =
        NativeReceiptInbox::reopen_registered(&f.store, &created.manager_id, &target.run)?;
    assert_eq!(reopened.collect(&f.store)?, 1);
    assert_eq!(reopened.collect(&f.store)?, 0);
    let saved = f.store.load(&created.manager_id)?;
    assert_eq!(saved.local_native_launch_attempts(), 1);
    assert!(saved.ledger().runs()[&target.run.run_id].started);
    assert!(
        saved.ledger().runs()[&target.run.run_id]
            .stopped_evidence
            .is_none()
    );
    assert_eq!(serde_json::to_value(saved.ledger())?["version"], 13);
    Ok(())
}

#[test]
fn manager_home_directory_claim_blocks_legacy_peer_in_same_registry() -> TestResult {
    use crate::manager_directory_coordinator::DirectoryStartGuard;
    use crate::manager_local_directory::VerifiedLocalDirectory;

    let f = Fixture::new()?;
    let created = create(&f.store, &f.intent)?;
    let target = prepare_home_worker(&f, &created.manager_id)?;
    let directory = VerifiedLocalDirectory::capture(&f.root.path().join("beta"))?;
    let start = DirectoryStartGuard::acquire(&f.store, &created.manager_id)?;
    let (mut saved, pending) = start.commit_registered_launch(
        &target,
        &directory,
        &f.state().join("receipts"),
        DecisionRequest {
            source_event: EventId("claim".into()),
            operation_id: OperationId("claim".into()),
            expected_revision: 2,
            rationale: "fixture claim".into(),
            changes: vec![Change::BeginNativeLaunch {
                run: target.run.clone(),
            }],
        },
    )?;
    let inbox = pending.create_and_commit(&mut saved, |_| Ok(()))?;
    drop(inbox);
    drop(saved);
    let target = prepare_legacy_peer(&f)?;
    let run = target.run.clone();
    let start = DirectoryStartGuard::acquire(&f.store, &target.manager_id)?;
    assert!(
        start
            .commit_start(
                &target,
                &directory,
                DecisionRequest {
                    source_event: EventId("must-block".into()),
                    operation_id: OperationId("must-block".into()),
                    expected_revision: 1,
                    rationale: "scope must span both layouts".into(),
                    changes: vec![Change::BeginNativeLaunch { run }]
                }
            )
            .is_err()
    );
    assert_eq!(
        f.store
            .load(&target.manager_id)?
            .local_native_launch_attempts(),
        0
    );
    Ok(())
}

#[test]
fn manager_home_cannot_make_its_state_or_root_the_shared_registry() -> TestResult {
    let root = tempfile::tempdir()?;
    for (registry, workspace) in [
        (root.path().join("index"), root.path().join("index")),
        (
            root.path().join("parent/.muxdock"),
            root.path().join("parent"),
        ),
    ] {
        let store = FileManagerWorkspaces::at(&registry);
        let intent = prepare_create(
            ManagerSettings {
                name: "overlap".into(),
                workspace: workspace.clone(),
                agent: Agent::ClaudeCode,
            },
            vec![],
            None,
        )?;
        assert_eq!(
            create(&store, &intent).err(),
            Some(SetupError::DirectoryOverlapsStorage)
        );
        assert!(!workspace.join(STATE_DIRECTORY).join(ANCHOR_NAME).exists());
        assert!(
            !workspace
                .join(STATE_DIRECTORY)
                .join(crate::manager_home::RECORD_NAME)
                .exists()
        );
    }
    Ok(())
}

fn prepare_legacy_peer(
    f: &Fixture,
) -> Result<crate::manager_dispatcher::DispatchTarget, Box<dyn std::error::Error>> {
    use crate::manager_dispatcher::DispatchTarget;
    use muxdock_core::manager::{
        ExecutionHost, LocationSnapshot, RunId, RunRef, RunRequest, SessionSnapshot,
    };
    use muxdock_core::manager_workspace::NativeLaunchBudget;
    let legacy = f.store.create(ManagerSettings {
        name: "legacy peer".into(),
        workspace: f.root.path().join("legacy-peer"),
        agent: Agent::ClaudeCode,
    })?;
    f.store.revise(
        legacy.id(),
        0,
        &[
            WorkspaceChange::LinkProject {
                project_id: "beta".into(),
                agent: None,
            },
            WorkspaceChange::SetNativeLaunchBudget {
                budget: NativeLaunchBudget::Limited(1),
            },
        ],
        f.catalog.catalog(),
    )?;
    let run = RunRef {
        run_id: RunId("legacy-run".into()),
        task_revision: 1,
        launch_id: "legacy-launch".into(),
    };
    f.store.transact(
        legacy.id(),
        1,
        DecisionRequest {
            source_event: EventId("legacy-intent".into()),
            operation_id: OperationId("legacy-intent".into()),
            expected_revision: 0,
            rationale: "fixture peer".into(),
            changes: vec![
                Change::CreateTask {
                    id: TaskId("peer".into()),
                    goal_id: None,
                    project_id: "beta".into(),
                    spec: TaskSpec {
                        objective: "peer".into(),
                        scope: "same directory".into(),
                        acceptance: "must wait".into(),
                    },
                },
                Change::PrepareRun(RunRequest {
                    id: run.run_id.clone(),
                    task_id: TaskId("peer".into()),
                    task_revision: 1,
                    location: LocationSnapshot {
                        location_id: "beta".into(),
                        version: 1,
                        host: ExecutionHost::Local,
                        directory: f.root.path().join("beta").to_string_lossy().into(),
                    },
                    session: SessionSnapshot {
                        agent: Agent::ClaudeCode,
                        launch_id: run.launch_id.clone(),
                        native_session_id: None,
                    },
                    input: "peer".into(),
                }),
            ],
        },
    )?;
    let target = DispatchTarget {
        manager_id: legacy.id().clone(),
        configuration_revision: 1,
        run,
    };
    Ok(target)
}
