use super::*;
use crate::manager_dispatcher::DispatchTarget;
use crate::manager_receipts::{NativeReceiptInbox, run_inbox_path};
use crate::manager_store::{acquire_lock, write_document};
use muxdock_core::manager::{
    Agent, Delivery, ExecutionHost, LocationSnapshot, Run, RunId, RunRequest, SessionSnapshot,
    TaskSpec,
};
#[cfg(windows)]
use muxdock_core::manager_messages::MessageProcessing;
use muxdock_core::manager_workspace::{ManagerSettings, WorkspaceChange};
use muxdock_core::project_catalog::{ProjectCatalog, parse_catalog};
use std::fs;
use std::path::PathBuf;

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Fixture {
    dir: tempfile::TempDir,
    store: FileManagerWorkspaces,
    target: DispatchTarget,
    catalog: ProjectCatalog,
    project: PathBuf,
}

impl Fixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let project = dir.path().join("old-project");
        fs::create_dir(&project)?;
        let store = FileManagerWorkspaces::at(dir.path().join("registry"));
        let manager = store.create(ManagerSettings {
            name: "notification fixture".into(),
            workspace: dir.path().join("manager"),
            agent: Agent::ClaudeCode,
        })?;
        let catalog = parse_catalog(
            "version=2\n[[project]]\nid='project'\nname='fixture'\npath='/old-project'\ntarget='local'\n",
        )?;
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
                run_id: RunId("run".into()),
                task_revision: 1,
                launch_id: "launch".into(),
            },
        };
        let f = Self {
            dir,
            store,
            target,
            catalog,
            project,
        };
        f.commit(
            "setup",
            "setup",
            "fixture".into(),
            vec![
                Change::CreateTask {
                    id: TaskId("task".into()),
                    goal_id: None,
                    project_id: "project".into(),
                    spec: TaskSpec {
                        objective: "fixture".into(),
                        scope: "own files".into(),
                        acceptance: "tests".into(),
                    },
                },
                Change::PrepareRun(RunRequest {
                    id: f.target.run.run_id.clone(),
                    task_id: TaskId("task".into()),
                    task_revision: 1,
                    location: LocationSnapshot {
                        location_id: "original".into(),
                        version: 1,
                        host: ExecutionHost::Local,
                        directory: f.project.to_string_lossy().into(),
                    },
                    session: SessionSnapshot {
                        agent: Agent::ClaudeCode,
                        launch_id: "launch".into(),
                        native_session_id: Some("native".into()),
                    },
                    input: "immutable input".into(),
                }),
                Change::BeginNativeLaunch {
                    run: f.target.run.clone(),
                },
                Change::RecordDelivery {
                    run_id: f.target.run.run_id.clone(),
                    delivery: Delivery::Sending,
                },
                Change::RecordDelivery {
                    run_id: f.target.run.run_id.clone(),
                    delivery: Delivery::Sent,
                },
            ],
        )?;
        Ok(f)
    }

    fn commit(
        &self,
        source: &str,
        operation: &str,
        rationale: String,
        changes: Vec<Change>,
    ) -> Result<(), ManagerStoreError> {
        let saved = self.store.load(&self.target.manager_id)?;
        self.store.transact(
            &self.target.manager_id,
            saved.revision(),
            DecisionRequest {
                source_event: EventId(source.into()),
                operation_id: OperationId(operation.into()),
                expected_revision: saved.ledger().revision(),
                rationale,
                changes,
            },
        )?;
        Ok(())
    }

    fn receipt(&self, sequence: u32) -> NativeReceipt {
        NativeReceipt {
            version: 1,
            manager_id: self.target.manager_id.clone(),
            task_id: TaskId("task".into()),
            run: self.target.run.clone(),
            event_id: format!("original-{sequence}"),
            sequence,
            payload: if sequence == 1 {
                ReceiptPayload::Started
            } else {
                ReceiptPayload::Result {
                    report: "untrusted free-form report; never a notification body".into(),
                }
            },
        }
    }

    fn change(&self, receipt: &NativeReceipt) -> Change {
        match &receipt.payload {
            ReceiptPayload::Started => Change::Started {
                run: self.target.run.clone(),
            },
            ReceiptPayload::Result { report } => Change::Report {
                run: self.target.run.clone(),
                report: report.clone(),
            },
        }
    }

    fn record(&self, sequence: u32) -> TestResult {
        let receipt = self.receipt(sequence);
        let source = receipt_source(&self.target.manager_id, &self.target.run, sequence);
        self.commit(
            &source.0,
            &source.0,
            serde_json::to_string(&receipt)?,
            vec![self.change(&receipt)],
        )?;
        Ok(())
    }

    fn collect(&self) -> Result<NotificationCollection, NotificationError> {
        collect(
            &FileManagerWorkspaces::at(self.store.root()),
            &self.target.manager_id,
            &self.target.run,
        )
    }

    fn run(&self) -> Result<Run, ManagerStoreError> {
        Ok(
            self.store.load(&self.target.manager_id)?.ledger().runs()[&self.target.run.run_id]
                .clone(),
        )
    }
}

