use super::*;
use crate::manager_dispatcher::DispatchTarget;
use crate::manager_receipts::run_inbox_path;

fn root(f: &Fixture) -> Result<PathBuf, std::io::Error> {
    let root = f.dir.path().join("receipt store 青");
    fs::create_dir(&root)?;
    fs::canonicalize(root)
}
fn prepare(
    f: &Fixture,
    source: &str,
    input: &str,
    root: &Path,
) -> Result<IntentPreparation, ManagerStoreError> {
    prepare_local_claude_with_receipts(&f.store, &f.catalog, f.request(source, input)?, root)
}

#[test]
fn manager_worker_intent_freezes_exact_task_new_ids_and_native_receipt_templates() -> TestResult {
    let f = Fixture::new()?;
    let root = root(&f)?;
    let user_input = "  exact user 青🙂\r\n\tbody\n";
    let (reference, receipt) = committed(prepare(&f, "protocol", user_input, &root)?)?;
    let saved = f.store.load(&f.id)?;
    let run = &saved.ledger().runs()[&reference.run_id];
    let protocol = run.worker_protocol.as_ref().ok_or("protocol")?;
    assert_eq!(protocol.user_input.as_bytes(), user_input.as_bytes());
    assert_eq!(
        protocol.task_spec,
        saved.ledger().tasks()[&TaskId("task".into())].revisions[0]
    );
    assert_eq!(
        Path::new(&protocol.manager_record_path),
        fs::canonicalize(f.path())?
    );
    assert_eq!(protocol.receipt_root, root.to_str().ok_or("root")?);
    let target = DispatchTarget {
        manager_id: f.id.clone(),
        configuration_revision: saved.revision(),
        run: reference.clone(),
    };
    let path = run_inbox_path(&root, &target);
    let packet: serde_json::Value = serde_json::from_str(&run.input)?;
    assert_eq!(
        packet["started_template"]["run"],
        serde_json::to_value(&reference)?
    );
    assert_eq!(packet["result_template"]["manager_id"], f.id.as_str());
    assert_eq!(packet["question_template"]["task_id"], "task");
    assert_eq!(packet["task_input"], user_input);
    assert_eq!(
        packet["receipt_directory"],
        crate::manager_native_transport::launch_path(&path)
            .to_str()
            .ok_or("path")?
    );
    assert_eq!(receipt.actions[0].input, run.input);
    assert!(run.input.ends_with('\n') && run.input.len() <= MAX_NATIVE_INPUT_BYTES);
    assert!(
        run.native_input.is_none()
            && run.receipt_location.is_none()
            && run.local_directory.is_none()
    );
    assert!(!run.native_launch_attempted && run.stopped_evidence.is_none());
    assert_eq!(saved.local_native_launch_attempts(), 0);
    assert_eq!(fs::read_dir(&root)?.count(), 0);
    assert_eq!(serde_json::to_value(saved.ledger())?["version"], 13);
    Ok(())
}

#[test]
fn manager_worker_intent_replay_precedes_allocation_catalog_and_receipt_path_checks() -> TestResult
{
    let f = Fixture::new()?;
    let root = root(&f)?;
    let (_, receipt) = committed(prepare(&f, "once", "original", &root)?)?;
    let before = fs::read(f.path())?;
    let mut request = f.request("once", "different")?;
    request.configuration_revision = 999;
    request.expected_ledger_revision = 999;
    request.task_id = TaskId("missing".into());
    let mut catalog = f.catalog.clone();
    catalog.projects.clear();
    let called = Cell::new(false);
    let result = prepare_with_protocol(
        &f.store,
        &catalog,
        request,
        Some(&f.dir.path().join("missing")),
        || {
            called.set(true);
            allocate()
        },
    )?;
    assert_eq!(result, IntentPreparation::Historical { receipt });
    assert!(!called.get());
    assert_eq!(fs::read(f.path())?, before);
    assert!(!f.dir.path().join("missing").exists());
    Ok(())
}

