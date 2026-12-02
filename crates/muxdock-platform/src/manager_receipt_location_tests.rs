use super::*;
use crate::manager_receipts::messages::{NativeMessage, NativeMessagePayload};
use crate::manager_receipts::notifications;
use muxdock_core::manager_messages::{MessageId, MessageProcessing};
use muxdock_core::manager_workspace::NativeLaunchBudget;

fn registered(f: &Fixture) -> Result<NativeReceiptInbox, ManagerStoreError> {
    NativeReceiptInbox::reopen_registered(&f.store, &f.target.manager_id, &f.target.run)
}
fn record_path(f: &Fixture) -> TestResultPath {
    Ok(fs::canonicalize(f.store.root())?.join(format!("{}.json", f.target.manager_id.as_str())))
}
type TestResultPath = Result<PathBuf, Box<dyn std::error::Error>>;

fn question(f: &Fixture) -> NativeMessage {
    NativeMessage {
        version: 1,
        manager_id: f.target.manager_id.clone(),
        task_id: TaskId("task".into()),
        run: f.target.run.clone(),
        task_revision: 1,
        event_id: "question-one".into(),
        sequence: 1,
        payload: NativeMessagePayload::Question {
            id: MessageId("original-question".into()),
            body: "original question".into(),
        },
    }
}
fn publish_question(f: &Fixture, inbox: &NativeReceiptInbox) -> TestResult {
    let messages = inbox.directory().join("messages");
    fs::create_dir(&messages)?;
    fs::write(
        messages.join("00000001.json"),
        serde_json::to_vec(&question(f))?,
    )?;
    Ok(())
}
fn assert_saved_location_before_spawn(
    f: &Fixture,
    inbox: &NativeReceiptInbox,
    run: &Run,
) -> TestResult {
    let location = run.receipt_location.as_ref().ok_or("location")?;
    assert!(location.created.is_some());
    assert_eq!(
        Path::new(&location.intent.manager_record_path),
        record_path(f)?
    );
    assert_eq!(
        inbox.directory(),
        run_inbox_path(
            Path::new(&location.intent.root.canonical_at_claim),
            &f.target
        )
    );
    assert!(
        inbox.directory().join("native-hooks.json").is_file(),
        "failure reached spawn after both saves"
    );
    let pending = f.store.load(&f.target.manager_id)?;
    let history = pending.ledger().history();
    assert!(matches!(
        history[history.len() - 2].changes.as_slice(),
        [
            Change::BindLocalDirectory { .. },
            Change::RegisterReceiptLocation { .. },
            Change::BeginNativeLaunch { .. }
        ]
    ));
    assert!(matches!(
        history[history.len() - 1].changes.as_slice(),
        [Change::ConfirmReceiptLocation { .. }]
    ));
    Ok(())
}