#[test]
fn manager_receipt_notifications_reopen_without_old_files_directory_cwd_or_membership() -> TestResult
{
    let f = Fixture::new()?;
    let root = f.dir.path().join("receipts");
    let inbox = NativeReceiptInbox::create(&root, &f.target, &f.run()?)?;
    for sequence in 1..=2 {
        write_document(
            &inbox.directory().join(format!("{sequence:08}.json")),
            &f.receipt(sequence),
            true,
        )?;
    }
    assert_eq!(inbox.collect(&f.store)?, 2);
    for filename in ["00000001.json", "00000002.json", "identity.json"] {
        fs::remove_file(inbox.directory().join(filename))?;
    }
    fs::remove_dir(inbox.directory())?;
    fs::remove_dir(&root)?;
    fs::remove_dir(&f.project)?;
    f.commit(
        "revise",
        "revise",
        "new task revision".into(),
        vec![Change::ReviseTask {
            id: TaskId("task".into()),
            spec: TaskSpec {
                objective: "new".into(),
                scope: "new".into(),
                acceptance: "new".into(),
            },
        }],
    )?;
    f.store.revise(
        &f.target.manager_id,
        1,
        &[WorkspaceChange::UnlinkProject {
            project_id: "project".into(),
        }],
        &f.catalog,
    )?;
    let original_run = f.run()?;
    let result = f.collect()?;
    assert_eq!(
        result,
        NotificationCollection {
            created: 2,
            existing: 0,
            missing_receipts: 0
        }
    );
    assert!(!root.exists() && !f.project.exists());
    let saved = f.store.load(&f.target.manager_id)?;
    let pending = saved.ledger().messages().pending_inbox(10);
    assert_eq!(pending.len(), 2);
    let mut references = Vec::new();
    for (message, (sequence, kind)) in pending
        .iter()
        .zip([(1, RunReceiptKind::Started), (2, RunReceiptKind::Result)])
    {
        assert_eq!(
            message.draft.id,
            receipt_notification_id(&receipt_source(
                &f.target.manager_id,
                &f.target.run,
                sequence
            ))
        );
        assert_eq!(message.draft.body, kind.notification_body());
        assert_eq!(message.draft.attribution.task_revision, 1);
        references.push(message.reference());
    }
    f.commit(
        "processed",
        "processed",
        "atomic inbox processing".into(),
        vec![Change::Message(MessageEvent::ResolveInbox {
            messages: references,
        })],
    )?;
    let before = f.store.load(&f.target.manager_id)?;
    assert_eq!(
        f.collect()?,
        NotificationCollection {
            created: 0,
            existing: 2,
            missing_receipts: 0
        }
    );
    assert_eq!(f.store.load(&f.target.manager_id)?, before);
    assert!(before.ledger().messages().pending_inbox(10).is_empty());
    assert_eq!(f.run()?, original_run);
    assert!(f.run()?.stopped_evidence.is_none());
    Ok(())
}

#[test]
fn manager_receipt_notifications_run_flags_and_noncanonical_events_are_not_receipt_provenance()
-> TestResult {
    let f = Fixture::new()?;
    assert_eq!(f.collect()?.missing_receipts, 2);
    for sequence in 1..=2 {
        let receipt = f.receipt(sequence);
        let source = format!("manual-{sequence}");
        f.commit(
            &source,
            &source,
            serde_json::to_string(&receipt)?,
            vec![f.change(&receipt)],
        )?;
    }
    assert!(f.run()?.started && f.run()?.report.is_some());
    assert_eq!(
        f.collect()?,
        NotificationCollection {
            created: 0,
            existing: 0,
            missing_receipts: 2
        }
    );
    assert!(
        f.store
            .load(&f.target.manager_id)?
            .ledger()
            .messages()
            .messages()
            .is_empty()
    );
    assert!(!run_inbox_path(&f.dir.path().join("receipts"), &f.target).exists());
    Ok(())
}

