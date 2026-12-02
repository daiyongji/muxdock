//! Synthetic owned-intent fixtures shared by controller and reader regressions.
//! Factory calls create ledger intent only. A test launch barrier is not a real child.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::manager_directory_coordinator::DirectoryStartGuard;
use crate::manager_dispatcher::{DispatchTarget, InputBinding};
use crate::manager_intents::{IntentPreparation, PrepareLocalClaudeIntent, prepare_local_claude};
use crate::manager_local_directory::VerifiedLocalDirectory;
use crate::manager_native_session::fresh_claude_session;
use crate::manager_store::ManagerStoreError;
use crate::manager_workspace_store::FileManagerWorkspaces;
use muxdock_core::manager::{
    Agent, Change, DecisionReceipt, DecisionRequest, EventId, ExecutionHost, LocationSnapshot,
    OperationId, RunId, RunRequest, TaskId, TaskSpec,
};
use muxdock_core::manager_workspace::{ManagerSettings, ManagerWorkspace, WorkspaceChange};
use muxdock_core::project_catalog::{
    CATALOG_VERSION, CatalogSource, ProjectCatalog, ProjectSpec, ProjectTargetSpec,
};

pub struct Fixture {
    pub directory: tempfile::TempDir,
    pub store: FileManagerWorkspaces,
    pub target: DispatchTarget,
    pub binding: InputBinding,
}
impl Fixture {
    pub fn fresh(input: &str) -> Result<Self, Box<dyn std::error::Error>> {
        Self::new(input, true)
    }
    pub fn legacy(input: &str) -> Result<Self, Box<dyn std::error::Error>> {
        Self::new(input, false)
    }

    fn new(input: &str, owned: bool) -> Result<Self, Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let project = directory.path().join("project");
        fs::create_dir(&project)?;
        let store = FileManagerWorkspaces::at(directory.path().join("registry"));
        let manager = store.create(ManagerSettings {
            name: "owned intent fixture".into(),
            workspace: directory.path().join("management"),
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
                path: project.to_str().ok_or("fixture path is not UTF-8")?.into(),
            }],
        };
        let linked = store.revise(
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
            linked.revision(),
            DecisionRequest {
                source_event: EventId("fixture-task".into()),
                operation_id: OperationId("fixture-task".into()),
                expected_revision: linked.ledger().revision(),
                rationale: "synthetic fixture task".into(),
                changes: vec![Change::CreateTask {
                    id: TaskId("task".into()),
                    goal_id: None,
                    project_id: "project".into(),
                    spec: TaskSpec {
                        objective: "fixture".into(),
                        scope: "own temporary files".into(),
                        acceptance: "unit checks".into(),
                    },
                }],
            },
        )?;
        let saved = store.load(manager.id())?;
        let run = if owned {
            let prepared = prepare_local_claude(
                &store,
                &catalog,
                PrepareLocalClaudeIntent {
                    manager_id: manager.id().clone(),
                    configuration_revision: saved.revision(),
                    expected_ledger_revision: saved.ledger().revision(),
                    task_id: TaskId("task".into()),
                    task_revision: 1,
                    input: input.into(),
                    source_event: EventId("fixture-owned-intent".into()),
                    operation_id: OperationId("fixture-owned-intent".into()),
                },
            )?;
            let IntentPreparation::Committed { run, .. } = prepared else {
                return Err("fresh factory returned history".into());
            };
            run
        } else {
            legacy_prepare(&store, &saved, &project, input)?
        };
        let saved = store.load(manager.id())?;
        let stored = &saved.ledger().runs()[&run.run_id];
        let binding = InputBinding {
            location: stored.location.clone(),
            session: stored.session.clone(),
        };
        Ok(Self {
            directory,
            store,
            target: DispatchTarget {
                manager_id: manager.id().clone(),
                configuration_revision: saved.revision(),
                run,
            },
            binding,
        })
    }

    pub fn snapshot(&self) -> Result<ManagerWorkspace, ManagerStoreError> {
        self.store.load(&self.target.manager_id)
    }
    pub fn path(&self) -> PathBuf {
        self.store
            .root()
            .join(format!("{}.json", self.target.manager_id.as_str()))
    }
    pub fn record_path(&self) -> Result<PathBuf, ManagerStoreError> {
        Ok(self
            .store
            .locked(&self.target.manager_id)?
            .record_path()
            .to_owned())
    }
    pub fn fingerprint(&self) -> io::Result<(Vec<u8>, SystemTime)> {
        Ok((
            fs::read(self.path())?,
            fs::metadata(self.path())?.modified()?,
        ))
    }
    pub fn record(
        &self,
        source: &str,
        changes: Vec<Change>,
    ) -> Result<DecisionReceipt, ManagerStoreError> {
        let saved = self.snapshot()?;
        self.store.transact(
            &self.target.manager_id,
            saved.revision(),
            DecisionRequest {
                source_event: EventId(source.into()),
                operation_id: OperationId(source.into()),
                expected_revision: saved.ledger().revision(),
                rationale: "PROVENANCE_FIXTURE_JOURNAL_ONLY".into(),
                changes,
            },
        )
    }
    pub fn record_launch(&self) -> Result<(), Box<dyn std::error::Error>> {
        let directory =
            VerifiedLocalDirectory::capture(Path::new(&self.binding.location.directory))?;
        let guard = DirectoryStartGuard::acquire(&self.store, &self.target.manager_id)?;
        let request = DecisionRequest {
            source_event: EventId("fixture-launch-barrier".into()),
            operation_id: OperationId("fixture-launch-barrier".into()),
            expected_revision: guard.snapshot().ledger().revision(),
            rationale: "synthetic launch barrier; no native child was created".into(),
            changes: vec![Change::BeginNativeLaunch {
                run: self.target.run.clone(),
            }],
        };
        drop(guard.commit_start(&self.target, &directory, request)?);
        Ok(())
    }
    pub fn retire(&self) -> Result<DecisionReceipt, ManagerStoreError> {
        self.record(
            "fixture-retired",
            vec![Change::RetireUnattemptedRun {
                run: self.target.run.clone(),
            }],
        )
    }
}

fn legacy_prepare(
    store: &FileManagerWorkspaces,
    saved: &ManagerWorkspace,
    project: &Path,
    input: &str,
) -> Result<muxdock_core::manager::RunRef, ManagerStoreError> {
    let session = fresh_claude_session();
    let reference = muxdock_core::manager::RunRef {
        run_id: RunId("legacy-run".into()),
        task_revision: 1,
        launch_id: session.launch_id.clone(),
    };
    store.transact(
        saved.id(),
        saved.revision(),
        DecisionRequest {
            source_event: EventId("fixture-legacy-intent".into()),
            operation_id: OperationId("fixture-legacy-intent".into()),
            expected_revision: saved.ledger().revision(),
            rationale: "legacy preparation is not proven disposable".into(),
            changes: vec![Change::PrepareRun(RunRequest {
                id: reference.run_id.clone(),
                task_id: TaskId("task".into()),
                task_revision: 1,
                location: LocationSnapshot {
                    location_id: "legacy-location".into(),
                    version: 1,
                    host: ExecutionHost::Local,
                    directory: project
                        .to_str()
                        .ok_or_else(|| {
                            ManagerStoreError::Format("fixture path is not UTF-8".into())
                        })?
                        .into(),
                },
                session,
                input: input.into(),
            })],
        },
    )?;
    Ok(reference)
}
