use super::*;
use crate::manager_decisions::{ManagerDecisions, ResolveAnswer, ResolveRequest};
use crate::manager_planning::{ManagerPlanning, PlanOperation, PlanRequest};
use muxdock_core::manager::{
    Agent, ExecutionHost, GoalId, LocationSnapshot, RunId, RunRequest, SessionSnapshot, TaskSpec,
};
use muxdock_core::manager_messages::{CancellationOutcome, MessageProcessing};
use muxdock_core::manager_workspace::{ManagerSettings, WorkspaceChange};
use muxdock_core::project_catalog::{ProjectCatalog, parse_catalog};
use serde_json::json;

type TestResult = Result<(), Box<dyn std::error::Error>>;
struct Fixture {
    directory: tempfile::TempDir,
    store: FileManagerWorkspaces,
    id: ManagerId,
    catalog: ProjectCatalog,
}
impl Fixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let store = FileManagerWorkspaces::at(directory.path().join("registry"));
        let manager = store.create(ManagerSettings {
            name: "outbox fixture".into(),
            workspace: directory.path().join("manager"),
            agent: Agent::ClaudeCode,
        })?;
        let catalog = parse_catalog(
            "version=2\n[[project]]\nid='alpha'\nname='alpha'\npath='/absent-original-project'\ntarget='local'\n",
        )?;
        store.revise(
            manager.id(),
            0,
            &[WorkspaceChange::LinkProject {
                project_id: "alpha".into(),
                agent: None,
            }],
            &catalog,
        )?;
        let f = Self {
            directory,
            store,
            id: manager.id().clone(),
            catalog,
        };
        f.commit(
            "fixture",
            vec![
                task("a"),
                task("b"),
                run("run-a", "a"),
                run("run-b", "b"),
                inbox("previous", "a", Some(reference("run-a"))),
                inbox("other", "b", Some(reference("run-b"))),
            ],
        )?;
        Ok(f)
    }
    fn port(&self) -> Result<ManagerRequests, RequestError> {
        ManagerRequests::new(&self.store, self.id.clone())
    }
    fn commit(&self, source: &str, changes: Vec<Change>) -> TestResult {
        self.commit_record(source, "fixture-only journal".into(), changes)
    }
    fn commit_record(&self, source: &str, rationale: String, changes: Vec<Change>) -> TestResult {
        let saved = self.store.load(&self.id)?;
        self.store.transact(
            &self.id,
            saved.revision(),
            DecisionRequest {
                source_event: EventId(source.into()),
                operation_id: OperationId(source.into()),
                expected_revision: saved.ledger().revision(),
                rationale,
                changes,
            },
        )?;
        Ok(())
    }
    fn request(
        &self,
        request_id: &str,
        message: OutboxMessage,
    ) -> Result<OutboxRequest, ManagerStoreError> {
        let saved = self.store.load(&self.id)?;
        Ok(OutboxRequest {
            request_id: request_id.into(),
            expected_configuration_revision: saved.revision(),
            expected_ledger_revision: saved.ledger().revision(),
            message,
        })
    }
    fn previous(&self, id: &str) -> Result<ResolveMessageRef, ManagerStoreError> {
        Ok(ResolveMessageRef::from(
            &self.store.load(&self.id)?.ledger().messages().messages()[&MessageId(id.into())]
                .reference(),
        ))
    }
    fn followup(&self, id: &str, revision: u64) -> Result<OutboxRequest, ManagerStoreError> {
        self.request(
            id,
            OutboxMessage::FollowUp {
                task_id: TaskId("a".into()),
                task_revision: revision,
                run: Some(wire_run("run-a")),
                previous: Some(self.previous("previous")?),
                body: "  exact follow-up🧪\r\n\tend\n".into(),
            },
        )
    }
    fn cancel(&self, id: &str) -> Result<OutboxRequest, ManagerStoreError> {
        self.request(
            id,
            OutboxMessage::CancelRequest {
                run: wire_run("run-a"),
                body: "  cancel original execution\n".into(),
            },
        )
    }
    fn path(&self) -> PathBuf {
        self.store.root().join(format!("{}.json", self.id.as_str()))
    }
}
fn spec() -> TaskSpec {
    TaskSpec {
        objective: "original objective".into(),
        scope: "own temporary files".into(),
        acceptance: "stored checks".into(),
    }
}
fn task(id: &str) -> Change {
    Change::CreateTask {
        id: TaskId(id.into()),
        goal_id: None,
        project_id: "alpha".into(),
        spec: spec(),
    }
}
fn reference(id: &str) -> RunRef {
    RunRef {
        run_id: RunId(id.into()),
        task_revision: 1,
        launch_id: format!("launch-{id}"),
    }
}
fn wire_run(id: &str) -> ResolveRunRef {
    let reference = reference(id);
    ResolveRunRef {
        run_id: reference.run_id,
        task_revision: reference.task_revision,
        launch_id: reference.launch_id,
    }
}
fn run(id: &str, task: &str) -> Change {
    Change::PrepareRun(RunRequest {
        id: RunId(id.into()),
        task_id: TaskId(task.into()),
        task_revision: 1,
        location: LocationSnapshot {
            location_id: format!("location-{id}"),
            version: 1,
            host: ExecutionHost::Local,
            directory: "/original-unavailable".into(),
        },
        session: SessionSnapshot {
            agent: Agent::ClaudeCode,
            launch_id: format!("launch-{id}"),
            native_session_id: Some(format!("native-{id}")),
        },
        input: "  original immutable input\r\n\t".into(),
    })
}
fn inbox(id: &str, task: &str, run: Option<RunRef>) -> Change {
    Change::Message(MessageEvent::Append(MessageDraft {
        id: MessageId(id.into()),
        attribution: MessageAttribution {
            task_id: TaskId(task.into()),
            task_revision: 1,
            run,
        },
        direction: MessageDirection::Inbox,
        kind: MessageKind::Question,
        body: "original question".into(),
    }))
}
fn raw_followup(id: &str) -> MessageDraft {
    MessageDraft {
        id: MessageId(id.into()),
        attribution: MessageAttribution {
            task_id: TaskId("a".into()),
            task_revision: 1,
            run: Some(reference("run-a")),
        },
        direction: MessageDirection::Outbox,
        kind: MessageKind::FollowUp { previous: None },
        body: "old saved follow-up".into(),
    }
}
fn metadata(
    id: &str,
    configuration_revision: u64,
    previous: Option<ResolveMessageRef>,
) -> Result<String, serde_json::Error> {
    serde_json::to_string(&RequestRecord {
        version: 1,
        request_id: id.into(),
        configuration_revision,
        previous,
    })
}

