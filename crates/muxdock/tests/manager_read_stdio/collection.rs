//! Real binary recovery from synthetic original journals; never an Agent launch.
use super::*;
use muxdock_core::manager_receipt_location::ReceiptLocationIntent;
use muxdock_core::manager_workspace::{ManagerWorkspace, NativeLaunchBudget};
use muxdock_platform::manager_dispatcher::DispatchTarget;
use muxdock_platform::manager_local_directory::VerifiedLocalDirectory;
use muxdock_platform::manager_receipts::messages::{NativeMessage, NativeMessagePayload};
use muxdock_platform::manager_receipts::{NativeReceipt, ReceiptPayload, run_inbox_path};

const COLLECT: &str = "--manager-collect-receipts";
const INPUT: &str = "synthetic persisted input\n";

struct ReceiptFixture {
    temporary: tempfile::TempDir,
    store: FileManagerWorkspaces,
    id: ManagerId,
    reference: RunRef,
    inbox: PathBuf,
    record: PathBuf,
}

impl ReceiptFixture {
    fn new(registered: bool, complete: bool) -> Result<Self, Box<dyn std::error::Error>> {
        let temporary = tempfile::tempdir()?;
        let base = fs::canonicalize(temporary.path())?;
        let project = base.join("project");
        fs::create_dir(&project)?;
        let store = FileManagerWorkspaces::at(base.join("original registry 青"));
        let manager = store.create(ManagerSettings {
            name: "collection fixture".into(),
            workspace: base.join("manager"),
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
                path: project.to_string_lossy().into(),
            }],
        };
        store.revise(
            manager.id(),
            0,
            &[
                WorkspaceChange::LinkProject {
                    project_id: "project".into(),
                    agent: None,
                },
                WorkspaceChange::SetNativeLaunchBudget {
                    budget: NativeLaunchBudget::Limited(1),
                },
            ],
            &catalog,
        )?;
        let reference = RunRef {
            run_id: RunId("original run 青".into()),
            task_revision: 1,
            launch_id: "fixture-launch".into(),
        };
        let target = DispatchTarget {
            manager_id: manager.id().clone(),
            configuration_revision: 1,
            run: reference.clone(),
        };
        let inbox = run_inbox_path(&base.join("receipts"), &target);
        let record =
            fs::canonicalize(store.root())?.join(format!("{}.json", manager.id().as_str()));
        let f = Self {
            temporary,
            store,
            id: manager.id().clone(),
            reference,
            inbox,
            record,
        };
        f.prepare(&project)?;
        f.register(registered, complete)?;
        f.save(vec![
            Change::RecordDelivery {
                run_id: f.reference.run_id.clone(),
                delivery: Delivery::Sending,
            },
            Change::RecordDelivery {
                run_id: f.reference.run_id.clone(),
                delivery: Delivery::Sent,
            },
        ])?;
        Ok(f)
    }

    fn save(&self, changes: Vec<Change>) -> TestResult {
        // This fixture deliberately constructs synthetic host facts through the
        // pure ledger. The tested CLI never has a registration or launch port.
        let mut manager = self.store.load(&self.id)?;
        let event = format!("fixture-{}", manager.ledger().revision());
        manager.transact(
            manager.revision(),
            DecisionRequest {
                source_event: EventId(event.clone()),
                operation_id: OperationId(event),
                expected_revision: manager.ledger().revision(),
                rationale: "synthetic cross-process fixture".into(),
                changes,
            },
        )?;
        fs::write(&self.record, serde_json::to_vec(&manager)?)?;
        Ok(())
    }

    fn prepare(&self, project: &Path) -> TestResult {
        self.save(vec![
            Change::CreateTask {
                id: TaskId("task".into()),
                goal_id: None,
                project_id: "project".into(),
                spec: TaskSpec {
                    objective: "fixture".into(),
                    scope: "own files".into(),
                    acceptance: "receipt collection only".into(),
                },
            },
            Change::PrepareRun(RunRequest {
                id: self.reference.run_id.clone(),
                task_id: TaskId("task".into()),
                task_revision: 1,
                location: LocationSnapshot {
                    location_id: "original".into(),
                    version: 1,
                    host: ExecutionHost::Local,
                    directory: project.to_string_lossy().into(),
                },
                session: SessionSnapshot {
                    agent: Agent::ClaudeCode,
                    launch_id: self.reference.launch_id.clone(),
                    native_session_id: Some("11111111-2222-4333-8444-555555555555".into()),
                },
                input: INPUT.into(),
            }),
        ])
    }

    fn register(&self, registered: bool, complete: bool) -> TestResult {
        if !registered {
            return self.save(vec![Change::BeginNativeLaunch {
                run: self.reference.clone(),
            }]);
        }
        let root = self.inbox.parent().ok_or("root")?;
        fs::create_dir(root)?;
        let directory = VerifiedLocalDirectory::capture(root)?;
        let manager = self.store.load(&self.id)?;
        let run = &manager.ledger().runs()[&self.reference.run_id];
        let project = VerifiedLocalDirectory::capture(Path::new(&run.location.directory))?;
        self.save(vec![
            Change::BindLocalDirectory {
                run: self.reference.clone(),
                identity: project.identity().clone(),
            },
            Change::RegisterReceiptLocation {
                run: self.reference.clone(),
                intent: ReceiptLocationIntent {
                    manager_record_path: self.record.to_str().ok_or("record UTF8")?.into(),
                    root: directory.identity().clone(),
                    leaf_name: self
                        .inbox
                        .file_name()
                        .and_then(|n| n.to_str())
                        .ok_or("leaf UTF8")?
                        .into(),
                },
            },
            Change::BeginNativeLaunch {
                run: self.reference.clone(),
            },
        ])?;
        fs::create_dir(&self.inbox)?;
        let identity = json!({
            "version":1, "manager_id":self.id, "task_id":"task", "run":self.reference,
            "location":run.location, "session":run.session, "input_sha256":input_digest(),
        });
        fs::write(
            self.inbox.join("identity.json"),
            serde_json::to_vec(&identity)?,
        )?;
        if complete {
            let leaf = VerifiedLocalDirectory::capture(&self.inbox)?;
            self.save(vec![Change::ConfirmReceiptLocation {
                run: self.reference.clone(),
                directory: leaf.identity().clone(),
            }])?;
        }
        Ok(())
    }

    fn args(&self) -> Vec<OsString> {
        vec![
            COLLECT.into(),
            "--manager-registry".into(),
            self.store.root().into(),
            "--manager-id".into(),
            self.id.as_str().into(),
            "--manager-run-id".into(),
            self.reference.run_id.0.clone().into(),
        ]
    }

    fn receipt(&self, sequence: u32) -> NativeReceipt {
        NativeReceipt {
            version: 1,
            manager_id: self.id.clone(),
            task_id: TaskId("task".into()),
            run: self.reference.clone(),
            event_id: format!("event-{sequence}"),
            sequence,
            payload: if sequence == 1 {
                ReceiptPayload::Started
            } else {
                ReceiptPayload::Result {
                    report: "synthetic result".into(),
                }
            },
        }
    }

    fn publish(&self) -> TestResult {
        for sequence in 1..=2 {
            fs::write(
                self.inbox.join(format!("{sequence:08}.json")),
                serde_json::to_vec(&self.receipt(sequence))?,
            )?;
        }
        let directory = self.inbox.join("messages");
        fs::create_dir(&directory)?;
        fs::write(
            directory.join("00000001.json"),
            serde_json::to_vec(&NativeMessage {
                version: 1,
                manager_id: self.id.clone(),
                task_id: TaskId("task".into()),
                run: self.reference.clone(),
                task_revision: 1,
                event_id: "question-source".into(),
                sequence: 1,
                payload: NativeMessagePayload::Question {
                    id: MessageId("worker-question".into()),
                    body: "synthetic question".into(),
                },
            })?,
        )?;
        Ok(())
    }

    fn collect(&self) -> Result<(ExitStatus, Value), Box<dyn std::error::Error>> {
        let result = run_case(self.temporary.path(), &self.args(), &[])?;
        assert!(
            result.stderr.is_empty(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        assert!(result.stdout.len() <= 16 * 1024);
        let value = serde_json::from_slice(&result.stdout)?;
        Ok((result.status, value))
    }
}

fn input_digest() -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write as _;
    let mut text = String::new();
    for byte in Sha256::digest(INPUT.as_bytes()) {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

fn assert_no_execution_change(
    before: &ManagerWorkspace,
    after: &ManagerWorkspace,
    reference: &RunRef,
) {
    assert_eq!(before.settings(), after.settings());
    assert_eq!(before.revision(), after.revision());
    assert_eq!(after.local_native_launch_attempts(), 1);
    assert_eq!(before.native_launch_budget(), after.native_launch_budget());
    assert!(after.ledger().manager_session().is_none());
    let original = &before.ledger().runs()[&reference.run_id];
    let current = &after.ledger().runs()[&reference.run_id];
    assert_eq!(original.receipt_location, current.receipt_location);
    assert_eq!(original.local_directory, current.local_directory);
    assert_eq!(original.input, current.input);
    assert_eq!(original.native_input, current.native_input);
    assert!(current.stopped_evidence.is_none());
    assert_ne!(
        after.ledger().tasks()[&TaskId("task".into())].phase,
        muxdock_core::manager::TaskPhase::Accepted
    );
}

#[test]
fn manager_collect_stdio_reopens_in_new_processes_and_deduplicates_without_runtime() -> TestResult {
    let f = ReceiptFixture::new(true, true)?;
    f.publish()?;
    let before = f.store.load(&f.id)?;
    let (status, first) = f.collect()?;
    assert!(status.success());
    assert_eq!(first["collection_only"], true);
    assert_eq!(first["version"], 1);
    assert_eq!(first["native_observations"]["status"], "unavailable");
    assert_eq!(first["receipts"]["accepted"], 2);
    assert_eq!(first["messages"]["accepted"], 1);
    assert_eq!(first["receipt_notifications"]["created"], 2);
    let saved = f.store.load(&f.id)?;
    assert_no_execution_change(&before, &saved, &f.reference);
    assert_eq!(saved.ledger().messages().pending_inbox(10).len(), 3);
    let original_files = registry_snapshot(f.store.root())?;
    let (status, again) = f.collect()?;
    assert!(status.success());
    assert_eq!(again["receipts"]["accepted"], 0);
    assert_eq!(again["messages"]["accepted"], 0);
    assert_eq!(again["messages"]["next_sequence"], 2);
    assert_eq!(again["receipt_notifications"]["existing"], 2);
    assert_eq!(f.store.load(&f.id)?, saved);
    assert_eq!(registry_snapshot(f.store.root())?, original_files);
    assert!(!f.inbox.join("native-hooks.json").exists());
    Ok(())
}

#[test]
fn manager_collect_stdio_keeps_valid_prefix_and_independent_notifications_on_failures() -> TestResult
{
    let f = ReceiptFixture::new(true, true)?;
    f.publish()?;
    fs::write(f.inbox.join("00000002.json"), b"{bad")?;
    fs::write(f.inbox.join("messages/00000001.json"), b"{bad")?;
    let (status, result) = f.collect()?;
    assert_eq!(status.code(), Some(1));
    assert_eq!(result["receipts"]["status"], "error");
    assert!(
        result["receipts"]["accepted"].is_null(),
        "an error cannot imply zero saved receipts"
    );
    assert_eq!(result["messages"]["status"], "error");
    assert_eq!(result["messages"]["next_sequence"], 1);
    assert_eq!(result["receipt_notifications"]["created"], 1);
    let saved = f.store.load(&f.id)?;
    assert!(saved.ledger().runs()[&f.reference.run_id].started);
    assert!(saved.ledger().runs()[&f.reference.run_id].report.is_none());
    fs::rename(&f.inbox, f.inbox.with_extension("lost"))?;
    let (status, result) = f.collect()?;
    assert_eq!(status.code(), Some(1));
    assert_eq!(result["receipt_notifications"]["existing"], 1);
    assert_eq!(f.store.load(&f.id)?, saved);
    assert!(!f.inbox.exists());
    Ok(())
}

#[test]
fn manager_collect_stdio_missing_directory_still_backfills_committed_original_notifications()
-> TestResult {
    let f = ReceiptFixture::new(true, true)?;
    f.publish()?;
    let receipt = f.receipt(1);
    let source = format!(
        "native-receipt:{}:1",
        f.inbox.file_name().and_then(|n| n.to_str()).ok_or("leaf")?
    );
    let saved = f.store.load(&f.id)?;
    f.store.transact(
        &f.id,
        saved.revision(),
        DecisionRequest {
            source_event: EventId(source.clone()),
            operation_id: OperationId(source),
            expected_revision: saved.ledger().revision(),
            rationale: serde_json::to_string(&receipt)?,
            changes: vec![Change::Started {
                run: f.reference.clone(),
            }],
        },
    )?;
    fs::rename(&f.inbox, f.inbox.with_extension("lost"))?;
    let before = f.store.load(&f.id)?;
    let (status, result) = f.collect()?;
    assert_eq!(status.code(), Some(1));
    assert_eq!(result["receipts"]["status"], "error");
    assert_eq!(result["messages"]["status"], "error");
    assert_eq!(result["receipt_notifications"]["created"], 1);
    assert!(!f.inbox.exists());
    assert_no_execution_change(&before, &f.store.load(&f.id)?, &f.reference);
    Ok(())
}

#[test]
fn manager_collect_stdio_incomplete_and_legacy_locations_never_create_or_complete() -> TestResult {
    for registered in [false, true] {
        let f = ReceiptFixture::new(registered, false)?;
        let before = f.store.load(&f.id)?;
        let files = registry_snapshot(f.temporary.path())?;
        let (status, result) = f.collect()?;
        assert_eq!(status.code(), Some(1));
        assert_eq!(result["receipts"]["status"], "error");
        assert_eq!(result["messages"]["status"], "error");
        assert_eq!(result["receipt_notifications"]["missing_receipts"], 2);
        assert_eq!(f.store.load(&f.id)?, before);
        assert_eq!(registry_snapshot(f.temporary.path())?, files);
        if !registered {
            assert!(!f.inbox.parent().ok_or("root")?.exists());
        }
    }
    Ok(())
}

#[test]
fn manager_collect_stdio_copied_and_unknown_scope_fail_admission_without_writes() -> TestResult {
    let f = ReceiptFixture::new(true, true)?;
    f.publish()?;
    let copy = f.temporary.path().join("copy-registry");
    fs::create_dir(&copy)?;
    fs::copy(&f.record, copy.join(format!("{}.json", f.id.as_str())))?;
    let original = registry_snapshot(&copy)?;
    let mut copied = f.args();
    copied[2] = copy.clone().into_os_string();
    let unknown_manager = {
        let mut args = f.args();
        args[4] = "manager-unknown".into();
        args
    };
    let unknown_run = {
        let mut args = f.args();
        args[6] = "unknown-run".into();
        args
    };
    let before = registry_snapshot(f.store.root())?;
    for args in [copied, unknown_manager, unknown_run] {
        let result = run_case(f.temporary.path(), &args, &[])?;
        assert_eq!(result.status.code(), Some(2));
        assert!(result.stdout.is_empty());
    }
    assert_eq!(registry_snapshot(&copy)?, original);
    assert_eq!(registry_snapshot(f.store.root())?, before);
    Ok(())
}

#[test]
fn manager_collect_stdio_invalid_or_mixed_modes_exit_before_storage_or_gui() -> TestResult {
    let f = ReceiptFixture::new(true, true)?;
    let before = registry_snapshot(f.store.root())?;
    let missing = f.temporary.path().join("must-not-create");
    let mut cases = vec![
        vec![COLLECT.into()],
        vec!["--manager-collectreceipt".into()],
        vec!["--manager-run-id=run".into()],
    ];
    for extra in [
        "--manager-read-mcp",
        "--manager-planning-mcp",
        "--computer-use-mcp",
        "--manager-session-probe",
        "--latest",
        "--receipt-root",
        COLLECT,
    ] {
        let mut args = f.args();
        args.push(extra.into());
        cases.push(args);
    }
    let mut mixed = f.args();
    mixed.extend([
        OsString::from("--isolated-gui-root"),
        missing.clone().into_os_string(),
    ]);
    cases.push(mixed);
    let mut unknown = f.args();
    unknown[2] = missing.clone().into_os_string();
    cases.push(unknown);
    for args in cases {
        let result = run_case(f.temporary.path(), &args, &[])?;
        assert_eq!(result.status.code(), Some(2));
        assert!(result.stdout.is_empty());
        assert!(!missing.exists());
    }
    assert_eq!(registry_snapshot(f.store.root())?, before);
    Ok(())
}
