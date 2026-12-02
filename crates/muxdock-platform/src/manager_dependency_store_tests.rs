//! Real temporary-registry dependency persistence; no Agent or transport calls.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::manager_store::{ManagerStoreError, acquire_lock};
use crate::manager_workspace_store::FileManagerWorkspaces;
use muxdock_core::manager::{
    Agent, Change, DecisionReceipt, DecisionRequest, Delivery, EventId, ExecutionHost, GoalId,
    LocationSnapshot, OperationId, RunId, RunRef, RunRequest, SessionSnapshot, TaskId, TaskSpec,
};
use muxdock_core::manager_dependencies::{ResolvedDependency, TaskDependency};
use muxdock_core::manager_dispatch::{ControlStamp, NativeInputEvent};
use muxdock_core::manager_messages::{
    MessageAttribution, MessageDirection, MessageDraft, MessageEvent, MessageId, MessageKind,
    RunReceiptKind, receipt_notification_id,
};
use muxdock_core::manager_observation::ClaudeTurnEvent;
use muxdock_core::manager_workspace::{
    ManagerId, ManagerSettings, ManagerWorkspace, WorkspaceChange,
};
use muxdock_core::project_catalog::{
    CATALOG_VERSION, CatalogSource, ProjectCatalog, ProjectSpec, ProjectTargetSpec,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Fixture {
    directory: tempfile::TempDir,
    store: FileManagerWorkspaces,
    id: ManagerId,
    catalog: ProjectCatalog,
}
impl Fixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let mut projects = Vec::new();
        for id in ["producer", "consumer"] {
            let path = directory.path().join(id);
            fs::create_dir(&path)?;
            projects.push(ProjectSpec {
                id: id.into(),
                name: id.into(),
                target: ProjectTargetSpec::Local,
                path: path.to_string_lossy().into(),
            });
        }
        let catalog = ProjectCatalog {
            version: CATALOG_VERSION,
            source: CatalogSource::V2,
            ssh_hosts: vec![],
            projects,
        };
        let store = FileManagerWorkspaces::at(directory.path().join("registry"));
        let manager = store.create(ManagerSettings {
            name: "dependency fixture".into(),
            workspace: directory.path().join("management"),
            agent: Agent::Codex,
        })?;
        store.revise(
            manager.id(),
            0,
            &[
                WorkspaceChange::LinkProject {
                    project_id: "producer".into(),
                    agent: None,
                },
                WorkspaceChange::LinkProject {
                    project_id: "consumer".into(),
                    agent: None,
                },
            ],
            &catalog,
        )?;
        let fixture = Self {
            directory,
            store,
            id: manager.id().clone(),
            catalog,
        };
        fixture.record(
            "tasks",
            ["producer", "consumer"]
                .into_iter()
                .map(|id| Change::CreateTask {
                    id: TaskId(id.into()),
                    goal_id: None,
                    project_id: id.into(),
                    spec: spec(id),
                })
                .collect(),
        )?;
        Ok(fixture)
    }
    fn snapshot(&self) -> Result<ManagerWorkspace, ManagerStoreError> {
        FileManagerWorkspaces::at(self.store.root()).load(&self.id)
    }
    fn path(&self) -> PathBuf {
        self.store.root().join(format!("{}.json", self.id.as_str()))
    }
    fn request(
        &self,
        event: &str,
        changes: Vec<Change>,
    ) -> Result<DecisionRequest, ManagerStoreError> {
        let saved = self.snapshot()?;
        Ok(DecisionRequest {
            source_event: EventId(event.into()),
            operation_id: OperationId(format!("operation-{event}")),
            expected_revision: saved.ledger().revision(),
            rationale: "synthetic dependency store fixture".into(),
            changes,
        })
    }
    fn record(
        &self,
        event: &str,
        changes: Vec<Change>,
    ) -> Result<DecisionReceipt, ManagerStoreError> {
        let saved = self.snapshot()?;
        self.store
            .transact(&self.id, saved.revision(), self.request(event, changes)?)
    }
    fn prepare(&self, task: &str, id: &str, task_revision: u64) -> Change {
        Change::PrepareRun(RunRequest {
            id: RunId(id.into()),
            task_id: TaskId(task.into()),
            task_revision,
            location: LocationSnapshot {
                location_id: format!("location-{task}"),
                version: 1,
                host: ExecutionHost::Local,
                directory: self.directory.path().join(task).to_string_lossy().into(),
            },
            session: SessionSnapshot {
                agent: Agent::ClaudeCode,
                launch_id: format!("launch-{id}"),
                native_session_id: Some(format!("native-{id}")),
            },
            input: "persisted fixture input".into(),
        })
    }
    fn producer_ready(&self) -> TestResult {
        self.record(
            "producer-prepare",
            vec![self.prepare("producer", "producer-run", 1)],
        )?;
        self.record(
            "producer-result",
            vec![
                Change::RecordDelivery {
                    run_id: RunId("producer-run".into()),
                    delivery: Delivery::Sending,
                },
                Change::RecordDelivery {
                    run_id: RunId("producer-run".into()),
                    delivery: Delivery::Sent,
                },
                Change::Report {
                    run: run_ref("producer-run", 1),
                    report: "fixture result".into(),
                },
                Change::ConfirmStopped {
                    run: run_ref("producer-run", 1),
                    evidence: "synthetic independently stopped fact".into(),
                },
            ],
        )?;
        Ok(())
    }
    fn add_dependency(&self) -> Result<DecisionReceipt, ManagerStoreError> {
        self.record(
            "consumer-dependencies",
            vec![dependency_change(1, vec![dependency()])],
        )
    }
}
fn spec(label: &str) -> TaskSpec {
    TaskSpec {
        objective: label.into(),
        scope: "own fixture only".into(),
        acceptance: "verified fixture fact".into(),
    }
}
fn run_ref(id: &str, task_revision: u64) -> RunRef {
    RunRef {
        run_id: RunId(id.into()),
        task_revision,
        launch_id: format!("launch-{id}"),
    }
}
fn dependency() -> TaskDependency {
    TaskDependency::AcceptedTaskRevision {
        task_id: TaskId("producer".into()),
        task_revision: 1,
    }
}
fn dependency_change(expected_task_revision: u64, dependencies: Vec<TaskDependency>) -> Change {
    Change::ReviseTaskDependencies {
        task_id: TaskId("consumer".into()),
        expected_task_revision,
        dependencies,
    }
}
fn accept_producer() -> Change {
    Change::AcceptTask {
        task_id: TaskId("producer".into()),
        run_id: RunId("producer-run".into()),
        task_revision: 1,
        evidence: "synthetic host acceptance".into(),
    }
}
fn resolved() -> ResolvedDependency {
    ResolvedDependency {
        task_id: TaskId("producer".into()),
        task_revision: 1,
        accepted_run: run_ref("producer-run", 1),
        acceptance_source: EventId("accept-producer".into()),
    }
}
#[derive(Debug, PartialEq, Eq)]
struct Fingerprint {
    bytes: Vec<u8>,
    modified: SystemTime,
}
fn fingerprint(path: &Path) -> std::io::Result<Fingerprint> {
    Ok(Fingerprint {
        bytes: fs::read(path)?,
        modified: fs::metadata(path)?.modified()?,
    })
}
fn pin_fingerprint(path: &Path) -> std::io::Result<Fingerprint> {
    File::options()
        .write(true)
        .open(path)?
        .set_modified(UNIX_EPOCH + Duration::from_secs(1_234_567_890))?;
    fingerprint(path)
}

