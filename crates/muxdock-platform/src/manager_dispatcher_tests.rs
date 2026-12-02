use super::*;

#[path = "manager_dependency_dispatch_tests.rs"]
mod dependency_tests;

#[path = "manager_cancellation_dispatch_tests.rs"]
mod cancellation_tests;

#[path = "manager_request_dispatch_tests.rs"]
mod request_tests;

#[path = "manager_input_observation_tests.rs"]
mod observation_tests;

use std::fs;
use std::sync::{Arc, Mutex as TraceMutex};

use muxdock_core::manager::{Agent, ExecutionHost, RunId, RunRequest, TaskId, TaskSpec};
use muxdock_core::manager_workspace::{ManagerSettings, WorkspaceChange};
use muxdock_core::project_catalog::{
    CATALOG_VERSION, CatalogSource, ProjectCatalog, ProjectSpec, ProjectTargetSpec,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Fixture {
    dir: tempfile::TempDir,
    store: FileManagerWorkspaces,
    target: DispatchTarget,
    binding: InputBinding,
    catalog: ProjectCatalog,
}
impl Fixture {
    fn new(input: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let project = dir.path().join("project");
        fs::create_dir(&project)?;
        let project = fs::canonicalize(project)?;
        let catalog = ProjectCatalog {
            version: CATALOG_VERSION,
            source: CatalogSource::V2,
            ssh_hosts: Vec::new(),
            projects: vec![ProjectSpec {
                id: "project".into(),
                name: "fixture".into(),
                path: project.to_string_lossy().into(),
                target: ProjectTargetSpec::Local,
            }],
        };
        let store = FileManagerWorkspaces::at(dir.path().join("registry"));
        let manager = store.create(ManagerSettings {
            name: "manager fixture".into(),
            workspace: dir.path().join("management"),
            agent: Agent::Codex,
        })?;
        store.revise(
            manager.id(),
            0,
            &[WorkspaceChange::LinkProject {
                project_id: "project".into(),
                agent: None,
            }],
            &catalog,
        )?;
        let binding = InputBinding {
            location: LocationSnapshot {
                location_id: "location-a".into(),
                version: 1,
                host: ExecutionHost::Local,
                directory: project.to_string_lossy().into(),
            },
            session: SessionSnapshot {
                agent: Agent::Codex,
                launch_id: "fixture-launch".into(),
                native_session_id: None,
            },
        };
        let target = DispatchTarget {
            manager_id: manager.id().clone(),
            configuration_revision: 1,
            run: RunRef {
                run_id: RunId("run".into()),
                task_revision: 1,
                launch_id: binding.session.launch_id.clone(),
            },
        };
        let result = Self {
            dir,
            store,
            target,
            binding,
            catalog,
        };
        result.commit(vec![
            Change::CreateTask {
                id: TaskId("task".into()),
                goal_id: None,
                project_id: "project".into(),
                spec: TaskSpec {
                    objective: "fixture".into(),
                    scope: "temporary files".into(),
                    acceptance: "observed".into(),
                },
            },
            Change::PrepareRun(RunRequest {
                id: result.target.run.run_id.clone(),
                task_id: TaskId("task".into()),
                task_revision: 1,
                location: result.binding.location.clone(),
                session: result.binding.session.clone(),
                input: input.into(),
            }),
        ])?;
        Ok(result)
    }
    fn commit(&self, changes: Vec<Change>) -> Result<(), ManagerStoreError> {
        let saved = self.store.load(&self.target.manager_id)?;
        let id = generate_catalog_id("fixture-event");
        self.store.transact(
            &self.target.manager_id,
            saved.revision(),
            DecisionRequest {
                source_event: EventId(id.clone()),
                operation_id: OperationId(id),
                expected_revision: saved.ledger().revision(),
                rationale: "fixture host observation".into(),
                changes,
            },
        )?;
        Ok(())
    }
    fn phase(&self) -> Result<Option<InputPhase>, ManagerStoreError> {
        Ok(
            self.store.load(&self.target.manager_id)?.ledger().runs()[&self.target.run.run_id]
                .native_input
                .as_ref()
                .map(|input| input.phase),
        )
    }
    #[cfg(windows)]
    fn record_path(&self) -> std::path::PathBuf {
        self.store
            .root()
            .join(format!("{}.json", self.target.manager_id.as_str()))
    }
}

#[derive(Default)]
struct Trace {
    bytes: Vec<u8>,
    phases: Vec<InputPhase>,
}
#[derive(Clone, Copy)]
enum Failure {
    None,
    Partial,
    Flush,
}

struct TraceWriter {
    store: FileManagerWorkspaces,
    target: DispatchTarget,
    trace: Arc<TraceMutex<Trace>>,
    failure: Failure,
    after_write: Option<Box<dyn FnMut() -> io::Result<()> + Send>>,
}
impl TraceWriter {
    fn new(fixture: &Fixture, failure: Failure) -> (Self, Arc<TraceMutex<Trace>>) {
        let trace = Arc::new(TraceMutex::new(Trace::default()));
        (
            Self {
                store: fixture.store.clone(),
                target: fixture.target.clone(),
                trace: Arc::clone(&trace),
                failure,
                after_write: None,
            },
            trace,
        )
    }
}
impl Write for TraceWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let saved = self
            .store
            .load(&self.target.manager_id)
            .map_err(io::Error::other)?;
        let phase = saved.ledger().runs()[&self.target.run.run_id]
            .native_input
            .as_ref()
            .ok_or_else(|| io::Error::other("write happened before durable native input"))?
            .phase;
        if matches!(phase, InputPhase::Writing | InputPhase::Submitting) {
            let conflict = self.store.transact(
                &self.target.manager_id,
                saved.revision(),
                DecisionRequest {
                    source_event: EventId("competing".into()),
                    operation_id: OperationId("competing".into()),
                    expected_revision: saved.ledger().revision(),
                    rationale: "lock assertion".into(),
                    changes: Vec::new(),
                },
            );
            if !matches!(conflict, Err(ManagerStoreError::Busy)) {
                return Err(io::Error::other(
                    "record lock was released before actual write",
                ));
            }
        }
        let mut trace = self
            .trace
            .lock()
            .map_err(|_| io::Error::other("trace poisoned"))?;
        if matches!(self.failure, Failure::Partial) && !trace.bytes.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "fixture partial write",
            ));
        }
        let count = if matches!(self.failure, Failure::Partial) {
            bytes.len().min(3)
        } else {
            bytes.len()
        };
        trace.bytes.extend_from_slice(&bytes[..count]);
        trace.phases.push(phase);
        drop(trace);
        if let Some(after) = &mut self.after_write {
            after()?;
        }
        Ok(count)
    }
    fn flush(&mut self) -> io::Result<()> {
        if matches!(self.failure, Failure::Flush) {
            Err(io::Error::other("fixture flush failure"))
        } else {
            Ok(())
        }
    }
}
fn bytes(trace: &TraceMutex<Trace>) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    Ok(trace.lock().map_err(|_| "trace poisoned")?.bytes.clone())
}
const PLAIN: fn(&str) -> io::Result<Vec<u8>> = |text| Ok(text.as_bytes().to_vec());