#[test]
fn manager_requests_followup_saves_exact_discussed_revision_with_original_run_and_sequence()
-> TestResult {
    let f = Fixture::new()?;
    f.commit(
        "revise",
        vec![Change::ReviseTask {
            id: TaskId("a".into()),
            spec: spec(),
        }],
    )?;
    let before = f.store.load(&f.id)?;
    let result = f.port()?.request(f.followup("follow", 2)?)?;
    assert_eq!(result.kind, OutboxKind::FollowUp);
    assert_eq!(
        result.message.id,
        MessageId("manager-request-message:follow".into())
    );
    assert_eq!(result.message.sequence, 3);
    assert_eq!(result.message.attribution.task_revision, 2);
    assert_eq!(result.message.attribution.run, Some(reference("run-a")));
    assert!(!result.delivery_attempted);
    let saved = f.store.load(&f.id)?;
    assert_eq!(saved.ledger().runs(), before.ledger().runs());
    assert_eq!(saved.ledger().tasks(), before.ledger().tasks());
    let message = &saved.ledger().messages().messages()[&result.message.id];
    assert_eq!(message.draft.body, "  exact follow-up🧪\r\n\tend\n");
    assert!(!message.received);
    assert_eq!(message.processing, MessageProcessing::Pending);
    assert_eq!(serde_json::to_value(saved)?["ledger"]["version"], 5);
    Ok(())
}

