use super::*;
use muxdock_core::manager::Delivery;
use muxdock_core::manager_dependencies::TaskDependency;

fn requirement(id: &str) -> TaskDependency {
    TaskDependency::AcceptedTaskRevision {
        task_id: TaskId(id.into()),
        task_revision: 1,
    }
}

fn producer_task(id: &str) -> Change {
    Change::CreateTask {
        id: TaskId(id.into()),
        goal_id: None,
        project_id: "project".into(),
        spec: TaskSpec {
            objective: "fixture prerequisite".into(),
            scope: "own data".into(),
            acceptance: "independent receipt and acceptance".into(),
        },
    }
}

fn accept_dependency_producer(f: &Fixture) -> TestResult {
    let producer = RunRef {
        run_id: RunId("producer-run".into()),
        task_revision: 1,
        launch_id: "producer-launch".into(),
    };
    f.commit(vec![
        producer_task("producer"),
        Change::PrepareRun(RunRequest {
            id: producer.run_id.clone(),
            task_id: TaskId("producer".into()),
            task_revision: 1,
            location: f.binding.location.clone(),
            session: SessionSnapshot {
                agent: Agent::Codex,
                launch_id: producer.launch_id.clone(),
                native_session_id: None,
            },
            input: "prerequisite fixture input".into(),
        }),
        Change::RecordDelivery {
            run_id: producer.run_id.clone(),
            delivery: Delivery::Sending,
        },
        Change::RecordDelivery {
            run_id: producer.run_id.clone(),
            delivery: Delivery::Sent,
        },
        Change::Report {
            run: producer.clone(),
            report: "fixture result".into(),
        },
        Change::ConfirmStopped {
            run: producer.clone(),
            evidence: "fixture host cessation".into(),
        },
    ])?;
    f.commit(vec![Change::AcceptTask {
        task_id: TaskId("producer".into()),
        run_id: producer.run_id,
        task_revision: 1,
        evidence: "fixture accepted prerequisite".into(),
    }])?;
    Ok(())
}

fn dependent_fixture() -> Result<Fixture, Box<dyn std::error::Error>> {
    let mut f = Fixture::new("exact original dependent input")?;
    accept_dependency_producer(&f)?;
    f.commit(vec![
        Change::ConfirmStopped {
            run: f.target.run.clone(),
            evidence: "unlaunched fixture closed by host".into(),
        },
        Change::ReviseTaskDependencies {
            task_id: TaskId("task".into()),
            expected_task_revision: 1,
            dependencies: vec![requirement("producer")],
        },
    ])?;
    f.target.run = RunRef {
        run_id: RunId("dependent-run".into()),
        task_revision: 2,
        launch_id: "dependent-launch".into(),
    };
    f.binding
        .session
        .launch_id
        .clone_from(&f.target.run.launch_id);
    f.commit(vec![Change::PrepareRun(RunRequest {
        id: f.target.run.run_id.clone(),
        task_id: TaskId("task".into()),
        task_revision: 2,
        location: f.binding.location.clone(),
        session: f.binding.session.clone(),
        input: "exact original dependent input".into(),
    })])?;
    Ok(f)
}

fn add_pending_requirement(f: &Fixture) -> Result<(), ManagerStoreError> {
    f.commit(vec![
        producer_task("pending"),
        Change::ReviseTaskDependencies {
            task_id: TaskId("task".into()),
            expected_task_revision: 2,
            dependencies: vec![requirement("producer"), requirement("pending")],
        },
    ])
}

#[test]
fn manager_dependencies_pending_revision_blocks_paste_and_legacy_sending_without_bytes()
-> TestResult {
    let f = dependent_fixture()?;
    add_pending_requirement(&f)?;
    let saved = f.store.load(&f.target.manager_id)?;
    assert_eq!(
        saved
            .ledger()
            .dependency_status(&TaskId("task".into()), 3)?
            .blocked
            .len(),
        1
    );
    let (writer, trace) = TraceWriter::new(&f, Failure::None);
    let controller = ControlledInput::new(f.binding.clone(), writer);
    assert!(
        controller
            .paste(
                &f.store,
                &f.target,
                &controller.automatic_stamp()?,
                "fixture readiness",
                PLAIN
            )
            .is_err()
    );
    assert!(
        f.commit(vec![Change::RecordDelivery {
            run_id: f.target.run.run_id.clone(),
            delivery: Delivery::Sending,
        }])
        .is_err()
    );
    assert!(bytes(&trace)?.is_empty());
    assert_eq!(f.phase()?, None);
    assert_eq!(f.store.load(&f.target.manager_id)?, saved);
    Ok(())
}

