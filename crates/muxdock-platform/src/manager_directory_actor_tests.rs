//! Actor/Worker reservation integration with owned directories. Synthetic
//! archived child facts exercise scanning only; they are not runtime observations.
use super::*;
use muxdock_core::manager::RunId;
use muxdock_core::manager_session::{ManagerSessionId, ManagerSessionLaunch, ManagerSessionRef};
use muxdock_core::manager_workspace::NativeLaunchBudget;

fn actor_launch(
    saved: &ManagerWorkspace,
    directory: &VerifiedLocalDirectory,
    tag: &str,
) -> ManagerSessionLaunch {
    ManagerSessionLaunch {
        session: ManagerSessionRef {
            session_id: ManagerSessionId(format!("actor-{tag}")),
            launch_id: format!("actor-launch-{tag}"),
            native_session_id: "44444444-4444-4444-8444-444444444444".into(),
            control_generation: 0,
        },
        agent: Agent::ClaudeCode,
        workspace: saved.settings().workspace.clone(),
        directory: directory.identity().clone(),
    }
}
fn start_actor(
    f: &Fixture,
    id: &ManagerId,
    source: &str,
) -> Result<LockedManagerWorkspace, DispatchError> {
    let guard = DirectoryStartGuard::acquire(&f.store, id)?;
    let directory = VerifiedLocalDirectory::capture(&guard.snapshot().settings().workspace)
        .map_err(DispatchError::Encoding)?;
    let launch = actor_launch(guard.snapshot(), &directory, source);
    let decision = request(
        guard.snapshot(),
        source,
        vec![Change::BeginManagerSession { launch }],
    );
    guard.commit_manager_start(&directory, decision)
}
fn worker_at(
    f: &Fixture,
    id: &ManagerId,
    directory: &Path,
    tag: &str,
) -> Result<DispatchTarget, Box<dyn std::error::Error>> {
    let catalog = ProjectCatalog {
        version: CATALOG_VERSION,
        source: CatalogSource::V2,
        ssh_hosts: vec![],
        projects: vec![ProjectSpec {
            id: tag.into(),
            name: tag.into(),
            target: ProjectTargetSpec::Local,
            path: directory.to_str().ok_or("fixture path not UTF-8")?.into(),
        }],
    };
    let before = f.store.load(id)?;
    let saved = f.store.revise(
        id,
        before.revision(),
        &[WorkspaceChange::LinkProject {
            project_id: tag.into(),
            agent: None,
        }],
        &catalog,
    )?;
    let reference = RunRef {
        run_id: RunId(tag.into()),
        task_revision: 1,
        launch_id: format!("worker-launch-{tag}"),
    };
    f.store.transact(
        id,
        saved.revision(),
        request(
            &saved,
            &format!("prepare-{tag}"),
            vec![
                Change::CreateTask {
                    id: TaskId(tag.into()),
                    goal_id: None,
                    project_id: tag.into(),
                    spec: TaskSpec {
                        objective: tag.into(),
                        scope: "fixture directory".into(),
                        acceptance: "no native launch".into(),
                    },
                },
                Change::PrepareRun(RunRequest {
                    id: reference.run_id.clone(),
                    task_id: TaskId(tag.into()),
                    task_revision: 1,
                    location: LocationSnapshot {
                        location_id: tag.into(),
                        version: 1,
                        host: ExecutionHost::Local,
                        directory: directory.to_str().ok_or("fixture path not UTF-8")?.into(),
                    },
                    session: SessionSnapshot {
                        agent: Agent::ClaudeCode,
                        launch_id: reference.launch_id.clone(),
                        native_session_id: Some(format!("worker-native-{tag}")),
                    },
                    input: "fixture worker input".into(),
                }),
            ],
        ),
    )?;
    Ok(DispatchTarget {
        manager_id: id.clone(),
        run: reference,
        configuration_revision: saved.revision(),
    })
}
fn record_path(f: &Fixture, id: &ManagerId) -> std::path::PathBuf {
    f.store.root().join(format!("{}.json", id.as_str()))
}
fn synthetic_exit(f: &Fixture, id: &ManagerId) -> TestResult {
    // Construct persisted test data through core replay only. Production can
    // record these facts solely with the runtime's unconstructible observer token.
    let path = record_path(f, id);
    let _held = acquire_lock(&path)?;
    let mut saved = f.store.load(id)?;
    let session = saved
        .ledger()
        .manager_session()
        .ok_or("actor missing")?
        .launch
        .session
        .clone();
    for (tag, change) in [
        (
            "synthetic-child",
            Change::RecordManagerSessionChild {
                session: session.clone(),
                pid: 4242,
            },
        ),
        (
            "synthetic-exit",
            Change::ObserveManagerSessionExit { session, pid: 4242 },
        ),
    ] {
        let decision = request(&saved, tag, vec![change]);
        saved.transact(saved.revision(), decision)?;
    }
    crate::manager_store::write_document(&path, &saved, false)?;
    Ok(())
}

