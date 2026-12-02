//! Launch/controlled-input guards and a non-Agent packet-only file producer.
use super::*;
use crate::manager_intents::{
    IntentPreparation, PrepareLocalClaudeIntent, prepare_local_claude_with_receipts,
};
use crate::manager_receipts::messages::NativeMessage;
use crate::manager_receipts::notifications;
use muxdock_core::manager_workspace::NativeLaunchBudget;

fn fixture() -> Result<Fixture, Box<dyn std::error::Error>> {
    let mut f = Fixture::new()?;
    f.commit(vec![Change::CreateTask {
        id: TaskId("protocol-task".into()),
        goal_id: None,
        project_id: "project".into(),
        spec: TaskSpec {
            objective: "protocol fixture".into(),
            scope: "only owned files".into(),
            acceptance: "typed original reports".into(),
        },
    }])?;
    let root = f.dir.path().join("receipts");
    fs::create_dir(&root)?;
    let saved = f.store.load(&f.target.manager_id)?;
    let prepared = prepare_local_claude_with_receipts(
        &f.store,
        &f.catalog,
        PrepareLocalClaudeIntent {
            manager_id: f.target.manager_id.clone(),
            configuration_revision: saved.revision(),
            expected_ledger_revision: saved.ledger().revision(),
            task_id: TaskId("protocol-task".into()),
            task_revision: 1,
            input: "  original user task 青🙂\r\n\tbody\n".into(),
            source_event: EventId("protocol-intent".into()),
            operation_id: OperationId("protocol-intent".into()),
        },
        &root,
    )?;
    let IntentPreparation::Committed { run, .. } = prepared else {
        return Err("not fresh".into());
    };
    f.target.run = run;
    Ok(f)
}

fn open_at(
    f: &Fixture,
    store: &FileManagerWorkspaces,
    root: &Path,
) -> Result<LocalClaudeSession, DispatchError> {
    LocalClaudeSession::open_with_command(
        store,
        &f.target,
        &f.catalog,
        root,
        PtySize::default(),
        SpawnConfig {
            program: "missing-protocol-fixture-executable".into(),
            ..SpawnConfig::default()
        },
        f.dir.path(),
    )
}

#[test]
fn manager_worker_native_wrong_root_and_copied_record_fail_before_begin() -> TestResult {
    let f = fixture()?;
    let before = f.store.load(&f.target.manager_id)?;
    let wrong = f.dir.path().join("wrong-root");
    fs::create_dir(&wrong)?;
    assert!(matches!(
        open_at(&f, &f.store, &wrong),
        Err(DispatchError::Store(ManagerStoreError::Format(_)))
    ));
    assert_eq!(fs::read_dir(&wrong)?.count(), 0);
    assert_eq!(f.store.load(&f.target.manager_id)?, before);
    let copy = FileManagerWorkspaces::at(f.dir.path().join("copy"));
    fs::create_dir(copy.root())?;
    let name = format!("{}.json", f.target.manager_id.as_str());
    fs::copy(f.store.root().join(&name), copy.root().join(name))?;
    assert!(matches!(
        open_at(&f, &copy, &f.dir.path().join("receipts")),
        Err(DispatchError::Store(ManagerStoreError::Format(_)))
    ));
    assert_eq!(copy.load(&f.target.manager_id)?, before);
    assert_eq!(fs::read_dir(f.dir.path().join("receipts"))?.count(), 0);
    Ok(())
}

fn tamper_packet(f: &Fixture) -> Result<(PathBuf, Vec<u8>), Box<dyn std::error::Error>> {
    let record = f
        .store
        .root()
        .join(format!("{}.json", f.target.manager_id.as_str()));
    let original = fs::read(&record)?;
    let mut value: serde_json::Value = serde_json::from_slice(&original)?;
    let decisions = value["ledger"]["decisions"]
        .as_array_mut()
        .ok_or("decisions")?;
    let prepared = decisions
        .iter_mut()
        .filter_map(|decision| decision["changes"].as_array_mut())
        .flatten()
        .find(|change| {
            change["PrepareReceiptAwareLocalRun"]["request"]["id"] == f.target.run.run_id.0
        })
        .ok_or("original packet preparation")?;
    let input = prepared["PrepareReceiptAwareLocalRun"]["request"]["input"]
        .as_str()
        .ok_or("input")?
        .to_owned();
    prepared["PrepareReceiptAwareLocalRun"]["request"]["input"] = format!("{input} ").into();
    fs::write(&record, serde_json::to_vec(&value)?)?;
    Ok((record, original))
}