#[test]
fn manager_receipt_location_failed_spawn_recovers_original_files_and_messages_without_runtime()
-> TestResult {
    let mut f = Fixture::new()?;
    f.store.revise(
        &f.target.manager_id,
        1,
        &[WorkspaceChange::SetNativeLaunchBudget {
            budget: NativeLaunchBudget::Limited(1),
        }],
        &f.catalog,
    )?;
    f.target.configuration_revision = 2;
    assert!(f.failed_launch().is_err());
    let inbox = registered(&f)?;
    let run = f.run()?;
    assert_saved_location_before_spawn(&f, &inbox, &run)?;
    // Synthetic delivery is fixture data, never a claim that the failed child consumed input.
    f.sent()?;
    publish(&inbox, &f.receipt(1))?;
    publish(&inbox, &f.receipt(2))?;
    publish_question(&f, &inbox)?;
    drop(inbox);
    fs::rename(
        Path::new(&run.location.directory),
        f.dir.path().join("moved-project"),
    )?;
    f.commit(vec![Change::ReviseTask {
        id: TaskId("task".into()),
        spec: TaskSpec {
            objective: "new requirement".into(),
            scope: "new".into(),
            acceptance: "new".into(),
        },
    }])?;
    f.store.revise(
        &f.target.manager_id,
        2,
        &[WorkspaceChange::UnlinkProject {
            project_id: "project".into(),
        }],
        &f.catalog,
    )?;
    let inbox = registered(&f)?;
    assert_eq!(inbox.collect(&f.store)?, 2);
    assert_eq!(inbox.message_collector().collect(&f.store)?.accepted, 1);
    assert_eq!(
        notifications::collect(&f.store, &f.target.manager_id, &f.target.run)?.created,
        2
    );
    drop(inbox);
    let before = f.store.load(&f.target.manager_id)?;
    assert_eq!(registered(&f)?.collect(&f.store)?, 0);
    assert_eq!(
        registered(&f)?
            .message_collector()
            .collect(&f.store)?
            .accepted,
        0
    );
    assert_eq!(
        notifications::collect(&f.store, &f.target.manager_id, &f.target.run)?.existing,
        2
    );
    let after = f.store.load(&f.target.manager_id)?;
    assert_eq!(after, before);
    assert_eq!(after.local_native_launch_attempts(), 1);
    let recovered = &after.ledger().runs()[&f.target.run.run_id];
    assert_eq!(recovered.local_directory, run.local_directory);
    assert_eq!(recovered.receipt_location, run.receipt_location);
    assert_eq!(recovered.input, run.input);
    assert!(recovered.native_input.is_none() && recovered.stopped_evidence.is_none());
    assert!(matches!(
        after.ledger().messages().messages()[&MessageId("original-question".into())].processing,
        MessageProcessing::Pending
    ));
    Ok(())
}

#[test]
fn manager_receipt_location_legacy_refuses_automatic_recovery_without_creating_directories()
-> TestResult {
    let f = Fixture::new()?;
    let before = f.store.load(&f.target.manager_id)?;
    assert!(registered(&f).is_err());
    assert_eq!(before, f.store.load(&f.target.manager_id)?);
    assert!(!f.dir.path().join("receipts").exists());
    f.commit(vec![Change::BeginNativeLaunch {
        run: f.target.run.clone(),
    }])?;
    let legacy = f.inbox()?;
    drop(legacy);
    assert!(registered(&f).is_err());
    assert!(
        NativeReceiptInbox::reopen(
            &f.store,
            &f.target.manager_id,
            &f.target.run,
            &f.dir.path().join("receipts")
        )
        .is_ok()
    );
    Ok(())
}

#[test]
fn manager_receipt_location_rejects_root_and_leaf_recreation_even_with_copied_identity()
-> TestResult {
    for replace_root in [true, false] {
        let f = Fixture::new()?;
        assert!(f.failed_launch().is_err());
        let inbox = registered(&f)?;
        let path = inbox.directory().to_owned();
        let root = path.parent().ok_or("root")?.to_owned();
        let identity = fs::read(path.join("identity.json"))?;
        let old = if replace_root {
            root.clone()
        } else {
            path.clone()
        };
        let backup = old.with_file_name(if replace_root { "old-root" } else { "old-leaf" });
        drop(inbox);
        fs::rename(&old, &backup)?;
        fs::create_dir(&old)?;
        if replace_root {
            fs::create_dir(&path)?;
        }
        fs::write(path.join("identity.json"), &identity)?;
        let before = f.store.load(&f.target.manager_id)?;
        assert!(registered(&f).is_err());
        assert!(
            NativeReceiptInbox::reopen(&f.store, &f.target.manager_id, &f.target.run, &root)
                .is_err()
        );
        assert_eq!(before, f.store.load(&f.target.manager_id)?);
    }
    Ok(())
}