#[test]
fn manager_directory_actor_start_retains_manager_lock_and_never_emits_worker_actions() -> TestResult
{
    let f = Fixture::new(false)?;
    let before = f.store.load(&f.first.manager_id)?;
    let held = start_actor(&f, &f.first.manager_id, "actor-start")?;
    let saved = held.snapshot();
    assert_eq!(saved.revision(), before.revision());
    assert_eq!(saved.ledger().revision(), before.ledger().revision() + 1);
    assert_eq!(saved.ledger().runs(), before.ledger().runs());
    assert_eq!(saved.ledger().tasks(), before.ledger().tasks());
    assert_eq!(
        saved.local_native_launch_attempts(),
        before.local_native_launch_attempts() + 1
    );
    let actor = saved.ledger().manager_session().ok_or("actor missing")?;
    assert!(actor.child_pid.is_none() && !actor.binding_observed && !actor.exit_observed);
    let receipt = saved
        .ledger()
        .decision(&EventId("actor-start".into()))
        .ok_or("receipt missing")?;
    assert!(receipt.actions.is_empty());
    let registry = acquire_lock(&f.store.root().join("registry"))?;
    assert!(matches!(
        f.store.locked(&f.first.manager_id),
        Err(ManagerStoreError::Busy)
    ));
    drop(registry);
    // A different Manager/directory remains usable while the Actor's original
    // file lock is held across the runtime's future spawn and child receipt.
    let other = f.start(&f.second, "other-worker-start")?;
    drop((other, held));
    let saved = f.store.load(&f.first.manager_id)?;
    let decision = saved
        .ledger()
        .history()
        .last()
        .ok_or("start missing")?
        .clone();
    let old = saved.clone();
    let guard = DirectoryStartGuard::acquire(&f.store, &f.first.manager_id)?;
    let directory = VerifiedLocalDirectory::capture(&saved.settings().workspace)?;
    assert!(matches!(
        guard.commit_manager_start(&directory, decision.clone()),
        Err(DispatchError::Blocked(
            "replayed Manager start is not spawn permission"
        ))
    ));
    assert_eq!(f.store.load(&f.first.manager_id)?, old);
    // Ordinary source replay returns only history, never a start guard.
    let historical = f
        .store
        .transact(&f.first.manager_id, saved.revision(), decision)?;
    assert!(historical.actions.is_empty());
    assert_eq!(f.store.load(&f.first.manager_id)?, old);
    Ok(())
}