#[test]
fn writes_are_persisted_first_and_paste_submit_started_are_separate() -> TestResult {
    let fixture = Fixture::new("fixture 青 task")?;
    let (writer, trace) = TraceWriter::new(&fixture, Failure::None);
    let controller = ControlledInput::new(fixture.binding.clone(), writer);
    let stamp = controller.automatic_stamp()?;
    assert_eq!(
        controller.paste(
            &fixture.store,
            &fixture.target,
            &stamp,
            "verified ready",
            PLAIN
        )?,
        InputPhase::Written
    );
    assert_eq!(bytes(&trace)?, "fixture 青 task".as_bytes());
    assert!(
        controller
            .paste(
                &fixture.store,
                &fixture.target,
                &stamp,
                "ready again",
                PLAIN
            )
            .is_err()
    );
    assert!(
        controller
            .submit(&fixture.store, &fixture.target, &stamp, || Ok(vec![b'\r']))
            .is_err()
    );
    controller.confirm_consumed(
        &fixture.store,
        &fixture.target,
        &stamp,
        "exact input observed",
    )?;
    assert_eq!(
        controller.submit(&fixture.store, &fixture.target, &stamp, || Ok(vec![b'\r']))?,
        InputPhase::Submitted
    );
    assert_eq!(bytes(&trace)?, "fixture 青 task\r".as_bytes());
    assert_eq!(
        trace.lock().map_err(|_| "trace poisoned")?.phases,
        vec![InputPhase::Writing, InputPhase::Submitting]
    );
    assert!(
        !fixture
            .store
            .load(&fixture.target.manager_id)?
            .ledger()
            .runs()[&fixture.target.run.run_id]
            .started
    );
    assert!(
        controller
            .submit(&fixture.store, &fixture.target, &stamp, || Ok(vec![b'\r']))
            .is_err()
    );
    fixture.commit(vec![Change::Started {
        run: fixture.target.run.clone(),
    }])?;
    assert!(
        fixture
            .store
            .load(&fixture.target.manager_id)?
            .ledger()
            .runs()[&fixture.target.run.run_id]
            .started
    );
    assert_eq!(bytes(&trace)?, "fixture 青 task\r".as_bytes());
    Ok(())
}

