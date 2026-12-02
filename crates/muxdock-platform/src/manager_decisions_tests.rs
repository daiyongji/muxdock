use super::*;
use muxdock_core::manager::{
    Agent, ExecutionHost, LocationSnapshot, RunId, RunRequest, SessionSnapshot, TaskSpec,
};
use muxdock_core::manager_workspace::{ManagerSettings, WorkspaceChange};
use muxdock_core::project_catalog::{ProjectCatalog, parse_catalog};

type TestResult = Result<(), Box<dyn std::error::Error>>;
struct Fixture {
    dir: tempfile::TempDir,
    store: FileManagerWorkspaces,
    id: ManagerId,
    catalog: ProjectCatalog,
}
impl Fixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let store = FileManagerWorkspaces::at(dir.path().join("registry"));
        let manager = store.create(ManagerSettings {
            name: "planning fixture".into(),
            workspace: dir.path().join("manager"),
            agent: Agent::ClaudeCode,
        })?;
        let catalog = parse_catalog(
            "version=2\n[[project]]\nid='alpha'\nname='alpha'\npath='/unavailable/project'\ntarget='local'\n",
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
            dir,
            store,
            id: manager.id().clone(),
            catalog,
        };
        f.commit(
            "setup",
            vec![
                task("task"),
                Change::PrepareRun(RunRequest {
                    id: RunId("run".into()),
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
                        launch_id: "original-launch".into(),
                        native_session_id: Some("original-native".into()),
                    },
                    input: "original immutable input".into(),
                }),
                inbox("question", "task", true, MessageKind::Question),
                inbox("task-question", "task", false, MessageKind::Question),
                inbox(
                    "notice",
                    "task",
                    false,
                    MessageKind::FollowUp { previous: None },
                ),
            ],
        )?;
        Ok(f)
    }
    fn commit(&self, source: &str, changes: Vec<Change>) -> Result<(), ManagerStoreError> {
        let saved = self.store.load(&self.id)?;
        self.store.transact(
            &self.id,
            saved.revision(),
            DecisionRequest {
                source_event: EventId(source.into()),
                operation_id: OperationId(source.into()),
                expected_revision: saved.ledger().revision(),
                rationale: "fixture".into(),
                changes,
            },
        )?;
        Ok(())
    }
    fn planner(&self) -> Result<ManagerDecisions, DecisionError> {
        ManagerDecisions::new(
            &FileManagerWorkspaces::at(self.store.root()),
            self.id.clone(),
        )
    }
    fn reference(&self, id: &str) -> Result<MessageRef, ManagerStoreError> {
        Ok(
            self.store.load(&self.id)?.ledger().messages().messages()[&MessageId(id.into())]
                .reference(),
        )
    }
    fn request(
        &self,
        processing_id: &str,
        ids: &[&str],
        answers: Vec<ResolveAnswer>,
    ) -> Result<ResolveRequest, ManagerStoreError> {
        let saved = self.store.load(&self.id)?;
        Ok(ResolveRequest {
            expected_configuration_revision: saved.revision(),
            expected_ledger_revision: saved.ledger().revision(),
            processing_id: processing_id.into(),
            messages: ids
                .iter()
                .map(|id| {
                    ResolveMessageRef::from(
                        &saved.ledger().messages().messages()[&MessageId((*id).into())].reference(),
                    )
                })
                .collect(),
            answers,
        })
    }
}
fn task(id: &str) -> Change {
    Change::CreateTask {
        id: TaskId(id.into()),
        goal_id: None,
        project_id: "alpha".into(),
        spec: TaskSpec {
            objective: "fixture task".into(),
            scope: "known project".into(),
            acceptance: "separate checks".into(),
        },
    }
}
fn inbox(id: &str, task: &str, run: bool, kind: MessageKind) -> Change {
    Change::Message(MessageEvent::Append(MessageDraft {
        id: MessageId(id.into()),
        attribution: MessageAttribution {
            task_id: TaskId(task.into()),
            task_revision: 1,
            run: run.then(|| RunRef {
                run_id: RunId("run".into()),
                task_revision: 1,
                launch_id: "original-launch".into(),
            }),
        },
        direction: MessageDirection::Inbox,
        kind,
        body: "stored original message".into(),
    }))
}
fn answer(question: &str, id: &str, body: &str) -> ResolveAnswer {
    ResolveAnswer {
        question_id: MessageId(question.into()),
        reply_id: MessageId(id.into()),
        body: body.into(),
    }
}