#[test]
fn manager_dependency_store_requires_prior_acceptance_and_replay_preserves_bytes() -> TestResult {
    let f = Fixture::new()?;
    f.producer_ready()?;
    f.add_dependency()?;
    let saved = f.snapshot()?;
    assert_eq!(
        saved.ledger().tasks()[&TaskId("consumer".into())]
            .revisions
            .len(),
        2
    );
    let status = saved
        .ledger()
        .dependency_status(&TaskId("consumer".into()), 2)?;
    assert_eq!(status.blocked.len(), 1);
    assert!(status.resolved.is_empty());
    let before = pin_fingerprint(&f.path())?;
    let prepare = f.prepare("consumer", "consumer-run", 2);
    assert!(f.record("blocked-prepare", vec![prepare.clone()]).is_err());
    for accepted_first in [false, true] {
        let mut changes = vec![Change::CreateGoal {
            id: GoalId("rollback".into()),
            objective: "must roll back".into(),
            acceptance: "whole transaction".into(),
        }];
        changes.extend(if accepted_first {
            vec![accept_producer(), prepare.clone()]
        } else {
            vec![prepare.clone(), accept_producer()]
        });
        assert!(f.record("same-batch", changes).is_err());
        assert_eq!(fingerprint(&f.path())?, before);
        assert_eq!(f.snapshot()?, saved);
    }
    f.record("accept-producer", vec![accept_producer()])?;
    let request = f.request("consumer-prepare", vec![prepare])?;
    let receipt = f
        .store
        .transact(&f.id, f.snapshot()?.revision(), request.clone())?;
    assert_eq!(receipt.actions.len(), 1); // Historical intent only; no transport is called.
    let stored = f.snapshot()?;
    let consumer = &stored.ledger().runs()[&RunId("consumer-run".into())];
    assert_eq!(consumer.dependencies, vec![resolved()]);
    assert!(
        !consumer.native_launch_attempted && consumer.native_input.is_none() && !consumer.started
    );
    let before = pin_fingerprint(&f.path())?;
    let reopened = FileManagerWorkspaces::at(f.store.root());
    assert_eq!(reopened.transact(&f.id, 0, request)?, receipt);
    assert_eq!(reopened.load(&f.id)?, stored);
    assert_eq!(fingerprint(&f.path())?, before);
    assert!(!f.directory.path().join("receipts").exists());
    Ok(())
}