#[test]
fn partial_write_and_flush_failure_are_durable_and_never_automatically_retried() -> TestResult {
    for failure in [Failure::Partial, Failure::Flush] {
        let fixture = Fixture::new("input-not-to-repeat")?;
        let (writer, trace) = TraceWriter::new(&fixture, failure);
        let controller = ControlledInput::new(fixture.binding.clone(), writer);
        let stamp = controller.automatic_stamp()?;
        assert!(matches!(
            controller.paste(&fixture.store, &fixture.target, &stamp, "verified", PLAIN),
            Err(DispatchError::Uncertain(_))
        ));
        assert_eq!(fixture.phase()?, Some(InputPhase::Uncertain));
        let original = bytes(&trace)?;
        assert!(
            controller
                .paste(&fixture.store, &fixture.target, &stamp, "again", PLAIN)
                .is_err()
        );
        let (writer, second) = TraceWriter::new(&fixture, Failure::None);
        let restarted = ControlledInput::new(fixture.binding.clone(), writer);
        let stamp = restarted.automatic_stamp()?;
        assert!(
            restarted
                .paste(&fixture.store, &fixture.target, &stamp, "reopened", PLAIN)
                .is_err()
        );
        assert!(
            restarted
                .submit(&fixture.store, &fixture.target, &stamp, || Ok(vec![b'\r']))
                .is_err()
        );
        assert_eq!(bytes(&trace)?, original);
        assert!(bytes(&second)?.is_empty());
    }
    Ok(())
}

#[test]
fn human_input_revokes_queued_automation_and_return_requires_reconciliation() -> TestResult {
    let fixture = Fixture::new("automatic")?;
    let (writer, trace) = TraceWriter::new(&fixture, Failure::None);
    let controller = ControlledInput::new(fixture.binding.clone(), writer);
    let old = controller.automatic_stamp()?;
    controller.paste(&fixture.store, &fixture.target, &old, "verified", PLAIN)?;
    controller.write_human(b" human draft")?;
    assert!(controller.automatic_stamp().is_err());
    assert!(
        controller
            .submit(&fixture.store, &fixture.target, &old, || Ok(vec![b'\r']))
            .is_err()
    );
    let new = controller.reclaim_after_verification("host checked current editor")?;
    assert_ne!(new, old);
    assert!(
        controller
            .confirm_consumed(&fixture.store, &fixture.target, &old, "stale observation")
            .is_err()
    );
    assert!(
        controller
            .confirm_consumed(
                &fixture.store,
                &fixture.target,
                &new,
                "new control, old input"
            )
            .is_err()
    );
    assert_eq!(bytes(&trace)?, b"automatic human draft");
    Ok(())
}

#[test]
fn reopened_written_or_consumed_input_cannot_submit_with_a_fresh_controller() -> TestResult {
    for consumed in [false, true] {
        let fixture = Fixture::new("only once")?;
        let (writer, _) = TraceWriter::new(&fixture, Failure::None);
        let first = ControlledInput::new(fixture.binding.clone(), writer);
        let old = first.automatic_stamp()?;
        first.paste(&fixture.store, &fixture.target, &old, "ready", PLAIN)?;
        if consumed {
            first.confirm_consumed(&fixture.store, &fixture.target, &old, "consumed")?;
        }
        drop(first);
        let (writer, trace) = TraceWriter::new(&fixture, Failure::None);
        let fresh = ControlledInput::new(fixture.binding.clone(), writer);
        let stamp = fresh.automatic_stamp()?;
        assert_ne!(stamp.controller_id, old.controller_id);
        assert!(
            fresh
                .confirm_consumed(&fixture.store, &fixture.target, &stamp, "recovered")
                .is_err()
        );
        assert!(
            fresh
                .submit(&fixture.store, &fixture.target, &stamp, || Ok(vec![b'\r']))
                .is_err()
        );
        assert!(bytes(&trace)?.is_empty());
    }
    Ok(())
}