#[test]
fn manager_worker_native_tampered_packet_and_missing_root_fail_without_launch() -> TestResult {
    let f = fixture()?;
    let (record, original) = tamper_packet(&f)?;
    assert!(f.failed_launch().is_err());
    assert!(!f.run()?.native_launch_attempted);
    assert_eq!(fs::read_dir(f.dir.path().join("receipts"))?.count(), 0);
    fs::write(&record, original)?;
    fs::remove_dir(f.dir.path().join("receipts"))?;
    assert!(f.failed_launch().is_err());
    assert!(!f.dir.path().join("receipts").exists());
    assert!(!f.run()?.native_launch_attempted);
    Ok(())
}

#[test]
fn manager_worker_native_budget_rejection_keeps_protocol_plan_and_root_empty() -> TestResult {
    let mut f = fixture()?;
    f.store.revise(
        &f.target.manager_id,
        1,
        &[WorkspaceChange::SetNativeLaunchBudget {
            budget: NativeLaunchBudget::Limited(0),
        }],
        &f.catalog,
    )?;
    f.target.configuration_revision = 2;
    let before = f.store.load(&f.target.manager_id)?;
    assert!(matches!(
        f.failed_launch(),
        Err(DispatchError::Store(ManagerStoreError::Workspace(_)))
    ));
    assert_eq!(before, f.store.load(&f.target.manager_id)?);
    assert_eq!(fs::read_dir(f.dir.path().join("receipts"))?.count(), 0);
    Ok(())
}

#[cfg(windows)]
#[test]
fn manager_worker_native_failed_creation_save_does_not_grant_writing_or_backfill() -> TestResult {
    let f = fixture()?;
    let record = f
        .store
        .root()
        .join(format!("{}.json", f.target.manager_id.as_str()));
    let permissions = fs::metadata(&record)?.permissions();
    let result = LocalClaudeSession::open_with_receipt_save(
        &f.store,
        &f.target,
        &f.catalog,
        &f.dir.path().join("receipts"),
        PtySize::default(),
        SpawnConfig {
            program: "must-not-spawn".into(),
            ..SpawnConfig::default()
        },
        f.dir.path(),
        |path| {
            let mut readonly = fs::metadata(path)?.permissions();
            readonly.set_readonly(true);
            fs::set_permissions(path, readonly)?;
            Ok(())
        },
    );
    fs::set_permissions(&record, permissions)?;
    assert!(matches!(
        result,
        Err(DispatchError::Store(ManagerStoreError::Io(_)))
    ));
    let before = f.store.load(&f.target.manager_id)?;
    assert!(
        f.run()?
            .receipt_location
            .ok_or("location")?
            .created
            .is_none()
    );
    assert!(
        f.commit(vec![Change::NativeInput {
            run: f.target.run.clone(),
            event: muxdock_core::manager_dispatch::NativeInputEvent::Begin {
                control: ControlStamp {
                    controller_id: "synthetic".into(),
                    generation: 1
                },
                readiness_evidence: "not a native permit".into(),
            }
        }])
        .is_err()
    );
    assert_eq!(before, f.store.load(&f.target.manager_id)?);
    assert!(
        NativeReceiptInbox::reopen_registered(&f.store, &f.target.manager_id, &f.target.run)
            .is_err()
    );
    assert!(f.failed_launch().is_err());
    assert_eq!(before, f.store.load(&f.target.manager_id)?);
    Ok(())
}