#[test]
fn manager_receipt_notifications_bad_result_retains_saved_started_notification() -> TestResult {
    let f = Fixture::new()?;
    f.record(1)?;
    let receipt = f.receipt(2);
    let source = receipt_source(&f.target.manager_id, &f.target.run, 2);
    let mut wrong = receipt.clone();
    wrong.payload = ReceiptPayload::Result {
        report: "different from actual typed Report".into(),
    };
    f.commit(
        &source.0,
        &source.0,
        serde_json::to_string(&wrong)?,
        vec![f.change(&receipt)],
    )?;
    let original_run = f.run()?;
    let error = f.collect().err().ok_or("mismatched result accepted")?;
    assert_eq!(error.progress.created, 1);
    let saved = f.store.load(&f.target.manager_id)?;
    assert_eq!(saved.ledger().messages().pending_inbox(10).len(), 1);
    let repeated = f.collect().err().ok_or("mismatch accepted on reopen")?;
    assert_eq!(repeated.progress.created, 0);
    assert_eq!(repeated.progress.existing, 1);
    assert_eq!(f.run()?, original_run);
    Ok(())
}

#[test]
fn manager_receipt_notifications_reject_invalid_canonical_receipt_metadata_and_unbounded_rationale()
-> TestResult {
    for index in 0..9 {
        let f = Fixture::new()?;
        let receipt = f.receipt(1);
        let source = receipt_source(&f.target.manager_id, &f.target.run, 1);
        let mut json = serde_json::to_value(&receipt)?;
        match index {
            0 => json["manager_id"] = serde_json::json!("foreign"),
            1 => json["task_id"] = serde_json::json!("foreign"),
            2 => json["run"]["launch_id"] = serde_json::json!("foreign"),
            3 => json["sequence"] = serde_json::json!(2),
            4 => json["version"] = serde_json::json!(2),
            5 => json["event_id"] = serde_json::json!("invalid id"),
            _ => {}
        }
        let mut rationale = serde_json::to_string_pretty(&json)?;
        if index == 8 {
            rationale.push_str(&" ".repeat(MAX_RECEIPT_BYTES));
        }
        let operation = if index == 6 {
            "wrong-operation"
        } else {
            &source.0
        };
        let changes = if index == 7 {
            vec![]
        } else {
            vec![f.change(&receipt)]
        };
        f.commit(&source.0, operation, rationale, changes)?;
        let before = f.store.load(&f.target.manager_id)?;
        assert!(f.collect().is_err(), "accepted bad receipt case {index}");
        assert_eq!(f.store.load(&f.target.manager_id)?, before);
    }
    Ok(())
}

#[test]
fn manager_receipt_notifications_require_canonical_started_and_distinct_pair_event_ids()
-> TestResult {
    for missing_started in [true, false] {
        let f = Fixture::new()?;
        let first = f.receipt(1);
        let source = if missing_started {
            EventId("manual-started".into())
        } else {
            receipt_source(&f.target.manager_id, &f.target.run, 1)
        };
        f.commit(
            &source.0,
            &source.0,
            serde_json::to_string(&first)?,
            vec![f.change(&first)],
        )?;
        let mut second = f.receipt(2);
        if !missing_started {
            second.event_id = first.event_id;
        }
        let source = receipt_source(&f.target.manager_id, &f.target.run, 2);
        f.commit(
            &source.0,
            &source.0,
            serde_json::to_string(&second)?,
            vec![f.change(&second)],
        )?;
        let error = f.collect().err().ok_or("invalid receipt pair accepted")?;
        assert_eq!(error.progress.created, usize::from(!missing_started));
    }
    Ok(())
}