#[test]
fn changed_scope_revision_or_writer_binding_prevents_any_input() -> TestResult {
    let fixture = Fixture::new("must not write")?;
    let (writer, trace) = TraceWriter::new(&fixture, Failure::None);
    let mut wrong = fixture.binding.clone();
    wrong.location.directory.push_str("-other");
    let controller = ControlledInput::new(wrong, writer);
    assert!(
        controller
            .paste(
                &fixture.store,
                &fixture.target,
                &controller.automatic_stamp()?,
                "verified",
                PLAIN
            )
            .is_err()
    );
    assert!(bytes(&trace)?.is_empty());

    let (writer, trace) = TraceWriter::new(&fixture, Failure::None);
    let controller = ControlledInput::new(fixture.binding.clone(), writer);
    let stamp = controller.automatic_stamp()?;
    fixture.store.revise(
        &fixture.target.manager_id,
        1,
        &[WorkspaceChange::UnlinkProject {
            project_id: "project".into(),
        }],
        &fixture.catalog,
    )?;
    assert!(
        controller
            .paste(
                &fixture.store,
                &fixture.target,
                &stamp,
                "stale config",
                PLAIN
            )
            .is_err()
    );
    let mut target = fixture.target.clone();
    target.configuration_revision = 2;
    assert!(
        controller
            .paste(&fixture.store, &target, &stamp, "unlinked", PLAIN)
            .is_err()
    );
    assert_eq!(fixture.phase()?, None);
    assert!(bytes(&trace)?.is_empty());
    Ok(())
}

#[test]
fn changing_default_project_location_preserves_in_flight_input_and_receipts() -> TestResult {
    let mut fixture = Fixture::new("old location task")?;
    let (writer, _) = TraceWriter::new(&fixture, Failure::None);
    let controller = ControlledInput::new(fixture.binding.clone(), writer);
    let stamp = controller.automatic_stamp()?;
    controller.paste(
        &fixture.store,
        &fixture.target,
        &stamp,
        "old session ready",
        PLAIN,
    )?;
    fixture.catalog.projects[0].path.push_str("-new-default");
    let manager = fixture.store.load(&fixture.target.manager_id)?;
    assert_ne!(
        manager.resolve_project("project", &fixture.catalog)?.path,
        fixture.binding.location.directory
    );
    controller.confirm_consumed(
        &fixture.store,
        &fixture.target,
        &stamp,
        "old session input consumed",
    )?;
    controller.submit(&fixture.store, &fixture.target, &stamp, || Ok(vec![b'\r']))?;
    fixture.commit(vec![
        Change::Report {
            run: fixture.target.run.clone(),
            report: "old location artifact".into(),
        },
        Change::ConfirmStopped {
            run: fixture.target.run.clone(),
            evidence: "old execution verified stopped".into(),
        },
    ])?;
    let manager = fixture.store.load(&fixture.target.manager_id)?;
    let run = &manager.ledger().runs()[&fixture.target.run.run_id];
    assert_eq!(run.location, fixture.binding.location);
    assert_eq!(run.session, fixture.binding.session);
    assert!(run.report.is_some());
    assert!(run.stopped_evidence.is_some());
    Ok(())
}