#[test]
fn manager_receipt_location_retained_message_collector_keeps_original_scope() -> TestResult {
    let f = Fixture::new()?;
    assert!(f.failed_launch().is_err());
    let inbox = registered(&f)?;
    f.sent()?;
    publish(&inbox, &f.receipt(1))?;
    assert_eq!(inbox.collect(&f.store)?, 1);
    publish_question(&f, &inbox)?;
    let mut messages = inbox.message_collector();
    drop(inbox);
    let copy = FileManagerWorkspaces::at(f.dir.path().join("copied-registry"));
    fs::create_dir(copy.root())?;
    fs::copy(
        record_path(&f)?,
        copy.root()
            .join(format!("{}.json", f.target.manager_id.as_str())),
    )?;
    assert!(
        NativeReceiptInbox::reopen_registered(&copy, &f.target.manager_id, &f.target.run).is_err()
    );
    assert!(
        NativeReceiptInbox::reopen(
            &copy,
            &f.target.manager_id,
            &f.target.run,
            &f.dir.path().join("receipts")
        )
        .is_err()
    );
    assert!(messages.collect(&copy).is_err());
    assert!(notifications::collect(&copy, &f.target.manager_id, &f.target.run).is_err());
    assert_eq!(
        notifications::collect(&f.store, &f.target.manager_id, &f.target.run)?.created,
        1
    );
    assert_eq!(messages.collect(&f.store)?.accepted, 1);
    assert!(
        copy.load(&f.target.manager_id)?
            .ledger()
            .messages()
            .messages()
            .is_empty()
    );
    Ok(())
}

#[test]
fn manager_receipt_location_tampering_and_missing_files_never_rebuild() -> TestResult {
    let f = Fixture::new()?;
    assert!(f.failed_launch().is_err());
    let inbox = registered(&f)?;
    let path = inbox.directory().join("identity.json");
    let original = fs::read(&path)?;
    let before = f.store.load(&f.target.manager_id)?;
    fs::write(&path, b"{}")?;
    assert!(registered(&f).is_err());
    assert!(inbox.collect(&f.store).is_err());
    assert!(inbox.message_collector().collect(&f.store).is_err());
    fs::remove_file(&path)?;
    assert!(registered(&f).is_err());
    assert!(!path.exists());
    fs::write(&path, original)?;
    let wrong = RunRef {
        task_revision: 2,
        ..f.target.run.clone()
    };
    assert!(NativeReceiptInbox::reopen_registered(&f.store, &f.target.manager_id, &wrong).is_err());
    assert_eq!(before, f.store.load(&f.target.manager_id)?);
    Ok(())
}

#[test]
fn manager_receipt_location_valid_prefix_messages_and_journal_notifications_remain_independent()
-> TestResult {
    let f = Fixture::new()?;
    assert!(f.failed_launch().is_err());
    let inbox = registered(&f)?;
    f.sent()?;
    publish(&inbox, &f.receipt(1))?;
    fs::write(inbox.directory().join("00000002.json"), b"{bad")?;
    publish_question(&f, &inbox)?;
    fs::write(inbox.directory().join("messages/00000002.json"), b"{bad")?;
    assert!(inbox.collect(&f.store).is_err());
    assert!(f.run()?.started);
    let error = inbox
        .message_collector()
        .collect(&f.store)
        .err()
        .ok_or("expected message error")?;
    assert_eq!(error.progress.accepted, 1);
    assert_eq!(error.progress.next_sequence, Some(2));
    let directory = inbox.directory().to_owned();
    drop(inbox);
    fs::rename(&directory, directory.with_file_name("unavailable-original"))?;
    assert!(registered(&f).is_err());
    assert_eq!(
        notifications::collect(&f.store, &f.target.manager_id, &f.target.run)?.created,
        1
    );
    assert_eq!(
        notifications::collect(&f.store, &f.target.manager_id, &f.target.run)?.existing,
        1
    );
    assert!(!directory.exists());
    Ok(())
}

#[cfg(windows)]
#[test]
fn manager_receipt_location_windows_retained_inbox_blocks_rename_of_root_leaf_and_ancestors()
-> TestResult {
    let f = Fixture::new()?;
    assert!(f.failed_launch().is_err());
    let inbox = registered(&f)?;
    let leaf = inbox.directory().to_owned();
    let root = leaf.parent().ok_or("root")?.to_owned();
    let mut messages = inbox.message_collector();
    drop(inbox);
    for path in [&root, &leaf, f.dir.path()] {
        assert!(
            fs::rename(path, path.with_extension("replaced")).is_err(),
            "held directory was renameable: {path:?}"
        );
    }
    assert_eq!(messages.collect(&f.store)?.accepted, 0);
    drop(messages);
    fs::rename(&leaf, leaf.with_extension("released"))?;
    assert!(registered(&f).is_err());
    Ok(())
}