#[test]
fn manager_requests_task_only_followup_requires_no_run_or_predecessor() -> TestResult {
    let f = Fixture::new()?;
    let result = f.port()?.request(f.request(
        "task-note",
        OutboxMessage::FollowUp {
            task_id: TaskId("a".into()),
            task_revision: 1,
            run: None,
            previous: None,
            body: "task planning discussion".into(),
        },
    )?)?;
    assert!(result.message.attribution.run.is_none());
    assert!(
        f.store.load(&f.id)?.ledger().messages().messages()[&result.message.id]
            .draft
            .attribution
            .run
            .is_none()
    );
    Ok(())
}

#[test]
fn manager_requests_cancel_uses_original_revision_after_unlink_and_different_id_cannot_duplicate()
-> TestResult {
    let f = Fixture::new()?;
    f.commit(
        "revision-two",
        vec![Change::ReviseTask {
            id: TaskId("a".into()),
            spec: spec(),
        }],
    )?;
    f.store.revise(
        &f.id,
        1,
        &[WorkspaceChange::UnlinkProject {
            project_id: "alpha".into(),
        }],
        &f.catalog,
    )?;
    let before = f.store.load(&f.id)?;
    assert_eq!(
        f.port()?.request(f.followup("blocked-follow", 2)?),
        Err(RequestError::Conflict)
    );
    let result = f.port()?.request(f.cancel("cancel")?)?;
    assert_eq!(result.kind, OutboxKind::CancelRequest);
    assert_eq!(result.message.attribution.task_id, TaskId("a".into()));
    assert_eq!(result.message.attribution.task_revision, 1);
    let saved = f.store.load(&f.id)?;
    assert_eq!(saved.ledger().runs(), before.ledger().runs());
    assert_eq!(saved.ledger().tasks(), before.ledger().tasks());
    assert!(
        saved
            .ledger()
            .messages()
            .has_cancellation(&RunId("run-a".into()))
    );
    let bytes = fs::read(f.path())?;
    assert_eq!(
        f.port()?.request(f.cancel("different-cancel")?),
        Err(RequestError::Conflict)
    );
    assert_eq!(fs::read(f.path())?, bytes);
    assert_eq!(serde_json::to_value(saved)?["ledger"]["version"], 6);
    Ok(())
}

#[test]
fn manager_requests_history_preserves_saved_ref_after_receipt_processing_reply_stop_and_unlink()
-> TestResult {
    let f = Fixture::new()?;
    let request = f.cancel("original")?;
    let original = f.port()?.request(request.clone())?;
    f.commit(
        "later-receiver-facts",
        vec![
            Change::Message(MessageEvent::AcknowledgeReceipt(original.message.clone())),
            Change::Message(MessageEvent::AcknowledgeProcessing(
                original.message.clone(),
            )),
            Change::Message(MessageEvent::Append(MessageDraft {
                id: MessageId("cancel-reply".into()),
                attribution: original.message.attribution.clone(),
                direction: MessageDirection::Inbox,
                kind: MessageKind::CancellationReply {
                    request: original.message.id.clone(),
                    outcome: CancellationOutcome::Acknowledged,
                },
                body: "collaborator response".into(),
            })),
            Change::ConfirmStopped {
                run: reference("run-a"),
                evidence: "fixture-only host fact".into(),
            },
        ],
    )?;
    f.store.revise(
        &f.id,
        1,
        &[WorkspaceChange::UnlinkProject {
            project_id: "alpha".into(),
        }],
        &f.catalog,
    )?;
    let before = fs::read(f.path())?;
    let mut retry = request;
    retry.expected_configuration_revision = 999;
    retry.expected_ledger_revision = 999;
    retry.message = OutboxMessage::FollowUp {
        task_id: TaskId("missing".into()),
        task_revision: 999,
        run: None,
        previous: None,
        body: String::new(),
    };
    let historical = f.port()?.request(retry)?;
    assert!(historical.historical);
    assert_eq!(historical.kind, OutboxKind::CancelRequest);
    assert_eq!(historical.message, original.message);
    assert_eq!(historical.ledger_revision, original.ledger_revision);
    assert_eq!(
        historical.configuration_revision,
        original.configuration_revision
    );
    assert!(!historical.delivery_attempted);
    assert_eq!(fs::read(f.path())?, before);
    Ok(())
}