#[derive(Clone)]
struct Captured(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
impl std::io::Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .map_err(|_| std::io::Error::other("fixture mutex"))?
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn manager_worker_native_controlled_writer_receives_only_complete_saved_packet() -> TestResult {
    let f = fixture()?;
    assert!(f.failed_launch().is_err());
    let run = f.run()?;
    let bytes = Arc::new(Mutex::new(Vec::new()));
    // Synthetic trusted-writer seam only, not an actual native editor permit.
    let controller = ControlledInput::new_owned(
        InputBinding {
            location: run.location.clone(),
            session: run.session.clone(),
        },
        Captured(Arc::clone(&bytes)),
        &f.target,
        &fs::canonicalize(f.store.root())?.join(format!("{}.json", f.target.manager_id.as_str())),
    );
    let stamp = controller.automatic_stamp()?;
    controller.paste(
        &f.store,
        &f.target,
        &stamp,
        "synthetic packet fixture",
        |input| {
            assert_eq!(input.as_bytes(), run.input.as_bytes());
            Ok(input.as_bytes().to_vec())
        },
    )?;
    assert_eq!(*bytes.lock().map_err(|_| "mutex")?, run.input.as_bytes());
    assert_eq!(
        f.run()?.native_input.ok_or("input")?.phase,
        InputPhase::Written
    );
    assert!(
        controller
            .submit(&f.store, &f.target, &stamp, || Ok(vec![b'\r']))
            .is_err()
    );
    assert_eq!(*bytes.lock().map_err(|_| "mutex")?, run.input.as_bytes());
    controller.confirm_consumed(
        &f.store,
        &f.target,
        &stamp,
        "synthetic independent packet observation",
    )?;
    controller.submit(&f.store, &f.target, &stamp, || Ok(vec![b'\r']))?;
    let mut expected = run.input.into_bytes();
    expected.push(b'\r');
    assert_eq!(*bytes.lock().map_err(|_| "mutex")?, expected);
    assert_eq!(
        f.store
            .load(&f.target.manager_id)?
            .local_native_launch_attempts(),
        1
    );
    assert!(f.run()?.stopped_evidence.is_none());
    Ok(())
}

const PUBLISHER_TEST: &str =
    "manager_native_session::tests::worker_protocol_tests::manager_worker_packet_publisher_child";
const PUBLISHER_INPUT: &str = "MUXDOCK_WORKER_PACKET_FIXTURE_INPUT";

#[test]
fn manager_worker_native_process_publishes_from_saved_input_without_destination_environment()
-> TestResult {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    struct Owned(std::process::Child);
    impl Drop for Owned {
        fn drop(&mut self) {
            if self.0.try_wait().ok().flatten().is_none() {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }
    }
    let f = fixture()?;
    assert!(f.failed_launch().is_err());
    let run = f.run()?;
    // Fixture transport state, not evidence that the failed Agent consumed input.
    f.sent()?;
    let packet = f.dir.path().join("saved-worker-input.json");
    fs::write(&packet, &run.input)?;
    let stderr = f.dir.path().join("publisher.stderr");
    let mut command = Command::new(std::env::current_exe()?);
    command
        .args(["--exact", PUBLISHER_TEST, "--ignored", "--nocapture"])
        .env(PUBLISHER_INPUT, &packet)
        .env("MUXDOCK_WORKER_PACKET_FIXTURE", "v1")
        .env_remove("FIXTURE_INBOX")
        .env_remove("FIXTURE_MANAGER_RECORD")
        .env_remove("FIXTURE_RUN")
        .current_dir(f.dir.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(fs::File::create(&stderr)?);
    crate::configure_background_command(&mut command);
    let mut child = Owned(command.spawn()?);
    let deadline = Instant::now() + Duration::from_secs(10);
    let status = loop {
        if let Some(status) = child.0.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            return Err("owned packet publisher exceeded 10 seconds".into());
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    assert!(
        status.success(),
        "publisher: {}",
        String::from_utf8_lossy(&fs::read(stderr)?)
    );
    let inbox =
        NativeReceiptInbox::reopen_registered(&f.store, &f.target.manager_id, &f.target.run)?;
    assert_eq!(inbox.collect(&f.store)?, 2);
    assert_eq!(inbox.message_collector().collect(&f.store)?.accepted, 1);
    assert_eq!(
        notifications::collect(&f.store, &f.target.manager_id, &f.target.run)?.created,
        2
    );
    let before = f.store.load(&f.target.manager_id)?;
    assert_eq!(inbox.collect(&f.store)?, 0);
    assert_eq!(inbox.message_collector().collect(&f.store)?.accepted, 0);
    assert_eq!(
        notifications::collect(&f.store, &f.target.manager_id, &f.target.run)?.existing,
        2
    );
    assert_eq!(before, f.store.load(&f.target.manager_id)?);
    let after = f.run()?;
    assert_eq!(after.input, run.input);
    assert_eq!(after.worker_protocol, run.worker_protocol);
    assert_eq!(after.local_directory, run.local_directory);
    assert!(after.stopped_evidence.is_none());
    assert_eq!(before.local_native_launch_attempts(), 1);
    Ok(())
}

#[test]
#[ignore = "internal bounded non-Agent publisher; invoked only by the original packet fixture"]
fn manager_worker_packet_publisher_child() -> TestResult {
    if std::env::var("MUXDOCK_WORKER_PACKET_FIXTURE").as_deref() != Ok("v1") {
        return Err("fixture marker missing".into());
    }
    let input = PathBuf::from(std::env::var_os(PUBLISHER_INPUT).ok_or("input missing")?);
    let root = fs::canonicalize(input.parent().ok_or("root")?)?;
    let bytes = crate::manager_receipts::read_receipt(&input)?.ok_or("saved input missing")?;
    if bytes.len() > crate::manager_dispatcher::MAX_NATIVE_INPUT_BYTES {
        return Err("packet bound".into());
    }
    let packet: serde_json::Value = serde_json::from_slice(&bytes)?;
    if packet["protocol"] != "muxdock-worker-input-v1" {
        return Err("packet version".into());
    }
    let directory = fs::canonicalize(packet["receipt_directory"].as_str().ok_or("directory")?)?;
    if directory == root || !directory.starts_with(&root) {
        return Err("packet destination outside owned fixture".into());
    }
    let started: NativeReceipt = serde_json::from_value(packet["started_template"].clone())?;
    let mut result: NativeReceipt = serde_json::from_value(packet["result_template"].clone())?;
    let mut question: NativeMessage = serde_json::from_value(packet["question_template"].clone())?;
    let identity: serde_json::Value =
        crate::manager_store::read_document(&directory.join("identity.json"))?;
    let envelope = serde_json::to_value(&started)?;
    for key in ["manager_id", "task_id", "run"] {
        if identity[key] != envelope[key] {
            return Err("original identity mismatch".into());
        }
    }
    let ReceiptPayload::Result { report } = &mut result.payload else {
        return Err("result kind".into());
    };
    *report = "synthetic packet-only producer; no Agent execution or cessation acceptance".into();
    let crate::manager_receipts::messages::NativeMessagePayload::Question { body, .. } =
        &mut question.payload
    else {
        return Err("question kind".into());
    };
    *body = "synthetic question attributed only through saved input".into();
    crate::manager_store::write_document(&directory.join("00000001.json"), &started, true)?;
    crate::manager_store::write_document(&directory.join("00000002.json"), &result, true)?;
    fs::create_dir(directory.join("messages"))?;
    crate::manager_store::write_document(
        &directory.join("messages/00000001.json"),
        &question,
        true,
    )?;
    Ok(())
}

#[test]
fn manager_worker_native_writer_rechecks_saved_packet_before_any_bytes() -> TestResult {
    let f = fixture()?;
    assert!(f.failed_launch().is_err());
    let run = f.run()?;
    let bytes = Arc::new(Mutex::new(Vec::new()));
    let controller = ControlledInput::new_owned(
        InputBinding {
            location: run.location,
            session: run.session,
        },
        Captured(Arc::clone(&bytes)),
        &f.target,
        &fs::canonicalize(f.store.root())?.join(format!("{}.json", f.target.manager_id.as_str())),
    );
    let stamp = controller.automatic_stamp()?;
    drop(tamper_packet(&f)?);
    let before = f.store.load(&f.target.manager_id)?;
    assert!(
        controller
            .paste(
                &f.store,
                &f.target,
                &stamp,
                "synthetic fixture",
                |input| Ok(input.as_bytes().to_vec())
            )
            .is_err()
    );
    assert!(bytes.lock().map_err(|_| "mutex")?.is_empty());
    assert_eq!(before, f.store.load(&f.target.manager_id)?);
    assert!(f.run()?.native_input.is_none());
    Ok(())
}
