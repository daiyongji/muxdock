//! Owned temporary directories and synthetic host facts only; no Agent runs.
use super::*;

#[path = "manager_directory_actor_tests.rs"]
mod actor_tests;
use std::io::{self, Write};
use std::sync::{Arc, Mutex};

use muxdock_core::manager::{
    Agent, EventId, LocationSnapshot, OperationId, RunRef, RunRequest, SessionSnapshot, TaskId,
    TaskSpec,
};
use muxdock_core::manager_dispatch::{ControlStamp, InputPhase};
use muxdock_core::manager_messages::{
    MessageAttribution, MessageDirection, MessageDraft, MessageEvent, MessageId, MessageKind,
};
use muxdock_core::manager_observation::ClaudeTurnEvent;
use muxdock_core::manager_workspace::{ManagerSettings, WorkspaceChange};
use muxdock_core::project_catalog::{
    CATALOG_VERSION, CatalogSource, ProjectCatalog, ProjectSpec, ProjectTargetSpec,
};

use crate::manager_dispatcher::{ControlledInput, InputBinding};
use crate::manager_store::ManagerStoreError;

type TestResult = Result<(), Box<dyn std::error::Error>>;
type ProbeController = ControlledInput<ProbeWriter>;
type SharedProbe = Arc<Mutex<Probe>>;

struct Fixture {
    dir: tempfile::TempDir,
    store: FileManagerWorkspaces,
    first: DispatchTarget,
    second: DispatchTarget,
}