#[test]
fn manager_requests_reject_wrong_run_revision_launch_task_and_previous_reference_atomically()
-> TestResult {
    let f = Fixture::new()?;
    let before = fs::read(f.path())?;
    let mut cases = Vec::new();
    for run in [
        ResolveRunRef {
            task_revision: 2,
            ..wire_run("run-a")
        },
        ResolveRunRef {
            launch_id: "wrong".into(),
            ..wire_run("run-a")
        },
        wire_run("absent"),
    ] {
        cases.push(OutboxMessage::CancelRequest {
            run,
            body: "cancel".into(),
        });
    }
    let mut previous = f.previous("previous")?;
    previous.sequence += 1;
    cases.push(OutboxMessage::FollowUp {
        task_id: TaskId("a".into()),
        task_revision: 1,
        run: Some(wire_run("run-a")),
        previous: Some(previous),
        body: "wrong predecessor".into(),
    });
    cases.push(OutboxMessage::FollowUp {
        task_id: TaskId("a".into()),
        task_revision: 1,
        run: Some(wire_run("run-b")),
        previous: None,
        body: "wrong original task".into(),
    });
    cases.push(OutboxMessage::FollowUp {
        task_id: TaskId("a".into()),
        task_revision: 1,
        run: Some(wire_run("run-a")),
        previous: Some(f.previous("other")?),
        body: "foreign predecessor".into(),
    });
    cases.push(OutboxMessage::FollowUp {
        task_id: TaskId("a".into()),
        task_revision: 3,
        run: None,
        previous: None,
        body: "unknown discussion revision".into(),
    });
    for message in cases {
        assert!(f.port()?.request(f.request("invalid", message)?).is_err());
        assert_eq!(fs::read(f.path())?, before);
    }
    Ok(())
}

#[test]
fn manager_requests_cancel_rejects_previously_stopped_or_retired_intent() -> TestResult {
    let f = Fixture::new()?;
    f.commit(
        "stopped",
        vec![Change::ConfirmStopped {
            run: reference("run-a"),
            evidence: "fixture-only host stop".into(),
        }],
    )?;
    let before = fs::read(f.path())?;
    assert_eq!(
        f.port()?.request(f.cancel("after-stop")?),
        Err(RequestError::Conflict)
    );
    assert_eq!(fs::read(f.path())?, before);
    let owned = crate::manager_owned_test_fixture::Fixture::fresh("unattempted input")?;
    owned.retire()?;
    let saved = owned.snapshot()?;
    let reference = &owned.target.run;
    let request = OutboxRequest {
        request_id: "after-retire".into(),
        expected_configuration_revision: saved.revision(),
        expected_ledger_revision: saved.ledger().revision(),
        message: OutboxMessage::CancelRequest {
            run: ResolveRunRef {
                run_id: reference.run_id.clone(),
                task_revision: reference.task_revision,
                launch_id: reference.launch_id.clone(),
            },
            body: "cannot cancel retired intent".into(),
        },
    };
    let before = owned.fingerprint()?;
    assert_eq!(
        ManagerRequests::new(&owned.store, owned.target.manager_id.clone())?.request(request),
        Err(RequestError::Conflict)
    );
    assert_eq!(owned.fingerprint()?, before);
    Ok(())
}

#[test]
fn manager_requests_existing_derived_id_is_never_adopted_even_with_identical_append_history()
-> TestResult {
    let f = Fixture::new()?;
    let draft = raw_followup("manager-request-message:claimed");
    f.commit(
        "other-source",
        vec![Change::Message(MessageEvent::Append(draft.clone()))],
    )?;
    let before = fs::read(f.path())?;
    assert_eq!(
        f.port()?.request(f.followup("claimed", 1)?),
        Err(RequestError::Conflict)
    );
    assert_eq!(fs::read(f.path())?, before);
    f.commit_record(
        "manager-request:claimed",
        metadata("claimed", 1, None)?,
        vec![Change::Message(MessageEvent::Append(draft))],
    )?;
    let before = fs::read(f.path())?;
    assert_eq!(
        f.port()?.request(f.followup("claimed", 1)?),
        Err(RequestError::Conflict)
    );
    assert_eq!(fs::read(f.path())?, before);
    Ok(())
}