#[test]
fn manager_directory_actor_claim_blocks_worker_in_same_or_other_manager() -> TestResult {
    for same_manager in [true, false] {
        let f = Fixture::new(false)?;
        drop(start_actor(&f, &f.first.manager_id, "actor-start")?);
        let actor_snapshot = f.store.load(&f.first.manager_id)?;
        let workspace = actor_snapshot.settings().workspace.clone();
        let id = if same_manager {
            &f.first.manager_id
        } else {
            &f.second.manager_id
        };
        let worker = worker_at(&f, id, &workspace.join("."), "contending-worker")?;
        let before = f.store.load(id)?;
        assert!(matches!(
            f.start(&worker, "blocked-worker"),
            Err(DispatchError::Blocked(
                "an original Manager session still reserves this local directory"
            ))
        ));
        assert_eq!(f.store.load(id)?, before);
        assert!(f.run(&worker)?.local_directory.is_none());
    }
    Ok(())
}

#[test]
fn manager_directory_worker_claim_blocks_actor_in_same_or_other_manager() -> TestResult {
    for same_manager in [true, false] {
        let f = Fixture::new(false)?;
        let workspace = f
            .store
            .load(&f.first.manager_id)?
            .settings()
            .workspace
            .clone();
        let id = if same_manager {
            &f.first.manager_id
        } else {
            &f.second.manager_id
        };
        let worker = worker_at(&f, id, &workspace, "existing-worker")?;
        drop(f.start(&worker, "worker-start")?);
        let before = f.store.load(&f.first.manager_id)?;
        assert!(matches!(
            start_actor(&f, &f.first.manager_id, "blocked-actor"),
            Err(DispatchError::Blocked(
                "another original Run still reserves this local directory"
            ))
        ));
        assert_eq!(f.store.load(&f.first.manager_id)?, before);
        assert!(before.ledger().manager_session().is_none());
    }
    Ok(())
}

#[test]
fn manager_directory_actor_exit_and_renamed_object_keep_original_directory_reservations()
-> TestResult {
    let f = Fixture::new(false)?;
    drop(start_actor(&f, &f.first.manager_id, "actor-start")?);
    synthetic_exit(&f, &f.first.manager_id)?;
    let original = f.store.load(&f.first.manager_id)?;
    let actor = original.ledger().manager_session().ok_or("actor missing")?;
    assert!(actor.exit_observed);
    let path = original.settings().workspace.clone();
    let moved = f.dir.path().join("moved-manager-workspace");
    fs::rename(&path, &moved)?;
    fs::create_dir(&path)?;
    let new_object = VerifiedLocalDirectory::capture(&path)?;
    assert!(!new_object.identity().same_object(&actor.launch.directory));
    for (tag, directory) in [
        ("retained-name", path.as_path()),
        ("retained-object", moved.as_path()),
    ] {
        let worker = worker_at(&f, &f.second.manager_id, directory, tag)?;
        assert!(matches!(
            f.start(&worker, &format!("blocked-{tag}")),
            Err(DispatchError::Blocked(
                "an original Manager session still reserves this local directory"
            ))
        ));
        assert!(f.run(&worker)?.local_directory.is_none());
    }
    assert_eq!(f.store.load(&f.first.manager_id)?, original);
    Ok(())
}

#[test]
fn manager_directory_actor_ordinary_and_worker_store_ports_cannot_record_actor_facts() -> TestResult
{
    let f = Fixture::new(false)?;
    let saved = f.store.load(&f.first.manager_id)?;
    let directory = VerifiedLocalDirectory::capture(&saved.settings().workspace)?;
    let launch = actor_launch(&saved, &directory, "forbidden");
    let session = launch.session.clone();
    for (index, change) in [
        Change::BeginManagerSession { launch },
        Change::RecordManagerSessionChild {
            session: session.clone(),
            pid: 99,
        },
        Change::ObserveManagerSessionBinding {
            session: session.clone(),
            pid: 99,
        },
        Change::ObserveManagerSessionExit { session, pid: 99 },
    ]
    .into_iter()
    .enumerate()
    {
        let decision = request(&saved, &format!("forbidden-{index}"), vec![change]);
        assert!(
            matches!(f.store.transact(&f.first.manager_id,saved.revision(),decision.clone()),Err(ManagerStoreError::Format(reason)) if reason == "new Manager actor events require coordinated start or owned runtime observation")
        );
        let mut locked = f.store.locked(&f.first.manager_id)?;
        assert!(
            matches!(locked.transact(saved.revision(),decision.clone()),Err(ManagerStoreError::Format(reason)) if reason == "new Manager actor events require coordinated start or owned runtime observation")
        );
        assert!(
            matches!(locked.transact_directory_start(saved.revision(),decision),Err(ManagerStoreError::Format(reason)) if reason == "Worker directory start cannot record Manager actor events")
        );
    }
    assert_eq!(f.store.load(&f.first.manager_id)?, saved);
    Ok(())
}

