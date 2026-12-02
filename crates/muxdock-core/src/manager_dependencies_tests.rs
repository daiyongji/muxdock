use super::*;
use crate::manager::{
    Agent, Delivery, ExecutionHost, GoalId, LocationSnapshot, ManagerLedger, OperationId,
    RunRequest, SessionSnapshot, TaskPhase, TaskSpec,
};
use crate::manager_dispatch::{ControlStamp, InputPhase, NativeInputEvent};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn spec(objective: &str) -> TaskSpec {
    TaskSpec {
        objective: objective.into(),
        scope: "fixture".into(),
        acceptance: "independent checks".into(),
    }
}
fn task(id: &str) -> Change {
    Change::CreateTask {
        id: TaskId(id.into()),
        goal_id: None,
        project_id: format!("project-{id}"),
        spec: spec(id),
    }
}
fn run(id: &str, task: &str, revision: u64) -> Change {
    Change::PrepareRun(RunRequest {
        id: RunId(id.into()),
        task_id: TaskId(task.into()),
        task_revision: revision,
        location: LocationSnapshot {
            location_id: format!("location-{task}"),
            version: 1,
            host: ExecutionHost::Local,
            directory: format!("/original/{task}"),
        },
        session: SessionSnapshot {
            agent: Agent::ClaudeCode,
            launch_id: format!("launch-{id}"),
            native_session_id: Some(format!("native-{id}")),
        },
        input: format!("immutable input for {id}"),
    })
}
fn reference(id: &str, revision: u64) -> RunRef {
    RunRef {
        run_id: RunId(id.into()),
        task_revision: revision,
        launch_id: format!("launch-{id}"),
    }
}
fn dep(task: &str, revision: u64) -> TaskDependency {
    TaskDependency::AcceptedTaskRevision {
        task_id: TaskId(task.into()),
        task_revision: revision,
    }
}
fn revise(task: &str, expected: u64, dependencies: Vec<TaskDependency>) -> Change {
    Change::ReviseTaskDependencies {
        task_id: TaskId(task.into()),
        expected_task_revision: expected,
        dependencies,
    }
}
fn apply(ledger: &mut ManagerLedger, event: &str, changes: Vec<Change>) -> Result<(), LedgerError> {
    ledger.transact(DecisionRequest {
        source_event: EventId(event.into()),
        operation_id: OperationId(event.into()),
        expected_revision: ledger.revision(),
        rationale: "dependency fixture".into(),
        changes,
    })?;
    Ok(())
}
fn fixture() -> Result<ManagerLedger, LedgerError> {
    let mut ledger = ManagerLedger::default();
    apply(
        &mut ledger,
        "setup",
        vec![
            task("producer"),
            task("consumer"),
            task("third"),
            run("p-run", "producer", 1),
        ],
    )?;
    Ok(ledger)
}
fn finish_producer(ledger: &mut ManagerLedger) -> Result<(), LedgerError> {
    apply(
        ledger,
        "producer-result",
        vec![
            Change::RecordDelivery {
                run_id: RunId("p-run".into()),
                delivery: Delivery::Sending,
            },
            Change::RecordDelivery {
                run_id: RunId("p-run".into()),
                delivery: Delivery::Sent,
            },
            Change::Started {
                run: reference("p-run", 1),
            },
            Change::Report {
                run: reference("p-run", 1),
                report: "producer report".into(),
            },
            Change::ConfirmStopped {
                run: reference("p-run", 1),
                evidence: "fixture host verified cessation".into(),
            },
        ],
    )
}
fn accept_producer() -> Change {
    Change::AcceptTask {
        task_id: TaskId("producer".into()),
        run_id: RunId("p-run".into()),
        task_revision: 1,
        evidence: "fixture acceptance".into(),
    }
}
fn ready() -> Result<ManagerLedger, LedgerError> {
    let mut ledger = fixture()?;
    apply(
        &mut ledger,
        "require-producer",
        vec![revise("consumer", 1, vec![dep("producer", 1)])],
    )?;
    finish_producer(&mut ledger)?;
    apply(&mut ledger, "accepted-producer", vec![accept_producer()])?;
    apply(
        &mut ledger,
        "prepare-consumer",
        vec![run("c-run", "consumer", 2)],
    )?;
    Ok(ledger)
}
fn control() -> ControlStamp {
    ControlStamp {
        controller_id: "fixture-controller".into(),
        generation: 1,
    }
}
fn input(event: NativeInputEvent) -> Change {
    Change::NativeInput {
        run: reference("c-run", 2),
        event,
    }
}
fn begin_input() -> Change {
    input(NativeInputEvent::Begin {
        control: control(),
        readiness_evidence: "fixture editor".into(),
    })
}
fn consumed_stages() -> Vec<Change> {
    vec![
        begin_input(),
        input(NativeInputEvent::Written { control: control() }),
        input(NativeInputEvent::Consumed {
            control: control(),
            evidence: "fixture exact consumption".into(),
        }),
    ]
}