#[test]
fn manager_decisions_resolve_derives_original_attribution_and_saves_exact_answers_without_input()
-> TestResult {
    let f = Fixture::new()?;
    let before = f.store.load(&f.id)?;
    let text = "  完整回答 🦀\r\n\tend\n";
    let result = f.planner()?.resolve(f.request(
        "process",
        &["question", "task-question"],
        vec![
            answer("question", "reply", text),
            answer("task-question", "task-reply", "task-level answer"),
        ],
    )?)?;
    assert!(!result.historical && !result.delivery_attempted);
    assert_eq!(result.disposition, ResolveDisposition::Saved);
    assert_eq!(
        result.resolved,
        vec![f.reference("question")?, f.reference("task-question")?]
    );
    assert_eq!(result.queued_answers.len(), 2);
    let saved = f.store.load(&f.id)?;
    assert_eq!(saved.ledger().runs(), before.ledger().runs());
    assert_eq!(saved.ledger().tasks(), before.ledger().tasks());
    let reply = &saved.ledger().messages().messages()[&MessageId("reply".into())];
    assert_eq!(reply.draft.body, text);
    assert_eq!(
        reply.draft.attribution,
        f.reference("question")?.attribution
    );
    assert!(!reply.received && reply.processing == MessageProcessing::Pending);
    assert!(
        saved.ledger().messages().messages()[&MessageId("task-reply".into())]
            .draft
            .attribution
            .run
            .is_none()
    );
    assert_eq!(saved.ledger().messages().pending_inbox(10).len(), 1);
    assert_eq!(
        serde_json::to_value(before.ledger())?["version"],
        serde_json::to_value(saved.ledger())?["version"]
    );
    Ok(())
}

#[test]
fn manager_decisions_non_question_can_be_resolved_without_reply_but_cannot_receive_answer()
-> TestResult {
    let f = Fixture::new()?;
    let before = f.store.load(&f.id)?;
    assert_eq!(
        f.planner()?.resolve(f.request(
            "bad-answer",
            &["notice"],
            vec![answer("notice", "reply", "wrong type")]
        )?),
        Err(DecisionError::InvalidRequest)
    );
    assert_eq!(f.store.load(&f.id)?, before);
    let resolved = f
        .planner()?
        .resolve(f.request("read-notice", &["notice"], vec![])?)?;
    assert!(resolved.queued_answers.is_empty());
    assert_eq!(resolved.resolved, vec![f.reference("notice")?]);
    Ok(())
}

#[test]
fn manager_decisions_answers_must_be_unique_and_refer_only_to_the_selected_batch() -> TestResult {
    let f = Fixture::new()?;
    for answers in [
        vec![answer("task-question", "reply", "outside selected batch")],
        vec![
            answer("question", "one", "one"),
            answer("question", "two", "two"),
        ],
        vec![answer("question", "reply", "  \n")],
    ] {
        let before = f.store.load(&f.id)?;
        assert_eq!(
            f.planner()?
                .resolve(f.request("invalid-answers", &["question"], answers)?),
            Err(DecisionError::InvalidRequest)
        );
        assert_eq!(f.store.load(&f.id)?, before);
    }
    let before = f.store.load(&f.id)?;
    assert_eq!(
        f.planner()?.resolve(f.request(
            "duplicate-reply",
            &["question", "task-question"],
            vec![
                answer("question", "same", "one"),
                answer("task-question", "same", "two"),
            ]
        )?),
        Err(DecisionError::InvalidRequest)
    );
    assert_eq!(
        f.planner()?
            .resolve(f.request("duplicate-selected", &["question", "question"], vec![])?),
        Err(DecisionError::InvalidRequest)
    );
    assert_eq!(
        f.planner()?.resolve(f.request(
            "existing-reply",
            &["question"],
            vec![answer("question", "notice", "existing ID")]
        )?),
        Err(DecisionError::Conflict)
    );
    assert_eq!(f.store.load(&f.id)?, before);
    Ok(())
}

#[test]
fn manager_decisions_replay_keeps_original_saved_outcome_after_ack_and_configuration_change()
-> TestResult {
    let f = Fixture::new()?;
    let original = f.planner()?.resolve(f.request(
        "process",
        &["question"],
        vec![answer("question", "reply", "original answer")],
    )?)?;
    f.commit(
        "received",
        vec![Change::Message(MessageEvent::AcknowledgeReceipt(
            original.queued_answers[0].clone(),
        ))],
    )?;
    f.store.revise(
        &f.id,
        original.configuration_revision,
        &[WorkspaceChange::UpdateProfile {
            name: "renamed".into(),
            agent: Agent::Codex,
        }],
        &f.catalog,
    )?;
    let before = f.store.load(&f.id)?;
    let replay = f.planner()?.resolve(ResolveRequest {
        expected_configuration_revision: 0,
        expected_ledger_revision: 0,
        processing_id: "process".into(),
        messages: vec![],
        answers: vec![answer("notice", "changed", "changed plan")],
    })?;
    let mut expected = original;
    expected.historical = true;
    assert_eq!(replay, expected);
    assert!(!replay.delivery_attempted);
    assert_eq!(f.store.load(&f.id)?, before);
    Ok(())
}