impl Fixture {
    fn new(shared: bool) -> Result<Self, Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let first_dir = dir.path().join("project-a");
        let second_dir = if shared {
            first_dir.join(".")
        } else {
            dir.path().join("project-b")
        };
        fs::create_dir_all(&first_dir)?;
        fs::create_dir_all(&second_dir)?;
        let store = FileManagerWorkspaces::at(dir.path().join("registry"));
        let first = Self::manager(&store, dir.path(), "first", &first_dir)?;
        let second = Self::manager(&store, dir.path(), "second", &second_dir)?;
        Ok(Self {
            dir,
            store,
            first,
            second,
        })
    }

    fn manager(
        store: &FileManagerWorkspaces,
        root: &Path,
        name: &str,
        directory: &Path,
    ) -> Result<DispatchTarget, Box<dyn std::error::Error>> {
        let manager = store.create(ManagerSettings {
            name: name.into(),
            workspace: root.join(format!("manager-{name}")),
            agent: Agent::ClaudeCode,
        })?;
        let catalog = ProjectCatalog {
            version: CATALOG_VERSION,
            source: CatalogSource::V2,
            ssh_hosts: vec![],
            projects: vec![ProjectSpec {
                id: "project".into(),
                name: "fixture".into(),
                target: ProjectTargetSpec::Local,
                path: directory.to_string_lossy().into(),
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
        let target = DispatchTarget {
            manager_id: manager.id().clone(),
            configuration_revision: 1,
            run: RunRef {
                run_id: muxdock_core::manager::RunId("run".into()),
                task_revision: 1,
                launch_id: format!("launch-{name}"),
            },
        };
        let saved = store.load(manager.id())?;
        store.transact(
            manager.id(),
            1,
            request(
                &saved,
                "prepare",
                vec![
                    Change::CreateTask {
                        id: TaskId("task".into()),
                        goal_id: None,
                        project_id: "project".into(),
                        spec: TaskSpec {
                            objective: "fixture".into(),
                            scope: "own directory".into(),
                            acceptance: "host facts".into(),
                        },
                    },
                    Change::PrepareRun(RunRequest {
                        id: target.run.run_id.clone(),
                        task_id: TaskId("task".into()),
                        task_revision: 1,
                        location: LocationSnapshot {
                            location_id: "original".into(),
                            version: 1,
                            host: ExecutionHost::Local,
                            directory: directory.to_string_lossy().into(),
                        },
                        session: SessionSnapshot {
                            agent: Agent::ClaudeCode,
                            launch_id: target.run.launch_id.clone(),
                            native_session_id: Some(format!("native-{name}")),
                        },
                        input: "fixture input".into(),
                    }),
                ],
            ),
        )?;
        Ok(target)
    }

    fn run(&self, target: &DispatchTarget) -> Result<Run, ManagerStoreError> {
        Ok(self.store.load(&target.manager_id)?.ledger().runs()[&target.run.run_id].clone())
    }

    fn commit(
        &self,
        target: &DispatchTarget,
        changes: Vec<Change>,
    ) -> Result<(), ManagerStoreError> {
        let saved = self.store.load(&target.manager_id)?;
        let source = format!("fixture-{}", saved.ledger().revision());
        self.store.transact(
            &target.manager_id,
            saved.revision(),
            request(&saved, &source, changes),
        )?;
        Ok(())
    }

    fn start(
        &self,
        target: &DispatchTarget,
        source: &str,
    ) -> Result<LockedManagerWorkspace, DispatchError> {
        let guard = DirectoryStartGuard::acquire(&self.store, &target.manager_id)?;
        let directory =
            VerifiedLocalDirectory::capture(Path::new(&self.run(target)?.location.directory))
                .map_err(DispatchError::Encoding)?;
        let decision = request(
            guard.snapshot(),
            source,
            vec![Change::BeginNativeLaunch {
                run: target.run.clone(),
            }],
        );
        guard.commit_start(target, &directory, decision)
    }

    fn controller(
        &self,
        target: &DispatchTarget,
    ) -> Result<(ProbeController, SharedProbe), Box<dyn std::error::Error>> {
        let run = self.run(target)?;
        let probe = Arc::new(Mutex::new(Probe::default()));
        let writer = ProbeWriter {
            store: self.store.clone(),
            target: target.clone(),
            probe: Arc::clone(&probe),
        };
        Ok((
            ControlledInput::new(
                InputBinding {
                    location: run.location,
                    session: run.session,
                },
                writer,
            ),
            probe,
        ))
    }
}

fn request(saved: &ManagerWorkspace, source: &str, changes: Vec<Change>) -> DecisionRequest {
    DecisionRequest {
        source_event: EventId(source.into()),
        operation_id: OperationId(source.into()),
        expected_revision: saved.ledger().revision(),
        rationale: "synthetic host fixture".into(),
        changes,
    }
}

#[derive(Default)]
struct Probe {
    bytes: Vec<u8>,
    writes: usize,
    fail_flush: bool,
    registry_held_externally: bool,
}
struct ProbeWriter {
    store: FileManagerWorkspaces,
    target: DispatchTarget,
    probe: Arc<Mutex<Probe>>,
}
impl Write for ProbeWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let outside_lock = self
            .probe
            .lock()
            .map_err(|_| io::Error::other("probe poisoned"))?
            .registry_held_externally;
        let registry = acquire_lock(&self.store.root().join("registry"));
        let registry = if outside_lock {
            if !matches!(registry, Err(ManagerStoreError::Busy)) {
                return Err(io::Error::other(
                    "fixture outside registry lock not observed",
                ));
            }
            None
        } else {
            Some(registry.map_err(io::Error::other)?)
        };
        if !matches!(
            self.store.locked(&self.target.manager_id),
            Err(ManagerStoreError::Busy)
        ) {
            return Err(io::Error::other(
                "Manager lock not held across actual writer",
            ));
        }
        let saved = self
            .store
            .load(&self.target.manager_id)
            .map_err(io::Error::other)?;
        let run = &saved.ledger().runs()[&self.target.run.run_id];
        if run.local_directory.is_none()
            || !run.native_input.as_ref().is_some_and(|input| {
                matches!(input.phase, InputPhase::Writing | InputPhase::Submitting)
            })
        {
            return Err(io::Error::other("writer preceded durable claim/start"));
        }
        drop(registry);
        let mut probe = self
            .probe
            .lock()
            .map_err(|_| io::Error::other("probe poisoned"))?;
        probe.bytes.extend_from_slice(bytes);
        probe.writes += 1;
        drop(probe);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        if self
            .probe
            .lock()
            .map_err(|_| io::Error::other("probe poisoned"))?
            .fail_flush
        {
            Err(io::Error::other("fixture flush failure"))
        } else {
            Ok(())
        }
    }
}