#[test]
fn manager_dependency_store_keeps_acceptance_anchor_after_move_unlink_and_new_revisions()
-> TestResult {
    let mut f = Fixture::new()?;
    f.producer_ready()?;
    f.record("accept-producer", vec![accept_producer()])?;
    f.add_dependency()?;
    let original = f.snapshot()?.ledger().runs()[&RunId("producer-run".into())].clone();
    f.catalog.projects[0].path = f
        .directory
        .path()
        .join("new-producer-location")
        .to_string_lossy()
        .into();
    f.store.revise(
        &f.id,
        f.snapshot()?.revision(),
        &[WorkspaceChange::UnlinkProject {
            project_id: "producer".into(),
        }],
        &f.catalog,
    )?;
    fs::remove_dir(f.directory.path().join("producer"))?;
    f.record(
        "producer-new-revision",
        vec![Change::ReviseTask {
            id: TaskId("producer".into()),
            spec: spec("new producer objective"),
        }],
    )?;
    let before_prepare = f.snapshot()?;
    let status = before_prepare
        .ledger()
        .dependency_status(&TaskId("consumer".into()), 2)?;
    assert!(status.blocked.is_empty());
    assert_eq!(status.resolved, vec![resolved()]);
    f.record(
        "consumer-prepare",
        vec![f.prepare("consumer", "consumer-run", 2)],
    )?;
    let old_consumer = f.snapshot()?.ledger().runs()[&RunId("consumer-run".into())].clone();
    f.record(
        "consumer-remove-dependency",
        vec![dependency_change(2, vec![])],
    )?;
    let restored = f.snapshot()?;
    let consumer_task = &restored.ledger().tasks()[&TaskId("consumer".into())];
    assert_eq!(consumer_task.dependencies[1], vec![dependency()]);
    assert!(consumer_task.dependencies[2].is_empty());
    assert_eq!(
        restored.ledger().runs()[&RunId("consumer-run".into())],
        old_consumer
    );
    let producer = &restored.ledger().runs()[&RunId("producer-run".into())];
    assert_eq!(producer, &original);
    assert_eq!(old_consumer.dependencies, vec![resolved()]);
    assert!(!old_consumer.native_launch_attempted && old_consumer.native_input.is_none());
    assert!(!f.directory.path().join("producer").exists());
    Ok(())
}

#[test]
fn manager_dependency_store_file_lock_rejects_revision_without_partial_write() -> TestResult {
    let f = Fixture::new()?;
    let before = pin_fingerprint(&f.path())?;
    let held = acquire_lock(&f.path())?;
    assert!(matches!(f.add_dependency(), Err(ManagerStoreError::Busy)));
    assert_eq!(fingerprint(&f.path())?, before);
    drop(held);
    f.add_dependency()?;
    assert_eq!(
        f.snapshot()?.ledger().tasks()[&TaskId("consumer".into())]
            .revisions
            .len(),
        2
    );
    Ok(())
}

#[cfg(windows)]
struct ReadOnlyFile {
    path: PathBuf,
    original: fs::Permissions,
    restored: bool,
}
#[cfg(windows)]
impl ReadOnlyFile {
    fn new(path: PathBuf) -> std::io::Result<Self> {
        let original = fs::metadata(&path)?.permissions();
        let mut readonly = original.clone();
        readonly.set_readonly(true);
        fs::set_permissions(&path, readonly)?;
        Ok(Self {
            path,
            original,
            restored: false,
        })
    }
    fn restore(mut self) -> std::io::Result<()> {
        fs::set_permissions(&self.path, self.original.clone())?;
        self.restored = true;
        Ok(())
    }
}
#[cfg(windows)]
impl Drop for ReadOnlyFile {
    fn drop(&mut self) {
        if !self.restored {
            let _ = fs::set_permissions(&self.path, self.original.clone());
        }
    }
}

