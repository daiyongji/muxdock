use super::*;
use crate::manager_project_context;
use crate::manager_setup::{create_manager_in_directory, prepare_create};
use muxdock_core::manager_workspace::{CreationProject, ManagerSettings};

type TestResult = std::result::Result<(), Box<dyn std::error::Error>>;
struct Fixture {
    root: tempfile::TempDir,
    store: FileManagerWorkspaces,
    id: ManagerId,
    catalog: VerifiedProjectCatalog,
}
impl Fixture {
    fn new() -> std::result::Result<Self, Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let project = root.path().join("project");
        fs::create_dir(&project)?;
        fs::write(
            project.join("MEMORY.md"),
            "只读项目记忆🙂\r\n保留末尾换行\n",
        )?;
        let catalog_path = root.path().join("projects.toml");
        fs::write(
            &catalog_path,
            format!(
                "version=2\n[[project]]\nid='project'\nname='Test'\ntarget='local'\npath={}\n",
                serde_json::to_string(&project)?
            ),
        )?;
        let catalog = VerifiedProjectCatalog::load(&catalog_path)?;
        let store = FileManagerWorkspaces::at(root.path().join("registry"));
        let prepared = prepare_create(
            ManagerSettings {
                name: "Execution fixture".into(),
                workspace: root.path().join("orchestrator"),
                agent: Agent::Codex,
            },
            vec![CreationProject {
                project_id: "project".into(),
                agent: Some(Agent::Codex),
            }],
            Some(&catalog),
        )?;
        let id = create_manager_in_directory(&store, &prepared)?.manager_id;
        let fixture = Self {
            root,
            store,
            id,
            catalog,
        };
        fixture.change(
            "initial-task",
            vec![Change::CreateTask {
                id: TaskId("task".into()),
                goal_id: None,
                project_id: "project".into(),
                spec: TaskSpec {
                    objective: "完成中文任务\n".into(),
                    scope: "只改自建工程\r\n".into(),
                    acceptance: "验证并人工验收\n".into(),
                },
            }],
        )?;
        Ok(fixture)
    }
    fn change(&self, id: &str, changes: Vec<Change>) -> TestResult {
        let saved = self.store.load(&self.id)?;
        self.store.transact(
            &self.id,
            saved.revision(),
            DecisionRequest {
                source_event: EventId(id.into()),
                operation_id: OperationId(id.into()),
                expected_revision: saved.ledger().revision(),
                rationale: "owned fixture".into(),
                changes,
            },
        )?;
        Ok(())
    }
    fn service(&self) -> Result<ManagerExecution> {
        ManagerExecution::new(&self.store, self.id.clone())
    }
    fn preview(&self, agent: Option<Agent>) -> Result<PreparedExecution> {
        let saved = self
            .store
            .load(&self.id)
            .map_err(|error| store_error(&error))?;
        self.service()?.preview(
            ExecutionPreviewRequest {
                transport: None,
                task_id: TaskId("task".into()),
                task_revision: saved.ledger().tasks()[&TaskId("task".into())]
                    .revisions
                    .len() as u64,
                expected_configuration_revision: saved.revision(),
                expected_ledger_revision: saved.ledger().revision(),
                agent,
            },
            &self.catalog,
        )
    }
    fn import(&self, id: &str) -> TestResult {
        let prepared = manager_project_context::discover(
            &self.store,
            &self.id,
            "project",
            0,
            &self.catalog,
            None,
            None,
        )?;
        let ids = prepared
            .preview()
            .sources
            .iter()
            .map(|source| source.source.id.clone())
            .collect::<Vec<_>>();
        manager_project_context::import(
            &self.store,
            &self.id,
            "project",
            id,
            prepared.preview().context_revision,
            Some(&prepared),
            &ids,
        )?;
        Ok(())
    }
    fn record(&self) -> std::result::Result<Vec<u8>, Box<dyn std::error::Error>> {
        Ok(fs::read(self.store.read_record_path(&self.id)?)?)
    }
    fn prepare(&self) -> std::result::Result<ExecutionResult, Box<dyn std::error::Error>> {
        let prepared = self.preview(Some(Agent::ClaudeCode))?;
        Ok(self
            .service()?
            .prepare(&prepared.preview.request_id, Some(&prepared))?)
    }
    fn retire(&self, run: RunRef, id: &str) -> Result<ExecutionResult> {
        let saved = self
            .store
            .load(&self.id)
            .map_err(|error| store_error(&error))?;
        self.service()?.retire(RetirePreparationRequest {
            request_id: id.into(),
            expected_configuration_revision: saved.revision(),
            expected_ledger_revision: saved.ledger().revision(),
            run,
        })
    }
}