#[test]
fn manager_dependencies_can_wait_on_existing_unaccepted_revision_without_creating_run() -> TestResult
{
    let mut ledger = fixture()?;
    apply(
        &mut ledger,
        "dependencies",
        vec![revise("consumer", 1, vec![dep("producer", 1)])],
    )?;
    let task = &ledger.tasks()[&TaskId("consumer".into())];
    assert_eq!(task.revisions.len(), 2);
    assert_eq!(task.revisions[0], task.revisions[1]);
    assert_eq!(task.dependencies, vec![vec![], vec![dep("producer", 1)]]);
    let status = ledger.dependency_status(&TaskId("consumer".into()), 2)?;
    assert_eq!(
        status.blocked[0].reason,
        DependencyBlockReason::PendingAcceptance
    );
    let before = ledger.clone();
    assert!(
        apply(
            &mut ledger,
            "blocked-prepare",
            vec![run("c-run", "consumer", 2)]
        )
        .is_err()
    );
    assert_eq!(ledger, before);
    finish_producer(&mut ledger)?;
    assert!(
        !ledger
            .dependency_status(&TaskId("consumer".into()), 2)?
            .blocked
            .is_empty()
    );
    Ok(())
}

#[test]
fn manager_dependencies_acceptance_must_be_previously_committed_and_freezes_exact_run_source()
-> TestResult {
    let mut ledger = fixture()?;
    apply(
        &mut ledger,
        "dependencies",
        vec![revise("consumer", 1, vec![dep("producer", 1)])],
    )?;
    finish_producer(&mut ledger)?;
    for changes in [
        vec![accept_producer(), run("c-run", "consumer", 2)],
        vec![run("c-run", "consumer", 2), accept_producer()],
    ] {
        let before = ledger.clone();
        assert!(apply(&mut ledger, "uncommitted-acceptance", changes).is_err());
        assert_eq!(ledger, before);
    }
    apply(
        &mut ledger,
        "accepted-producer",
        vec![
            accept_producer(),
            Change::CreateGoal {
                id: GoalId("assessment-summary".into()),
                objective: "other decision content".into(),
                acceptance: "check".into(),
            },
        ],
    )?;
    apply(
        &mut ledger,
        "prepare-consumer",
        vec![run("c-run", "consumer", 2)],
    )?;
    assert_eq!(
        ledger.runs()[&RunId("c-run".into())].dependencies,
        vec![ResolvedDependency {
            task_id: TaskId("producer".into()),
            task_revision: 1,
            accepted_run: reference("p-run", 1),
            acceptance_source: EventId("accepted-producer".into())
        }]
    );
    Ok(())
}

