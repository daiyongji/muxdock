use super::*;
use std::cell::Cell;
use std::fs;
#[cfg(windows)]
use std::time::{Duration, Instant};

use crate::manager_store::ManagerStoreError;
use muxdock_core::manager::{ExecutionHost, LocationSnapshot, RunId, RunRequest, TaskId, TaskSpec};
use muxdock_core::manager_workspace::{ManagerSettings, NativeLaunchBudget, WorkspaceChange};
use muxdock_core::project_catalog::{
    CATALOG_VERSION, CatalogSource, ProjectCatalog, ProjectSpec, ProjectTargetSpec,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[cfg(windows)]
#[path = "manager_native_manager_real_tests.rs"]
mod real_tests;

#[cfg(windows)]
#[path = "manager_native_manager_terminal_tests.rs"]
mod terminal_tests;

struct Fixture {
    dir: tempfile::TempDir,
    store: FileManagerWorkspaces,
    id: ManagerId,
    config: PathBuf,
}

impl Fixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let store = FileManagerWorkspaces::at(dir.path().join("registry"));
        let manager = store.create(ManagerSettings {
            name: "owned Manager fixture".into(),
            workspace: dir.path().join("management"),
            agent: Agent::ClaudeCode,
        })?;
        let project = dir.path().join("worker-project");
        fs::create_dir(&project)?;
        let catalog = ProjectCatalog {
            version: CATALOG_VERSION,
            source: CatalogSource::V2,
            ssh_hosts: vec![],
            projects: vec![ProjectSpec {
                id: "worker-project".into(),
                name: "worker".into(),
                target: ProjectTargetSpec::Local,
                path: project.to_str().ok_or("non UTF-8 project")?.into(),
            }],
        };
        store.revise(
            manager.id(),
            0,
            &[
                WorkspaceChange::LinkProject {
                    project_id: "worker-project".into(),
                    agent: None,
                },
                WorkspaceChange::SetNativeLaunchBudget {
                    budget: NativeLaunchBudget::Limited(1),
                },
            ],
            &catalog,
        )?;
        let worker_session = fresh_claude_session();
        store.transact(
            manager.id(),
            1,
            DecisionRequest {
                source_event: EventId("worker-data".into()),
                operation_id: OperationId("worker-data".into()),
                expected_revision: 0,
                rationale: "independent stored Worker intent".into(),
                changes: vec![
                    Change::CreateTask {
                        id: TaskId("task".into()),
                        goal_id: None,
                        project_id: "worker-project".into(),
                        spec: TaskSpec {
                            objective: "worker objective".into(),
                            scope: "worker scope".into(),
                            acceptance: "worker acceptance".into(),
                        },
                    },
                    Change::PrepareRun(RunRequest {
                        id: RunId("worker-run".into()),
                        task_id: TaskId("task".into()),
                        task_revision: 1,
                        location: LocationSnapshot {
                            location_id: "worker-location".into(),
                            version: 1,
                            host: ExecutionHost::Local,
                            directory: project.to_str().ok_or("non UTF-8 project")?.into(),
                        },
                        session: worker_session,
                        input: "  original Worker input 中文🙂\r\n\tline\n".into(),
                    }),
                ],
            },
        )?;
        let config = dir.path().join("isolated-claude");
        fs::create_dir_all(config.join("sessions"))?;
        Ok(Self {
            dir,
            store,
            id: manager.id().clone(),
            config,
        })
    }

    fn target(&self) -> Result<ManagerSessionTarget, ManagerStoreError> {
        let saved = self.store.load(&self.id)?;
        Ok(ManagerSessionTarget {
            manager_id: self.id.clone(),
            configuration_revision: saved.revision(),
            expected_ledger_revision: saved.ledger().revision(),
        })
    }

    fn path(&self) -> PathBuf {
        self.store.root().join(format!("{}.json", self.id.as_str()))
    }

    fn invalid_command(&self) -> Result<LocalManagerClaude, DispatchError> {
        LocalManagerClaude::open_with_command_factory(
            &self.store,
            &self.target()?,
            PtySize::default(),
            &self.config,
            |_, _, _| {
                Ok(SpawnConfig {
                    program: self
                        .dir
                        .path()
                        .join("missing-owned-child.exe")
                        .to_string_lossy()
                        .into(),
                    ..SpawnConfig::default()
                })
            },
        )
    }
}