#[test]
fn execution_preview_preserves_source_and_ledger_and_honors_agent_selection() -> TestResult {
    let f = Fixture::new()?;
    f.import("first-import")?;
    let before = f.record()?;
    let preferred = f.preview(None)?;
    assert_eq!(preferred.preview.agent, Agent::Codex);
    assert!(!preferred.preview.can_prepare);
    assert_eq!(
        f.service()?
            .prepare(&preferred.preview.request_id, Some(&preferred))
            .err()
            .map(ExecutionError::code),
        Some("execution_agent_unavailable")
    );
    let preview = f.preview(Some(Agent::ClaudeCode))?;
    assert!(preview.preview.can_prepare);
    assert_eq!(
        preview.preview.delivery_blocker,
        "native_editor_confirmation_unavailable"
    );
    assert_eq!(
        preview.preview.context.sources[0].content.as_bytes(),
        fs::read(f.root.path().join("project/MEMORY.md"))?
    );
    assert!(preview.preview.context.sources[0].complete);
    assert_eq!(before, f.record()?);
    assert!(f.store.load(&f.id)?.ledger().runs().is_empty());
    Ok(())
}
#[test]
fn execution_prepare_freezes_context_and_reopens_without_source_or_ticket() -> TestResult {
    let f = Fixture::new()?;
    f.import("first-import")?;
    let prepared = f.preview(Some(Agent::ClaudeCode))?;
    let result = f
        .service()?
        .prepare(&prepared.preview.request_id, Some(&prepared))?;
    assert!(!result.historical && !result.delivery_attempted);
    let saved = f.store.load(&f.id)?;
    let run = &saved.ledger().runs()[&result.run.run_id];
    let protocol = run
        .worker_protocol
        .as_ref()
        .ok_or("missing Worker protocol")?;
    let context: SavedContext = serde_json::from_str(&protocol.user_input)?;
    assert_eq!(context.context, prepared.preview.context);
    assert_eq!(protocol.task_spec, prepared.preview.task);
    assert_eq!(run.session.agent, Agent::ClaudeCode);
    assert_eq!(saved.projects()["project"].agent, Some(Agent::Codex));
    assert!(
        !run.native_launch_attempted
            && !run.started
            && run.native_input.is_none()
            && run.local_directory.is_none()
            && run.receipt_location.is_none()
    );
    assert_eq!(saved.local_native_launch_attempts(), 0);
    assert_eq!(serde_json::to_value(saved.ledger())?["version"], 13);
    let before = f.record()?;
    fs::remove_file(f.root.path().join("project/MEMORY.md"))?;
    fs::remove_file(f.catalog.path())?;
    let replay = f.service()?.prepare(&result.request_id, None)?;
    assert!(replay.historical && !replay.delivery_attempted);
    assert_eq!(replay.run, result.run);
    assert_eq!(before, f.record()?);
    assert!(
        !PathBuf::from(&protocol.receipt_root)
            .join(&protocol.receipt_leaf)
            .exists()
    );
    Ok(())
}
#[test]
fn execution_context_change_rejects_old_preview_without_creating_run() -> TestResult {
    let f = Fixture::new()?;
    f.import("first-import")?;
    let preview = f.preview(Some(Agent::ClaudeCode))?;
    fs::write(f.root.path().join("project/MEMORY.md"), "new facts")?;
    f.import("second-import")?;
    let before = f.record()?;
    assert_eq!(
        f.service()?
            .prepare(&preview.preview.request_id, Some(&preview))
            .err()
            .map(ExecutionError::code),
        Some("execution_context_changed")
    );
    assert_eq!(before, f.record()?);
    assert!(f.store.load(&f.id)?.ledger().runs().is_empty());
    Ok(())
}
#[test]
fn execution_task_revision_and_duplicate_preparations_are_rejected() -> TestResult {
    let f = Fixture::new()?;
    let preview = f.preview(Some(Agent::ClaudeCode))?;
    f.change(
        "new-spec",
        vec![Change::ReviseTask {
            id: TaskId("task".into()),
            spec: TaskSpec {
                objective: "new task".into(),
                scope: "scope".into(),
                acceptance: "acceptance".into(),
            },
        }],
    )?;
    assert_eq!(
        f.service()?
            .prepare(&preview.preview.request_id, Some(&preview))
            .err()
            .map(ExecutionError::code),
        Some("stale_ledger")
    );
    let saved = f.prepare()?;
    assert_eq!(
        f.preview(Some(Agent::ClaudeCode))
            .err()
            .map(ExecutionError::code),
        Some("execution_already_pending")
    );
    assert_eq!(
        f.service()?.prepare(&saved.request_id, None)?.run,
        saved.run
    );
    Ok(())
}
#[test]
fn execution_project_replacement_and_foreign_record_cannot_use_preview() -> TestResult {
    let f = Fixture::new()?;
    let preview = f.preview(Some(Agent::ClaudeCode))?;
    fs::rename(
        f.root.path().join("project"),
        f.root.path().join("original-project"),
    )?;
    fs::create_dir(f.root.path().join("project"))?;
    assert_eq!(
        f.service()?
            .prepare(&preview.preview.request_id, Some(&preview))
            .err()
            .map(ExecutionError::code),
        Some("scope_changed")
    );
    let other = Fixture::new()?;
    assert_eq!(
        other
            .service()?
            .prepare(&preview.preview.request_id, Some(&preview))
            .err()
            .map(ExecutionError::code),
        Some("scope_changed")
    );
    assert!(f.store.load(&f.id)?.ledger().runs().is_empty());
    Ok(())
}
#[test]
fn execution_cancel_restores_ready_and_old_retry_never_recreates_run() -> TestResult {
    let f = Fixture::new()?;
    let original = f.prepare()?;
    let cancelled = f.retire(original.run.clone(), "cancel-one")?;
    assert!(!cancelled.delivery_attempted);
    let saved = f.store.load(&f.id)?;
    let run = &saved.ledger().runs()[&original.run.run_id];
    assert!(run.retired_by.is_some() && run.stopped_evidence.is_none());
    assert_eq!(
        saved.ledger().tasks()[&TaskId("task".into())].phase,
        TaskPhase::Ready
    );
    let before = f.record()?;
    assert!(f.retire(original.run.clone(), "cancel-one")?.historical);
    assert_eq!(
        f.service()?.prepare(&original.request_id, None)?.run,
        original.run
    );
    assert_eq!(before, f.record()?);
    let next = f.prepare()?;
    assert_ne!(original.run, next.run);
    assert_eq!(f.store.load(&f.id)?.local_native_launch_attempts(), 0);
    Ok(())
}
fn reported_fixture()
-> std::result::Result<crate::manager_owned_test_fixture::Fixture, Box<dyn std::error::Error>> {
    use crate::manager_receipts::{NativeReceipt, NativeReceiptInbox, ReceiptPayload};
    let fixture = crate::manager_owned_test_fixture::Fixture::fresh("synthetic receipt fixture")?;
    fixture.record_launch()?;
    fixture.record(
        "synthetic-delivery",
        vec![
            Change::RecordDelivery {
                run_id: fixture.target.run.run_id.clone(),
                delivery: muxdock_core::manager::Delivery::Sending,
            },
            Change::RecordDelivery {
                run_id: fixture.target.run.run_id.clone(),
                delivery: muxdock_core::manager::Delivery::Sent,
            },
        ],
    )?;
    let saved = fixture.snapshot()?;
    let inbox = NativeReceiptInbox::create(
        &fixture.directory.path().join("receipts"),
        &fixture.target,
        &saved.ledger().runs()[&fixture.target.run.run_id],
    )?;
    for sequence in 1..=2 {
        let receipt = NativeReceipt {
            version: 1,
            manager_id: fixture.target.manager_id.clone(),
            task_id: TaskId("task".into()),
            run: fixture.target.run.clone(),
            event_id: format!("synthetic-receipt-{sequence}"),
            sequence,
            payload: if sequence == 1 {
                ReceiptPayload::Started
            } else {
                ReceiptPayload::Result {
                    report: "synthetic receipt fixture; no Agent ran".into(),
                }
            },
        };
        crate::manager_store::write_document(
            &inbox.directory().join(format!("{sequence:08}.json")),
            &receipt,
            true,
        )?;
    }
    assert_eq!(inbox.collect(&fixture.store)?, 2);
    let inbox_path = inbox.directory().to_path_buf();
    drop(inbox);
    for name in ["00000001.json", "00000002.json", "identity.json"] {
        fs::remove_file(inbox_path.join(name))?;
    }
    fs::remove_dir(inbox_path)?;
    Ok(fixture)
}
#[test]
fn execution_reporting_prevents_cancellation_without_claiming_stop() -> TestResult {
    let f = reported_fixture()?;
    let service = ManagerExecution::new(&f.store, f.target.manager_id.clone())?;
    let saved = f.snapshot()?;
    let before = f.fingerprint()?;
    assert!(
        service
            .retire(RetirePreparationRequest {
                request_id: "cannot-cancel".into(),
                expected_configuration_revision: saved.revision(),
                expected_ledger_revision: saved.ledger().revision(),
                run: f.target.run.clone()
            })
            .is_err()
    );
    assert_eq!(before, f.fingerprint()?);
    assert!(
        f.snapshot()?.ledger().runs()[&f.target.run.run_id]
            .stopped_evidence
            .is_none()
    );
    Ok(())
}
#[test]
fn execution_oversize_packet_and_missing_ticket_have_no_saved_effects() -> TestResult {
    let f = Fixture::new()?;
    f.change(
        "large",
        vec![Change::ReviseTask {
            id: TaskId("task".into()),
            spec: TaskSpec {
                objective: "大任务".repeat(6000),
                scope: "scope".into(),
                acceptance: "acceptance".into(),
            },
        }],
    )?;
    let preview = f.preview(Some(Agent::ClaudeCode))?;
    let before = f.record()?;
    assert_eq!(
        f.service()?
            .prepare(&preview.preview.request_id, Some(&preview))
            .err()
            .map(ExecutionError::code),
        Some("too_large")
    );
    assert_eq!(
        f.service()?
            .prepare("missing-ticket", None)
            .err()
            .map(ExecutionError::code),
        Some("execution_ticket_expired")
    );
    assert_eq!(before, f.record()?);
    Ok(())
}
#[test]
fn execution_foreign_decision_namespace_is_not_a_preparation_receipt() -> TestResult {
    let f = Fixture::new()?;
    f.change(
        "manager-execution:collision",
        vec![Change::CreateGoal {
            id: muxdock_core::manager::GoalId("other".into()),
            objective: "fixture".into(),
            acceptance: "fixture".into(),
        }],
    )?;
    let before = f.record()?;
    assert_eq!(
        f.service()?
            .prepare("collision", None)
            .err()
            .map(ExecutionError::code),
        Some("conflict")
    );
    assert_eq!(before, f.record()?);
    Ok(())
}
#[test]
fn execution_context_excerpts_are_bounded_exact_utf8_prefixes() -> TestResult {
    let f = Fixture::new()?;
    let content = "中文🙂\r\n".repeat(2000);
    fs::write(f.root.path().join("project/MEMORY.md"), &content)?;
    f.import("large-source")?;
    let preview = f.preview(Some(Agent::ClaudeCode))?;
    let snippet = &preview.preview.context.sources[0];
    assert!(!snippet.complete);
    assert!(snippet.content.len() <= 768);
    assert_eq!(snippet.content, content[..snippet.excerpt_end_byte]);
    assert_eq!(snippet.source_bytes, content.len());
    assert!(serde_json::to_vec(&preview.preview.context)?.len() <= 6 * 1024);
    Ok(())
}