#[test]
fn manager_dependencies_keep_historical_acceptance_after_producer_revision_and_inherit_on_consumer_revision()
-> TestResult {
    let mut ledger = ready()?;
    let original_run = ledger.runs()[&RunId("c-run".into())].clone();
    apply(
        &mut ledger,
        "revise-producer",
        vec![
            Change::ReviseTask {
                id: TaskId("producer".into()),
                spec: spec("new producer scope"),
            },
            run("p-next", "producer", 2),
        ],
    )?;
    assert!(
        ledger.tasks()[&TaskId("producer".into())]
            .acceptance_evidence
            .is_none()
    );
    let status = ledger.dependency_status(&TaskId("consumer".into()), 2)?;
    assert!(status.blocked.is_empty());
    assert_eq!(status.resolved, original_run.dependencies);
    apply(
        &mut ledger,
        "revise-consumer",
        vec![Change::ReviseTask {
            id: TaskId("consumer".into()),
            spec: spec("new consumer scope"),
        }],
    )?;
    assert_eq!(
        ledger.tasks()[&TaskId("consumer".into())].dependencies[2],
        vec![dep("producer", 1)]
    );
    assert_eq!(ledger.runs()[&RunId("c-run".into())], original_run);
    assert!(
        ledger
            .dependency_status(&TaskId("consumer".into()), 3)?
            .blocked
            .is_empty()
    );
    Ok(())
}

#[test]
fn manager_dependencies_superseded_unaccepted_producer_stays_bound_and_blocked() -> TestResult {
    let mut ledger = fixture()?;
    apply(
        &mut ledger,
        "dependency",
        vec![revise("consumer", 1, vec![dep("producer", 1)])],
    )?;
    apply(
        &mut ledger,
        "revise-producer",
        vec![Change::ReviseTask {
            id: TaskId("producer".into()),
            spec: spec("new scope"),
        }],
    )?;
    let status = ledger.dependency_status(&TaskId("consumer".into()), 2)?;
    assert_eq!(
        status.blocked,
        vec![DependencyBlock {
            dependency: dep("producer", 1),
            reason: DependencyBlockReason::SupersededWithoutAcceptance
        }]
    );
    assert!(status.resolved.is_empty());
    Ok(())
}

#[test]
fn manager_dependencies_missing_duplicate_self_and_version_cycles_roll_back_whole_decision()
-> TestResult {
    for changes in [
        vec![revise("consumer", 1, vec![dep("missing", 1)])],
        vec![revise("consumer", 1, vec![dep("producer", 0)])],
        vec![revise("consumer", 1, vec![dep("producer", 2)])],
        vec![revise(
            "consumer",
            1,
            vec![dep("producer", 1), dep("producer", 1)],
        )],
        vec![revise("consumer", 1, vec![dep("consumer", 2)])],
        vec![
            revise("consumer", 1, vec![dep("third", 2)]),
            revise("third", 1, vec![dep("consumer", 2)]),
        ],
        vec![
            revise("consumer", 1, vec![dep("third", 2)]),
            revise("third", 1, vec![dep("producer", 2)]),
            revise("producer", 1, vec![dep("consumer", 2)]),
        ],
    ] {
        let mut ledger = fixture()?;
        let before = ledger.clone();
        assert!(apply(&mut ledger, "invalid-graph", changes).is_err());
        assert_eq!(ledger, before);
    }
    Ok(())
}

#[test]
fn manager_dependencies_valid_forward_revision_in_same_batch_and_empty_explicit_revision_are_preserved()
-> TestResult {
    let mut ledger = fixture()?;
    apply(
        &mut ledger,
        "forward-reference",
        vec![
            revise("consumer", 1, vec![dep("third", 2)]),
            revise("third", 1, vec![]),
        ],
    )?;
    assert_eq!(
        ledger
            .dependency_status(&TaskId("consumer".into()), 2)?
            .blocked[0]
            .dependency,
        dep("third", 2)
    );
    apply(
        &mut ledger,
        "same-content-revision",
        vec![revise("consumer", 2, vec![dep("third", 2)])],
    )?;
    assert_eq!(
        ledger.tasks()[&TaskId("consumer".into())].revisions.len(),
        3
    );
    let before = ledger.clone();
    apply(
        &mut ledger,
        "same-content-revision",
        vec![revise("consumer", 3, vec![])],
    )?;
    assert_eq!(ledger, before);
    assert!(
        apply(
            &mut ledger,
            "stale-dependency-edit",
            vec![revise("consumer", 2, vec![])]
        )
        .is_err()
    );
    apply(
        &mut ledger,
        "clear-dependencies",
        vec![revise("consumer", 3, vec![])],
    )?;
    assert_eq!(
        ledger.dependency_status(&TaskId("consumer".into()), 4)?,
        DependencyStatus::default()
    );
    Ok(())
}