#[test]
fn empty_unverified_oversized_or_failed_encoding_never_starts_delivery() -> TestResult {
    let fixture = Fixture::new("input")?;
    let (writer, trace) = TraceWriter::new(&fixture, Failure::None);
    let controller = ControlledInput::new(fixture.binding.clone(), writer);
    let stamp = controller.automatic_stamp()?;
    assert!(
        controller
            .paste(&fixture.store, &fixture.target, &stamp, " ", PLAIN)
            .is_err()
    );
    assert!(
        controller
            .paste(&fixture.store, &fixture.target, &stamp, "verified", |_| Ok(
                Vec::new()
            ))
            .is_err()
    );
    assert!(
        controller
            .paste(&fixture.store, &fixture.target, &stamp, "verified", |_| Ok(
                vec![0; MAX_ENCODED_INPUT_BYTES + 1]
            ))
            .is_err()
    );
    assert!(
        controller
            .paste(
                &fixture.store,
                &fixture.target,
                &stamp,
                "verified",
                |_| Err(io::Error::other("editor became busy"))
            )
            .is_err()
    );
    assert_eq!(fixture.phase()?, None);
    assert!(bytes(&trace)?.is_empty());
    let large = Fixture::new(&"x".repeat(MAX_NATIVE_INPUT_BYTES + 1))?;
    let controller = ControlledInput::new(large.binding.clone(), io::sink());
    assert!(
        controller
            .paste(
                &large.store,
                &large.target,
                &controller.automatic_stamp()?,
                "verified",
                PLAIN
            )
            .is_err()
    );
    assert_eq!(large.phase()?, None);
    Ok(())
}

#[cfg(windows)]
#[test]
fn persistence_failure_before_and_after_write_returns_no_false_completion() -> TestResult {
    let fixture = Fixture::new("before")?;
    let (writer, trace) = TraceWriter::new(&fixture, Failure::None);
    let controller = ControlledInput::new(fixture.binding.clone(), writer);
    let path = fixture.record_path();
    let original = fs::metadata(&path)?.permissions();
    let mut readonly = original.clone();
    readonly.set_readonly(true);
    fs::set_permissions(&path, readonly)?;
    let result = controller.paste(
        &fixture.store,
        &fixture.target,
        &controller.automatic_stamp()?,
        "verified",
        PLAIN,
    );
    fs::set_permissions(&path, original)?;
    assert!(matches!(result, Err(DispatchError::Store(_))));
    assert_eq!(fixture.phase()?, None);
    assert!(bytes(&trace)?.is_empty());

    let fixture = Fixture::new("after")?;
    let (mut writer, trace) = TraceWriter::new(&fixture, Failure::None);
    let path = fixture.record_path();
    let original = fs::metadata(&path)?.permissions();
    let mut readonly = original.clone();
    readonly.set_readonly(true);
    let locked_path = path.clone();
    writer.after_write = Some(Box::new(move || {
        fs::set_permissions(&locked_path, readonly.clone())
    }));
    let controller = ControlledInput::new(fixture.binding.clone(), writer);
    let stamp = controller.automatic_stamp()?;
    let result = controller.paste(&fixture.store, &fixture.target, &stamp, "verified", PLAIN);
    fs::set_permissions(&path, original)?;
    assert!(matches!(result, Err(DispatchError::Uncertain(_))));
    assert_eq!(fixture.phase()?, Some(InputPhase::Writing));
    assert_eq!(bytes(&trace)?, b"after");
    assert!(
        controller
            .paste(
                &fixture.store,
                &fixture.target,
                &stamp,
                "do not repeat",
                PLAIN
            )
            .is_err()
    );
    assert_eq!(bytes(&trace)?, b"after");
    Ok(())
}

#[test]
fn an_in_progress_write_reports_busy_for_takeover_without_bypassing_the_writer() -> TestResult {
    use std::sync::mpsc;
    use std::time::Duration;
    struct BlockingWriter {
        entered: mpsc::Sender<()>,
        release: mpsc::Receiver<()>,
    }
    impl Write for BlockingWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.entered.send(()).map_err(io::Error::other)?;
            self.release
                .recv_timeout(Duration::from_secs(10))
                .map_err(io::Error::other)?;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let fixture = Fixture::new("held write")?;
    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let controller = Arc::new(ControlledInput::new(
        fixture.binding.clone(),
        BlockingWriter {
            entered: entered_tx,
            release: release_rx,
        },
    ));
    let stamp = controller.automatic_stamp()?;
    let worker = Arc::clone(&controller);
    let store = fixture.store.clone();
    let target = fixture.target.clone();
    let worker_stamp = stamp.clone();
    let thread =
        std::thread::spawn(move || worker.paste(&store, &target, &worker_stamp, "verified", PLAIN));
    entered_rx.recv_timeout(Duration::from_secs(10))?;
    let takeover = controller.take_over();
    let human = controller.write_human(b"user");
    release_tx.send(())?;
    let result = thread.join().map_err(|_| "fixture writer panicked")?;
    assert!(matches!(takeover, Err(DispatchError::Busy)));
    assert!(matches!(human, Err(DispatchError::Busy)));
    assert_eq!(result?, InputPhase::Written);
    controller.take_over()?;
    assert!(
        controller
            .submit(&fixture.store, &fixture.target, &stamp, || Ok(vec![b'\r']))
            .is_err()
    );
    Ok(())
}