#[test]
fn execution_collection_keeps_notifications_when_original_directory_is_unavailable() -> TestResult {
    let f = reported_fixture()?;
    let service = ManagerExecution::new(&f.store, f.target.manager_id.clone())?;
    let collected = service.collect(&f.target.run)?;
    assert!(
        !collected.observations.available
            && !collected.receipts.available
            && !collected.messages.available
    );
    assert!(collected.receipts.committed.is_none());
    assert!(collected.notifications.available);
    assert_eq!(collected.notifications.committed, Some(2));
    let before = f.fingerprint()?;
    assert_eq!(
        service.collect(&f.target.run)?.notifications.committed,
        Some(0)
    );
    assert_eq!(before, f.fingerprint()?);
    Ok(())
}
#[test]
fn execution_original_context_survives_task_revision_unlink_and_project_move() -> TestResult {
    let f = Fixture::new()?;
    f.import("first-import")?;
    let result = f.prepare()?;
    let input = f.store.load(&f.id)?.ledger().runs()[&result.run.run_id]
        .input
        .clone();
    f.change(
        "revise-after-preparation",
        vec![Change::ReviseTask {
            id: TaskId("task".into()),
            spec: TaskSpec {
                objective: "new objective".into(),
                scope: "new scope".into(),
                acceptance: "new acceptance".into(),
            },
        }],
    )?;
    f.store.revise(
        &f.id,
        0,
        &[
            muxdock_core::manager_workspace::WorkspaceChange::UnlinkProject {
                project_id: "project".into(),
            },
        ],
        f.catalog.catalog(),
    )?;
    fs::rename(
        f.root.path().join("project"),
        f.root.path().join("moved-project"),
    )?;
    let before = f.record()?;
    assert_eq!(
        f.service()?.prepare(&result.request_id, None)?.run,
        result.run
    );
    assert_eq!(
        f.store.load(&f.id)?.ledger().runs()[&result.run.run_id].input,
        input
    );
    assert_eq!(before, f.record()?);
    Ok(())
}
#[test]
fn execution_context_omits_excess_sources_explicitly() -> TestResult {
    let f = Fixture::new()?;
    fs::create_dir(f.root.path().join("project/docs"))?;
    for i in 0..10 {
        fs::write(
            f.root.path().join(format!("project/docs/{i}.md")),
            format!("source {i}"),
        )?;
    }
    f.import("many-sources")?;
    let preview = f.preview(Some(Agent::ClaudeCode))?;
    assert_eq!(preview.preview.context.sources.len(), 6);
    assert_eq!(preview.preview.context.omitted_sources, 5);
    assert_eq!(preview.preview.context.sources[0].path, "MEMORY.md");
    Ok(())
}
#[test]
fn execution_copied_registry_does_not_recover_an_original_run() -> TestResult {
    let f = Fixture::new()?;
    let result = f.prepare()?;
    let copied = f.root.path().join("copied-registry");
    fs::create_dir(&copied)?;
    fs::copy(
        f.store.read_record_path(&f.id)?,
        copied.join(format!("{}.json", f.id.as_str())),
    )?;
    let service = ManagerExecution::new(&FileManagerWorkspaces::at(&copied), f.id.clone())?;
    let before = fs::read(copied.join(format!("{}.json", f.id.as_str())))?;
    assert!(service.prepare(&result.request_id, None).is_err());
    assert_eq!(
        service.collect(&result.run).err().map(ExecutionError::code),
        Some("scope_changed")
    );
    let saved = f.store.load(&f.id)?;
    assert_eq!(
        service
            .retire(RetirePreparationRequest {
                request_id: "cancel-copied".into(),
                expected_configuration_revision: saved.revision(),
                expected_ledger_revision: saved.ledger().revision(),
                run: result.run,
            })
            .err()
            .map(ExecutionError::code),
        Some("scope_changed")
    );
    assert_eq!(
        before,
        fs::read(copied.join(format!("{}.json", f.id.as_str())))?
    );
    Ok(())
}

