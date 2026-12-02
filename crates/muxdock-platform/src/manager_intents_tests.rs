use super::*;

#[path = "manager_worker_intent_tests.rs"]
mod worker_protocol_tests;
use std::cell::Cell;
use std::sync::Barrier;

use muxdock_core::manager::{RunOrigin, TaskSpec};
use muxdock_core::manager_workspace::{ManagerSettings, WorkspaceChange};
use muxdock_core::project_catalog::{CATALOG_VERSION, ProjectSpec};

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Fixture {
    dir: tempfile::TempDir,
    store: FileManagerWorkspaces,
    id: ManagerId,
    catalog: ProjectCatalog,
}
impl Fixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let project = dir.path().join("project");
        fs::create_dir(&project)?;
        let store = FileManagerWorkspaces::at(dir.path().join("registry"));
        let manager = store.create(ManagerSettings {
            name: "factory fixture".into(),
            workspace: dir.path().join("management"),
            agent: Agent::Codex,
        })?;
        let catalog = ProjectCatalog {
            version: CATALOG_VERSION,
            source: CatalogSource::V2,
            ssh_hosts: vec![],
            projects: vec![ProjectSpec {
                id: "project".into(),
                name: "local".into(),
                target: ProjectTargetSpec::Local,
                path: project.to_str().ok_or("non UTF-8 fixture")?.into(),
            }],
        };
        store.revise(
            manager.id(),
            0,
            &[WorkspaceChange::LinkProject {
                project_id: "project".into(),
                agent: None,
            }],
            &catalog,
        )?;
        store.transact(
            manager.id(),
            1,
            DecisionRequest {
                source_event: EventId("setup".into()),
                operation_id: OperationId("setup".into()),
                expected_revision: 0,
                rationale: "only an existing Task".into(),
                changes: vec![Change::CreateTask {
                    id: TaskId("task".into()),
                    goal_id: None,
                    project_id: "project".into(),
                    spec: TaskSpec {
                        objective: "fixture".into(),
                        scope: "own files".into(),
                        acceptance: "checks".into(),
                    },
                }],
            },
        )?;
        Ok(Self {
            dir,
            store,
            id: manager.id().clone(),
            catalog,
        })
    }
    fn request(
        &self,
        source: &str,
        input: &str,
    ) -> Result<PrepareLocalClaudeIntent, ManagerStoreError> {
        let saved = self.store.load(&self.id)?;
        Ok(PrepareLocalClaudeIntent {
            manager_id: self.id.clone(),
            configuration_revision: saved.revision(),
            expected_ledger_revision: saved.ledger().revision(),
            task_id: TaskId("task".into()),
            task_revision: 1,
            input: input.into(),
            source_event: EventId(source.into()),
            operation_id: OperationId(format!("op-{source}")),
        })
    }
    fn path(&self) -> PathBuf {
        self.store.root().join(format!("{}.json", self.id.as_str()))
    }
    fn prepare(&self, source: &str, input: &str) -> Result<IntentPreparation, ManagerStoreError> {
        prepare_local_claude(&self.store, &self.catalog, self.request(source, input)?)
    }
    fn retire(&self, source: &str, run: RunRef) -> Result<(), ManagerStoreError> {
        let saved = self.store.load(&self.id)?;
        self.store.transact(
            &self.id,
            saved.revision(),
            DecisionRequest {
                source_event: EventId(source.into()),
                operation_id: OperationId(source.into()),
                expected_revision: saved.ledger().revision(),
                rationale: "retire planning only".into(),
                changes: vec![Change::RetireUnattemptedRun { run }],
            },
        )?;
        Ok(())
    }
}

fn committed(
    result: IntentPreparation,
) -> Result<(RunRef, DecisionReceipt), Box<dyn std::error::Error>> {
    match result {
        IntentPreparation::Committed { run, receipt } => Ok((run, receipt)),
        IntentPreparation::Historical { .. } => Err("unexpected historical fixture".into()),
    }
}