#[test]
fn manager_requests_history_rejects_extra_changes_bad_previous_and_wrong_operation_identity()
-> TestResult {
    let f = Fixture::new()?;
    f.commit_record(
        "manager-request:extra",
        metadata("extra", 1, None)?,
        vec![
            Change::Message(MessageEvent::Append(raw_followup(
                "manager-request-message:extra",
            ))),
            Change::CreateGoal {
                id: GoalId("extra-goal".into()),
                objective: "fixture historical goal".into(),
                acceptance: "fixture".into(),
            },
        ],
    )?;
    assert_eq!(
        f.port()?.request(f.followup("extra", 1)?),
        Err(RequestError::Conflict)
    );
    let mut previous = f.previous("previous")?;
    previous.sequence += 1;
    let mut draft = raw_followup("manager-request-message:bad-previous");
    draft.kind = MessageKind::FollowUp {
        previous: Some(MessageId("previous".into())),
    };
    f.commit_record(
        "manager-request:bad-previous",
        metadata("bad-previous", 1, Some(previous))?,
        vec![Change::Message(MessageEvent::Append(draft))],
    )?;
    assert_eq!(
        f.port()?.request(f.followup("bad-previous", 1)?),
        Err(RequestError::Conflict)
    );
    let saved = f.store.load(&f.id)?;
    f.store.transact(
        &f.id,
        saved.revision(),
        DecisionRequest {
            source_event: EventId("manager-request:wrong-op".into()),
            operation_id: OperationId("foreign-op".into()),
            expected_revision: saved.ledger().revision(),
            rationale: metadata("wrong-op", 1, None)?,
            changes: vec![Change::Message(MessageEvent::Append(raw_followup(
                "manager-request-message:wrong-op",
            )))],
        },
    )?;
    assert_eq!(
        f.port()?.request(f.followup("wrong-op", 1)?),
        Err(RequestError::Conflict)
    );
    Ok(())
}

#[test]
fn manager_requests_dual_cas_and_busy_preserve_messages_before_same_request_retry() -> TestResult {
    let f = Fixture::new()?;
    let port = f.port()?;
    let request = f.followup("cas", 1)?;
    let before = fs::read(f.path())?;
    let mut stale = request.clone();
    stale.expected_configuration_revision += 1;
    assert_eq!(port.request(stale), Err(RequestError::StaleConfiguration));
    let mut stale = request.clone();
    stale.expected_ledger_revision += 1;
    assert_eq!(port.request(stale), Err(RequestError::StaleLedger));
    let held = f.store.locked(&f.id)?;
    assert_eq!(port.request(request.clone()), Err(RequestError::Busy));
    drop(held);
    assert_eq!(fs::read(f.path())?, before);
    let first = port.request(request.clone())?;
    let retry = f.port()?.request(request)?;
    assert!(retry.historical);
    assert_eq!(retry.message, first.message);
    Ok(())
}

#[cfg(windows)]
#[test]
fn manager_requests_failed_replace_returns_no_saved_claim_and_same_id_retries_only_storage()
-> TestResult {
    let f = Fixture::new()?;
    let port = f.port()?;
    let request = f.cancel("failure")?;
    let before = fs::read(f.path())?;
    let original = fs::metadata(f.path())?.permissions();
    let mut readonly = original.clone();
    readonly.set_readonly(true);
    fs::set_permissions(f.path(), readonly)?;
    let result = port.request(request.clone());
    fs::set_permissions(f.path(), original)?;
    assert_eq!(result, Err(RequestError::Unavailable));
    assert_eq!(fs::read(f.path())?, before);
    assert!(
        !f.store
            .load(&f.id)?
            .ledger()
            .messages()
            .has_cancellation(&RunId("run-a".into()))
    );
    let saved = port.request(request.clone())?;
    assert_eq!(f.port()?.request(request)?.message, saved.message);
    Ok(())
}