#[cfg(windows)]
#[test]
fn manager_receipt_location_start_save_failure_creates_no_leaf_hooks_or_launch() -> TestResult {
    let f = Fixture::new()?;
    let record = record_path(&f)?;
    let original_permissions = fs::metadata(&record)?.permissions();
    let mut readonly = original_permissions.clone();
    readonly.set_readonly(true);
    fs::set_permissions(&record, readonly)?;
    let before = f.store.load(&f.target.manager_id)?;
    let result = f.failed_launch();
    fs::set_permissions(&record, original_permissions)?;
    assert!(matches!(
        result,
        Err(DispatchError::Store(ManagerStoreError::Io(_)))
    ));
    assert_eq!(before, f.store.load(&f.target.manager_id)?);
    assert!(!run_inbox_path(&f.dir.path().join("receipts"), &f.target).exists());
    Ok(())
}

#[cfg(windows)]
#[test]
fn manager_receipt_location_failed_second_save_retains_intent_but_never_hooks_spawn_or_recovers()
-> TestResult {
    let f = Fixture::new()?;
    let record = record_path(&f)?;
    let original_permissions = fs::metadata(&record)?.permissions();
    let mut reached = false;
    let result = LocalClaudeSession::open_with_receipt_save(
        &f.store,
        &f.target,
        &f.catalog,
        &f.dir.path().join("receipts"),
        PtySize::default(),
        SpawnConfig {
            program: "cmd.exe".into(),
            args: vec!["/d".into(), "/c".into(), "exit".into(), "0".into()],
            ..SpawnConfig::default()
        },
        f.dir.path(),
        |path| {
            reached = true;
            let run = f.run()?;
            assert!(run.native_launch_attempted);
            assert!(
                run.receipt_location
                    .as_ref()
                    .ok_or_else(|| ManagerStoreError::Format("location".into()))?
                    .created
                    .is_none()
            );
            assert!(
                run_inbox_path(&f.dir.path().join("receipts"), &f.target)
                    .join("identity.json")
                    .is_file()
            );
            let mut readonly = fs::metadata(path)?.permissions();
            readonly.set_readonly(true);
            fs::set_permissions(path, readonly)?;
            Ok(())
        },
    );
    fs::set_permissions(&record, original_permissions)?;
    assert!(reached);
    assert!(matches!(
        result,
        Err(DispatchError::Store(ManagerStoreError::Io(_)))
    ));
    let run = f.run()?;
    assert!(run.native_launch_attempted && run.local_directory.is_some());
    assert!(
        run.receipt_location
            .as_ref()
            .ok_or("location")?
            .created
            .is_none()
    );
    assert_eq!(
        f.store
            .load(&f.target.manager_id)?
            .local_native_launch_attempts(),
        1
    );
    let directory = run_inbox_path(&f.dir.path().join("receipts"), &f.target);
    assert!(directory.join("identity.json").is_file());
    assert!(!directory.join("native-hooks.json").exists());
    let before = f.store.load(&f.target.manager_id)?;
    assert!(registered(&f).is_err());
    assert!(
        NativeReceiptInbox::reopen(
            &f.store,
            &f.target.manager_id,
            &f.target.run,
            &f.dir.path().join("receipts")
        )
        .is_err()
    );
    assert!(f.failed_launch().is_err());
    assert_eq!(before, f.store.load(&f.target.manager_id)?);
    assert!(!directory.join("native-hooks.json").exists());
    Ok(())
}

#[test]
fn manager_receipt_location_ordinary_and_directory_store_paths_cannot_forge_registration()
-> TestResult {
    let f = Fixture::new()?;
    assert!(f.failed_launch().is_err());
    let saved = f.store.load(&f.target.manager_id)?;
    let location = f.run()?.receipt_location.ok_or("location")?;
    for change in [
        Change::RegisterReceiptLocation {
            run: f.target.run.clone(),
            intent: location.intent,
        },
        Change::ConfirmReceiptLocation {
            run: f.target.run.clone(),
            directory: location.created.ok_or("created")?,
        },
    ] {
        let request = DecisionRequest {
            source_event: EventId("forged".into()),
            operation_id: OperationId("forged".into()),
            expected_revision: saved.ledger().revision(),
            rationale: "model assertion".into(),
            changes: vec![change],
        };
        assert!(matches!(
            f.store
                .transact(&f.target.manager_id, saved.revision(), request.clone()),
            Err(ManagerStoreError::Format(_))
        ));
        let mut locked = f.store.locked(&f.target.manager_id)?;
        assert!(matches!(
            locked.transact_directory_start(saved.revision(), request),
            Err(ManagerStoreError::Format(_))
        ));
    }
    Ok(())
}