#[test]
fn manager_directory_coordinator_atomic_claim_releases_registry_but_keeps_manager_lock()
-> TestResult {
    let f = Fixture::new(true)?;
    let guard = DirectoryStartGuard::acquire(&f.store, &f.first.manager_id)?;
    assert!(matches!(
        DirectoryStartGuard::acquire(&f.store, &f.second.manager_id),
        Err(DispatchError::Store(ManagerStoreError::Busy))
    ));
    let blocked = f.dir.path().join("blocked-manager-workspace");
    assert!(matches!(
        f.store.create(ManagerSettings {
            name: "blocked".into(),
            workspace: blocked.clone(),
            agent: Agent::ClaudeCode
        }),
        Err(ManagerStoreError::Busy)
    ));
    assert!(!blocked.exists());
    let directory =
        VerifiedLocalDirectory::capture(Path::new(&f.run(&f.first)?.location.directory))?;
    let decision = request(
        guard.snapshot(),
        "start",
        vec![Change::BeginNativeLaunch {
            run: f.first.run.clone(),
        }],
    );
    let held = guard.commit_start(&f.first, &directory, decision)?;
    let history = held
        .snapshot()
        .ledger()
        .history()
        .last()
        .ok_or("missing start")?;
    assert!(matches!(
        history.changes.as_slice(),
        [
            Change::BindLocalDirectory { .. },
            Change::BeginNativeLaunch { .. }
        ]
    ));
    let registry = acquire_lock(&f.store.root().join("registry"))?;
    assert!(matches!(
        f.store.locked(&f.first.manager_id),
        Err(ManagerStoreError::Busy)
    ));
    drop(registry);
    assert!(f.start(&f.second, "contender").is_err());
    drop(held);
    assert!(f.start(&f.second, "contender-again").is_err());
    assert!(!f.run(&f.second)?.native_launch_attempted);
    Ok(())
}

#[test]
fn manager_directory_coordinator_distinct_directories_do_not_wait_for_other_manager_io()
-> TestResult {
    let f = Fixture::new(false)?;
    let first = f.start(&f.first, "first-start")?;
    let second = f.start(&f.second, "second-start")?;
    let registry = acquire_lock(&f.store.root().join("registry"))?;
    assert!(matches!(
        f.store.locked(&f.first.manager_id),
        Err(ManagerStoreError::Busy)
    ));
    assert!(matches!(
        f.store.locked(&f.second.manager_id),
        Err(ManagerStoreError::Busy)
    ));
    drop((registry, first, second));
    assert!(f.run(&f.first)?.local_directory.is_some());
    assert!(f.run(&f.second)?.local_directory.is_some());
    Ok(())
}

#[test]
fn manager_directory_coordinator_corrupt_or_legacy_unscoped_records_fail_closed() -> TestResult {
    for legacy in [false, true] {
        let f = Fixture::new(false)?;
        let path = f
            .store
            .root()
            .join(format!("{}.json", f.second.manager_id.as_str()));
        if legacy {
            let saved = f.store.load(&f.second.manager_id)?;
            let old_start = request(
                &saved,
                "legacy-start",
                vec![Change::BeginNativeLaunch {
                    run: f.second.run.clone(),
                }],
            );
            let mut json = serde_json::to_value(saved)?;
            json["ledger"]["version"] = 3.into();
            json["ledger"]["decisions"]
                .as_array_mut()
                .ok_or("missing decisions")?
                .push(serde_json::to_value(old_start)?);
            fs::write(path, serde_json::to_vec(&json)?)?;
            assert!(f.run(&f.second)?.native_launch_attempted);
        } else {
            fs::write(path, b"{SECRET_FOREIGN_RECORD")?;
        }
        let result = f.start(&f.first, "blocked-start");
        let error = result.err().ok_or("unverifiable registry admitted")?;
        assert!(!error.to_string().contains("SECRET_FOREIGN_RECORD"));
        assert!(!f.run(&f.first)?.native_launch_attempted);
        assert!(f.run(&f.first)?.local_directory.is_none());
    }
    Ok(())
}

#[test]
fn manager_directory_coordinator_replay_wrong_shape_and_uncoordinated_bind_are_not_permission()
-> TestResult {
    let f = Fixture::new(false)?;
    let held = f.start(&f.first, "same-source")?;
    drop(held);
    let before = f.store.load(&f.first.manager_id)?;
    assert!(f.start(&f.first, "same-source").is_err());
    assert_eq!(f.store.load(&f.first.manager_id)?, before);
    let guard = DirectoryStartGuard::acquire(&f.store, &f.second.manager_id)?;
    let directory =
        VerifiedLocalDirectory::capture(Path::new(&f.run(&f.second)?.location.directory))?;
    let malformed = request(guard.snapshot(), "wrong-shape", vec![]);
    assert!(
        guard
            .commit_start(&f.second, &directory, malformed)
            .is_err()
    );
    let saved = f.store.load(&f.second.manager_id)?;
    let bind = request(
        &saved,
        "raw-bind",
        vec![
            Change::BindLocalDirectory {
                run: f.second.run.clone(),
                identity: directory.identity().clone(),
            },
            Change::BeginNativeLaunch {
                run: f.second.run.clone(),
            },
        ],
    );
    assert!(
        f.store
            .transact(&f.second.manager_id, saved.revision(), bind)
            .is_err()
    );
    assert_eq!(f.store.load(&f.second.manager_id)?, saved);
    Ok(())
}