#[test]
fn manager_native_manager_failed_spawn_keeps_attempt_and_worker_data_and_never_retries()
-> TestResult {
    let f = Fixture::new()?;
    let before = f.store.load(&f.id)?;
    assert!(f.invalid_command().is_err());
    let saved = f.store.load(&f.id)?;
    let actor = saved.ledger().manager_session().ok_or("attempt missing")?;
    assert!(actor.child_pid.is_none() && !actor.binding_observed && !actor.exit_observed);
    assert_eq!(actor.launch.session.control_generation, 0);
    assert_eq!(actor.launch.workspace, before.settings().workspace);
    assert_eq!(saved.local_native_launch_attempts(), 1);
    assert_eq!(saved.ledger().runs(), before.ledger().runs());
    assert_eq!(saved.ledger().tasks(), before.ledger().tasks());
    let bytes = fs::read(f.path())?;
    let invoked = Cell::new(false);
    assert!(
        LocalManagerClaude::open_with_command_factory(
            &f.store,
            &f.target()?,
            PtySize::default(),
            &f.config,
            |_, _, _| {
                invoked.set(true);
                Ok(SpawnConfig::default())
            }
        )
        .is_err()
    );
    assert!(!invoked.get());
    assert_eq!(fs::read(f.path())?, bytes);
    Ok(())
}

#[test]
fn manager_native_manager_stale_scope_profile_and_zero_budget_stop_before_factory() -> TestResult {
    let f = Fixture::new()?;
    let original = f.target()?;
    for invalid in [
        ManagerSessionTarget {
            configuration_revision: 0,
            ..original.clone()
        },
        ManagerSessionTarget {
            expected_ledger_revision: 0,
            ..original
        },
    ] {
        let called = Cell::new(false);
        assert!(
            LocalManagerClaude::open_with_command_factory(
                &f.store,
                &invalid,
                PtySize::default(),
                &f.config,
                |_, _, _| {
                    called.set(true);
                    Ok(SpawnConfig::default())
                }
            )
            .is_err()
        );
        assert!(!called.get());
    }
    let catalog = ProjectCatalog {
        version: CATALOG_VERSION,
        source: CatalogSource::V2,
        ssh_hosts: vec![],
        projects: vec![],
    };
    for change in [
        WorkspaceChange::SetNativeLaunchBudget {
            budget: NativeLaunchBudget::Limited(0),
        },
        WorkspaceChange::UpdateProfile {
            name: "other preferred tool".into(),
            agent: Agent::Codex,
        },
    ] {
        let saved = f.store.load(&f.id)?;
        let changes = if matches!(&change, WorkspaceChange::UpdateProfile { .. }) {
            vec![
                WorkspaceChange::SetNativeLaunchBudget {
                    budget: NativeLaunchBudget::Limited(1),
                },
                change,
            ]
        } else {
            vec![change]
        };
        f.store
            .revise(&f.id, saved.revision(), &changes, &catalog)?;
        let bytes = fs::read(f.path())?;
        let called = Cell::new(false);
        assert!(
            LocalManagerClaude::open_with_command_factory(
                &f.store,
                &f.target()?,
                PtySize::default(),
                &f.config,
                |_, _, _| {
                    called.set(true);
                    Ok(SpawnConfig::default())
                }
            )
            .is_err()
        );
        assert!(!called.get());
        assert_eq!(fs::read(f.path())?, bytes);
    }
    assert!(f.store.load(&f.id)?.ledger().manager_session().is_none());
    Ok(())
}

#[cfg(windows)]
const CHILD_TEST: &str = "manager_native_manager::tests::manager_native_manager_fixture_child";

#[cfg(windows)]
fn open_fixture(f: &Fixture) -> Result<LocalManagerClaude, DispatchError> {
    open_fixture_after_spawn(f, |_| Ok(()))
}