#[test]
fn manager_worker_intent_invalid_root_or_packet_overflow_never_saves_or_creates() -> TestResult {
    let f = Fixture::new()?;
    let root = root(&f)?;
    let before = fs::read(f.path())?;
    let file = f.dir.path().join("root-file");
    fs::write(&file, b"unchanged")?;
    for bad in [
        PathBuf::from("relative"),
        file.clone(),
        f.dir.path().join("missing"),
    ] {
        let called = Cell::new(false);
        assert!(
            prepare_with_protocol(
                &f.store,
                &f.catalog,
                f.request("invalid", "body")?,
                Some(&bad),
                || {
                    called.set(true);
                    allocate()
                }
            )
            .is_err()
        );
        assert!(!called.get());
        assert_eq!(fs::read(f.path())?, before);
    }
    assert!(prepare(&f, "oversize", &"x".repeat(MAX_NATIVE_INPUT_BYTES), &root).is_err());
    assert_eq!(fs::read(f.path())?, before);
    assert_eq!(fs::read_dir(&root)?.count(), 0);
    assert_eq!(fs::read(file)?, b"unchanged");
    assert!(!f.dir.path().join("missing").exists());
    Ok(())
}

#[test]
fn manager_worker_intent_distinct_runs_get_distinct_global_question_ids() -> TestResult {
    let f = Fixture::new()?;
    let root = root(&f)?;
    let (first_reference, _) = committed(prepare(&f, "first", "task one", &root)?)?;
    let before = f.store.load(&f.id)?;
    let first: serde_json::Value =
        serde_json::from_str(&before.ledger().runs()[&first_reference.run_id].input)?;
    f.retire("retire", first_reference)?;
    let (second, _) = committed(prepare(&f, "second", "task two", &root)?)?;
    let saved = f.store.load(&f.id)?;
    let second: serde_json::Value =
        serde_json::from_str(&saved.ledger().runs()[&second.run_id].input)?;
    assert_ne!(
        first["question_template"]["payload"]["id"],
        second["question_template"]["payload"]["id"]
    );
    assert_eq!(saved.local_native_launch_attempts(), 0);
    Ok(())
}

#[test]
fn manager_worker_intent_ordinary_store_and_directory_privilege_reject_new_prepare_event()
-> TestResult {
    let f = Fixture::new()?;
    let root = root(&f)?;
    prepare(&f, "first", "input", &root)?;
    let saved = f.store.load(&f.id)?;
    let mut forged = saved.ledger().history().last().ok_or("history")?.clone();
    assert!(matches!(
        forged.changes.as_slice(),
        [Change::PrepareReceiptAwareLocalRun { .. }]
    ));
    forged.source_event = EventId("forged".into());
    forged.operation_id = OperationId("forged".into());
    forged.expected_revision = saved.ledger().revision();
    assert!(matches!(
        f.store.transact(&f.id, saved.revision(), forged.clone()),
        Err(ManagerStoreError::Format(_))
    ));
    let mut locked = f.store.locked(&f.id)?;
    assert!(matches!(
        locked.transact_directory_start(saved.revision(), forged),
        Err(ManagerStoreError::Format(_))
    ));
    Ok(())
}

#[test]
fn manager_worker_intent_reopen_rejects_foreign_protocol_manager_even_when_core_journal_is_valid()
-> TestResult {
    let f = Fixture::new()?;
    let root = root(&f)?;
    prepare(&f, "prepared", "body", &root)?;
    let saved = f.store.load(&f.id)?;
    let mut wire = serde_json::to_value(&saved)?;
    let history = wire["ledger"]["decisions"]
        .as_array_mut()
        .ok_or("history")?;
    let protocol = &mut history.last_mut().ok_or("prepare")?["changes"][0]["PrepareReceiptAwareLocalRun"]
        ["protocol"];
    protocol["manager_id"] = "manager-foreign".into();
    protocol["manager_record_path"] = "/registry/manager-foreign.json".into();
    assert!(
        serde_json::from_value::<muxdock_core::manager::ManagerLedger>(wire["ledger"].clone())
            .is_ok()
    );
    assert!(serde_json::from_value::<ManagerWorkspace>(wire).is_err());
    Ok(())
}