#[test]
fn manager_requests_strict_wire_rejects_message_ids_native_actions_and_nested_unknown_fields()
-> TestResult {
    let f = Fixture::new()?;
    let wire = serde_json::to_value(f.followup("strict", 1)?)?;
    for pointer in [
        "",
        "/message",
        "/message/run",
        "/message/previous",
        "/message/previous/attribution",
        "/message/previous/attribution/run",
    ] {
        let mut changed = wire.clone();
        changed
            .pointer_mut(pointer)
            .and_then(serde_json::Value::as_object_mut)
            .ok_or("fixture object")?
            .insert("message_id".into(), "caller-chosen".into());
        assert!(serde_json::from_value::<OutboxRequest>(changed).is_err());
    }
    for kind in [
        "answer",
        "cancellation_reply",
        "acknowledge_receipt",
        "acknowledge_processing",
        "confirm_stopped",
        "prepare_run",
        "accept_task",
        "native_input",
        "link_project",
        "set_native_launch_budget",
    ] {
        let mut changed = wire.clone();
        changed["message"] = json!({"kind":kind});
        assert!(serde_json::from_value::<OutboxRequest>(changed).is_err());
    }
    let mut invalid = f.cancel("invalid")?;
    invalid.request_id = "path/with/slash".into();
    assert_eq!(
        f.port()?.request(invalid),
        Err(RequestError::InvalidRequest)
    );
    Ok(())
}

#[test]
fn manager_requests_body_request_and_derived_result_are_bounded_before_persistence() -> TestResult {
    let f = Fixture::new()?;
    let before = fs::read(f.path())?;
    assert_eq!(
        f.port()?.request(f.request(
            "body",
            OutboxMessage::CancelRequest {
                run: wire_run("run-a"),
                body: "🧪".repeat(MAX_MESSAGE_BYTES / 4 + 1)
            }
        )?),
        Err(RequestError::TooLarge)
    );
    let long_run = ResolveRunRef {
        launch_id: "x".repeat(MAX_OUTBOX_REQUEST_BYTES),
        ..wire_run("run-a")
    };
    assert_eq!(
        f.port()?.request(f.request(
            "wire",
            OutboxMessage::CancelRequest {
                run: long_run,
                body: "cancel".into()
            }
        )?),
        Err(RequestError::TooLarge)
    );
    assert_eq!(fs::read(f.path())?, before);
    let huge = "t".repeat(MAX_OUTBOX_RESULT_BYTES + 1);
    f.commit("large-original", vec![task(&huge), run("huge-run", &huge)])?;
    let before = fs::read(f.path())?;
    let request = f.request(
        "result",
        OutboxMessage::CancelRequest {
            run: wire_run("huge-run"),
            body: "cancel original".into(),
        },
    )?;
    assert!(serde_json::to_vec(&request)?.len() < MAX_OUTBOX_REQUEST_BYTES);
    assert_eq!(f.port()?.request(request), Err(RequestError::TooLarge));
    assert_eq!(fs::read(f.path())?, before);
    Ok(())
}

#[test]
fn manager_requests_open_keeps_original_scope_and_missing_registry_does_not_create() -> TestResult {
    let f = Fixture::new()?;
    let before = fs::read(f.path())?;
    let modified = fs::metadata(f.path())?.modified()?;
    let port = f.port()?;
    assert_eq!(fs::read(f.path())?, before);
    assert_eq!(fs::metadata(f.path())?.modified()?, modified);
    let copy = f.directory.path().join("other-registry");
    fs::create_dir(&copy)?;
    let copied_record = copy.join(format!("{}.json", f.id.as_str()));
    fs::copy(f.path(), &copied_record)?;
    port.request(f.followup("original-only", 1)?)?;
    assert_eq!(fs::read(copied_record)?, before);
    let missing = f.directory.path().join("missing-registry");
    assert!(matches!(
        ManagerRequests::new(&FileManagerWorkspaces::at(&missing), f.id.clone()),
        Err(RequestError::Unavailable)
    ));
    assert!(!missing.exists());
    assert!(matches!(
        ManagerRequests::new(&FileManagerWorkspaces::at("relative"), f.id),
        Err(RequestError::InvalidRequest)
    ));
    Ok(())
}