fn command_preparation(
    f: &Fixture,
    agent: Agent,
) -> std::result::Result<(PreparedExecution, ExecutionResult), Box<dyn std::error::Error>> {
    let saved = f.store.load(&f.id)?;
    let mut preview = f.service()?.preview(
        ExecutionPreviewRequest {
            transport: Some(ExecutionTransport::NativeCommand),
            agent: Some(agent),
            task_id: TaskId("task".into()),
            task_revision: 1,
            expected_configuration_revision: saved.revision(),
            expected_ledger_revision: saved.ledger().revision(),
        },
        &f.catalog,
    )?;
    // Keep historical v2 command coverage with the non-Agent child fixture.
    // Production previews select interactive v3 (Claude) or v4 (Codex).
    preview.request.transport = Some(ExecutionTransport::NativeCommand);
    preview.preview.transport = ExecutionTransport::NativeCommand;
    let result = f
        .service()?
        .prepare(&preview.preview.request_id, Some(&preview))?;
    Ok((preview, result))
}
#[test]
fn command_journal_requires_v14_and_public_store_rejects_runtime_facts() -> TestResult {
    let f = Fixture::new()?;
    let (_, prepared) = command_preparation(&f, Agent::Codex)?;
    let saved = f.store.load(&f.id)?;
    let run = &saved.ledger().runs()[&prepared.run.run_id];
    assert_eq!(
        run.origin,
        muxdock_core::manager::RunOrigin::OwnedFreshLocalCommand
    );
    assert_eq!(
        run.worker_protocol
            .as_ref()
            .ok_or("missing command packet")?
            .version,
        2
    );
    let mut encoded = serde_json::to_value(saved.ledger())?;
    assert_eq!(encoded["version"], 14);
    encoded["version"] = 13.into();
    assert!(serde_json::from_value::<muxdock_core::manager::ManagerLedger>(encoded).is_err());
    let before = f.record()?;
    assert!(
        f.change(
            "forged-native-pid",
            vec![Change::NativeCommand {
                run: prepared.run,
                event: muxdock_core::manager_command::NativeCommandEvent::ChildSpawned { pid: 123 }
            }]
        )
        .is_err()
    );
    assert_eq!(before, f.record()?);
    Ok(())
}