#[test]
fn manager_intents_factory_preserves_exact_input_and_records_only_unattempted_fresh_origin()
-> TestResult {
    let f = Fixture::new()?;
    let input = "  exact 中文🙂\r\n\tsecond line\n";
    let (reference, receipt) = committed(f.prepare("fresh", input)?)?;
    let saved = f.store.load(&f.id)?;
    let run = &saved.ledger().runs()[&reference.run_id];
    assert_eq!(run.input.as_bytes(), input.as_bytes());
    assert_eq!(run.origin, RunOrigin::OwnedFreshLocalClaude);
    assert_eq!(run.session.agent, Agent::ClaudeCode);
    assert_eq!(
        run.session.native_session_id.as_deref().map(str::len),
        Some(36)
    );
    assert_eq!(
        Path::new(&run.location.directory),
        fs::canonicalize(&f.catalog.projects[0].path)?
    );
    assert_eq!(run.location.version, 1);
    assert!(
        run.retired_by.is_none() && run.local_directory.is_none() && !run.native_launch_attempted
    );
    assert!(
        run.native_input.is_none()
            && run.claude_turn.is_none()
            && !run.started
            && run.report.is_none()
            && run.stopped_evidence.is_none()
    );
    assert_eq!(saved.local_native_launch_attempts(), 0);
    assert_eq!(receipt.actions.len(), 1);
    assert_eq!(receipt.actions[0].input.as_bytes(), input.as_bytes());
    assert_eq!(serde_json::to_value(saved.ledger())?["version"], 10);
    assert_eq!(fs::read_dir(f.dir.path().join("management"))?.count(), 0);
    assert_eq!(fs::read_dir(f.dir.path().join("project"))?.count(), 0);
    Ok(())
}

#[test]
fn manager_intents_replay_is_historical_before_allocation_or_catalog_checks() -> TestResult {
    let f = Fixture::new()?;
    let allocations = Cell::new(0);
    let first = prepare_with_allocator(
        &f.store,
        &f.catalog,
        f.request("source", "original")?,
        || {
            allocations.set(allocations.get() + 1);
            allocate()
        },
    )?;
    let (_, receipt) = committed(first)?;
    let before = fs::read(f.path())?;
    let mut replay = f.request("source", "different incoming input")?;
    replay.configuration_revision = 999;
    replay.expected_ledger_revision = 999;
    replay.task_id = TaskId("missing".into());
    replay.operation_id = OperationId("different incoming operation".into());
    let mut unavailable = f.catalog.clone();
    unavailable.projects.clear();
    let result = prepare_with_allocator(&f.store, &unavailable, replay, || {
        allocations.set(allocations.get() + 1);
        allocate()
    })?;
    assert_eq!(result, IntentPreparation::Historical { receipt });
    assert_eq!(allocations.get(), 1);
    assert_eq!(fs::read(f.path())?, before);
    assert_eq!(f.store.load(&f.id)?.ledger().runs().len(), 1);
    Ok(())
}

#[test]
fn manager_intents_stale_scope_invalid_input_and_reused_operation_allocate_nothing() -> TestResult {
    let f = Fixture::new()?;
    let before = fs::read(f.path())?;
    for invalid in 0..9 {
        let mut request = f.request("invalid", "input")?;
        match invalid {
            0 => request.configuration_revision += 1,
            1 => request.expected_ledger_revision += 1,
            2 => request.task_revision = 0,
            3 => request.task_revision = 2,
            4 => request.task_id = TaskId("missing".into()),
            5 => request.input = " \n\t".into(),
            6 => request.input = "x".repeat(MAX_NATIVE_INPUT_BYTES + 1),
            7 => request.source_event = EventId(String::new()),
            _ => request.operation_id = OperationId("setup".into()),
        }
        let allocated = Cell::new(false);
        assert!(
            prepare_with_allocator(&f.store, &f.catalog, request, || {
                allocated.set(true);
                allocate()
            })
            .is_err()
        );
        assert!(!allocated.get());
        assert_eq!(fs::read(f.path())?, before);
    }
    Ok(())
}

#[test]
fn manager_intents_requires_current_linked_local_existing_catalog_directory() -> TestResult {
    let f = Fixture::new()?;
    let before = fs::read(f.path())?;
    for invalid in 0..5 {
        let mut catalog = f.catalog.clone();
        match invalid {
            0 => catalog.source = CatalogSource::V1Projected,
            1 => catalog.projects.clear(),
            2 => {
                catalog.projects[0].target = ProjectTargetSpec::Wsl {
                    distro: "fixture".into(),
                }
            }
            3 => catalog.projects[0].path = "relative".into(),
            _ => catalog.projects[0].path = f.dir.path().join("missing").to_string_lossy().into(),
        }
        assert!(
            prepare_local_claude(&f.store, &catalog, f.request("invalid-catalog", "input")?)
                .is_err()
        );
        assert_eq!(fs::read(f.path())?, before);
    }
    f.store.revise(
        &f.id,
        1,
        &[WorkspaceChange::UnlinkProject {
            project_id: "project".into(),
        }],
        &f.catalog,
    )?;
    let before = fs::read(f.path())?;
    assert!(f.prepare("unlinked", "input").is_err());
    assert_eq!(fs::read(f.path())?, before);
    Ok(())
}