#[test]
fn session_input_occupancy_spans_managers_and_report_alone_does_not_release_it() -> TestResult {
    let fixture = Fixture::new("first manager")?;
    let controller = ControlledInput::new(fixture.binding.clone(), io::sink());
    let stamp = controller.automatic_stamp()?;
    controller.paste(&fixture.store, &fixture.target, &stamp, "verified", PLAIN)?;
    let second = fixture.store.create(ManagerSettings {
        name: "second manager".into(),
        workspace: fixture.dir.path().join("second-management"),
        agent: Agent::OpenCode,
    })?;
    fixture.store.revise(
        second.id(),
        0,
        &[WorkspaceChange::LinkProject {
            project_id: "project".into(),
            agent: None,
        }],
        &fixture.catalog,
    )?;
    let run = RunRef {
        run_id: RunId("other-run".into()),
        task_revision: 1,
        launch_id: fixture.binding.session.launch_id.clone(),
    };
    fixture.store.transact(
        second.id(),
        1,
        DecisionRequest {
            source_event: EventId("second".into()),
            operation_id: OperationId("second".into()),
            expected_revision: 0,
            rationale: "fixture second manager".into(),
            changes: vec![
                Change::CreateTask {
                    id: TaskId("other".into()),
                    goal_id: None,
                    project_id: "project".into(),
                    spec: TaskSpec {
                        objective: "other".into(),
                        scope: "fixture".into(),
                        acceptance: "checked".into(),
                    },
                },
                Change::PrepareRun(RunRequest {
                    id: run.run_id.clone(),
                    task_id: TaskId("other".into()),
                    task_revision: 1,
                    location: fixture.binding.location.clone(),
                    session: fixture.binding.session.clone(),
                    input: "second manager".into(),
                }),
            ],
        },
    )?;
    let target = DispatchTarget {
        manager_id: second.id().clone(),
        run,
        configuration_revision: 1,
    };
    assert!(
        controller
            .paste(&fixture.store, &target, &stamp, "same writer", PLAIN)
            .is_err()
    );
    fixture.commit(vec![Change::Report {
        run: fixture.target.run.clone(),
        report: "report only".into(),
    }])?;
    assert!(
        controller
            .paste(
                &fixture.store,
                &target,
                &stamp,
                "report is not stopped",
                PLAIN
            )
            .is_err()
    );
    fixture.commit(vec![Change::ConfirmStopped {
        run: fixture.target.run.clone(),
        evidence: "independent stop".into(),
    }])?;
    assert_eq!(
        controller.paste(&fixture.store, &target, &stamp, "verified new input", PLAIN)?,
        InputPhase::Written
    );
    Ok(())
}

#[cfg(windows)]
mod native_pty {
    use super::*;
    use crate::pty::{Pty, PtySize, SpawnConfig, spawn_pty};
    use muxdock_core::vt::parser::VtParser;
    use muxdock_core::vt::screen::{ScreenBuffer, ScreenSize};
    use std::io::Read;
    use std::time::{Duration, Instant};

