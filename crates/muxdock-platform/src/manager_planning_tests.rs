use super::*;
use muxdock_core::manager::{
    Agent, Delivery, ExecutionHost, LocationSnapshot, RunId, RunRequest, SessionSnapshot,
};
use muxdock_core::manager_messages::MessageId;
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
            name: "planning".into(),
            workspace: directory.path().join("manager"),
            agent: Agent::ClaudeCode,
        })?;
        let catalog = parse_catalog(
            "version=2\n[[project]]\nid='alpha'\nname='alpha'\npath='/absent-alpha'\ntarget='local'\n[[project]]\nid='beta'\nname='beta'\npath='/absent-beta'\ntarget='local'\n",
        )?;
        store.revise(
            manager.id(),
            0,
            &[
                WorkspaceChange::LinkProject {
                    project_id: "alpha".into(),
                    agent: None,
                },
                WorkspaceChange::LinkProject {
                    project_id: "beta".into(),
                    agent: None,
                },
            ],
            &catalog,
        )?;
        Ok(Self {
            directory,
            store,
            id: manager.id().clone(),
            catalog,
        })
    }
    fn seeded() -> Result<Self, Box<dyn std::error::Error>> {
        let f = Self::new()?;
        f.commit("tasks", vec![task("a", "alpha"), task("b", "beta")])?;
        Ok(f)
    }
    fn active() -> Result<Self, Box<dyn std::error::Error>> {
        let f = Self::seeded()?;
        f.commit(
            "active",
            vec![
                run("run", "a"),
                Change::RecordDelivery {
                    run_id: RunId("run".into()),
                    delivery: Delivery::Sending,
                },
                Change::RecordDelivery {
                    run_id: RunId("run".into()),
                    delivery: Delivery::Sent,
                },
                Change::Started {
                    run: run_ref("run"),
                },
                Change::Report {
                    run: run_ref("run"),
                    report: "stored report".into(),
                },
                inbox("question", "a", Some(run_ref("run"))),
            ],
        )?;
        Ok(f)
    }
    fn commit(&self, source: &str, changes: Vec<Change>) -> TestResult {
        let saved = self.store.load(&self.id)?;
        self.store.transact(
            &self.id,
            saved.revision(),
            DecisionRequest {
                source_event: EventId(source.into()),
                operation_id: OperationId(source.into()),
                expected_revision: saved.ledger().revision(),
                rationale: "fixture-only journal".into(),
                changes,
            },
        )?;
        Ok(())
    }
    fn planner(&self) -> Result<ManagerPlanning, PlanError> {
        ManagerPlanning::new(&self.store, self.id.clone())
    }
    fn request(
        &self,
        planning_id: &str,
        operations: Vec<PlanOperation>,
    ) -> Result<PlanRequest, ManagerStoreError> {
        let saved = self.store.load(&self.id)?;
        Ok(PlanRequest {
            planning_id: planning_id.into(),
            expected_configuration_revision: saved.revision(),
            expected_ledger_revision: saved.ledger().revision(),
            operations,
            messages: Vec::new(),
            answers: Vec::new(),
        })
    }
    fn with_question(
        &self,
        mut request: PlanRequest,
        question: &str,
        reply: &str,
    ) -> Result<PlanRequest, ManagerStoreError> {
        let saved = self.store.load(&self.id)?;
        request.messages.push(ResolveMessageRef::from(
            &saved.ledger().messages().messages()[&MessageId(question.into())].reference(),
        ));
        request.answers.push(ResolveAnswer {
            question_id: MessageId(question.into()),
            reply_id: MessageId(reply.into()),
            body: "  exact answer🧪\r\n\tend\n".into(),
        });
        Ok(request)
    }
    fn path(&self) -> PathBuf {
        self.store.root().join(format!("{}.json", self.id.as_str()))
    }
}
fn spec(text: &str) -> PlanTaskSpec {
    PlanTaskSpec {
        objective: text.into(),
        scope: "fixed scope".into(),
        acceptance: "explicit checks".into(),
    }
}
fn goal(id: &str) -> PlanOperation {
    PlanOperation::CreateGoal {
        goal_id: GoalId(id.into()),
        objective: "goal objective".into(),
        acceptance: "goal checks".into(),
    }
}
fn create(id: &str, project: &str) -> PlanOperation {
    PlanOperation::CreateTask {
        task_id: TaskId(id.into()),
        goal_id: None,
        project_id: project.into(),
        spec: spec("task objective"),
    }
}
fn revise(id: &str, expected: u64) -> PlanOperation {
    PlanOperation::ReviseTask {
        task_id: TaskId(id.into()),
        expected_task_revision: expected,
        spec: spec("new specification"),
    }
}
fn dependency(id: &str, expected: u64, producer: &str, revision: u64) -> PlanOperation {
    PlanOperation::ReviseTaskDependencies {
        task_id: TaskId(id.into()),
        expected_task_revision: expected,
        dependencies: vec![PlanDependency::AcceptedTaskRevision {
            task_id: TaskId(producer.into()),
            task_revision: revision,
        }],
    }
}
fn task(id: &str, project: &str) -> Change {
    Change::CreateTask {
        id: TaskId(id.into()),
        goal_id: None,
        project_id: project.into(),
        spec: spec("task").spec(),
    }
}
fn run_ref(id: &str) -> RunRef {
    RunRef {
        run_id: RunId(id.into()),
        task_revision: 1,
        launch_id: format!("launch-{id}"),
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
        input: "  original input\r\n\t".into(),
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

#[test]
fn manager_planning_initial_atomic_plan_records_each_original_revision_and_no_actions() -> TestResult
{
    let f = Fixture::new()?;
    let request = f.request(
        "initial",
        vec![
            goal("g"),
            PlanOperation::CreateTask {
                task_id: TaskId("a".into()),
                goal_id: Some(GoalId("g".into())),
                project_id: "alpha".into(),
                spec: spec("initial"),
            },
            revise("a", 1),
            create("b", "beta"),
            dependency("a", 2, "b", 2),
            revise("b", 1),
        ],
    )?;
    let result = f.planner()?.plan(request)?;
    assert_eq!(result.ledger_revision, 1);
    assert_eq!(
        result.operations,
        vec![
            PlanOperationResult::CreateGoal {
                goal_id: GoalId("g".into())
            },
            PlanOperationResult::CreateTask {
                task_id: TaskId("a".into()),
                task_revision: 1
            },
            PlanOperationResult::ReviseTask {
                task_id: TaskId("a".into()),
                task_revision: 2
            },
            PlanOperationResult::CreateTask {
                task_id: TaskId("b".into()),
                task_revision: 1
            },
            PlanOperationResult::ReviseTaskDependencies {
                task_id: TaskId("a".into()),
                task_revision: 3
            },
            PlanOperationResult::ReviseTask {
                task_id: TaskId("b".into()),
                task_revision: 2
            }
        ]
    );
    assert!(!result.delivery_attempted);
    let saved = f.store.load(&f.id)?;
    assert_eq!(saved.ledger().history().len(), 1);
    assert!(saved.ledger().runs().is_empty());
    assert!(
        saved
            .ledger()
            .decisions()
            .values()
            .all(|receipt| receipt.actions.is_empty())
    );
    assert_eq!(
        saved
            .ledger()
            .dependency_status(&TaskId("a".into()), 3)?
            .blocked
            .len(),
        1
    );
    assert_eq!(serde_json::to_value(&saved)?["ledger"]["version"], 8);
    Ok(())
}

#[test]
fn manager_planning_final_graph_validation_allows_forward_revision_and_atomic_dependency_swap()
-> TestResult {
    let f = Fixture::seeded()?;
    f.planner()?
        .plan(f.request("old-order", vec![dependency("a", 1, "b", 1)])?)?;
    let request = f.request(
        "swap",
        vec![
            dependency("b", 1, "a", 3),
            PlanOperation::ReviseTaskDependencies {
                task_id: TaskId("a".into()),
                expected_task_revision: 2,
                dependencies: Vec::new(),
            },
        ],
    )?;
    let result = f.planner()?.plan(request)?;
    assert_eq!(
        result.operations,
        vec![
            PlanOperationResult::ReviseTaskDependencies {
                task_id: TaskId("b".into()),
                task_revision: 2
            },
            PlanOperationResult::ReviseTaskDependencies {
                task_id: TaskId("a".into()),
                task_revision: 3
            }
        ]
    );
    assert!(
        f.store
            .load(&f.id)?
            .ledger()
            .dependency_status(&TaskId("a".into()), 3)?
            .blocked
            .is_empty()
    );
    Ok(())
}

#[test]
fn manager_planning_bad_graph_missing_references_unlinked_create_and_stale_operation_roll_back()
-> TestResult {
    let f = Fixture::seeded()?;
    let before = fs::read(f.path())?;
    for operations in [
        vec![
            goal("must-not-survive"),
            dependency("a", 1, "b", 2),
            dependency("b", 1, "a", 2),
        ],
        vec![goal("must-not-survive"), dependency("a", 1, "b", 999)],
        vec![goal("must-not-survive"), create("new", "unlinked")],
        vec![goal("must-not-survive"), revise("a", 1), revise("a", 1)],
        vec![goal("must-not-survive"), dependency("a", 1, "missing", 1)],
    ] {
        assert!(
            f.planner()?
                .plan(f.request("invalid", operations)?)
                .is_err()
        );
        assert_eq!(fs::read(f.path())?, before);
    }
    Ok(())
}

#[test]
fn manager_planning_atomic_answer_and_revision_preserve_active_original_run_and_message_attribution()
-> TestResult {
    let f = Fixture::active()?;
    let before = f.store.load(&f.id)?;
    let request = f.with_question(
        f.request("question-plan", vec![revise("a", 1)])?,
        "question",
        "answer",
    )?;
    let result = f.planner()?.plan(request)?;
    let saved = f.store.load(&f.id)?;
    assert_eq!(saved.ledger().runs(), before.ledger().runs());
    assert_eq!(
        result.operations,
        vec![PlanOperationResult::ReviseTask {
            task_id: TaskId("a".into()),
            task_revision: 2
        }]
    );
    assert_eq!(result.queued_answers[0].attribution.task_revision, 1);
    assert_eq!(
        result.queued_answers[0].attribution.run,
        Some(run_ref("run"))
    );
    let messages = saved.ledger().messages().messages();
    assert_eq!(
        messages[&MessageId("answer".into())].draft.body,
        "  exact answer🧪\r\n\tend\n"
    );
    assert!(matches!(
        messages[&MessageId("question".into())].processing,
        MessageProcessing::Resolved { .. }
    ));
    assert!(!messages[&MessageId("answer".into())].received);
    assert!(!result.delivery_attempted);
    Ok(())
}

#[test]
fn manager_planning_historical_retry_returns_original_revisions_after_later_revisions_and_unlink()
-> TestResult {
    let f = Fixture::active()?;
    let request = f.with_question(
        f.request("original", vec![revise("a", 1), revise("a", 2)])?,
        "question",
        "answer",
    )?;
    let original = f.planner()?.plan(request.clone())?;
    f.planner()?
        .plan(f.request("later", vec![revise("a", 3)])?)?;
    let saved = f.store.load(&f.id)?;
    f.store.revise(
        &f.id,
        saved.revision(),
        &[WorkspaceChange::UnlinkProject {
            project_id: "alpha".into(),
        }],
        &f.catalog,
    )?;
    let before = fs::read(f.path())?;
    let mut retry = request;
    retry.expected_configuration_revision = 999;
    retry.expected_ledger_revision = 999;
    retry.operations.clear();
    retry.answers.clear();
    let historical = f.planner()?.plan(retry)?;
    assert!(historical.historical);
    assert_eq!(historical.operations, original.operations);
    assert_eq!(historical.ledger_revision, original.ledger_revision);
    assert_eq!(
        historical.configuration_revision,
        original.configuration_revision
    );
    assert_eq!(historical.queued_answers, original.queued_answers);
    assert_eq!(fs::read(f.path())?, before);
    assert_eq!(
        f.store.load(&f.id)?.ledger().tasks()[&TaskId("a".into())]
            .revisions
            .len(),
        4
    );
    Ok(())
}

#[test]
fn manager_planning_new_id_cannot_reprocess_inbox_with_extra_goal_or_answer() -> TestResult {
    let f = Fixture::active()?;
    f.planner()?.plan(f.with_question(
        f.request("first", vec![revise("a", 1)])?,
        "question",
        "first-answer",
    )?)?;
    let before = fs::read(f.path())?;
    let request = f.with_question(
        f.request("different", vec![goal("smuggled")])?,
        "question",
        "smuggled-answer",
    )?;
    assert_eq!(f.planner()?.plan(request), Err(PlanError::Conflict));
    assert_eq!(fs::read(f.path())?, before);
    Ok(())
}

#[test]
fn manager_planning_unlinked_changed_task_rejects_but_unlinked_accepted_producer_remains_usable()
-> TestResult {
    let f = Fixture::seeded()?;
    f.commit(
        "accepted-producer",
        vec![
            run("producer", "b"),
            Change::RecordDelivery {
                run_id: RunId("producer".into()),
                delivery: Delivery::Sending,
            },
            Change::RecordDelivery {
                run_id: RunId("producer".into()),
                delivery: Delivery::Sent,
            },
            Change::Started {
                run: run_ref("producer"),
            },
            Change::Report {
                run: run_ref("producer"),
                report: "fixture completed report".into(),
            },
            Change::ConfirmStopped {
                run: run_ref("producer"),
                evidence: "fixture-only host stop".into(),
            },
            Change::AcceptTask {
                task_id: TaskId("b".into()),
                run_id: RunId("producer".into()),
                task_revision: 1,
                evidence: "fixture-only host acceptance".into(),
            },
        ],
    )?;
    f.store.revise(
        &f.id,
        1,
        &[WorkspaceChange::UnlinkProject {
            project_id: "beta".into(),
        }],
        &f.catalog,
    )?;
    let before = fs::read(f.path())?;
    assert_eq!(
        f.planner()?
            .plan(f.request("unlinked-edit", vec![goal("rollback"), revise("b", 1)])?),
        Err(PlanError::Conflict)
    );
    assert_eq!(fs::read(f.path())?, before);
    f.planner()?
        .plan(f.request("use-history", vec![dependency("a", 1, "b", 1)])?)?;
    let status = f
        .store
        .load(&f.id)?
        .ledger()
        .dependency_status(&TaskId("a".into()), 2)?;
    assert_eq!(status.resolved.len(), 1);
    assert_eq!(
        status.resolved[0].acceptance_source,
        EventId("accepted-producer".into())
    );
    assert_eq!(status.resolved[0].accepted_run, run_ref("producer"));
    Ok(())
}

#[test]
fn manager_planning_dual_cas_and_held_lock_never_partially_save() -> TestResult {
    let f = Fixture::seeded()?;
    let planner = f.planner()?;
    let request = f.request("cas", vec![goal("new")])?;
    let before = fs::read(f.path())?;
    let mut stale = request.clone();
    stale.expected_configuration_revision += 1;
    assert_eq!(planner.plan(stale), Err(PlanError::StaleConfiguration));
    let mut stale = request.clone();
    stale.expected_ledger_revision += 1;
    assert_eq!(planner.plan(stale), Err(PlanError::StaleLedger));
    let held = f.store.locked(&f.id)?;
    assert_eq!(planner.plan(request.clone()), Err(PlanError::Busy));
    drop(held);
    assert_eq!(fs::read(f.path())?, before);
    assert!(!planner.plan(request)?.historical);
    Ok(())
}

#[cfg(windows)]
#[test]
fn manager_planning_failed_replacement_preserves_plan_and_pending_inbox_then_same_id_saves()
-> TestResult {
    let f = Fixture::active()?;
    let planner = f.planner()?;
    let request = f.with_question(
        f.request("save-retry", vec![revise("a", 1)])?,
        "question",
        "answer",
    )?;
    let before = fs::read(f.path())?;
    let original = fs::metadata(f.path())?.permissions();
    let mut readonly = original.clone();
    readonly.set_readonly(true);
    fs::set_permissions(f.path(), readonly)?;
    let failed = planner.plan(request.clone());
    fs::set_permissions(f.path(), original)?;
    assert_eq!(failed, Err(PlanError::Unavailable));
    assert_eq!(fs::read(f.path())?, before);
    assert_eq!(
        f.store
            .load(&f.id)?
            .ledger()
            .messages()
            .pending_inbox(16)
            .len(),
        1
    );
    let result = planner.plan(request.clone())?;
    assert!(!result.historical);
    assert!(f.planner()?.plan(request)?.historical);
    Ok(())
}

#[test]
fn manager_planning_strict_dtos_exclude_all_generic_native_changes_and_nested_extra_semantics()
-> TestResult {
    let f = Fixture::active()?;
    let request = f.with_question(
        f.request(
            "strict",
            vec![create("new", "alpha"), dependency("a", 1, "b", 1)],
        )?,
        "question",
        "answer",
    )?;
    let wire = serde_json::to_value(&request)?;
    for pointer in [
        "",
        "/operations/0",
        "/operations/0/spec",
        "/operations/1/dependencies/0",
        "/messages/0",
        "/messages/0/attribution",
        "/messages/0/attribution/run",
        "/answers/0",
    ] {
        let mut changed = wire.clone();
        changed
            .pointer_mut(pointer)
            .and_then(serde_json::Value::as_object_mut)
            .ok_or("fixture object")?
            .insert("evidence".into(), "not authority".into());
        assert!(serde_json::from_value::<PlanRequest>(changed).is_err());
    }
    for kind in [
        "prepare_run",
        "prepare_owned_local_run",
        "native_input",
        "begin_native_launch",
        "confirm_stopped",
        "accept_task",
        "retire_unattempted_run",
        "cancel_request",
        "link_project",
        "set_native_launch_budget",
    ] {
        let mut changed = wire.clone();
        changed["operations"] = json!([{"kind":kind}]);
        assert!(serde_json::from_value::<PlanRequest>(changed).is_err());
    }
    let mut reserved = request;
    reserved.answers[0].reply_id = MessageId("run-receipt-notification:future".into());
    assert_eq!(f.planner()?.plan(reserved), Err(PlanError::InvalidRequest));
    Ok(())
}

#[test]
fn manager_planning_limits_request_utf8_and_complete_result_before_saving() -> TestResult {
    let f = Fixture::seeded()?;
    let before = fs::read(f.path())?;
    assert_eq!(
        f.planner()?.plan(
            f.request(
                "many",
                (0..=MAX_PLAN_OPERATIONS)
                    .map(|n| goal(&format!("g{n}")))
                    .collect()
            )?
        ),
        Err(PlanError::InvalidRequest)
    );
    let text = "🦀".repeat(MAX_PLAN_TEXT_BYTES / 4 + 1);
    assert_eq!(
        f.planner()?.plan(f.request(
            "utf8",
            vec![PlanOperation::CreateGoal {
                goal_id: GoalId("large".into()),
                objective: text,
                acceptance: "checks".into()
            }]
        )?),
        Err(PlanError::TooLarge)
    );
    assert_eq!(fs::read(f.path())?, before);
    let huge_id = "t".repeat(MAX_PLAN_RESULT_BYTES / 2 + 1);
    f.commit(
        "large-original-reference",
        vec![
            task(&huge_id, "alpha"),
            inbox("large-question", &huge_id, None),
        ],
    )?;
    let before = fs::read(f.path())?;
    let request = f.with_question(
        f.request("large-result", vec![goal("not-saved")])?,
        "large-question",
        "large-answer",
    )?;
    assert!(serde_json::to_vec(&request)?.len() < MAX_PLAN_REQUEST_BYTES);
    assert_eq!(f.planner()?.plan(request), Err(PlanError::TooLarge));
    assert_eq!(fs::read(f.path())?, before);
    Ok(())
}

#[test]
fn manager_planning_historical_metadata_cannot_invent_revision_or_admit_prepare_action()
-> TestResult {
    let f = Fixture::seeded()?;
    let saved = f.store.load(&f.id)?;
    let source = "manager-plan:forged";
    let record = PlanRecord {
        version: 1,
        planning_id: "forged".into(),
        configuration_revision: saved.revision(),
        operations: vec![PlanOperationResult::ReviseTask {
            task_id: TaskId("a".into()),
            task_revision: 999,
        }],
    };
    f.store.transact(
        &f.id,
        saved.revision(),
        DecisionRequest {
            source_event: EventId(source.into()),
            operation_id: OperationId(source.into()),
            expected_revision: saved.ledger().revision(),
            rationale: serde_json::to_string(&record)?,
            changes: vec![Change::ReviseTask {
                id: TaskId("a".into()),
                spec: spec("host-side historical change").spec(),
            }],
        },
    )?;
    assert_eq!(
        f.planner()?
            .plan(f.request("forged", vec![goal("unused")])?),
        Err(PlanError::Conflict)
    );
    let saved = f.store.load(&f.id)?;
    let source = "manager-plan:unsafe";
    let record = PlanRecord {
        version: 1,
        planning_id: "unsafe".into(),
        configuration_revision: saved.revision(),
        operations: vec![PlanOperationResult::CreateGoal {
            goal_id: GoalId("unsafe-goal".into()),
        }],
    };
    f.store.transact(
        &f.id,
        saved.revision(),
        DecisionRequest {
            source_event: EventId(source.into()),
            operation_id: OperationId(source.into()),
            expected_revision: saved.ledger().revision(),
            rationale: serde_json::to_string(&record)?,
            changes: vec![
                Change::CreateGoal {
                    id: GoalId("unsafe-goal".into()),
                    objective: "saved goal".into(),
                    acceptance: "saved checks".into(),
                },
                run("unsafe-run", "b"),
            ],
        },
    )?;
    let before = fs::read(f.path())?;
    assert_eq!(
        f.planner()?
            .plan(f.request("unsafe", vec![goal("unused")])?),
        Err(PlanError::Conflict)
    );
    assert_eq!(fs::read(f.path())?, before);
    Ok(())
}

#[test]
fn manager_planning_open_is_read_only_and_fixed_original_registry_survives_explicit_copy()
-> TestResult {
    let f = Fixture::seeded()?;
    let before = fs::read(f.path())?;
    let modified = fs::metadata(f.path())?.modified()?;
    let planner = f.planner()?;
    assert_eq!(fs::read(f.path())?, before);
    assert_eq!(fs::metadata(f.path())?.modified()?, modified);
    let copied = f.directory.path().join("copied-registry");
    fs::create_dir(&copied)?;
    let copy = copied.join(format!("{}.json", f.id.as_str()));
    fs::copy(f.path(), &copy)?;
    planner.plan(f.request("fixed-scope", vec![goal("original-only")])?)?;
    assert_eq!(fs::read(copy)?, before);
    let missing = f.directory.path().join("missing-registry");
    assert!(matches!(
        ManagerPlanning::new(&FileManagerWorkspaces::at(&missing), f.id.clone()),
        Err(PlanError::Unavailable)
    ));
    assert!(!missing.exists());
    assert!(matches!(
        ManagerPlanning::new(&FileManagerWorkspaces::at("relative"), f.id),
        Err(PlanError::InvalidRequest)
    ));
    Ok(())
}
