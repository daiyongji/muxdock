use super::*;
use muxdock_core::manager_dependencies::{DependencyBlockReason, TaskDependency};

fn requirement() -> TaskDependency {
    TaskDependency::AcceptedTaskRevision {
        task_id: TaskId("t1".into()),
        task_revision: 1,
    }
}

fn dependent_reader_fixture() -> Result<Fixture, Box<dyn std::error::Error>> {
    let f = Fixture::new()?;
    f.commit(vec![Change::ReviseTaskDependencies {
        task_id: TaskId("t2".into()),
        expected_task_revision: 1,
        dependencies: vec![requirement()],
    }])?;
    Ok(f)
}

fn record_producer_receipts(f: &Fixture) -> TestResult {
    f.commit(vec![
        Change::RecordDelivery {
            run_id: RunId("r-old".into()),
            delivery: Delivery::Sending,
        },
        Change::RecordDelivery {
            run_id: RunId("r-old".into()),
            delivery: Delivery::Sent,
        },
        Change::Report {
            run: reference("r-old", 1),
            report: "producer report".into(),
        },
        Change::ConfirmStopped {
            run: reference("r-old", 1),
            evidence: "DEPENDENCY_STOP_SECRET".into(),
        },
    ])?;
    Ok(())
}

fn accept_producer(f: &Fixture) -> Result<EventId, Box<dyn std::error::Error>> {
    record_producer_receipts(f)?;
    f.commit(vec![Change::AcceptTask {
        task_id: TaskId("t1".into()),
        run_id: RunId("r-old".into()),
        task_revision: 1,
        evidence: "DEPENDENCY_ACCEPTANCE_SECRET".into(),
    }])?;
    Ok(f.store
        .load(&f.id)?
        .ledger()
        .history()
        .last()
        .ok_or("missing acceptance")?
        .source_event
        .clone())
}

#[test]
fn manager_dependencies_reader_distinguishes_selected_requirements_and_current_status() -> TestResult
{
    let f = dependent_reader_fixture()?;
    let before = fs::read(f.path())?;
    let old = f.read(serde_json::json!({"view":"task","task_id":"t2","spec_revision":1}))?;
    assert_eq!(old.data["selected_dependencies"]["task_revision"], 1);
    assert_eq!(
        old.data["selected_dependencies"]["requirements"],
        serde_json::json!([])
    );
    assert_eq!(old.data["current_dependencies"]["task_revision"], 2);
    assert_eq!(
        old.data["current_dependencies"]["requirements"],
        serde_json::to_value(vec![requirement()])?
    );
    assert_eq!(
        old.data["current_dependencies"]["status_in_snapshot"]["blocked"][0]["reason"],
        serde_json::to_value(DependencyBlockReason::PendingAcceptance)?
    );
    assert!(old.snapshot_only);
    assert_eq!(fs::read(f.path())?, before);
    let source = accept_producer(&f)?;
    let current = f.read(serde_json::json!({"view":"task","task_id":"t2"}))?;
    let resolved = &current.data["selected_dependencies"]["status_in_snapshot"]["resolved"][0];
    assert_eq!(resolved["acceptance_source"], serde_json::to_value(source)?);
    assert_eq!(
        resolved["accepted_run"],
        serde_json::to_value(reference("r-old", 1))?
    );
    assert!(!serde_json::to_string(&current)?.contains("DEPENDENCY_ACCEPTANCE_SECRET"));
    Ok(())
}

#[test]
fn manager_dependencies_reader_preserves_run_anchors_and_exposes_current_consumer_revision()
-> TestResult {
    let f = dependent_reader_fixture()?;
    let source = accept_producer(&f)?;
    let Change::PrepareRun(mut request) = run("r-dependent", 2, "/original-dependent") else {
        return Err("missing fixture Run request".into());
    };
    request.task_id = TaskId("t2".into());
    f.commit(vec![Change::PrepareRun(request)])?;
    let first = f.read(serde_json::json!({"view":"run","run_id":"r-dependent"}))?;
    let frozen = first.data["dependencies_at_prepare"].clone();
    assert_eq!(
        frozen[0]["accepted_run"],
        serde_json::to_value(reference("r-old", 1))?
    );
    assert_eq!(
        frozen[0]["acceptance_source"],
        serde_json::to_value(source)?
    );
    f.commit(vec![Change::ReviseTaskDependencies {
        task_id: TaskId("t2".into()),
        expected_task_revision: 2,
        dependencies: vec![],
    }])?;
    let before = fs::read(f.path())?;
    let current = f.read(serde_json::json!({"view":"run","run_id":"r-dependent"}))?;
    assert_eq!(current.data["task_revision"], 2);
    assert_eq!(current.data["current_task_revision"], 3);
    assert_eq!(current.data["dependencies_at_prepare"], frozen);
    let selected = f.read(serde_json::json!({"view":"task","task_id":"t2","spec_revision":2}))?;
    assert_eq!(
        selected.data["selected_dependencies"]["requirements"],
        serde_json::to_value(vec![requirement()])?
    );
    assert_eq!(
        selected.data["current_dependencies"]["requirements"],
        serde_json::json!([])
    );
    assert_eq!(fs::read(f.path())?, before);
    let encoded = serde_json::to_string(&(current, selected))?;
    assert!(
        !encoded.contains("DEPENDENCY_ACCEPTANCE_SECRET")
            && !encoded.contains("DEPENDENCY_STOP_SECRET")
    );
    assert!(!encoded.contains("can_dispatch") && !encoded.contains("readiness_evidence"));
    Ok(())
}

#[test]
fn manager_dependencies_reader_metadata_obeys_output_budget_without_affecting_other_page()
-> TestResult {
    let f = dependent_reader_fixture()?;
    record_producer_receipts(&f)?;
    let saved = f.store.load(&f.id)?;
    f.store.transact(
        &f.id,
        saved.revision(),
        DecisionRequest {
            source_event: EventId(format!(
                "large-acceptance-source-{}",
                "x".repeat(MAX_VIEW_BYTES / 2 + 8192)
            )),
            operation_id: OperationId("bounded-view-acceptance".into()),
            expected_revision: saved.ledger().revision(),
            rationale: "large identity fixture".into(),
            changes: vec![Change::AcceptTask {
                task_id: TaskId("t1".into()),
                run_id: RunId("r-old".into()),
                task_revision: 1,
                evidence: "DEPENDENCY_ACCEPTANCE_SECRET".into(),
            }],
        },
    )?;
    let before = fs::read(f.path())?;
    assert_eq!(
        f.reader().read(ReadQuery::Task {
            task_id: TaskId("t2".into()),
            spec_revision: None
        }),
        Err(ReadError::TooLarge)
    );
    let first = f.read(serde_json::json!({"view":"tasks","page":{"limit":1}}))?;
    assert_eq!(first.data.as_array().ok_or("not array")?.len(), 1);
    assert_eq!(first.data[0]["id"], "t1");
    assert_eq!(fs::read(f.path())?, before);
    Ok(())
}