#[test]
fn manager_directory_actor_requires_exact_witness_single_event_and_available_budget() -> TestResult
{
    let f = Fixture::new(false)?;
    let saved = f.store.load(&f.first.manager_id)?;
    let directory = VerifiedLocalDirectory::capture(&saved.settings().workspace)?;
    let other =
        VerifiedLocalDirectory::capture(&f.store.load(&f.second.manager_id)?.settings().workspace)?;
    let launch = actor_launch(&saved, &directory, "original");
    for changes in [
        vec![],
        vec![
            Change::BeginManagerSession {
                launch: launch.clone(),
            },
            Change::BeginNativeLaunch {
                run: f.first.run.clone(),
            },
        ],
    ] {
        let guard = DirectoryStartGuard::acquire(&f.store, &f.first.manager_id)?;
        assert!(matches!(
            guard.commit_manager_start(&directory, request(&saved, "wrong-shape", changes)),
            Err(DispatchError::Blocked(
                "Manager start requires one original actor start"
            ))
        ));
    }
    let guard = DirectoryStartGuard::acquire(&f.store, &f.first.manager_id)?;
    assert!(matches!(
        guard.commit_manager_start(
            &other,
            request(
                &saved,
                "wrong-witness",
                vec![Change::BeginManagerSession { launch }]
            )
        ),
        Err(DispatchError::Blocked(
            "Manager start does not match its original workspace witness"
        ))
    ));
    assert_eq!(f.store.load(&f.first.manager_id)?, saved);
    let budgeted = f.store.revise(
        &f.first.manager_id,
        saved.revision(),
        &[WorkspaceChange::SetNativeLaunchBudget {
            budget: NativeLaunchBudget::Limited(0),
        }],
        &ProjectCatalog {
            version: CATALOG_VERSION,
            source: CatalogSource::V2,
            ssh_hosts: vec![],
            projects: vec![],
        },
    )?;
    assert!(matches!(
        start_actor(&f, &f.first.manager_id, "budget-rejected"),
        Err(DispatchError::Store(ManagerStoreError::Workspace(
            muxdock_core::manager_workspace::WorkspaceError::LocalNativeLaunchBudgetExceeded {
                limit: 0,
                ..
            }
        )))
    ));
    assert_eq!(f.store.load(&f.first.manager_id)?, budgeted);
    assert!(budgeted.ledger().manager_session().is_none());
    Ok(())
}

#[test]
fn manager_directory_actor_start_rejects_legacy_unscoped_or_corrupt_other_activity() -> TestResult {
    for legacy in [true, false] {
        let f = Fixture::new(false)?;
        let path = record_path(&f, &f.second.manager_id);
        if legacy {
            let saved = f.store.load(&f.second.manager_id)?;
            let old_start = request(
                &saved,
                "legacy-unscoped",
                vec![Change::BeginNativeLaunch {
                    run: f.second.run.clone(),
                }],
            );
            let mut value = serde_json::to_value(saved)?;
            value["ledger"]["version"] = 3.into();
            value["ledger"]["decisions"]
                .as_array_mut()
                .ok_or("journal missing")?
                .push(serde_json::to_value(old_start)?);
            fs::write(path, serde_json::to_vec(&value)?)?;
        } else {
            fs::write(path, b"{PRIVATE_BROKEN_MANAGER")?;
        }
        let before = f.store.load(&f.first.manager_id)?;
        let error = start_actor(&f, &f.first.manager_id, "blocked")
            .err()
            .ok_or("unverified registry admitted")?;
        assert!(!error.to_string().contains("PRIVATE_BROKEN_MANAGER"));
        assert_eq!(f.store.load(&f.first.manager_id)?, before);
    }
    Ok(())
}