#[test]
fn manager_directory_coordinator_changed_capture_and_old_claim_name_cannot_be_reused() -> TestResult
{
    let f = Fixture::new(true)?;
    let run = f.run(&f.first)?;
    let original = Path::new(&run.location.directory);
    let directory = VerifiedLocalDirectory::capture(original)?;
    let held = f.start(&f.first, "first-start")?;
    drop(held);
    fs::rename(original, f.dir.path().join("retired-project"))?;
    fs::create_dir(original)?;
    assert!(directory.revalidate().is_err());
    let contender = VerifiedLocalDirectory::capture(original)?;
    assert!(!contender.identity().same_object(directory.identity()));
    assert!(f.start(&f.second, "replacement-start").is_err());
    assert!(f.run(&f.second)?.local_directory.is_none());
    Ok(())
}

fn submitted(
    f: &Fixture,
) -> Result<(ProbeController, ControlStamp, SharedProbe), Box<dyn std::error::Error>> {
    drop(f.start(&f.first, "fixture-owned-launch")?);
    let (input, probe) = f.controller(&f.first)?;
    let stamp = input.automatic_stamp()?;
    input.paste(
        &f.store,
        &f.first,
        &stamp,
        "synthetic fixture readiness",
        |text| Ok(text.as_bytes().to_vec()),
    )?;
    input.confirm_consumed(&f.store, &f.first, &stamp, "synthetic exact consumption")?;
    input.submit(&f.store, &f.first, &stamp, || Ok(vec![b'\r']))?;
    Ok((input, stamp, probe))
}

#[test]
fn manager_directory_coordinator_report_stop_hook_and_cancel_keep_claim_until_host_stop()
-> TestResult {
    let f = Fixture::new(true)?;
    let (_input, stamp, probe) = submitted(&f)?;
    assert_eq!(
        probe.lock().map_err(|_| "probe poisoned")?.bytes,
        b"fixture input\r"
    );
    f.commit(
        &f.first,
        vec![
            Change::ObserveClaudeTurn {
                run: f.first.run.clone(),
                event: ClaudeTurnEvent::PromptSubmitted {
                    control: stamp.clone(),
                    prompt: "fixture input".into(),
                },
            },
            Change::ObserveClaudeTurn {
                run: f.first.run.clone(),
                event: ClaudeTurnEvent::StopHook {
                    control: stamp,
                    stop_hook_active: false,
                },
            },
            Change::Started {
                run: f.first.run.clone(),
            },
            Change::Report {
                run: f.first.run.clone(),
                report: "reported result is not full cessation".into(),
            },
            Change::Message(MessageEvent::Append(MessageDraft {
                id: MessageId("cancel".into()),
                attribution: MessageAttribution {
                    task_id: TaskId("task".into()),
                    task_revision: 1,
                    run: Some(f.first.run.clone()),
                },
                direction: MessageDirection::Outbox,
                kind: MessageKind::CancelRequest,
                body: "cancel requested".into(),
            })),
        ],
    )?;
    let before = f.run(&f.first)?.local_directory;
    assert!(f.start(&f.second, "still-blocked").is_err());
    f.commit(
        &f.first,
        vec![Change::ConfirmStopped {
            run: f.first.run.clone(),
            evidence: "independent host fixture cessation".into(),
        }],
    )?;
    assert_eq!(f.run(&f.first)?.local_directory, before);
    drop(f.start(&f.second, "after-host-stop")?);
    Ok(())
}

#[test]
fn manager_directory_coordinator_claimed_submit_ignores_registry_lock_and_uncertainty_keeps_claim()
-> TestResult {
    let f = Fixture::new(false)?;
    drop(f.start(&f.first, "fixture-owned-launch")?);
    let (input, probe) = f.controller(&f.first)?;
    let stamp = input.automatic_stamp()?;
    input.paste(&f.store, &f.first, &stamp, "fixture readiness", |text| {
        Ok(text.as_bytes().to_vec())
    })?;
    input.confirm_consumed(&f.store, &f.first, &stamp, "fixture consumed")?;
    {
        let mut probe = probe.lock().map_err(|_| "probe poisoned")?;
        probe.registry_held_externally = true;
        probe.fail_flush = true;
    }
    let registry = acquire_lock(&f.store.root().join("registry"))?;
    assert!(matches!(
        input.submit(&f.store, &f.first, &stamp, || Ok(vec![b'\r'])),
        Err(DispatchError::Uncertain(_))
    ));
    drop(registry);
    let run = f.run(&f.first)?;
    assert_eq!(
        run.native_input.ok_or("no input")?.phase,
        InputPhase::Uncertain
    );
    assert!(run.local_directory.is_some() && run.stopped_evidence.is_none());
    assert_eq!(probe.lock().map_err(|_| "probe poisoned")?.writes, 2);
    Ok(())
}