#[test]
fn manager_dependencies_reject_all_starts_after_consumer_dependency_revision() -> TestResult {
    for stage in 0..4 {
        let mut ledger = ready()?;
        if stage == 3 {
            apply(&mut ledger, "consumed", consumed_stages())?;
        }
        apply(
            &mut ledger,
            "change-dependencies",
            vec![revise("consumer", 2, vec![])],
        )?;
        let start = match stage {
            0 => Change::BeginNativeLaunch {
                run: reference("c-run", 2),
            },
            1 => Change::RecordDelivery {
                run_id: RunId("c-run".into()),
                delivery: Delivery::Sending,
            },
            2 => begin_input(),
            _ => input(NativeInputEvent::BeginSubmit { control: control() }),
        };
        let before = ledger.clone();
        assert!(apply(&mut ledger, "blocked-start", vec![start]).is_err());
        assert_eq!(ledger, before);
    }
    Ok(())
}

#[test]
fn manager_dependencies_final_batch_validation_rejects_both_orders_of_start_and_revision()
-> TestResult {
    for start in [
        Change::BeginNativeLaunch {
            run: reference("c-run", 2),
        },
        Change::RecordDelivery {
            run_id: RunId("c-run".into()),
            delivery: Delivery::Sending,
        },
        begin_input(),
    ] {
        for reverse in [false, true] {
            let mut ledger = ready()?;
            let before = ledger.clone();
            let mut changes = vec![start.clone(), revise("consumer", 2, vec![])];
            if reverse {
                changes.reverse();
            }
            assert!(apply(&mut ledger, "mixed-start", changes).is_err());
            assert_eq!(ledger, before);
        }
    }
    let mut ledger = ready()?;
    apply(&mut ledger, "consumed", consumed_stages())?;
    let before = ledger.clone();
    assert!(
        apply(
            &mut ledger,
            "mixed-submit",
            vec![
                input(NativeInputEvent::BeginSubmit { control: control() }),
                revise("consumer", 2, vec![])
            ]
        )
        .is_err()
    );
    assert_eq!(ledger, before);
    Ok(())
}

#[test]
fn manager_dependencies_late_write_consumption_submission_and_receipts_remain_original_facts()
-> TestResult {
    let mut written = ready()?;
    apply(&mut written, "writing", vec![begin_input()])?;
    apply(&mut written, "revised", vec![revise("consumer", 2, vec![])])?;
    apply(
        &mut written,
        "late-written-consumed",
        vec![
            input(NativeInputEvent::Written { control: control() }),
            input(NativeInputEvent::Consumed {
                control: control(),
                evidence: "late original consumption".into(),
            }),
        ],
    )?;
    assert_eq!(
        written.runs()[&RunId("c-run".into())]
            .native_input
            .as_ref()
            .ok_or("missing state")?
            .phase,
        InputPhase::Consumed
    );
    let mut submitted = ready()?;
    let mut stages = consumed_stages();
    stages.push(input(NativeInputEvent::BeginSubmit { control: control() }));
    apply(&mut submitted, "submitting", stages)?;
    apply(
        &mut submitted,
        "revised",
        vec![revise("consumer", 2, vec![])],
    )?;
    apply(
        &mut submitted,
        "late-submit-and-report",
        vec![
            input(NativeInputEvent::Submitted { control: control() }),
            Change::Started {
                run: reference("c-run", 2),
            },
            Change::Report {
                run: reference("c-run", 2),
                report: "original result".into(),
            },
        ],
    )?;
    let run = &submitted.runs()[&RunId("c-run".into())];
    assert_eq!(run.input, "immutable input for c-run");
    assert_eq!(run.task_revision, 2);
    assert!(run.report.is_some() && run.stopped_evidence.is_none());
    assert_ne!(
        submitted.tasks()[&TaskId("consumer".into())].phase,
        TaskPhase::Accepted
    );
    Ok(())
}

