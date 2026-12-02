//! Original-Run outbox requests through fresh, owned non-Agent MCP children.
use super::*;

fn request_arguments(
    fixture: &Fixture,
    request_id: &str,
    message: Value,
) -> Result<Value, Box<dyn std::error::Error>> {
    let saved = fixture.store.load(&fixture.id)?;
    let mut arguments = json!({
        "request_id":request_id,
        "expected_configuration_revision":saved.revision(),
        "expected_ledger_revision":saved.ledger().revision(),
    });
    arguments["message"] = message;
    Ok(arguments)
}

fn original_run() -> RunRef {
    RunRef {
        run_id: RunId("run".into()),
        task_revision: 1,
        launch_id: "fixture-launch".into(),
    }
}

#[test]
fn manager_request_stdio_follow_up_reconnect_returns_original_ref_after_task_revision() -> TestResult
{
    let fixture = Fixture::new()?;
    let previous = question(&fixture)?;
    let arguments = request_arguments(
        &fixture,
        "stdio-follow-up",
        json!({
            "kind":"follow_up","task_id":"task","task_revision":1,"run":original_run(),
            "previous":previous,"body":"  exact follow-up 中文🙂\r\n\tline\n"
        }),
    )?;
    let before = fixture.store.load(&fixture.id)?;
    let first = exchange(
        &fixture,
        PLANNING_MODE,
        vec![call(2, "manager_request", arguments.clone())],
    )?;
    let original = tool_data(&first[1])?;
    assert_eq!(
        original["message"]["id"],
        "manager-request-message:stdio-follow-up"
    );
    assert_eq!(original["delivery_attempted"], false);
    let saved = fixture.store.load(&fixture.id)?;
    assert_eq!(saved.ledger().runs(), before.ledger().runs());
    let message = &saved.ledger().messages().messages()
        [&MessageId("manager-request-message:stdio-follow-up".into())];
    assert_eq!(message.draft.body, "  exact follow-up 中文🙂\r\n\tline\n");
    assert_eq!(message.draft.attribution.run, Some(original_run()));
    assert!(!message.received);
    assert_eq!(message.processing, MessageProcessing::Pending);
    fixture.commit(
        "later-requirements",
        vec![Change::ReviseTask {
            id: TaskId("task".into()),
            spec: TaskSpec {
                objective: "later task revision".into(),
                scope: "later scope".into(),
                acceptance: "later acceptance".into(),
            },
        }],
    )?;
    let snapshot = registry_snapshot(fixture.store.root())?;
    let replay = exchange(
        &fixture,
        PLANNING_MODE,
        vec![call(2, "manager_request", arguments)],
    )?;
    let mut recovered = tool_data(&replay[1])?;
    assert_eq!(recovered["historical"], true);
    recovered["historical"] = json!(false);
    assert_eq!(recovered, original);
    assert_eq!(registry_snapshot(fixture.store.root())?, snapshot);
    assert_eq!(
        fixture.store.load(&fixture.id)?.ledger().runs(),
        before.ledger().runs()
    );
    Ok(())
}

#[test]
fn manager_request_stdio_cancel_keeps_original_run_after_project_unlink_and_does_not_stop()
-> TestResult {
    let fixture = Fixture::new()?;
    let before = fixture.store.load(&fixture.id)?;
    let empty_catalog = ProjectCatalog {
        version: CATALOG_VERSION,
        source: CatalogSource::V2,
        ssh_hosts: vec![],
        projects: vec![],
    };
    fixture.store.revise(
        &fixture.id,
        before.revision(),
        &[WorkspaceChange::UnlinkProject {
            project_id: "project".into(),
        }],
        &empty_catalog,
    )?;
    let arguments = request_arguments(
        &fixture,
        "stdio-cancel",
        json!({
            "kind":"cancel_request","run":original_run(),"body":"Please cancel this original Run."
        }),
    )?;
    let first = exchange(
        &fixture,
        PLANNING_MODE,
        vec![call(2, "manager_request", arguments.clone())],
    )?;
    let result = tool_data(&first[1])?;
    assert_eq!(result["kind"], "cancel_request");
    assert_eq!(result["delivery_attempted"], false);
    assert_eq!(
        result["message"]["attribution"]["run"],
        serde_json::to_value(original_run())?
    );
    let saved = fixture.store.load(&fixture.id)?;
    assert_eq!(saved.ledger().runs(), before.ledger().runs());
    let run = &saved.ledger().runs()[&RunId("run".into())];
    assert!(run.stopped_evidence.is_none());
    let message = &saved.ledger().messages().messages()
        [&MessageId("manager-request-message:stdio-cancel".into())];
    assert_eq!(message.draft.kind, MessageKind::CancelRequest);
    assert!(!message.received);
    assert_eq!(message.processing, MessageProcessing::Pending);
    let snapshot = registry_snapshot(fixture.store.root())?;
    let recovered = exchange(
        &fixture,
        PLANNING_MODE,
        vec![call(2, "manager_request", arguments)],
    )?;
    assert_eq!(tool_data(&recovered[1])?["historical"], true);
    assert_eq!(registry_snapshot(fixture.store.root())?, snapshot);
    Ok(())
}

#[test]
fn manager_request_stdio_read_mode_and_claimed_message_id_cannot_write() -> TestResult {
    let fixture = Fixture::new()?;
    let arguments = request_arguments(
        &fixture,
        "private-request-id",
        json!({
            "kind":"follow_up","task_id":"task","task_revision":1,"body":"private message text"
        }),
    )?;
    let before = registry_snapshot(fixture.store.root())?;
    let read = exchange(
        &fixture,
        MODE,
        vec![call(2, "manager_request", arguments.clone())],
    )?;
    assert_eq!(read[1]["error"]["message"], "Unknown tool");
    let mut invalid = arguments;
    invalid["message"]["message_id"] = json!("caller-claimed-id");
    invalid["message"]["evidence"] = json!("private-evidence-token");
    let rejected = exchange(
        &fixture,
        PLANNING_MODE,
        vec![call(2, "manager_request", invalid)],
    )?;
    assert_eq!(rejected[1]["error"]["code"], -32602);
    let encoded = serde_json::to_string(&rejected)?;
    assert!(!encoded.contains("private-evidence-token") && !encoded.contains("private-request-id"));
    assert_eq!(registry_snapshot(fixture.store.root())?, before);
    Ok(())
}