#[test]
fn manager_directory_coordinator_rejects_noncanonical_json_record_names() -> TestResult {
    let f = Fixture::new(false)?;
    let canonical = f
        .store
        .root()
        .join(format!("{}.json", f.second.manager_id.as_str()));
    let noncanonical = f
        .store
        .root()
        .join(format!("{}.JSON", f.second.manager_id.as_str()));
    if cfg!(windows) {
        fs::rename(&canonical, &noncanonical)?;
    } else {
        fs::write(&noncanonical, b"{foreign uppercase record")?;
    }
    let before = f.store.load(&f.first.manager_id)?;
    assert!(f.start(&f.first, "noncanonical-blocked").is_err());
    assert_eq!(f.store.load(&f.first.manager_id)?, before);
    Ok(())
}

#[test]
fn manager_directory_coordinator_first_writing_atomically_claims_before_bytes() -> TestResult {
    let f = Fixture::new(true)?;
    let (input, probe) = f.controller(&f.first)?;
    let stamp = input.automatic_stamp()?;
    input.paste(&f.store, &f.first, &stamp, "fixture readiness", |text| {
        Ok(text.as_bytes().to_vec())
    })?;
    let saved = f.store.load(&f.first.manager_id)?;
    assert!(saved.ledger().history().iter().any(|decision| matches!(
        decision.changes.as_slice(),
        [
            Change::BindLocalDirectory { .. },
            Change::NativeInput {
                event: NativeInputEvent::Begin { .. },
                ..
            }
        ]
    )));
    let run = &saved.ledger().runs()[&f.first.run.run_id];
    assert!(run.local_directory.is_some());
    assert!(!run.native_launch_attempted);
    assert_eq!(
        run.native_input.as_ref().ok_or("missing input")?.phase,
        InputPhase::Written
    );
    assert_eq!(
        probe.lock().map_err(|_| "probe poisoned")?.bytes,
        b"fixture input"
    );
    assert!(f.start(&f.second, "conflicting-after-paste").is_err());
    let view = crate::manager_read::ManagerReader::new(f.store.clone(), f.first.manager_id.clone())
        .read(crate::manager_read::ReadQuery::Run {
            run_id: f.first.run.run_id.clone(),
        })?;
    assert_eq!(view.data["stored"]["local_directory_recorded"], true);
    assert!(view.snapshot_only);
    Ok(())
}

#[test]
fn manager_directory_coordinator_own_snapshot_claims_survive_missing_directory_entry() -> TestResult
{
    let f = Fixture::new(false)?;
    drop(f.start(&f.first, "original-start")?);
    let original = f.run(&f.first)?;
    let next = DispatchTarget {
        manager_id: f.first.manager_id.clone(),
        configuration_revision: 1,
        run: RunRef {
            run_id: muxdock_core::manager::RunId("next-run".into()),
            task_revision: 1,
            launch_id: "next-launch".into(),
        },
    };
    f.commit(
        &f.first,
        vec![
            Change::CreateTask {
                id: TaskId("next-task".into()),
                goal_id: None,
                project_id: "project".into(),
                spec: TaskSpec {
                    objective: "fixture".into(),
                    scope: "same directory".into(),
                    acceptance: "host facts".into(),
                },
            },
            Change::PrepareRun(RunRequest {
                id: next.run.run_id.clone(),
                task_id: TaskId("next-task".into()),
                task_revision: 1,
                location: original.location.clone(),
                session: SessionSnapshot {
                    agent: Agent::ClaudeCode,
                    launch_id: next.run.launch_id.clone(),
                    native_session_id: Some("next-native".into()),
                },
                input: "next input".into(),
            }),
        ],
    )?;
    let guard = DirectoryStartGuard::acquire(&f.store, &f.first.manager_id)?;
    let directory = VerifiedLocalDirectory::capture(Path::new(&original.location.directory))?;
    let decision = request(
        guard.snapshot(),
        "must-not-start",
        vec![Change::BeginNativeLaunch {
            run: next.run.clone(),
        }],
    );
    let record = f
        .store
        .root()
        .join(format!("{}.json", f.first.manager_id.as_str()));
    // Simulate loss of this fixture's own record after its locked snapshot was
    // loaded. Directory iteration alone must not erase known same-Manager claims.
    fs::remove_file(&record)?;
    assert!(guard.commit_start(&next, &directory, decision).is_err());
    assert!(!record.exists());
    Ok(())
}