#[test]
fn manager_dependencies_consumer_revision_blocks_enter_but_preserves_late_consumption() -> TestResult
{
    let f = dependent_fixture()?;
    let (writer, trace) = TraceWriter::new(&f, Failure::None);
    let controller = ControlledInput::new(f.binding.clone(), writer);
    let stamp = controller.automatic_stamp()?;
    controller.paste(&f.store, &f.target, &stamp, "fixture readiness", PLAIN)?;
    add_pending_requirement(&f)?;
    controller.confirm_consumed(
        &f.store,
        &f.target,
        &stamp,
        "late exact fixture observation",
    )?;
    assert!(
        controller
            .submit(&f.store, &f.target, &stamp, || Ok(b"\r".to_vec()))
            .is_err()
    );
    assert_eq!(bytes(&trace)?, b"exact original dependent input");
    assert_eq!(f.phase()?, Some(InputPhase::Consumed));
    let saved = f.store.load(&f.target.manager_id)?;
    let run = &saved.ledger().runs()[&f.target.run.run_id];
    assert_eq!(run.task_revision, 2);
    assert_eq!(run.dependencies.len(), 1);
    assert!(run.stopped_evidence.is_none());
    Ok(())
}

#[test]
fn manager_dependencies_even_satisfied_consumer_edits_revoke_old_run_start() -> TestResult {
    let f = dependent_fixture()?;
    f.commit(vec![Change::ReviseTaskDependencies {
        task_id: TaskId("task".into()),
        expected_task_revision: 2,
        dependencies: vec![requirement("producer")],
    }])?;
    let saved = f.store.load(&f.target.manager_id)?;
    assert!(
        saved
            .ledger()
            .dependency_status(&TaskId("task".into()), 3)?
            .blocked
            .is_empty()
    );
    let (writer, trace) = TraceWriter::new(&f, Failure::None);
    let controller = ControlledInput::new(f.binding.clone(), writer);
    assert!(
        controller
            .paste(
                &f.store,
                &f.target,
                &controller.automatic_stamp()?,
                "fixture readiness",
                PLAIN
            )
            .is_err()
    );
    assert!(bytes(&trace)?.is_empty());
    assert_eq!(f.phase()?, None);
    Ok(())
}

#[test]
fn manager_dependencies_late_submission_completion_and_receipts_survive_new_requirements()
-> TestResult {
    for uncertain in [false, true] {
        let f = dependent_fixture()?;
        let (writer, trace) = TraceWriter::new(&f, Failure::None);
        let controller = ControlledInput::new(f.binding.clone(), writer);
        let stamp = controller.automatic_stamp()?;
        controller.paste(&f.store, &f.target, &stamp, "fixture readiness", PLAIN)?;
        controller.confirm_consumed(&f.store, &f.target, &stamp, "fixture exact consumption")?;
        // Model the durable Submitting / completion gap. This fixture does not
        // send a real Enter or claim a native Agent consumed the input.
        f.commit(vec![Change::NativeInput {
            run: f.target.run.clone(),
            event: NativeInputEvent::BeginSubmit {
                control: stamp.clone(),
            },
        }])?;
        add_pending_requirement(&f)?;
        let event = if uncertain {
            NativeInputEvent::Uncertain {
                reason: "old write completion unknown".into(),
            }
        } else {
            NativeInputEvent::Submitted { control: stamp }
        };
        f.commit(vec![
            Change::NativeInput {
                run: f.target.run.clone(),
                event,
            },
            Change::Started {
                run: f.target.run.clone(),
            },
            Change::Report {
                run: f.target.run.clone(),
                report: "late original result".into(),
            },
        ])?;
        assert_eq!(bytes(&trace)?, b"exact original dependent input");
        assert_eq!(
            f.phase()?,
            Some(if uncertain {
                InputPhase::Uncertain
            } else {
                InputPhase::Submitted
            })
        );
        let saved = f.store.load(&f.target.manager_id)?;
        let run = &saved.ledger().runs()[&f.target.run.run_id];
        assert!(run.started && run.report.is_some() && run.stopped_evidence.is_none());
        assert_eq!(run.task_revision, 2);
        assert_eq!(
            saved.ledger().tasks()[&TaskId("task".into())]
                .revisions
                .len(),
            3
        );
    }
    Ok(())
}