#[cfg(windows)]
fn open_fixture_after_spawn(
    f: &Fixture,
    after_spawn: impl FnOnce(&LocalManagerClaude) -> Result<(), DispatchError>,
) -> Result<LocalManagerClaude, DispatchError> {
    let root = fs::canonicalize(f.dir.path()).map_err(DispatchError::Encoding)?;
    let executable = std::env::current_exe().map_err(DispatchError::Encoding)?;
    LocalManagerClaude::open_with_after_spawn(
        &f.store,
        &f.target()?,
        PtySize::new(100, 24),
        &f.config,
        |session, registry, data_directory| {
            if !matches!(f.store.locked(&f.id), Err(ManagerStoreError::Busy)) {
                return Err(DispatchError::Blocked("Manager lock missing before spawn"));
            }
            let registry_lock = crate::manager_store::acquire_lock(&registry.join("registry"))?;
            drop(registry_lock);
            let mut command = SpawnConfig {
                program: executable
                    .to_str()
                    .ok_or(DispatchError::Blocked("non UTF-8 fixture executable"))?
                    .into(),
                args: vec![
                    "--exact".into(),
                    CHILD_TEST.into(),
                    "--ignored".into(),
                    "--nocapture".into(),
                    "--".into(),
                ],
                env: std::collections::HashMap::from([
                    (
                        "MUXDOCK_MANAGER_CHILD_MARKER".into(),
                        "owned-manager-v1".into(),
                    ),
                    (
                        "MUXDOCK_MANAGER_CHILD_ROOT".into(),
                        root.to_str()
                            .ok_or(DispatchError::Blocked("non UTF-8 root"))?
                            .into(),
                    ),
                    ("MUXDOCK_MANAGER_CHILD_ID".into(), f.id.as_str().into()),
                ]),
                ..SpawnConfig::default()
            };
            crate::manager_session_mcp::configure_in(
                &mut command,
                registry,
                data_directory,
                &f.id,
                session,
                &executable,
            )?;
            command
                .args
                .extend(["--session-id".into(), session.native_session_id.clone()]);
            Ok(command)
        },
        after_spawn,
    )
}