#[cfg(windows)]
#[test]
fn manager_dependency_store_save_failure_preserves_revision_and_run_absence() -> TestResult {
    for preparing_run in [false, true] {
        let f = Fixture::new()?;
        f.producer_ready()?;
        f.record("accept-producer", vec![accept_producer()])?;
        if preparing_run {
            f.add_dependency()?;
        }
        let old = f.snapshot()?;
        let before = pin_fingerprint(&f.path())?;
        let guard = ReadOnlyFile::new(f.path())?;
        let outcome = if preparing_run {
            f.record(
                "save-failure",
                vec![f.prepare("consumer", "consumer-run", 2)],
            )
        } else {
            f.record(
                "save-failure",
                vec![dependency_change(1, vec![dependency()])],
            )
        };
        guard.restore()?;
        assert!(matches!(outcome, Err(ManagerStoreError::Io(_))));
        assert_eq!(fingerprint(&f.path())?, before);
        assert_eq!(f.snapshot()?, old);
        assert!(
            !f.snapshot()?
                .ledger()
                .runs()
                .contains_key(&RunId("consumer-run".into()))
        );
        if preparing_run {
            f.record(
                "save-failure",
                vec![f.prepare("consumer", "consumer-run", 2)],
            )?;
        } else {
            f.record(
                "save-failure",
                vec![dependency_change(1, vec![dependency()])],
            )?;
        }
        assert_eq!(
            f.snapshot()?.ledger().revision(),
            old.ledger().revision() + 1
        );
    }
    Ok(())
}

fn legacy_message(kind: MessageKind, direction: MessageDirection, id: MessageId) -> MessageDraft {
    MessageDraft {
        id,
        attribution: MessageAttribution {
            task_id: TaskId("producer".into()),
            task_revision: 1,
            run: Some(run_ref("producer-run", 1)),
        },
        direction,
        kind,
        body: "legacy fixture message".into(),
    }
}
fn native_input_events(control: &ControlStamp) -> Vec<Change> {
    [
        NativeInputEvent::Begin {
            control: control.clone(),
            readiness_evidence: "fixture ready".into(),
        },
        NativeInputEvent::Written {
            control: control.clone(),
        },
        NativeInputEvent::Consumed {
            control: control.clone(),
            evidence: "fixture consumed".into(),
        },
        NativeInputEvent::BeginSubmit {
            control: control.clone(),
        },
        NativeInputEvent::Submitted {
            control: control.clone(),
        },
    ]
    .into_iter()
    .map(|event| Change::NativeInput {
        run: run_ref("producer-run", 1),
        event,
    })
    .collect()
}
fn legacy_notification(f: &Fixture) -> TestResult {
    f.record(
        "legacy-sent",
        vec![
            Change::RecordDelivery {
                run_id: RunId("producer-run".into()),
                delivery: Delivery::Sending,
            },
            Change::RecordDelivery {
                run_id: RunId("producer-run".into()),
                delivery: Delivery::Sent,
            },
        ],
    )?;
    let source = EventId("legacy-started".into());
    f.record(
        &source.0,
        vec![Change::Started {
            run: run_ref("producer-run", 1),
        }],
    )?;
    let mut message = legacy_message(
        MessageKind::RunReceiptNotification {
            receipt_source: source.clone(),
            kind: RunReceiptKind::Started,
        },
        MessageDirection::Inbox,
        receipt_notification_id(&source),
    );
    message.body = RunReceiptKind::Started.notification_body().into();
    f.record(
        "legacy-notification",
        vec![Change::Message(MessageEvent::Append(message))],
    )?;
    Ok(())
}