#[test]
fn manager_directory_actor_scans_bound_all_entries_and_known_manager_snapshots() -> TestResult {
    let f = Fixture::new(false)?;
    for index in 0..4 {
        fs::write(
            f.store.root().join(format!("non-manager-{index}.tmp")),
            b"ignored file",
        )?;
    }
    let guard = DirectoryStartGuard::acquire(&f.store, &f.first.manager_id)?;
    let directory = VerifiedLocalDirectory::capture(&guard.snapshot().settings().workspace)?;
    let entries = fs::read_dir(f.store.root())?.count();
    assert!(matches!(
        guard.scan_registry_limited(
            None,
            directory.identity(),
            entries - 1,
            MAX_DIRECTORY_MANAGERS
        ),
        Err(DispatchError::Blocked(
            "directory registry entry limit exceeded"
        ))
    ));
    assert!(matches!(
        guard.scan_registry_limited(None, directory.identity(), entries, 1),
        Err(DispatchError::Blocked(
            "directory registry Manager limit exceeded"
        ))
    ));
    guard.scan_registry_limited(None, directory.identity(), entries, 2)?;
    assert!(guard.snapshot().ledger().manager_session().is_none());
    Ok(())
}

#[test]
fn manager_directory_actor_known_own_claim_is_not_lost_when_record_entry_disappears() -> TestResult
{
    let f = Fixture::new(false)?;
    drop(start_actor(&f, &f.first.manager_id, "actor-start")?);
    let workspace = f
        .store
        .load(&f.first.manager_id)?
        .settings()
        .workspace
        .clone();
    let worker = worker_at(&f, &f.first.manager_id, &workspace, "same-manager-worker")?;
    let guard = DirectoryStartGuard::acquire(&f.store, &f.first.manager_id)?;
    let directory = VerifiedLocalDirectory::capture(&workspace)?;
    let decision = request(
        guard.snapshot(),
        "worker-start",
        vec![Change::BeginNativeLaunch {
            run: worker.run.clone(),
        }],
    );
    let path = record_path(&f, &f.first.manager_id);
    fs::remove_file(&path)?;
    assert!(matches!(
        guard.commit_start(&worker, &directory, decision),
        Err(DispatchError::Blocked(
            "an original Manager session still reserves this local directory"
        ))
    ));
    assert!(!path.exists());
    Ok(())
}

#[cfg(windows)]
#[test]
fn manager_directory_actor_failed_save_returns_no_guard_and_keeps_actor_absent() -> TestResult {
    struct RestorePermission {
        path: std::path::PathBuf,
        original: fs::Permissions,
    }
    impl Drop for RestorePermission {
        fn drop(&mut self) {
            let _ = fs::set_permissions(&self.path, self.original.clone());
        }
    }
    let f = Fixture::new(false)?;
    let path = record_path(&f, &f.first.manager_id);
    let saved = f.store.load(&f.first.manager_id)?;
    let before = fs::read(&path)?;
    let restore = RestorePermission {
        path: path.clone(),
        original: fs::metadata(&path)?.permissions(),
    };
    let mut readonly = restore.original.clone();
    readonly.set_readonly(true);
    fs::set_permissions(&path, readonly)?;
    let result = start_actor(&f, &f.first.manager_id, "failed-save");
    drop(restore);
    assert!(matches!(
        result,
        Err(DispatchError::Store(ManagerStoreError::Io(_)))
    ));
    assert_eq!(fs::read(&path)?, before);
    assert_eq!(f.store.load(&f.first.manager_id)?, saved);
    assert!(saved.ledger().manager_session().is_none());
    Ok(())
}
