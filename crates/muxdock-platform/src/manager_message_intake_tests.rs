use super::*;
use crate::manager_dispatcher::DispatchTarget;
use crate::manager_store::{acquire_lock, write_document};
use muxdock_core::manager::{
    Agent, ExecutionHost, LocationSnapshot, Run, RunId, RunRequest, SessionSnapshot, TaskSpec,
};
use muxdock_core::manager_messages::MessageProcessing;
use muxdock_core::manager_workspace::{ManagerSettings, WorkspaceChange};
use muxdock_core::project_catalog::{ProjectCatalog, parse_catalog};
use std::fs;

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Fixture {
    dir: tempfile::TempDir,
    store: FileManagerWorkspaces,
    target: DispatchTarget,
    catalog: ProjectCatalog,
    inbox: NativeReceiptInbox,
}

impl Fixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let store = FileManagerWorkspaces::at(dir.path().join("registry"));
        let manager = store.create(ManagerSettings {
            name: "messages fixture".into(),
            workspace: dir.path().join("manager"),
            agent: Agent::ClaudeCode,
        })?;
        let catalog = parse_catalog(
            "version=2\n[[project]]\nid='project'\nname='fixture'\npath='/original'\ntarget='local'\n",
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
        store.transact(
            manager.id(),
            1,
            DecisionRequest {
                source_event: EventId("setup".into()),
                operation_id: OperationId("setup".into()),
                expected_revision: 0,
                rationale: "fixture".into(),
                changes: vec![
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
                        id: target.run.run_id.clone(),
                        task_id: TaskId("task".into()),
                        task_revision: 1,
                        location: LocationSnapshot {
                            location_id: "original".into(),
                            version: 1,
                            host: ExecutionHost::Local,
                            directory: "/original".into(),
                        },
                        session: SessionSnapshot {
                            agent: Agent::ClaudeCode,
                            launch_id: "launch".into(),
                            native_session_id: Some("native".into()),
                        },
                        input: "immutable input".into(),
                    }),
                    Change::BeginNativeLaunch {
                        run: target.run.clone(),
                    },
                ],
            },
        )?;
        let saved = store.load(manager.id())?;
        let run = &saved.ledger().runs()[&target.run.run_id];
        let inbox = NativeReceiptInbox::create(&dir.path().join("receipts"), &target, run)?;
        Ok(Self {
            dir,
            store,
            target,
            catalog,
            inbox,
        })
    }

    fn commit(&self, changes: Vec<Change>) -> Result<(), ManagerStoreError> {
        let saved = self.store.load(&self.target.manager_id)?;
        let event = format!("fixture-{}", saved.ledger().revision());
        self.store.transact(
            &self.target.manager_id,
            saved.revision(),
            DecisionRequest {
                source_event: EventId(event.clone()),
                operation_id: OperationId(event),
                expected_revision: saved.ledger().revision(),
                rationale: "fixture".into(),
                changes,
            },
        )?;
        Ok(())
    }

    fn run(&self) -> Result<Run, ManagerStoreError> {
        Ok(
            self.store.load(&self.target.manager_id)?.ledger().runs()[&self.target.run.run_id]
                .clone(),
        )
    }

    fn reopen(&self) -> Result<NativeMessageCollector, ManagerStoreError> {
        Ok(NativeReceiptInbox::reopen(
            &FileManagerWorkspaces::at(self.store.root()),
            &self.target.manager_id,
            &self.target.run,
            &self.dir.path().join("receipts"),
        )?
        .message_collector())
    }

    fn event(&self, sequence: u64, payload: NativeMessagePayload) -> NativeMessage {
        NativeMessage {
            version: 1,
            manager_id: self.target.manager_id.clone(),
            task_id: TaskId("task".into()),
            run: self.target.run.clone(),
            task_revision: 1,
            event_id: format!("event-{sequence}"),
            sequence,
            payload,
        }
    }

    fn question(&self, sequence: u64) -> NativeMessage {
        self.event(
            sequence,
            NativeMessagePayload::Question {
                id: MessageId(format!("question-{sequence}")),
                body: "  完整问题 🦀\r\n\tend\n".into(),
            },
        )
    }

    fn publish(&self, message: &NativeMessage) -> TestResult {
        let directory = self.inbox.message_collector().directory();
        fs::create_dir_all(&directory)?;
        write_document(
            &directory.join(format!("{:08}.json", message.sequence)),
            message,
            true,
        )?;
        Ok(())
    }

    fn outbox(&self, id: &str, kind: MessageKind) -> Result<MessageRef, ManagerStoreError> {
        let message = MessageDraft {
            id: MessageId(id.into()),
            attribution: self.question(1).attribution(),
            direction: MessageDirection::Outbox,
            kind,
            body: "saved response".into(),
        };
        self.commit(vec![Change::Message(MessageEvent::Append(message))])?;
        Ok(self
            .store
            .load(&self.target.manager_id)?
            .ledger()
            .messages()
            .messages()[&MessageId(id.into())]
            .reference())
    }
}