#[test]
fn manager_receipt_location_rejects_redirected_root_leaf_and_message_directory() -> TestResult {
    use crate::manager_local_directory::tests::{create_alias, remove_alias};
    for replace_root in [true, false] {
        let f = Fixture::new()?;
        assert!(f.failed_launch().is_err());
        let inbox = registered(&f)?;
        let leaf = inbox.directory().to_owned();
        let path = if replace_root {
            leaf.parent().ok_or("root")?.to_owned()
        } else {
            leaf
        };
        let original = path.with_extension("original");
        drop(inbox);
        fs::rename(&path, &original)?;
        create_alias(&original, &path)?;
        let result = registered(&f);
        remove_alias(&path)?;
        assert!(result.is_err());
    }
    let f = Fixture::new()?;
    assert!(f.failed_launch().is_err());
    let inbox = registered(&f)?;
    let foreign = f.dir.path().join("foreign-messages");
    fs::create_dir(&foreign)?;
    fs::write(
        foreign.join("00000001.json"),
        serde_json::to_vec(&question(&f))?,
    )?;
    let path = inbox.directory().join("messages");
    create_alias(&foreign, &path)?;
    let before = f.store.load(&f.target.manager_id)?;
    let error = inbox.message_collector().collect(&f.store);
    remove_alias(&path)?;
    assert!(error.is_err());
    assert_eq!(before, f.store.load(&f.target.manager_id)?);
    Ok(())
}

#[test]
fn manager_receipt_location_preexisting_leaf_cannot_gain_creation_confirmation() -> TestResult {
    let f = Fixture::new()?;
    let legacy = f.inbox()?;
    let identity = fs::read(legacy.directory().join("identity.json"))?;
    assert!(f.failed_launch().is_err());
    let run = f.run()?;
    assert!(run.native_launch_attempted);
    assert!(run.receipt_location.ok_or("location")?.created.is_none());
    assert_eq!(
        fs::read(legacy.directory().join("identity.json"))?,
        identity
    );
    assert!(!legacy.directory().join("native-hooks.json").exists());
    assert!(
        legacy.collect(&f.store).is_err(),
        "legacy collector cannot bypass a new partial registration"
    );
    assert!(registered(&f).is_err());
    Ok(())
}

#[test]
fn manager_receipt_location_completion_does_not_overwrite_a_record_changed_outside_the_lock()
-> TestResult {
    let f = Fixture::new()?;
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
            let mut external = f.store.load(&f.target.manager_id)?;
            external.transact(
                external.revision(),
                DecisionRequest {
                    source_event: EventId("external-fixture".into()),
                    operation_id: OperationId("external-fixture".into()),
                    expected_revision: external.ledger().revision(),
                    rationale: "test noncooperating record writer".into(),
                    changes: vec![Change::CreateGoal {
                        id: muxdock_core::manager::GoalId("external".into()),
                        objective: "external".into(),
                        acceptance: "retained".into(),
                    }],
                },
            )?;
            crate::manager_store::write_document(path, &external, false)?;
            Ok(())
        },
    );
    assert!(matches!(
        result,
        Err(DispatchError::Store(ManagerStoreError::Format(_)))
    ));
    let saved = f.store.load(&f.target.manager_id)?;
    assert!(
        saved
            .ledger()
            .goals()
            .contains_key(&muxdock_core::manager::GoalId("external".into()))
    );
    assert!(
        f.run()?
            .receipt_location
            .ok_or("location")?
            .created
            .is_none()
    );
    assert!(
        !run_inbox_path(&f.dir.path().join("receipts"), &f.target)
            .join("native-hooks.json")
            .exists()
    );
    Ok(())
}
