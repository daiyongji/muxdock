use super::*;

fn begin(f: &Fixture) -> TestResult {
    f.commit(vec![Change::BeginNativeLaunch {
        run: f.target.run.clone(),
    }])?;
    Ok(())
}

fn reopen(f: &Fixture) -> Result<NativeReceiptInbox, ManagerStoreError> {
    NativeReceiptInbox::reopen(
        &FileManagerWorkspaces::at(f.store.root()),
        &f.target.manager_id,
        &f.target.run,
        &f.dir.path().join("receipts"),
    )
}

#[test]
fn manager_receipt_recovery_collects_original_run_after_unlink_and_revision() -> TestResult {
    let f = Fixture::new()?;
    begin(&f)?;
    let inbox = f.inbox()?;
    f.sent()?;
    publish(&inbox, &f.receipt(1))?;
    assert_eq!(inbox.collect(&f.store)?, 1);
    fs::remove_file(inbox.directory().join("00000001.json"))?;
    publish(&inbox, &f.receipt(2))?;
    drop(inbox);
    f.commit(vec![Change::ReviseTask {
        id: TaskId("task".into()),
        spec: TaskSpec {
            objective: "later revision".into(),
            scope: "new scope".into(),
            acceptance: "new acceptance".into(),
        },
    }])?;
    f.store.revise(
        &f.target.manager_id,
        1,
        &[WorkspaceChange::UnlinkProject {
            project_id: "project".into(),
        }],
        &f.catalog,
    )?;
    let before = f.store.load(&f.target.manager_id)?;
    let recovered = reopen(&f)?;
    assert_eq!(before, f.store.load(&f.target.manager_id)?);
    assert_eq!(recovered.collect(&f.store)?, 1);
    assert_eq!(reopen(&f)?.collect(&f.store)?, 0);
    let after = f.store.load(&f.target.manager_id)?;
    assert_eq!(after.ledger().revision(), before.ledger().revision() + 1);
    let run = &after.ledger().runs()[&f.target.run.run_id];
    assert!(run.report.is_some());
    assert!(run.native_input.is_none());
    assert!(run.stopped_evidence.is_none());
    assert_eq!(run.task_revision, 1);
    assert_ne!(
        after.ledger().tasks()[&TaskId("task".into())].phase,
        muxdock_core::manager::TaskPhase::Accepted
    );
    Ok(())
}

#[test]
fn manager_receipt_recovery_rejects_missing_partial_and_foreign_identity() -> TestResult {
    let f = Fixture::new()?;
    let before = f.store.load(&f.target.manager_id)?;
    assert!(reopen(&f).is_err());
    assert!(!f.dir.path().join("receipts").exists());
    let inbox = f.inbox()?;
    assert!(reopen(&f).is_err());
    assert_eq!(before, f.store.load(&f.target.manager_id)?);
    begin(&f)?;
    assert!(reopen(&f).is_ok());
    let path = inbox.directory().join("identity.json");
    let original = fs::read(&path)?;
    let good: serde_json::Value = serde_json::from_slice(&original)?;
    for (field, bad) in [
        ("input_sha256", serde_json::json!("different input")),
        ("task_id", serde_json::json!("other task")),
        ("version", serde_json::json!(2)),
        ("location", serde_json::json!({})),
        ("session", serde_json::json!({})),
    ] {
        let mut changed = good.clone();
        changed[field] = bad;
        fs::write(&path, serde_json::to_vec(&changed)?)?;
        assert!(reopen(&f).is_err(), "accepted changed {field}");
    }
    fs::write(&path, b"{\"version\":")?;
    assert!(reopen(&f).is_err());
    fs::remove_file(&path)?;
    assert!(reopen(&f).is_err());
    assert!(!path.exists());
    fs::write(&path, &original)?;
    let mut wrong = f.target.run.clone();
    wrong.task_revision += 1;
    assert!(
        NativeReceiptInbox::reopen(
            &f.store,
            &f.target.manager_id,
            &wrong,
            &f.dir.path().join("receipts")
        )
        .is_err()
    );
    wrong = f.target.run.clone();
    wrong.launch_id.push_str("-foreign");
    assert!(
        NativeReceiptInbox::reopen(
            &f.store,
            &f.target.manager_id,
            &wrong,
            &f.dir.path().join("receipts")
        )
        .is_err()
    );
    assert!(
        NativeReceiptInbox::reopen(
            &f.store,
            &f.target.manager_id,
            &f.target.run,
            Path::new("relative")
        )
        .is_err()
    );
    Ok(())
}

#[test]
fn manager_receipt_recovery_preserves_committed_prefix_after_bad_second_file() -> TestResult {
    let f = Fixture::new()?;
    begin(&f)?;
    let inbox = f.inbox()?;
    f.sent()?;
    publish(&inbox, &f.receipt(1))?;
    fs::write(inbox.directory().join("00000002.json"), b"{")?;
    assert!(reopen(&f)?.collect(&f.store).is_err());
    assert!(f.run()?.started);
    assert!(f.run()?.report.is_none());
    fs::remove_file(inbox.directory().join("00000002.json"))?;
    publish(&inbox, &f.receipt(2))?;
    assert_eq!(reopen(&f)?.collect(&f.store)?, 1);
    let revision = f.store.load(&f.target.manager_id)?.ledger().revision();
    assert_eq!(reopen(&f)?.collect(&f.store)?, 0);
    assert_eq!(
        f.store.load(&f.target.manager_id)?.ledger().revision(),
        revision
    );
    Ok(())
}