fn build_legacy_history(f: &Fixture, version: u64) -> TestResult {
    f.record(
        "legacy-consumer-revision",
        vec![Change::ReviseTask {
            id: TaskId("consumer".into()),
            spec: spec("legacy revised consumer"),
        }],
    )?;
    f.record(
        "legacy-prepare",
        vec![f.prepare("producer", "producer-run", 1)],
    )?;
    let control = ControlStamp {
        controller_id: "fixture-controller".into(),
        generation: 1,
    };
    match version {
        1 => {}
        2 => {
            f.record(
                "legacy-input",
                vec![Change::NativeInput {
                    run: run_ref("producer-run", 1),
                    event: NativeInputEvent::Begin {
                        control,
                        readiness_evidence: "fixture ready".into(),
                    },
                }],
            )?;
        }
        3 => {
            f.record(
                "legacy-launch",
                vec![Change::BeginNativeLaunch {
                    run: run_ref("producer-run", 1),
                }],
            )?;
        }
        4 => {
            let mut changes = vec![Change::BeginNativeLaunch {
                run: run_ref("producer-run", 1),
            }];
            changes.extend(native_input_events(&control));
            f.record("legacy-submit", changes)?;
            f.record(
                "legacy-observation",
                vec![Change::ObserveClaudeTurn {
                    run: run_ref("producer-run", 1),
                    event: ClaudeTurnEvent::PromptSubmitted {
                        control,
                        prompt: "persisted fixture input".into(),
                    },
                }],
            )?;
        }
        5 | 6 => {
            f.record(
                "legacy-message",
                vec![Change::Message(MessageEvent::Append(legacy_message(
                    if version == 5 {
                        MessageKind::Question
                    } else {
                        MessageKind::CancelRequest
                    },
                    if version == 5 {
                        MessageDirection::Inbox
                    } else {
                        MessageDirection::Outbox
                    },
                    MessageId("legacy".into()),
                )))],
            )?;
        }
        7 => legacy_notification(f)?,
        _ => return Err("unsupported legacy fixture version".into()),
    }
    Ok(())
}

#[test]
fn manager_dependency_store_v1_through_v7_reopen_and_replay_preserve_original_bytes() -> TestResult
{
    for version in 1..=7 {
        let f = Fixture::new()?;
        build_legacy_history(&f, version)?;
        let mut wire = serde_json::to_value(f.snapshot()?)?;
        assert_eq!(wire["ledger"]["version"], version);
        wire["version"] = 1.into();
        wire.as_object_mut()
            .ok_or("fixture workspace object")?
            .remove("native_launch_budget");
        let bytes = format!(" \n{}\n ", serde_json::to_string_pretty(&wire)?).into_bytes();
        fs::write(f.path(), &bytes)?;
        let before = pin_fingerprint(&f.path())?;
        let restored = f.snapshot()?;
        assert!(
            restored.ledger().tasks()[&TaskId("consumer".into())]
                .dependencies
                .iter()
                .all(Vec::is_empty)
        );
        let consumer = &restored.ledger().tasks()[&TaskId("consumer".into())];
        assert_eq!(consumer.revisions.len(), 2);
        assert_eq!(consumer.dependencies.len(), consumer.revisions.len());
        let status = restored
            .ledger()
            .dependency_status(&TaskId("consumer".into()), 1)?;
        assert!(status.resolved.is_empty() && status.blocked.is_empty());
        let original = restored
            .ledger()
            .history()
            .last()
            .ok_or("legacy event missing")?
            .clone();
        let receipt = restored
            .ledger()
            .decision(&original.source_event)
            .ok_or("legacy receipt missing")?
            .clone();
        assert_eq!(f.store.transact(&f.id, 0, original)?, receipt);
        f.store.revise(
            &f.id,
            restored.revision(),
            &[WorkspaceChange::UpdateProfile {
                name: restored.settings().name.clone(),
                agent: restored.settings().agent,
            }],
            &f.catalog,
        )?;
        assert_eq!(
            fingerprint(&f.path())?,
            before,
            "legacy journal {version} was rewritten"
        );
        assert_eq!(f.snapshot()?, restored);
        assert!(!f.directory.path().join("receipts").exists());
    }
    Ok(())
}

#[test]
fn manager_dependency_store_rejects_v8_journal_disguised_as_older_without_overwrite() -> TestResult
{
    let f = Fixture::new()?;
    f.add_dependency()?;
    let original = serde_json::to_value(f.snapshot()?)?;
    assert_eq!(original["ledger"]["version"], 8);
    for version in 1..=7 {
        let mut damaged = original.clone();
        damaged["ledger"]["version"] = version.into();
        fs::write(f.path(), serde_json::to_vec_pretty(&damaged)?)?;
        let before = pin_fingerprint(&f.path())?;
        assert!(
            f.snapshot().is_err(),
            "accepted dependency journal as v{version}"
        );
        let request = DecisionRequest {
            source_event: EventId("must-not-overwrite".into()),
            operation_id: OperationId("must-not-overwrite".into()),
            expected_revision: 0,
            rationale: "blocked corrupt recovery".into(),
            changes: vec![],
        };
        assert!(f.store.transact(&f.id, 0, request).is_err());
        assert_eq!(fingerprint(&f.path())?, before);
    }
    Ok(())
}