#[test]
fn manager_message_intake_questions_followups_and_separate_acks_do_not_send_or_process_inbox()
-> TestResult {
    let f = Fixture::new()?;
    let before_run = f.run()?;
    let mut collector = f.inbox.message_collector();
    assert_eq!(collector.collect(&f.store)?.accepted, 0);
    assert!(!collector.directory().exists());
    f.publish(&f.question(1))?;
    f.publish(&f.event(
        2,
        NativeMessagePayload::FollowUp {
            id: MessageId("followup".into()),
            previous: Some(MessageId("question-1".into())),
            body: "  additional\n".into(),
        },
    ))?;
    assert_eq!(collector.collect(&f.store)?.accepted, 2);
    let saved = f.store.load(&f.target.manager_id)?;
    assert_eq!(saved.ledger().messages().pending_inbox(10).len(), 2);
    assert_eq!(
        saved.ledger().messages().messages()[&MessageId("question-1".into())]
            .draft
            .body,
        "  完整问题 🦀\r\n\tend\n"
    );
    let answer = f.outbox(
        "answer",
        MessageKind::Answer {
            question: MessageId("question-1".into()),
        },
    )?;
    f.publish(&f.event(
        3,
        NativeMessagePayload::Received {
            message: answer.clone(),
        },
    ))?;
    assert_eq!(collector.collect(&f.store)?.accepted, 1);
    assert_eq!(
        f.store
            .load(&f.target.manager_id)?
            .ledger()
            .messages()
            .outbox_waiting_processing(10)
            .len(),
        1
    );
    f.publish(&f.event(
        4,
        NativeMessagePayload::Processed {
            message: answer.clone(),
        },
    ))?;
    assert_eq!(collector.collect(&f.store)?.accepted, 1);
    let saved = f.store.load(&f.target.manager_id)?;
    assert_eq!(saved.ledger().messages().pending_inbox(10).len(), 2);
    assert!(matches!(
        saved.ledger().messages().messages()[&answer.id].processing,
        MessageProcessing::Acknowledged { .. }
    ));
    assert_eq!(f.run()?, before_run);
    assert!(
        saved
            .ledger()
            .history()
            .iter()
            .filter(|d| d.source_event.0.starts_with("native-message:"))
            .all(|d| d.changes.iter().all(|c| matches!(c, Change::Message(_))))
    );
    Ok(())
}

#[test]
fn manager_message_intake_answers_require_the_original_question_attribution() -> TestResult {
    let f = Fixture::new()?;
    let question = f.outbox("manager-question", MessageKind::Question)?;
    let answer = f.event(
        1,
        NativeMessagePayload::Answer {
            id: MessageId("native-answer".into()),
            question: question.id,
            body: "answer without execution evidence".into(),
        },
    );
    f.publish(&answer)?;
    assert_eq!(f.reopen()?.collect(&f.store)?.accepted, 1);
    assert_eq!(
        f.store
            .load(&f.target.manager_id)?
            .ledger()
            .messages()
            .pending_inbox(10)
            .len(),
        1
    );
    assert!(!f.run()?.started && f.run()?.stopped_evidence.is_none());
    Ok(())
}