#[test]
fn manager_requests_namespace_is_reserved_for_fresh_answers_but_old_answer_history_remains_readable()
-> TestResult {
    let f = Fixture::new()?;
    let saved = f.store.load(&f.id)?;
    let previous = f.previous("previous")?;
    let answer = ResolveAnswer {
        question_id: previous.id.clone(),
        reply_id: MessageId("manager-request-message:old-answer".into()),
        body: "original old answer".into(),
    };
    let resolve = ResolveRequest {
        expected_configuration_revision: saved.revision(),
        expected_ledger_revision: saved.ledger().revision(),
        processing_id: "old-resolve".into(),
        messages: vec![previous.clone()],
        answers: vec![answer.clone()],
    };
    assert!(matches!(
        ManagerDecisions::new(&f.store, f.id.clone())?.resolve(resolve.clone()),
        Err(crate::manager_decisions::DecisionError::InvalidRequest)
    ));
    let plan = PlanRequest {
        planning_id: "fresh-plan".into(),
        expected_configuration_revision: saved.revision(),
        expected_ledger_revision: saved.ledger().revision(),
        operations: vec![PlanOperation::CreateGoal {
            goal_id: GoalId("fresh-goal".into()),
            objective: "goal".into(),
            acceptance: "check".into(),
        }],
        messages: vec![previous.clone()],
        answers: vec![answer.clone()],
    };
    assert!(matches!(
        ManagerPlanning::new(&f.store, f.id.clone())?.plan(plan),
        Err(crate::manager_planning::PlanError::InvalidRequest)
    ));
    let reference = message_reference(&previous);
    f.commit_record("manager-resolve:old-resolve", json!({"version":1,"processing_id":"old-resolve","configuration_revision":saved.revision()}).to_string(),
        vec![Change::Message(MessageEvent::Append(MessageDraft { id: answer.reply_id.clone(), attribution: reference.attribution.clone(), direction: MessageDirection::Outbox,
            kind: MessageKind::Answer { question: previous.id }, body: answer.body })), Change::Message(MessageEvent::ResolveInbox { messages: vec![reference] })])?;
    let history = ManagerDecisions::new(&f.store, f.id.clone())?.resolve(resolve)?;
    assert!(history.historical);
    assert_eq!(history.queued_answers[0].id, answer.reply_id);
    let previous = f.previous("other")?;
    let reference = message_reference(&previous);
    let saved = f.store.load(&f.id)?;
    let answer_id = MessageId("manager-request-message:old-plan-answer".into());
    f.commit_record("manager-plan:old-plan", json!({"version":1,"planning_id":"old-plan","configuration_revision":saved.revision(),"operations":[{"kind":"create_goal","goal_id":"old-goal"}]}).to_string(),
        vec![Change::CreateGoal { id: GoalId("old-goal".into()), objective: "old goal".into(), acceptance: "check".into() }, Change::Message(MessageEvent::Append(MessageDraft { id: answer_id.clone(), attribution: reference.attribution.clone(),
            direction: MessageDirection::Outbox, kind: MessageKind::Answer { question: previous.id }, body: "old answer".into() })), Change::Message(MessageEvent::ResolveInbox { messages: vec![reference] })])?;
    let history = ManagerPlanning::new(&f.store, f.id.clone())?.plan(PlanRequest {
        planning_id: "old-plan".into(),
        expected_configuration_revision: 999,
        expected_ledger_revision: 999,
        operations: Vec::new(),
        messages: Vec::new(),
        answers: Vec::new(),
    })?;
    assert!(history.historical);
    assert_eq!(history.queued_answers[0].id, answer_id);
    Ok(())
}