    #[derive(Clone)]
    pub(super) struct SharedWriter(Arc<TraceMutex<Box<dyn Write + Send>>>);
    impl Write for SharedWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0
                .lock()
                .map_err(|_| io::Error::other("writer poisoned"))?
                .write(bytes)
        }
        fn flush(&mut self) -> io::Result<()> {
            self.0
                .lock()
                .map_err(|_| io::Error::other("writer poisoned"))?
                .flush()
        }
    }

    pub(super) struct Terminal {
        child: Box<dyn Pty>,
        screen: Arc<TraceMutex<VtParser<ScreenBuffer>>>,
        writer: SharedWriter,
        pub artifact: std::path::PathBuf,
    }
    impl Drop for Terminal {
        fn drop(&mut self) {
            let _ = self.child.kill();
        }
    }
    impl Terminal {
        pub fn open(fixture: &Fixture) -> Result<Self, Box<dyn std::error::Error>> {
            let artifact = std::path::Path::new(&fixture.binding.location.directory)
                .join("manager-output.txt");
            let program = std::env::var_os("COMSPEC").ok_or("COMSPEC missing on Windows")?;
            let child = spawn_pty(
                &SpawnConfig {
                    program: std::path::PathBuf::from(program).to_string_lossy().into(),
                    args: vec![
                        "/d".into(),
                        "/q".into(),
                        "/k".into(),
                        "cd & prompt DISPATCH_READY$G".into(),
                    ],
                    // canonicalize supplies a verbatim Windows identity path.
                    // cmd rejects that spelling and falls back to Windows, so
                    // launch from the original absolute path and verify actual cwd.
                    cwd: Some(fixture.dir.path().join("project")),
                    env: std::collections::HashMap::from([(
                        "MUXDOCK_FIXTURE_ARTIFACT".into(),
                        artifact.to_string_lossy().into(),
                    )]),
                },
                PtySize::new(160, 30),
            )?;
            let writer = SharedWriter(Arc::new(TraceMutex::new(child.writer())));
            let reply_writer = writer.clone();
            let mut screen = ScreenBuffer::new(ScreenSize {
                cols: 160,
                rows: 30,
            });
            screen.set_reply_writer(move |reply| {
                let mut writer = reply_writer.clone();
                let _ = writer
                    .write_all(reply.as_bytes())
                    .and_then(|()| writer.flush());
            });
            let terminal = Self {
                child,
                writer,
                artifact,
                screen: Arc::new(TraceMutex::new(VtParser::new(screen))),
            };
            let reader_screen = Arc::clone(&terminal.screen);
            let mut reader = terminal.child.reader();
            std::thread::Builder::new()
                .name("manager-dispatch-fixture-reader".into())
                .spawn(move || {
                    let mut bytes = [0; 4096];
                    while let Ok(count) = reader.read(&mut bytes) {
                        if count == 0 {
                            break;
                        }
                        let Ok(mut parser) = reader_screen.lock() else {
                            break;
                        };
                        parser.feed(&bytes[..count]);
                    }
                })?;
            Ok(terminal)
        }
        pub fn writer(&self) -> SharedWriter {
            self.writer.clone()
        }
        pub fn wait_screen(&self, suffix: &str) -> TestResult {
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline {
                let parser = self.screen.lock().map_err(|_| "screen poisoned")?;
                let buffer = parser.sink();
                let found = (0..buffer.size().rows)
                    .any(|row| buffer.row_text(row).trim_end().ends_with(suffix));
                drop(parser);
                if found {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(format!("owned fixture screen did not show {suffix}").into())
        }
        pub fn verify_cwd(&self, expected: &str) -> TestResult {
            let expected = fs::canonicalize(expected)?;
            let parser = self.screen.lock().map_err(|_| "screen poisoned")?;
            let rows: Vec<String> = (0..parser.sink().size().rows)
                .map(|row| parser.sink().row_text(row))
                .collect();
            drop(parser);
            let matches = rows.iter().any(|row| {
                let path = std::path::Path::new(row.trim());
                path.is_absolute() && fs::canonicalize(path).is_ok_and(|actual| actual == expected)
            });
            if matches {
                Ok(())
            } else {
                Err(format!(
                    "owned cmd cwd did not match Run binding; screen:\n{}",
                    rows.join("\n")
                )
                .into())
            }
        }
        pub fn wait_output(&self) -> TestResult {
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline {
                if fs::read_to_string(&self.artifact)
                    .is_ok_and(|text| text.trim() == "DISPATCH_STAGE_OK")
                {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            let parser = self.screen.lock().map_err(|_| "screen poisoned")?;
            let visible = (0..parser.sink().size().rows)
                .map(|row| parser.sink().row_text(row))
                .collect::<Vec<_>>()
                .join("\n");
            drop(parser);
            Err(format!("fixture artifact missing or incomplete; screen:\n{visible}").into())
        }
        pub fn exit(&mut self, controller: &ControlledInput<SharedWriter>) -> TestResult {
            controller.write_human(b"exit\r")?;
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline {
                if self.child.try_wait()? {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err("owned fixture did not exit".into())
        }
    }
}

#[cfg(windows)]
#[test]
fn controlled_dispatch_writes_to_an_owned_real_pty_without_implicit_submit() -> TestResult {
    let command = "echo DISPATCH_STAGE_OK>\"%MUXDOCK_FIXTURE_ARTIFACT%\"";
    let fixture = Fixture::new(command)?;
    let mut terminal = native_pty::Terminal::open(&fixture)?;
    terminal.wait_screen("DISPATCH_READY>")?;
    terminal.verify_cwd(&fixture.binding.location.directory)?;
    let controller = ControlledInput::new(fixture.binding.clone(), terminal.writer());
    let stamp = controller.automatic_stamp()?;
    controller.paste(
        &fixture.store,
        &fixture.target,
        &stamp,
        "owned cmd fixture prompt",
        PLAIN,
    )?;
    terminal.wait_screen(command)?;
    assert!(
        !terminal.artifact.exists(),
        "paste must not append submission"
    );
    controller.confirm_consumed(
        &fixture.store,
        &fixture.target,
        &stamp,
        "owned cmd fixture echoed exact line",
    )?;
    controller.submit(&fixture.store, &fixture.target, &stamp, || Ok(vec![b'\r']))?;
    terminal.wait_output()?;
    assert_eq!(fixture.phase()?, Some(InputPhase::Submitted));
    assert!(
        !fixture
            .store
            .load(&fixture.target.manager_id)?
            .ledger()
            .runs()[&fixture.target.run.run_id]
            .started
    );
    // Own the process handle throughout cleanup; never look up/kill by numeric PID.
    terminal.exit(&controller)?;
    Ok(())
}

#[test]
fn an_internal_event_replay_is_never_fresh_permission_to_write() -> TestResult {
    let fixture = Fixture::new("must not be replayed")?;
    let snapshot = fixture.store.load(&fixture.target.manager_id)?;
    let existing_event = snapshot.ledger().history()[0].source_event.0.clone();
    let before = fs::read(
        fixture
            .store
            .root()
            .join(format!("{}.json", fixture.target.manager_id.as_str())),
    )?;
    let mut saved = fixture.store.locked(&fixture.target.manager_id)?;
    let result = record_with_id(
        &mut saved,
        &fixture.target,
        NativeInputEvent::Begin {
            control: ControlStamp {
                controller_id: "test-controller".into(),
                generation: 1,
            },
            readiness_evidence: "verified, but this event ID was already handled".into(),
        },
        existing_event,
    );
    assert!(matches!(result, Err(ManagerStoreError::Format(_))));
    drop(saved);
    assert_eq!(fixture.phase()?, None);
    assert_eq!(
        fs::read(
            fixture
                .store
                .root()
                .join(format!("{}.json", fixture.target.manager_id.as_str()))
        )?,
        before
    );
    Ok(())
}

#[test]
fn native_observer_arms_only_after_durable_submitting_under_both_locks() -> TestResult {
    let fixture = Fixture::new("abc")?;
    let (writer, trace) = TraceWriter::new(&fixture, Failure::None);
    let controller = ControlledInput::new(fixture.binding.clone(), writer);
    let stamp = controller.automatic_stamp()?;
    controller.paste(
        &fixture.store,
        &fixture.target,
        &stamp,
        "fixture readiness",
        PLAIN,
    )?;
    let called = std::cell::Cell::new(false);
    assert!(
        controller
            .submit_observed(
                &fixture.store,
                &fixture.target,
                &stamp,
                || Ok(vec![b'\r']),
                || called.set(true)
            )
            .is_err()
    );
    assert!(!called.get(), "Written cannot arm the submission observer");
    controller.confirm_consumed(
        &fixture.store,
        &fixture.target,
        &stamp,
        "fixture exact editor",
    )?;
    controller.submit_observed(
        &fixture.store,
        &fixture.target,
        &stamp,
        || Ok(vec![b'\r']),
        || {
            assert_eq!(fixture.phase().ok().flatten(), Some(InputPhase::Submitting));
            assert!(matches!(
                fixture.store.locked(&fixture.target.manager_id),
                Err(ManagerStoreError::Busy)
            ));
            assert!(matches!(controller.take_over(), Err(DispatchError::Busy)));
            assert_eq!(bytes(&trace).ok().as_deref(), Some(b"abc".as_slice()));
            called.set(true);
        },
    )?;
    assert!(called.get());
    assert_eq!(bytes(&trace)?, b"abc\r");
    Ok(())
}