#[test]
fn manager_decisions_unlinked_project_blocks_new_answers_without_processing_but_allows_resolution()
-> TestResult {
    let f = Fixture::new()?;
    let saved = f.store.load(&f.id)?;
    f.store.revise(
        &f.id,
        saved.revision(),
        &[WorkspaceChange::UnlinkProject {
            project_id: "alpha".into(),
        }],
        &f.catalog,
    )?;
    let before = f.store.load(&f.id)?;
    assert_eq!(
        f.planner()?.resolve(f.request(
            "reply-unlinked",
            &["question"],
            vec![answer("question", "reply", "answer")]
        )?),
        Err(DecisionError::Conflict)
    );
    assert_eq!(f.store.load(&f.id)?, before);
    assert!(
        f.planner()?
            .resolve(f.request("resolve-unlinked", &["question"], vec![])?)?
            .queued_answers
            .is_empty()
    );
    Ok(())
}

#[test]
fn manager_decisions_reserved_processing_source_requires_exact_saved_protocol_shape() -> TestResult
{
    for malformed in [true, false] {
        let f = Fixture::new()?;
        let saved = f.store.load(&f.id)?;
        let source = format!("{SOURCE_PREFIX}collision");
        let rationale = if malformed {
            "not a resolve record".into()
        } else {
            serde_json::to_string(&ResolveRecord {
                version: 1,
                processing_id: "collision".into(),
                configuration_revision: saved.revision(),
            })?
        };
        f.store.transact(
            &f.id,
            saved.revision(),
            DecisionRequest {
                source_event: EventId(source.clone()),
                operation_id: OperationId(source),
                expected_revision: saved.ledger().revision(),
                rationale,
                changes: vec![
                    Change::Message(MessageEvent::ResolveInbox {
                        messages: vec![f.reference("question")?],
                    }),
                    Change::CreateGoal {
                        id: muxdock_core::manager::GoalId("unrelated".into()),
                        objective: "unrelated".into(),
                        acceptance: "check".into(),
                    },
                ],
            },
        )?;
        let before = f.store.load(&f.id)?;
        assert_eq!(
            f.planner()?
                .resolve(f.request("collision", &["task-question"], vec![])?),
            Err(DecisionError::Conflict)
        );
        assert_eq!(f.store.load(&f.id)?, before);
    }
    Ok(())
}

#[test]
fn manager_decisions_opening_existing_record_is_read_only_and_relative_or_missing_scope_fails()
-> TestResult {
    let dir = tempfile::tempdir()?;
    let store = FileManagerWorkspaces::at(dir.path().join("registry"));
    let manager = store.create(ManagerSettings {
        name: "empty".into(),
        workspace: dir.path().join("workspace"),
        agent: Agent::ClaudeCode,
    })?;
    let record = store.root().join(format!("{}.json", manager.id().as_str()));
    let lock = store
        .root()
        .join(format!("{}.json.lock", manager.id().as_str()));
    let before = fs::read(&record)?;
    assert!(!lock.exists());
    let _planner = ManagerDecisions::new(&store, manager.id().clone())?;
    assert!(!lock.exists());
    assert_eq!(fs::read(&record)?, before);
    assert!(matches!(
        ManagerDecisions::new(&FileManagerWorkspaces::at("relative"), manager.id().clone()),
        Err(DecisionError::InvalidRequest)
    ));
    let missing = dir.path().join("missing");
    assert!(matches!(
        ManagerDecisions::new(&FileManagerWorkspaces::at(&missing), manager.id().clone()),
        Err(DecisionError::Unavailable)
    ));
    assert!(!missing.exists());
    Ok(())
}

#[test]
fn manager_decisions_oversized_result_is_rejected_before_any_processing_or_answer_save()
-> TestResult {
    let f = Fixture::new()?;
    let big_id = "t".repeat(MAX_RESOLVE_RESULT_BYTES / 2 + 1);
    f.commit(
        "large-reference",
        vec![
            task(&big_id),
            inbox("large-question", &big_id, false, MessageKind::Question),
        ],
    )?;
    let before = f.store.load(&f.id)?;
    assert_eq!(
        f.planner()?.resolve(f.request(
            "oversized-result",
            &["large-question"],
            vec![answer("large-question", "large-reply", "small body")]
        )?),
        Err(DecisionError::TooLarge)
    );
    assert_eq!(f.store.load(&f.id)?, before);
    assert!(!f.dir.path().join("receipts").exists());
    Ok(())
}