#[test]
fn manager_message_intake_gap_and_partial_json_preserve_saved_prefix_after_reopen() -> TestResult {
    let f = Fixture::new()?;
    let mut collector = f.inbox.message_collector();
    f.publish(&f.question(2))?;
    assert_eq!(collector.collect(&f.store)?.next_sequence, Some(1));
    assert!(
        f.store
            .load(&f.target.manager_id)?
            .ledger()
            .messages()
            .messages()
            .is_empty()
    );
    f.publish(&f.question(1))?;
    fs::write(
        collector.directory().join("00000002.json"),
        b"{\"version\":",
    )?;
    let error = collector
        .collect(&f.store)
        .err()
        .ok_or("partial JSON accepted")?;
    assert_eq!(error.progress.accepted, 1);
    assert_eq!(error.progress.next_sequence, Some(2));
    fs::remove_file(collector.directory().join("00000001.json"))?;
    fs::write(
        collector.directory().join("00000002.json"),
        serde_json::to_vec(&f.question(2))?,
    )?;
    let mut reopened = f.reopen()?;
    let progress = reopened.collect(&f.store)?;
    assert_eq!(progress.accepted, 1);
    assert_eq!(progress.next_sequence, Some(3));
    let before = f.store.load(&f.target.manager_id)?;
    assert_eq!(reopened.collect(&f.store)?.accepted, 0);
    assert_eq!(f.store.load(&f.target.manager_id)?, before);
    assert_eq!(before.ledger().messages().messages().len(), 2);
    Ok(())
}

#[test]
fn manager_message_intake_rejects_foreign_identity_revision_sequence_and_oversized_files()
-> TestResult {
    let f = Fixture::new()?;
    let mut collector = f.inbox.message_collector();
    fs::create_dir(collector.directory())?;
    let path = collector.directory().join("00000001.json");
    let before = f.store.load(&f.target.manager_id)?;
    let original = serde_json::to_value(f.question(1))?;
    for (field, value) in [
        ("manager_id", serde_json::json!("other")),
        ("task_id", serde_json::json!("other")),
        ("task_revision", serde_json::json!(2)),
        ("sequence", serde_json::json!(2)),
        ("version", serde_json::json!(2)),
        ("unexpected", serde_json::json!(true)),
        (
            "payload",
            serde_json::json!({"kind":"cancel_request","id":"untrusted","body":"cancel"}),
        ),
        (
            "run",
            serde_json::json!({"run_id":"run","task_revision":1,"launch_id":"foreign"}),
        ),
    ] {
        let mut invalid = original.clone();
        invalid[field] = value;
        fs::write(&path, serde_json::to_vec(&invalid)?)?;
        assert!(
            collector.collect(&f.store).is_err(),
            "accepted invalid {field}"
        );
        assert_eq!(f.store.load(&f.target.manager_id)?, before);
    }
    fs::File::create(&path)?.set_len((super::super::MAX_RECEIPT_BYTES + 1) as u64)?;
    assert!(collector.collect(&f.store).is_err());
    assert_eq!(f.store.load(&f.target.manager_id)?, before);
    Ok(())
}

#[test]
fn manager_message_intake_acks_cannot_cross_original_run_or_skip_received_state() -> TestResult {
    let f = Fixture::new()?;
    let reference = f.outbox("out", MessageKind::Question)?;
    let mut collector = f.inbox.message_collector();
    let before = f.store.load(&f.target.manager_id)?;
    f.publish(&f.event(
        1,
        NativeMessagePayload::Processed {
            message: reference.clone(),
        },
    ))?;
    assert!(collector.collect(&f.store).is_err());
    let mut foreign = reference.clone();
    foreign
        .attribution
        .run
        .as_mut()
        .ok_or("missing run")?
        .launch_id = "other".into();
    fs::write(
        collector.directory().join("00000001.json"),
        serde_json::to_vec(&f.event(1, NativeMessagePayload::Received { message: foreign }))?,
    )?;
    assert!(collector.collect(&f.store).is_err());
    let mut wrong_sequence = reference;
    wrong_sequence.sequence += 1;
    fs::write(
        collector.directory().join("00000001.json"),
        serde_json::to_vec(&f.event(
            1,
            NativeMessagePayload::Received {
                message: wrong_sequence,
            },
        ))?,
    )?;
    assert!(collector.collect(&f.store).is_err());
    assert_eq!(f.store.load(&f.target.manager_id)?, before);
    Ok(())
}

#[test]
fn manager_message_intake_new_source_cannot_reuse_event_or_message_identity() -> TestResult {
    let f = Fixture::new()?;
    let mut collector = f.inbox.message_collector();
    f.publish(&f.question(1))?;
    assert_eq!(collector.collect(&f.store)?.accepted, 1);
    let before = f.store.load(&f.target.manager_id)?;
    let mut duplicate = f.question(1);
    duplicate.sequence = 2;
    duplicate.event_id = "new-event".into();
    f.publish(&duplicate)?;
    assert!(collector.collect(&f.store).is_err());
    let mut reused_event = f.question(2);
    reused_event.event_id = "event-1".into();
    fs::write(
        collector.directory().join("00000002.json"),
        serde_json::to_vec(&reused_event)?,
    )?;
    assert!(collector.collect(&f.store).is_err());
    assert_eq!(f.store.load(&f.target.manager_id)?, before);
    Ok(())
}

