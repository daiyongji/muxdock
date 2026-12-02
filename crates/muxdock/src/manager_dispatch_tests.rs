//! Compose the controlled dispatcher with the application's production encoders.
//! These are transport integration tests, not native Agent or GUI acceptance.

use std::io::{self, Write};
use std::sync::{Arc, Mutex};

use iced::keyboard::{Key, Location, Modifiers, key::Named};
use muxdock_core::manager::{
    Agent, Change, DecisionRequest, EventId, ExecutionHost, LocationSnapshot, OperationId, RunId,
    RunRef, RunRequest, SessionSnapshot, TaskId, TaskSpec,
};
use muxdock_core::manager_dispatch::InputPhase;
use muxdock_core::manager_workspace::{ManagerSettings, WorkspaceChange};
use muxdock_core::project_catalog::{
    CATALOG_VERSION, CatalogSource, ProjectCatalog, ProjectSpec, ProjectTargetSpec,
};
use muxdock_platform::manager_dispatcher::{ControlledInput, DispatchTarget, InputBinding};
use muxdock_platform::manager_workspace_store::FileManagerWorkspaces;

#[derive(Clone)]
struct CapturedWriter(Arc<Mutex<Vec<u8>>>);
impl Write for CapturedWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .map_err(|_| io::Error::other("fixture writer poisoned"))?
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn manager_dispatch_uses_production_paste_and_separate_enter_in_both_input_modes()
-> Result<(), Box<dyn std::error::Error>> {
    for win32 in [false, true] {
        let dir = tempfile::tempdir()?;
        let project_path = dir.path().join("project");
        std::fs::create_dir(&project_path)?;
        let catalog = ProjectCatalog {
            version: CATALOG_VERSION,
            source: CatalogSource::V2,
            ssh_hosts: Vec::new(),
            projects: vec![ProjectSpec {
                id: "project".into(),
                name: "fixture".into(),
                target: ProjectTargetSpec::Local,
                path: project_path.to_string_lossy().into(),
            }],
        };
        let store = FileManagerWorkspaces::at(dir.path().join("registry"));
        let manager = store.create(ManagerSettings {
            name: "codec fixture".into(),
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
                location_id: "local".into(),
                version: 1,
                host: ExecutionHost::Local,
                directory: project_path.to_string_lossy().into(),
            },
            session: SessionSnapshot {
                agent: Agent::Codex,
                launch_id: "codec-launch".into(),
                native_session_id: None,
            },
        };
        let input = "a\t青🙂\r\nb";
        store.transact(
            manager.id(),
            1,
            DecisionRequest {
                source_event: EventId("user".into()),
                operation_id: OperationId("prepare".into()),
                expected_revision: 0,
                rationale: "fixture".into(),
                changes: vec![
                    Change::CreateTask {
                        id: TaskId("task".into()),
                        goal_id: None,
                        project_id: "project".into(),
                        spec: TaskSpec {
                            objective: "codec".into(),
                            scope: "fixture".into(),
                            acceptance: "exact input".into(),
                        },
                    },
                    Change::PrepareRun(RunRequest {
                        id: RunId("run".into()),
                        task_id: TaskId("task".into()),
                        task_revision: 1,
                        location: binding.location.clone(),
                        session: binding.session.clone(),
                        input: input.into(),
                    }),
                ],
            },
        )?;
        let target = DispatchTarget {
            manager_id: manager.id().clone(),
            configuration_revision: 1,
            run: RunRef {
                run_id: RunId("run".into()),
                task_revision: 1,
                launch_id: "codec-launch".into(),
            },
        };
        let bytes = Arc::new(Mutex::new(Vec::new()));
        let controller = ControlledInput::new(binding, CapturedWriter(Arc::clone(&bytes)));
        let stamp = controller.automatic_stamp()?;
        controller.paste(&store, &target, &stamp, "fixture observed editor", |text| {
            assert_eq!(text, input, "encoder must receive the committed Run input");
            Ok(crate::terminal_handler::terminal_paste_bytes(
                text, true, win32, true,
            ))
        })?;
        let expected = if win32 {
            crate::terminal_handler::terminal_text_bytes("a    青🙂\nb", true)
        } else {
            "\x1b[200~a    青🙂\nb\x1b[201~".as_bytes().to_vec()
        };
        assert_eq!(*bytes.lock().map_err(|_| "writer poisoned")?, expected);
        assert_eq!(
            store.load(manager.id())?.ledger().runs()[&target.run.run_id]
                .native_input
                .as_ref()
                .ok_or("native input missing")?
                .phase,
            InputPhase::Written
        );
        controller.confirm_consumed(
            &store,
            &target,
            &stamp,
            "fixture independently observed exact input",
        )?;
        controller.submit(&store, &target, &stamp, || {
            crate::input::key_to_bytes(
                &Key::Named(Named::Enter),
                Modifiers::empty(),
                None,
                false,
                Location::Standard,
            )
            .ok_or_else(|| io::Error::other("Enter has no production encoding"))
        })?;
        let mut expected = expected;
        expected.push(b'\r');
        assert_eq!(*bytes.lock().map_err(|_| "writer poisoned")?, expected);
    }
    Ok(())
}