#[cfg(windows)]
fn await_binding(
    f: &Fixture,
    owned: &LocalManagerClaude,
) -> Result<ManagerSessionView, Box<dyn std::error::Error>> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let view = owned.inspect()?;
        if view.binding_verified && f.dir.path().join("child-proof.json").is_file() {
            return Ok(view);
        }
        if !view.alive || Instant::now() >= deadline {
            return Err(format!(
                "owned Manager fixture did not bind: {:?}; {}",
                view.binding_error, view.screen
            )
            .into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(windows)]
#[test]
fn manager_native_manager_owned_pty_records_original_pid_uuid_cwd_and_keeps_claim_after_exit()
-> TestResult {
    let f = Fixture::new()?;
    let before = f.store.load(&f.id)?;
    let owned = open_fixture(&f)?;
    let view = await_binding(&f, &owned)?;
    assert!(view.observations.binding_recorded && !view.observations.exit_recorded);
    assert_eq!(view.session.control_generation, 0);
    let proof: serde_json::Value =
        serde_json::from_slice(&fs::read(f.dir.path().join("child-proof.json"))?)?;
    assert_eq!(proof["pid"], view.pid);
    assert_eq!(proof["native_session_id"], view.session.native_session_id);
    assert_eq!(proof["journal_version"], 11);
    let saved = f.store.load(&f.id)?;
    assert_eq!(saved.ledger().runs(), before.ledger().runs());
    assert_eq!(saved.ledger().tasks(), before.ledger().tasks());
    assert_eq!(saved.local_native_launch_attempts(), 1);
    let bytes = fs::read(f.path())?;
    assert!(f.invalid_command().is_err());
    assert_eq!(fs::read(f.path())?, bytes);
    fs::write(f.dir.path().join("exit-request"), b"exit owned fixture")?;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let view = owned.inspect()?;
        if !view.alive {
            assert!(view.observations.exit_recorded);
            break;
        }
        if Instant::now() >= deadline {
            return Err("owned fixture did not exit".into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let exited = f.store.load(&f.id)?;
    let actor = exited.ledger().manager_session().ok_or("actor lost")?;
    assert!(actor.exit_observed && actor.binding_observed && actor.child_pid == Some(view.pid));
    assert_eq!(
        actor.launch.directory,
        saved
            .ledger()
            .manager_session()
            .ok_or("actor missing")?
            .launch
            .directory
    );
    assert!(f.invalid_command().is_err());
    assert_eq!(exited.ledger().runs(), before.ledger().runs());
    Ok(())
}

#[cfg(windows)]
#[test]
fn manager_native_manager_copied_record_cannot_redirect_owned_exit_observation() -> TestResult {
    let f = Fixture::new()?;
    let owned = open_fixture(&f)?;
    await_binding(&f, &owned)?;
    let other = f.dir.path().join("other-registry");
    fs::create_dir(&other)?;
    let copied = other.join(format!("{}.json", f.id.as_str()));
    fs::copy(f.path(), &copied)?;
    let bytes = fs::read(&copied)?;
    fs::write(f.dir.path().join("exit-request"), b"exit owned fixture")?;
    let deadline = Instant::now() + Duration::from_secs(5);
    while owned.transport.guard.alive()? {
        if Instant::now() >= deadline {
            return Err("owned child did not exit".into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let mut locked = FileManagerWorkspaces::at(&other).locked(&f.id)?;
    assert!(owned.record(&mut locked, Observation::Exit).is_err());
    drop(locked);
    assert_eq!(fs::read(&copied)?, bytes);
    assert!(owned.inspect()?.observations.exit_recorded);
    assert!(f.invalid_command().is_err());
    Ok(())
}

#[cfg(windows)]
#[test]
fn manager_native_manager_drop_terminates_only_owned_child_without_claiming_exit() -> TestResult {
    let f = Fixture::new()?;
    let owned = open_fixture(&f)?;
    await_binding(&f, &owned)?;
    let guard = owned.transport.guard.clone();
    drop(owned);
    let deadline = Instant::now() + Duration::from_secs(5);
    while guard.alive()? {
        if Instant::now() >= deadline {
            return Err("dropped owned child stayed alive".into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let saved = f.store.load(&f.id)?;
    let actor = saved.ledger().manager_session().ok_or("attempt lost")?;
    assert!(actor.binding_observed && !actor.exit_observed);
    assert_eq!(saved.local_native_launch_attempts(), 1);
    assert!(f.invalid_command().is_err());
    Ok(())
}

#[cfg(windows)]
#[test]
fn manager_native_manager_spawned_child_save_failure_keeps_attempt_and_kills_owned_child()
-> TestResult {
    let f = Fixture::new()?;
    let before = f.store.load(&f.id)?;
    let original = fs::metadata(f.path())?.permissions();
    let held = std::cell::RefCell::new(None);
    let result = open_fixture_after_spawn(&f, |owned| {
        if !owned
            .transport
            .guard
            .alive()
            .map_err(DispatchError::Encoding)?
        {
            return Err(DispatchError::Blocked(
                "fixture child was not alive after successful spawn",
            ));
        }
        *held.borrow_mut() = Some((
            std::sync::Arc::clone(&owned.transport.guard.pty),
            owned.transport.guard.pid,
        ));
        let mut readonly = original.clone();
        readonly.set_readonly(true);
        fs::set_permissions(f.path(), readonly).map_err(DispatchError::Encoding)?;
        Ok(())
    });
    // Restore only this fixture's original permissions even if the save result
    // was unexpected. An unexpectedly returned runtime is dropped before checks.
    fs::set_permissions(f.path(), original)?;
    let save_failed = match result {
        Err(DispatchError::Store(ManagerStoreError::Io(_))) => true,
        Ok(owned) => {
            drop(owned);
            false
        }
        Err(_) => false,
    };
    let (child, pid) = held
        .into_inner()
        .ok_or("after-spawn injection was not reached")?;
    assert!(pid > 0);
    assert!(
        save_failed,
        "expected RecordChild replacement failure after spawn"
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let exited = child
            .lock()
            .map_err(|_| "owned child lock poisoned")?
            .try_wait()?;
        if exited {
            break;
        }
        if Instant::now() >= deadline {
            return Err("this failed-save fixture child did not exit after Drop".into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let saved = f.store.load(&f.id)?;
    let actor = saved
        .ledger()
        .manager_session()
        .ok_or("launch attempt was lost")?;
    assert!(actor.child_pid.is_none() && !actor.binding_observed && !actor.exit_observed);
    assert_eq!(saved.ledger().revision(), before.ledger().revision() + 1);
    assert_eq!(saved.local_native_launch_attempts(), 1);
    assert_eq!(saved.ledger().runs(), before.ledger().runs());
    assert_eq!(saved.ledger().tasks(), before.ledger().tasks());
    assert_eq!(saved.ledger().messages(), before.ledger().messages());
    assert_eq!(
        actor.launch.directory,
        *VerifiedLocalDirectory::capture(&saved.settings().workspace)?.identity()
    );
    let bytes = fs::read(f.path())?;
    let invoked = Cell::new(false);
    assert!(
        LocalManagerClaude::open_with_command_factory(
            &f.store,
            &f.target()?,
            PtySize::default(),
            &f.config,
            |_, _, _| {
                invoked.set(true);
                Ok(SpawnConfig::default())
            }
        )
        .is_err()
    );
    assert!(!invoked.get());
    assert_eq!(fs::read(f.path())?, bytes);
    Ok(())
}

#[cfg(windows)]
#[test]
#[ignore = "Only the bounded owned Manager parent fixture invokes this child entry"]
fn manager_native_manager_fixture_child() -> TestResult {
    if std::env::var("MUXDOCK_MANAGER_CHILD_MARKER").as_deref() != Ok("owned-manager-v1") {
        return Err("owned Manager marker required".into());
    }
    let root = PathBuf::from(std::env::var_os("MUXDOCK_MANAGER_CHILD_ROOT").ok_or("root missing")?);
    if !root.is_absolute() || fs::canonicalize(&root)? != root {
        return Err("canonical temporary root required".into());
    }
    let id = ManagerId::new(std::env::var("MUXDOCK_MANAGER_CHILD_ID")?)?;
    let store = FileManagerWorkspaces::at(root.join("registry"));
    let saved = store.load(&id)?;
    let actor = saved
        .ledger()
        .manager_session()
        .ok_or("start barrier missing")?;
    let args: Vec<_> = std::env::args_os().collect();
    let boundary = args
        .iter()
        .position(|arg| arg == "--")
        .ok_or("argv boundary missing")?;
    let tail = &args[boundary + 1..];
    if tail.len() != 4
        || tail[0] != "--mcp-config"
        || tail[2] != "--session-id"
        || tail[3].to_str() != Some(actor.launch.session.native_session_id.as_str())
    {
        return Err("native Manager argv mismatch".into());
    }
    validate_mcp_scope(&root, &id, Path::new(&tail[1]))?;
    let actual = VerifiedLocalDirectory::capture(&std::env::current_dir()?)?;
    if actual.identity() != &actor.launch.directory {
        return Err("actual child cwd/object mismatch".into());
    }
    let journal_version = serde_json::to_value(saved.ledger())?["version"].clone();
    if journal_version != 11 || saved.local_native_launch_attempts() != 1 {
        return Err("saved Manager barrier/budget missing".into());
    }
    let pid = std::process::id();
    let manifest = serde_json::json!({"pid":pid,"sessionId":actor.launch.session.native_session_id,"cwd":actual.identity().canonical_at_claim,
        "updatedAt":std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_millis()});
    crate::manager_store::write_document(
        &root
            .join("isolated-claude/sessions")
            .join(format!("{pid}.json")),
        &manifest,
        true,
    )?;
    crate::manager_store::write_document(
        &root.join("child-proof.json"),
        &serde_json::json!({
            "pid":pid,"native_session_id":actor.launch.session.native_session_id,"journal_version":journal_version,
            "directory":actual.identity(),"manager_id":id,
        }),
        true,
    )?;
    // No PTY input is needed. The parent owns a bounded file signal and child
    // handle; no blocking synchronous write is used to make this fixture exit.
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut output_published = false;
    while !root.join("exit-request").exists() {
        // An optional own-fixture signal exercises output after the parent has
        // transferred the parser. It carries no Agent prompt or control input.
        if !output_published && root.join("render-request").is_file() {
            use std::io::Write;
            let bytes = fs::read(root.join("render-request"))?;
            if bytes.len() > 256 {
                return Err("fixture output signal too large".into());
            }
            std::io::stdout().write_all(&bytes)?;
            std::io::stdout().flush()?;
            output_published = true;
        }
        if Instant::now() >= deadline {
            return Err("owned child deadline reached".into());
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    Ok(())
}

#[cfg(windows)]
fn validate_mcp_scope(root: &Path, id: &ManagerId, path: &Path) -> TestResult {
    let path = fs::canonicalize(path)?;
    if !path.starts_with(root) {
        return Err("MCP file left fixture root".into());
    }
    let config: serde_json::Value = serde_json::from_slice(&fs::read(path)?)?;
    let servers = config["mcpServers"]
        .as_object()
        .ok_or("MCP servers missing")?;
    if servers.len() != 1 {
        return Err("unexpected MCP server scope".into());
    }
    let server = servers.values().next().ok_or("MCP server missing")?;
    let registry = fs::canonicalize(root.join("registry"))?;
    let expected = serde_json::json!([
        "--manager-planning-mcp",
        "--manager-registry",
        registry,
        "--manager-id",
        id.as_str()
    ]);
    if server["args"] != expected
        || fs::canonicalize(server["command"].as_str().ok_or("MCP command missing")?)?
            != fs::canonicalize(std::env::current_exe()?)?
    {
        return Err("MCP scope does not match original Manager/executable".into());
    }
    Ok(())
}