#[test]
fn manager_message_intake_bounded_audit_rotates_without_starving_new_messages() -> TestResult {
    let f = Fixture::new()?;
    let mut collector = f.inbox.message_collector();
    for sequence in 1..=24 {
        f.publish(&f.question(sequence))?;
    }
    let first = collector.collect(&f.store)?;
    assert_eq!(first.accepted, MAX_MESSAGES_PER_POLL);
    assert_eq!(first.audited, 0);
    assert_eq!(first.next_sequence, Some(17));
    let second = collector.collect(&f.store)?;
    assert_eq!(second.accepted, 8);
    assert_eq!(second.audited, MAX_MESSAGE_AUDITS_PER_POLL);
    let mut changed = f.question(17);
    changed.event_id = "changed-after-acceptance".into();
    fs::write(
        collector.directory().join("00000017.json"),
        serde_json::to_vec(&changed)?,
    )?;
    let third = collector.collect(&f.store)?;
    assert_eq!(third.audited, 8);
    assert_eq!(third.accepted, 0);
    let error = collector
        .collect(&f.store)
        .err()
        .ok_or("missed historical mutation")?;
    assert_eq!(error.progress.next_sequence, Some(25));
    assert_eq!(error.progress.accepted, 0);
    assert_eq!(
        f.store
            .load(&f.target.manager_id)?
            .ledger()
            .messages()
            .messages()
            .len(),
        24
    );
    Ok(())
}