fn launch_fixture(
    f: &Fixture,
    result: &ExecutionResult,
    mode: &str,
) -> std::result::Result<
    crate::manager_native_command::NativeCommandRuntime,
    Box<dyn std::error::Error>,
> {
    let mut cmd = std::process::Command::new(std::env::current_exe()?);
    cmd.args([
        "--exact",
        "manager_execution::tests::native_command_child_fixture",
        "--ignored",
        "--nocapture",
    ])
    .current_dir(f.root.path().join("project"))
    .env("MUXDOCK_COMMAND_FIXTURE", mode);
    let saved = f.store.load(&f.id)?;
    let run = &saved.ledger().runs()[&result.run.run_id];
    if let Some(id) = &run.session.native_session_id {
        cmd.env("MUXDOCK_COMMAND_SESSION", id);
    }
    Ok(
        crate::manager_native_command::NativeCommandRuntime::launch_fixture(
            &f.store,
            &crate::manager_dispatcher::DispatchTarget {
                manager_id: f.id.clone(),
                configuration_revision: saved.revision(),
                run: result.run.clone(),
            },
            &f.catalog,
            cmd,
            std::time::Duration::from_secs(8),
        )?,
    )
}
fn wait_command(runtime: &crate::manager_native_command::NativeCommandRuntime) {
    // The owned-command deadline is 8s; the rest is slack for spawning the
    // test executable as the fixture child on a loaded machine. Keep this
    // bound well below the hang fixture's own sleep so a natural exit can
    // never stand in for the deadline ending the child.
    let until = std::time::Instant::now() + std::time::Duration::from_secs(40);
    while !runtime.is_finished() && std::time::Instant::now() < until {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    assert!(
        runtime.is_finished(),
        "owned command fixture exceeded bounded exit"
    );
}
#[test]
fn command_owned_child_receives_saved_input_and_returns_recoverable_receipts() -> TestResult {
    let f = Fixture::new()?;
    let (preview, prepared) = command_preparation(&f, Agent::Codex)?;
    let original_input = f.store.load(&f.id)?.ledger().runs()[&prepared.run.run_id]
        .input
        .clone();
    let runtime = launch_fixture(&f, &prepared, "codex")?;
    wait_command(&runtime);
    let saved = f.store.load(&f.id)?;
    let run = &saved.ledger().runs()[&prepared.run.run_id];
    let state = run.command.as_ref().ok_or("command state missing")?;
    assert!(state.pid.is_some() && state.exited && state.exit_code == Some(0));
    assert_eq!(
        state.phase,
        muxdock_core::manager_command::CommandInputPhase::Written
    );
    assert!(state.failure.is_none(), "{:?}", state.failure);
    assert!(
        run.started
            && run
                .report
                .as_ref()
                .is_some_and(|report| report.contains("fixture processed saved input"))
    );
    assert_eq!(run.input, original_input);
    assert!(
        run.native_input.is_none()
            && run.stopped_evidence.is_none()
            && run.local_directory.is_some()
    );
    assert_eq!(saved.local_native_launch_attempts(), 1);
    let historical = f.service()?.prepare(&prepared.request_id, None)?;
    assert!(historical.historical);
    assert!(f.service()?.launch_fresh(&historical, &preview).is_err());
    assert!(
        f.retire(prepared.run.clone(), "cannot-retire-launched")
            .is_err()
    );
    let before = f.record()?;
    f.service()?.collect(&prepared.run)?;
    assert_eq!(before, f.record()?);
    let log = crate::manager_native_command::read_log(&f.store, &f.id, &prepared.run)?;
    assert!(log.contains("turn.started") && log.contains("turn.completed"));
    let saved = f.store.load(&f.id)?;
    let stopped = f.service()?.confirm_stopped(ConfirmStoppedRequest {
        request_id: "confirm-stop".into(),
        expected_configuration_revision: saved.revision(),
        expected_ledger_revision: saved.ledger().revision(),
        run: prepared.run.clone(),
        evidence: "fixture user confirmed the exited child and related work stopped".into(),
    })?;
    assert!(!stopped.historical);
    assert!(
        f.store.load(&f.id)?.ledger().runs()[&prepared.run.run_id]
            .stopped_evidence
            .is_some()
    );
    Ok(())
}
#[test]
fn command_claude_frame_preserves_full_saved_input_without_tui_permits() -> TestResult {
    let f = Fixture::new()?;
    let (_, prepared) = command_preparation(&f, Agent::ClaudeCode)?;
    let runtime = launch_fixture(&f, &prepared, "claude")?;
    wait_command(&runtime);
    let saved = f.store.load(&f.id)?;
    let run = &saved.ledger().runs()[&prepared.run.run_id];
    assert!(run.started && run.report.is_some());
    assert!(run.native_input.is_none() && run.stopped_evidence.is_none());
    let log = crate::manager_native_command::read_log(&f.store, &f.id, &prepared.run)?;
    let echo = log
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find(|event| event["type"] == "user")
        .ok_or("missing native fixture echo")?;
    assert_eq!(
        echo["message"]["content"].as_str(),
        Some(run.input.as_str())
    );
    Ok(())
}
#[test]
fn command_deadline_ends_owned_child_without_granting_cessation() -> TestResult {
    let f = Fixture::new()?;
    let (_, prepared) = command_preparation(&f, Agent::Codex)?;
    let runtime = launch_fixture(&f, &prepared, "hang")?;
    wait_command(&runtime);
    let saved = f.store.load(&f.id)?;
    let run = &saved.ledger().runs()[&prepared.run.run_id];
    let state = run.command.as_ref().ok_or("missing command")?;
    assert!(state.exited && state.failure.is_some());
    assert!(run.stopped_evidence.is_none() && run.local_directory.is_some());
    assert_eq!(saved.local_native_launch_attempts(), 1);
    Ok(())
}
#[test]
#[ignore = "internal owned command fixture entry"]
fn native_command_child_fixture() -> TestResult {
    use std::io::{Read as _, Write as _};
    let mode = std::env::var("MUXDOCK_COMMAND_FIXTURE")?;
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;
    if mode == "hang" {
        std::thread::sleep(std::time::Duration::from_secs(90));
        return Ok(());
    }
    let text = if mode == "claude" {
        let envelope: serde_json::Value = serde_json::from_str(&input)?;
        let native = std::env::var("MUXDOCK_COMMAND_SESSION")?;
        println!(
            "{}",
            serde_json::json!({"type":"system","subtype":"init","session_id":native})
        );
        println!("{envelope}");
        println!(
            "{}",
            serde_json::json!({"type":"assistant","session_id":native,"parent_tool_use_id":null,"message":{"content":[]}})
        );
        envelope["message"]["content"]
            .as_str()
            .ok_or("missing exact command input")?
            .to_owned()
    } else {
        println!(
            "{}",
            serde_json::json!({"type":"thread.started","thread_id":format!("fixture-{}",std::process::id())})
        );
        println!("{}", serde_json::json!({"type":"turn.started"}));
        input
    };
    let packet: serde_json::Value = serde_json::from_str(&text)?;
    assert_eq!(packet["protocol"], "muxdock-native-command-input-v1");
    assert!(text.ends_with('\n'));
    assert_eq!(packet["task"]["objective"], "完成中文任务\n");
    if mode == "claude" {
        println!(
            "{}",
            serde_json::json!({"type":"result","session_id":std::env::var("MUXDOCK_COMMAND_SESSION")?,"is_error":false,"result":"fixture processed saved input"})
        );
    } else {
        println!(
            "{}",
            serde_json::json!({"type":"item.completed","item":{"type":"agent_message","text":"fixture processed saved input"}})
        );
        println!("{}", serde_json::json!({"type":"turn.completed"}));
    }
    std::io::stdout().flush()?;
    Ok(())
}