#[test]
fn manager_intents_explicit_other_agent_selection_is_not_silently_replaced() -> TestResult {
    let f = Fixture::new()?;
    f.store.revise(
        &f.id,
        1,
        &[WorkspaceChange::LinkProject {
            project_id: "project".into(),
            agent: Some(Agent::OpenCode),
        }],
        &f.catalog,
    )?;
    let before = fs::read(f.path())?;
    assert!(f.prepare("other-agent", "input").is_err());
    assert_eq!(fs::read(f.path())?, before);
    Ok(())
}

#[test]
fn manager_intents_ordinary_store_cannot_declare_owned_origin_or_promote_legacy() -> TestResult {
    let f = Fixture::new()?;
    let saved = f.store.load(&f.id)?;
    let prepared = RunRequest {
        id: RunId("caller-run".into()),
        task_id: TaskId("task".into()),
        task_revision: 1,
        location: LocationSnapshot {
            location_id: "caller-location".into(),
            version: 1,
            host: ExecutionHost::Local,
            directory: f.catalog.projects[0].path.clone(),
        },
        session: fresh_claude_session(),
        input: "caller input".into(),
    };
    let mut decision = DecisionRequest {
        source_event: EventId("caller-source".into()),
        operation_id: OperationId("caller-op".into()),
        expected_revision: saved.ledger().revision(),
        rationale: "caller claims freshness".into(),
        changes: vec![Change::PrepareOwnedLocalRun(prepared.clone())],
    };
    assert!(
        f.store
            .transact(&f.id, saved.revision(), decision.clone())
            .is_err()
    );
    assert_eq!(f.store.load(&f.id)?, saved);
    decision.changes = vec![Change::PrepareRun(prepared)];
    let receipt = f.store.transact(&f.id, saved.revision(), decision)?;
    let before = fs::read(f.path())?;
    let replay = f.prepare("caller-source", "new input must be ignored")?;
    assert_eq!(replay, IntentPreparation::Historical { receipt });
    let loaded = f.store.load(&f.id)?;
    let run = loaded
        .ledger()
        .runs()
        .values()
        .next()
        .ok_or("missing run")?;
    assert_eq!(run.origin, RunOrigin::LegacyUnknown);
    assert_eq!(fs::read(f.path())?, before);
    let reference = RunRef {
        run_id: RunId("caller-run".into()),
        task_revision: 1,
        launch_id: run.session.launch_id.clone(),
    };
    assert!(f.retire("no-legacy-retirement", reference).is_err());
    Ok(())
}

#[test]
fn manager_intents_retirement_and_fresh_reprepare_use_distinct_identities_without_stopping()
-> TestResult {
    let f = Fixture::new()?;
    let (first, _) = committed(f.prepare("first", "first input")?)?;
    f.retire("retire", first.clone())?;
    let (second, _) = committed(f.prepare("second", "second input")?)?;
    assert_ne!(first, second);
    let saved = f.store.load(&f.id)?;
    let old = &saved.ledger().runs()[&first.run_id];
    let new = &saved.ledger().runs()[&second.run_id];
    assert_ne!(old.session.native_session_id, new.session.native_session_id);
    assert_ne!(old.location.location_id, new.location.location_id);
    assert_eq!(old.retired_by, Some(EventId("retire".into())));
    assert!(old.stopped_evidence.is_none() && new.stopped_evidence.is_none());
    assert!(!old.native_launch_attempted && !new.native_launch_attempted);
    assert_eq!(saved.local_native_launch_attempts(), 0);
    Ok(())
}