#[test]
fn manager_receipt_notifications_conflicting_notification_source_is_not_overwritten() -> TestResult
{
    let f = Fixture::new()?;
    f.record(1)?;
    let source = receipt_notification_id(&receipt_source(&f.target.manager_id, &f.target.run, 1));
    f.commit(
        &source.0,
        &source.0,
        "unrelated reserved-source decision".into(),
        vec![],
    )?;
    let before = f.store.load(&f.target.manager_id)?;
    assert!(f.collect().is_err());
    assert_eq!(f.store.load(&f.target.manager_id)?, before);
    Ok(())
}

#[test]
fn manager_receipt_notifications_busy_and_foreign_run_do_not_create_pending_events() -> TestResult {
    let f = Fixture::new()?;
    f.record(1)?;
    let path = f
        .store
        .root()
        .join(format!("{}.json", f.target.manager_id.as_str()));
    let lock = acquire_lock(&path)?;
    let error = f.collect().err().ok_or("competing writer accepted")?;
    assert!(matches!(error.cause, ManagerStoreError::Busy));
    assert_eq!(error.progress, NotificationCollection::default());
    drop(lock);
    let mut foreign = f.target.run.clone();
    foreign.launch_id = "other".into();
    assert!(collect(&f.store, &f.target.manager_id, &foreign).is_err());
    foreign = f.target.run.clone();
    foreign.task_revision += 1;
    assert!(collect(&f.store, &f.target.manager_id, &foreign).is_err());
    assert!(
        f.store
            .load(&f.target.manager_id)?
            .ledger()
            .messages()
            .messages()
            .is_empty()
    );
    Ok(())
}

#[cfg(windows)]
#[test]
fn manager_receipt_notifications_failed_second_save_preserves_processed_first_and_reopens()
-> TestResult {
    let f = Fixture::new()?;
    f.record(1)?;
    assert_eq!(f.collect()?.created, 1);
    let first_id = receipt_notification_id(&receipt_source(&f.target.manager_id, &f.target.run, 1));
    let first = f
        .store
        .load(&f.target.manager_id)?
        .ledger()
        .messages()
        .messages()[&first_id]
        .reference();
    f.commit(
        "resolved-first",
        "resolved-first",
        "processed first notification".into(),
        vec![Change::Message(MessageEvent::ResolveInbox {
            messages: vec![first],
        })],
    )?;
    f.record(2)?;
    let path = f
        .store
        .root()
        .join(format!("{}.json", f.target.manager_id.as_str()));
    let before = fs::read(&path)?;
    let original_permissions = fs::metadata(&path)?.permissions();
    let mut readonly = original_permissions.clone();
    readonly.set_readonly(true);
    fs::set_permissions(&path, readonly)?;
    let outcome = f.collect();
    fs::set_permissions(&path, original_permissions)?;
    let error = outcome.err().ok_or("readonly notification save accepted")?;
    assert!(matches!(error.cause, ManagerStoreError::Io(_)));
    assert_eq!(error.progress.created, 0);
    assert_eq!(error.progress.existing, 1);
    assert_eq!(fs::read(&path)?, before);
    assert_eq!(
        f.collect()?,
        NotificationCollection {
            created: 1,
            existing: 1,
            missing_receipts: 0
        }
    );
    let saved = f.store.load(&f.target.manager_id)?;
    assert_eq!(saved.ledger().messages().pending_inbox(10).len(), 1);
    assert!(matches!(
        saved.ledger().messages().messages()[&first_id].processing,
        MessageProcessing::Resolved { .. }
    ));
    assert!(f.run()?.stopped_evidence.is_none());
    Ok(())
}

#[test]
fn manager_receipt_notifications_accept_typed_receipt_with_different_json_order_and_whitespace()
-> TestResult {
    let f = Fixture::new()?;
    let receipt = f.receipt(1);
    let source = receipt_source(&f.target.manager_id, &f.target.run, 1);
    let reordered = serde_json::to_string_pretty(&serde_json::to_value(&receipt)?)?;
    assert_ne!(reordered, serde_json::to_string(&receipt)?);
    f.commit(&source.0, &source.0, reordered, vec![f.change(&receipt)])?;
    assert_eq!(
        f.collect()?,
        NotificationCollection {
            created: 1,
            existing: 0,
            missing_receipts: 1
        }
    );
    assert_eq!(
        f.store
            .load(&f.target.manager_id)?
            .ledger()
            .messages()
            .pending_inbox(10)
            .len(),
        1
    );
    Ok(())
}