#[test]
fn manager_dependencies_v8_replay_keeps_anchors_and_rejects_downgrades_and_unknown_fields()
-> TestResult {
    let ledger = ready()?;
    let value = serde_json::to_value(&ledger)?;
    assert_eq!(value["version"], 8);
    assert_eq!(
        serde_json::from_value::<ManagerLedger>(value.clone())?,
        ledger
    );
    for version in 1..8 {
        let mut old = value.clone();
        old["version"] = version.into();
        assert!(serde_json::from_value::<ManagerLedger>(old).is_err());
    }
    let mut malformed = value;
    malformed["decisions"][1]["changes"][0]["ReviseTaskDependencies"]["dependencies"][0]["AcceptedTaskRevision"]
        ["contract_version"] = serde_json::json!("unverified");
    assert!(serde_json::from_value::<ManagerLedger>(malformed).is_err());
    Ok(())
}

#[test]
fn manager_dependencies_legacy_mixed_prepare_revision_history_stays_readable_until_v8_opt_in()
-> TestResult {
    let mut ledger = fixture()?;
    apply(
        &mut ledger,
        "legacy-mixed",
        vec![
            run("c-run", "consumer", 1),
            Change::ReviseTask {
                id: TaskId("consumer".into()),
                spec: spec("legacy revision after prepare"),
            },
        ],
    )?;
    let encoded = serde_json::to_value(&ledger)?;
    assert_eq!(encoded["version"], 1);
    for version in 1..8 {
        let mut legacy = encoded.clone();
        legacy["version"] = version.into();
        let restored: ManagerLedger = serde_json::from_value(legacy)?;
        assert_eq!(restored, ledger);
        assert_eq!(serde_json::to_value(restored)?["version"], 1);
    }
    apply(
        &mut ledger,
        "enable-dependencies",
        vec![revise("consumer", 2, vec![])],
    )?;
    let before = ledger.clone();
    assert!(
        apply(
            &mut ledger,
            "v8-mixed",
            vec![
                run("third-run", "third", 1),
                Change::ReviseTask {
                    id: TaskId("third".into()),
                    spec: spec("changed after prepare")
                }
            ]
        )
        .is_err()
    );
    assert_eq!(ledger, before);
    Ok(())
}

#[test]
fn manager_dependencies_historical_same_task_revision_is_a_valid_node_not_a_self_cycle()
-> TestResult {
    let mut ledger = fixture()?;
    finish_producer(&mut ledger)?;
    apply(&mut ledger, "accepted-producer", vec![accept_producer()])?;
    apply(
        &mut ledger,
        "producer-next-contract",
        vec![revise("producer", 1, vec![dep("producer", 1)])],
    )?;
    let status = ledger.dependency_status(&TaskId("producer".into()), 2)?;
    assert!(status.blocked.is_empty());
    assert_eq!(status.resolved[0].accepted_run, reference("p-run", 1));
    apply(
        &mut ledger,
        "prepare-next-producer",
        vec![run("p-next", "producer", 2)],
    )?;
    assert_eq!(
        ledger.runs()[&RunId("p-next".into())].dependencies,
        status.resolved
    );
    Ok(())
}

#[test]
fn manager_dependencies_first_policy_event_rejects_start_earlier_in_the_same_batch() -> TestResult {
    let mut ledger = fixture()?;
    let before = ledger.clone();
    assert_eq!(serde_json::to_value(&before)?["version"], 1);
    assert!(
        apply(
            &mut ledger,
            "first-policy-mixed",
            vec![
                Change::BeginNativeLaunch {
                    run: reference("p-run", 1)
                },
                revise("producer", 1, vec![]),
            ]
        )
        .is_err()
    );
    assert_eq!(ledger, before);
    assert!(!ledger.runs()[&RunId("p-run".into())].native_launch_attempted);
    Ok(())
}