#[test]
fn manager_intents_manager_lock_and_cas_allow_only_one_concurrent_preparation() -> TestResult {
    let f = Fixture::new()?;
    let first = f.request("first-race", "first")?;
    let second = f.request("second-race", "second")?;
    let held = f.store.locked(&f.id)?;
    let allocations = Cell::new(0);
    assert!(matches!(
        prepare_with_allocator(&f.store, &f.catalog, first.clone(), || {
            allocations.set(allocations.get() + 1);
            allocate()
        }),
        Err(ManagerStoreError::Busy)
    ));
    assert_eq!(allocations.get(), 0);
    drop(held);
    let barrier = Barrier::new(2);
    let outcomes = std::thread::scope(|scope| {
        let a = scope.spawn(|| {
            barrier.wait();
            prepare_local_claude(&f.store, &f.catalog, first)
        });
        let b = scope.spawn(|| {
            barrier.wait();
            prepare_local_claude(&f.store, &f.catalog, second)
        });
        Ok::<_, Box<dyn std::error::Error>>((
            a.join().map_err(|_| "first fixture panic")?,
            b.join().map_err(|_| "second fixture panic")?,
        ))
    })?;
    assert_eq!(
        [&outcomes.0, &outcomes.1]
            .into_iter()
            .filter(|outcome| matches!(outcome, Ok(IntentPreparation::Committed { .. })))
            .count(),
        1
    );
    let saved = f.store.load(&f.id)?;
    assert_eq!(saved.ledger().runs().len(), 1);
    assert_eq!(saved.local_native_launch_attempts(), 0);
    Ok(())
}

#[cfg(windows)]
#[test]
fn manager_intents_failed_atomic_save_leaves_no_run_and_retry_creates_only_one_intent() -> TestResult
{
    let f = Fixture::new()?;
    let request = f.request("save-retry", "exact input")?;
    let before = fs::read(f.path())?;
    let original = fs::metadata(f.path())?.permissions();
    let mut readonly = original.clone();
    readonly.set_readonly(true);
    fs::set_permissions(f.path(), readonly)?;
    let failed = prepare_local_claude(&f.store, &f.catalog, request.clone());
    fs::set_permissions(f.path(), original)?;
    assert!(matches!(failed, Err(ManagerStoreError::Io(_))));
    assert_eq!(fs::read(f.path())?, before);
    assert!(f.store.load(&f.id)?.ledger().runs().is_empty());
    let (_, receipt) = committed(prepare_local_claude(&f.store, &f.catalog, request.clone())?)?;
    let saved = fs::read(f.path())?;
    assert_eq!(
        prepare_local_claude(&f.store, &f.catalog, request)?,
        IntentPreparation::Historical { receipt }
    );
    assert_eq!(fs::read(f.path())?, saved);
    assert_eq!(f.store.load(&f.id)?.ledger().runs().len(), 1);
    Ok(())
}

#[test]
fn manager_intents_directory_store_port_rejects_new_and_historical_owned_origin() -> TestResult {
    let f = Fixture::new()?;
    let seed = allocate();
    let mut held = f.store.locked(&f.id)?;
    let before = held.snapshot().clone();
    let bypass = DecisionRequest {
        source_event: EventId("directory-port-bypass".into()),
        operation_id: OperationId("directory-port-bypass".into()),
        expected_revision: before.ledger().revision(),
        rationale: "caller cannot use directory privilege to declare origin".into(),
        changes: vec![Change::PrepareOwnedLocalRun(RunRequest {
            id: seed.run_id,
            task_id: TaskId("task".into()),
            task_revision: 1,
            location: LocationSnapshot {
                location_id: seed.location_id,
                version: 1,
                host: ExecutionHost::Local,
                directory: f.catalog.projects[0].path.clone(),
            },
            session: seed.session,
            input: "bypass".into(),
        })],
    };
    assert!(
        held.transact_directory_start(before.revision(), bypass)
            .is_err()
    );
    assert_eq!(held.snapshot(), &before);
    drop(held);
    let (_, receipt) = committed(f.prepare("real-factory", "input")?)?;
    let mut held = f.store.locked(&f.id)?;
    let history = held
        .snapshot()
        .ledger()
        .history()
        .last()
        .ok_or("missing factory history")?
        .clone();
    let before = held.snapshot().clone();
    assert!(
        held.transact_directory_start(before.revision(), history.clone())
            .is_err()
    );
    assert_eq!(held.snapshot(), &before);
    drop(held);
    assert_eq!(
        f.store.transact(&f.id, before.revision(), history)?,
        receipt
    );
    Ok(())
}