#[test]
fn manager_message_intake_original_run_survives_task_revision_and_project_unlink() -> TestResult {
    let f = Fixture::new()?;
    f.commit(vec![Change::ReviseTask {
        id: TaskId("task".into()),
        spec: TaskSpec {
            objective: "revised".into(),
            scope: "changed".into(),
            acceptance: "new checks".into(),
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
    f.publish(&f.question(1))?;
    let mut followup = f.event(
        2,
        NativeMessagePayload::FollowUp {
            id: MessageId("revision-2-followup".into()),
            previous: Some(MessageId("question-1".into())),
            body: "discuss new revision".into(),
        },
    );
    followup.task_revision = 2;
    f.publish(&followup)?;
    assert_eq!(f.reopen()?.collect(&f.store)?.accepted, 2);
    let saved = f.store.load(&f.target.manager_id)?;
    let message = &saved.ledger().messages().messages()[&MessageId("revision-2-followup".into())];
    assert_eq!(message.draft.attribution.task_revision, 2);
    assert_eq!(
        message
            .draft
            .attribution
            .run
            .as_ref()
            .ok_or("missing run")?
            .task_revision,
        1
    );
    assert!(saved.projects().is_empty());
    assert!(f.run()?.native_input.is_none() && f.run()?.stopped_evidence.is_none());
    Ok(())
}

#[test]
fn manager_message_intake_conflicting_source_and_competing_writer_fail_closed() -> TestResult {
    let f = Fixture::new()?;
    let mut collector = f.inbox.message_collector();
    f.publish(&f.question(1))?;
    let path = f
        .store
        .root()
        .join(format!("{}.json", f.target.manager_id.as_str()));
    let lock = acquire_lock(&path)?;
    let error = collector
        .collect(&f.store)
        .err()
        .ok_or("competing lock accepted")?;
    assert!(matches!(error.cause, ManagerStoreError::Busy));
    assert_eq!(error.progress.accepted, 0);
    drop(lock);
    let saved = f.store.load(&f.target.manager_id)?;
    let source = collector.source(2)?;
    f.store.transact(
        &f.target.manager_id,
        saved.revision(),
        DecisionRequest {
            source_event: source.clone(),
            operation_id: OperationId(source.0),
            expected_revision: saved.ledger().revision(),
            rationale: "unrelated decision".into(),
            changes: vec![],
        },
    )?;
    let before = f.store.load(&f.target.manager_id)?;
    assert!(collector.collect(&f.store).is_err());
    assert_eq!(f.store.load(&f.target.manager_id)?, before);
    Ok(())
}

#[cfg(windows)]
#[test]
fn manager_message_intake_failed_save_does_not_advance_and_reopen_retries_only_persistence()
-> TestResult {
    let f = Fixture::new()?;
    f.publish(&f.question(1))?;
    let path = f
        .store
        .root()
        .join(format!("{}.json", f.target.manager_id.as_str()));
    let before = fs::read(&path)?;
    let original_permissions = fs::metadata(&path)?.permissions();
    let mut readonly = original_permissions.clone();
    readonly.set_readonly(true);
    fs::set_permissions(&path, readonly)?;
    let outcome = f.inbox.message_collector().collect(&f.store);
    fs::set_permissions(&path, original_permissions)?;
    let error = outcome.err().ok_or("readonly save accepted")?;
    assert!(matches!(error.cause, ManagerStoreError::Io(_)));
    assert_eq!(error.progress.accepted, 0);
    assert_eq!(error.progress.next_sequence, Some(1));
    assert_eq!(fs::read(&path)?, before);
    let mut reopened = f.reopen()?;
    assert_eq!(reopened.collect(&f.store)?.accepted, 1);
    assert_eq!(reopened.collect(&f.store)?.accepted, 0);
    assert_eq!(
        f.store
            .load(&f.target.manager_id)?
            .ledger()
            .messages()
            .messages()
            .len(),
        1
    );
    assert!(f.run()?.native_input.is_none() && !f.run()?.started);
    Ok(())
}

#[test]
fn manager_message_intake_identity_or_directory_replacement_never_reports_a_verified_cursor()
-> TestResult {
    let f = Fixture::new()?;
    let mut collector = f.inbox.message_collector();
    let identity_path = f.inbox.directory().join("identity.json");
    let identity = fs::read(&identity_path)?;
    fs::write(&identity_path, b"{\"version\":2}")?;
    let error = collector
        .collect(&f.store)
        .err()
        .ok_or("changed identity accepted")?;
    assert_eq!(error.progress.next_sequence, None);
    assert_eq!(error.progress.accepted, 0);
    fs::write(&identity_path, identity)?;
    fs::write(collector.directory(), b"not a directory")?;
    let error = collector
        .collect(&f.store)
        .err()
        .ok_or("file directory accepted")?;
    assert_eq!(error.progress.next_sequence, Some(1));
    assert_eq!(error.progress.accepted, 0);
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

#[test]
fn manager_message_intake_fault_does_not_discard_independent_fixed_started_result_receipts()
-> TestResult {
    use super::super::{NativeReceipt, ReceiptPayload};
    use muxdock_core::manager::Delivery;
    let f = Fixture::new()?;
    f.commit(vec![
        Change::RecordDelivery {
            run_id: f.target.run.run_id.clone(),
            delivery: Delivery::Sending,
        },
        Change::RecordDelivery {
            run_id: f.target.run.run_id.clone(),
            delivery: Delivery::Sent,
        },
    ])?;
    for (sequence, payload) in [
        (1, ReceiptPayload::Started),
        (
            2,
            ReceiptPayload::Result {
                report: "independent valid report".into(),
            },
        ),
    ] {
        let receipt = NativeReceipt {
            version: 1,
            manager_id: f.target.manager_id.clone(),
            task_id: TaskId("task".into()),
            run: f.target.run.clone(),
            event_id: format!("legacy-{sequence}"),
            sequence,
            payload,
        };
        write_document(
            &f.inbox.directory().join(format!("{sequence:08}.json")),
            &receipt,
            true,
        )?;
    }
    let mut messages = f.inbox.message_collector();
    fs::create_dir(messages.directory())?;
    let message_path = messages.directory().join("00000001.json");
    fs::write(&message_path, b"{")?;
    assert!(messages.collect(&f.store).is_err());
    assert_eq!(f.inbox.collect(&f.store)?, 2);
    assert!(f.run()?.started && f.run()?.report.is_some());
    fs::write(&message_path, serde_json::to_vec(&f.question(1))?)?;
    assert_eq!(messages.collect(&f.store)?.accepted, 1);
    assert_eq!(f.inbox.collect(&f.store)?, 0);
    assert!(f.run()?.stopped_evidence.is_none());
    Ok(())
}

#[test]
fn manager_message_intake_recovery_rejects_duplicate_message_hidden_in_reserved_source()
-> TestResult {
    let f = Fixture::new()?;
    let message = f.question(1);
    f.commit(vec![message.change()?])?;
    let collector = f.inbox.message_collector();
    let source = collector.source(1)?;
    let saved = f.store.load(&f.target.manager_id)?;
    f.store.transact(
        &f.target.manager_id,
        saved.revision(),
        DecisionRequest {
            source_event: source.clone(),
            operation_id: OperationId(source.0),
            expected_revision: saved.ledger().revision(),
            rationale: serde_json::to_string(&message)?,
            changes: vec![message.change()?],
        },
    )?;
    let before = f.store.load(&f.target.manager_id)?;
    let error = f
        .reopen()?
        .collect(&f.store)
        .err()
        .ok_or("duplicate recovered message accepted")?;
    assert_eq!(error.progress.next_sequence, None);
    assert_eq!(f.store.load(&f.target.manager_id)?, before);
    Ok(())
}

#[test]
fn manager_message_intake_cancellation_replies_preserve_barrier_and_never_confirm_stop()
-> TestResult {
    use muxdock_core::manager::Delivery;
    let f = Fixture::new()?;
    let request = f.outbox("cancel", MessageKind::CancelRequest)?;
    let mut collector = f.reopen()?;
    for (sequence, outcome) in [
        (1, CancellationOutcome::Acknowledged),
        (2, CancellationOutcome::UnableToCancel),
    ] {
        f.publish(&f.event(
            sequence,
            NativeMessagePayload::CancellationReply {
                id: MessageId(format!("cancel-reply-{sequence}")),
                request: request.id.clone(),
                outcome,
                body: "collaborator report without cessation evidence".into(),
            },
        ))?;
        assert_eq!(collector.collect(&f.store)?.accepted, 1);
        let saved = f.store.load(&f.target.manager_id)?;
        let status = saved
            .ledger()
            .messages()
            .cancellation_status(&f.target.run.run_id)
            .ok_or("missing cancellation")?;
        assert_eq!(
            status.response.ok_or("missing cancellation response")?.1,
            outcome
        );
        assert!(!status.received);
        assert_eq!(status.processing, MessageProcessing::Pending);
        assert!(
            saved
                .ledger()
                .messages()
                .has_cancellation(&f.target.run.run_id)
        );
        assert_eq!(serde_json::to_value(saved.ledger())?["version"], 6);
        assert!(
            f.commit(vec![Change::RecordDelivery {
                run_id: f.target.run.run_id.clone(),
                delivery: Delivery::Sending
            }])
            .is_err()
        );
        assert!(f.run()?.native_input.is_none() && f.run()?.stopped_evidence.is_none());
    }
    Ok(())
}

#[test]
fn manager_message_intake_cancellation_reply_rejects_wrong_request_run_or_discussed_revision()
-> TestResult {
    let f = Fixture::new()?;
    let ordinary = f.outbox("ordinary-question", MessageKind::Question)?;
    let cancellation = f.outbox("cancel", MessageKind::CancelRequest)?;
    f.commit(vec![Change::ReviseTask {
        id: TaskId("task".into()),
        spec: TaskSpec {
            objective: "revised".into(),
            scope: "new scope".into(),
            acceptance: "new checks".into(),
        },
    }])?;
    let original = f.event(
        1,
        NativeMessagePayload::CancellationReply {
            id: MessageId("cancel-reply".into()),
            request: cancellation.id,
            outcome: CancellationOutcome::Acknowledged,
            body: "reported acknowledgment".into(),
        },
    );
    let mut collector = f.reopen()?;
    fs::create_dir(collector.directory())?;
    let before = f.store.load(&f.target.manager_id)?;
    for index in 0..4 {
        let mut invalid = original.clone();
        match index {
            0 | 1 => {
                if let NativeMessagePayload::CancellationReply { request, .. } =
                    &mut invalid.payload
                {
                    *request = if index == 0 {
                        MessageId("unknown-request".into())
                    } else {
                        ordinary.id.clone()
                    };
                }
            }
            2 => invalid.run.launch_id = "other-original-run".into(),
            _ => invalid.task_revision = 2,
        }
        fs::write(
            collector.directory().join("00000001.json"),
            serde_json::to_vec(&invalid)?,
        )?;
        assert!(collector.collect(&f.store).is_err());
        assert_eq!(f.store.load(&f.target.manager_id)?, before);
    }
    assert!(f.run()?.stopped_evidence.is_none());
    Ok(())
}
