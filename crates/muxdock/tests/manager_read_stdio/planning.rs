//! Actual binary planning admission, isolated from native Agent execution.

use super::*;

use muxdock_core::manager_messages::{MessageProcessing, MessageRef};

const PLANNING_MODE: &str = "--manager-planning-mcp";
const QUESTION: &str = "planning-question";
const ANSWER: &str = "  保留 Unicode 与空白\n回答\n";

fn question(fixture: &Fixture) -> Result<MessageRef, Box<dyn std::error::Error>> {
    fixture.commit(
        "planning-question-source",
        vec![Change::Message(MessageEvent::Append(MessageDraft {
            id: MessageId(QUESTION.into()),
            attribution: MessageAttribution {
                task_id: TaskId("task".into()),
                task_revision: 1,
                run: Some(RunRef {
                    run_id: RunId("run".into()),
                    task_revision: 1,
                    launch_id: "fixture-launch".into(),
                }),
            },
            direction: MessageDirection::Inbox,
            kind: MessageKind::Question,
            body: "应保留哪一版要求？\n".into(),
        }))],
    )?;
    Ok(fixture
        .store
        .load(&fixture.id)?
        .ledger()
        .messages()
        .messages()[&MessageId(QUESTION.into())]
        .reference())
}

fn resolve_arguments(
    fixture: &Fixture,
    reference: &MessageRef,
) -> Result<Value, Box<dyn std::error::Error>> {
    let saved = fixture.store.load(&fixture.id)?;
    Ok(json!({
        "expected_configuration_revision": saved.revision(),
        "expected_ledger_revision": saved.ledger().revision(),
        "processing_id": "planning-process",
        "messages": [reference],
        "answers": [{"question_id": QUESTION, "reply_id": "planning-answer", "body": ANSWER}]
    }))
}

fn call(id: u64, name: &str, arguments: Value) -> Value {
    let mut request = json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name}});
    request["params"]["arguments"] = arguments;
    request
}

fn exchange(
    fixture: &Fixture,
    mode: &str,
    calls: Vec<Value>,
) -> Result<Vec<Value>, Box<dyn std::error::Error>> {
    let mut args = fixture.arguments();
    args[0] = mode.into();
    let mut requests = vec![
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"planning-fixture","version":"1"}}}),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    ];
    requests.extend(calls);
    let mut input = Vec::new();
    for request in requests {
        serde_json::to_writer(&mut input, &request)?;
        input.push(b'\n');
    }
    let captured = run_case(fixture.temporary.path(), &args, &input)?;
    assert!(
        captured.status.success(),
        "stdio exit: {:?}; {}",
        captured.status.code(),
        String::from_utf8_lossy(&captured.stderr)
    );
    String::from_utf8(captured.stdout)?
        .lines()
        .map(|line| serde_json::from_str(line).map_err(Into::into))
        .collect()
}

fn tool_data(response: &Value) -> Result<Value, Box<dyn std::error::Error>> {
    assert_eq!(response["result"]["isError"], false, "{response}");
    Ok(serde_json::from_str(
        response["result"]["content"][0]["text"]
            .as_str()
            .ok_or("tool text missing")?,
    )?)
}

#[test]
fn manager_planning_stdio_reads_resolves_and_recovers_one_unsent_answer() -> TestResult {
    let fixture = Fixture::new()?;
    let reference = question(&fixture)?;
    let arguments = resolve_arguments(&fixture, &reference)?;
    let before = fixture.store.load(&fixture.id)?;
    let responses = exchange(
        &fixture,
        PLANNING_MODE,
        vec![
            json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
            call(
                3,
                "manager_read",
                json!({"view":"message","message_id":QUESTION}),
            ),
            call(4, "manager_resolve", arguments.clone()),
            call(
                5,
                "manager_read",
                json!({"view":"message","message_id":"planning-answer"}),
            ),
        ],
    )?;
    assert_eq!(responses.len(), 5);
    assert_eq!(
        responses[0]["result"]["serverInfo"]["name"],
        "muxdock-manager-planning"
    );
    let tools = responses[1]["result"]["tools"]
        .as_array()
        .ok_or("tool list missing")?;
    assert_eq!(tools.len(), 4);
    assert!(tools.iter().any(|tool| tool["name"] == "manager_read"));
    assert!(tools.iter().any(|tool| tool["name"] == "manager_resolve"));
    assert!(tools.iter().any(|tool| tool["name"] == "manager_plan"));
    assert!(tools.iter().any(|tool| tool["name"] == "manager_request"));
    assert_eq!(
        tool_data(&responses[2])?["data"]["body"],
        "应保留哪一版要求？\n"
    );
    let result = tool_data(&responses[3])?;
    assert_eq!(result["historical"], false);
    assert_eq!(result["delivery_attempted"], false);
    assert_eq!(tool_data(&responses[4])?["data"]["body"], ANSWER);
    let saved = fixture.store.load(&fixture.id)?;
    assert_eq!(saved.ledger().revision(), before.ledger().revision() + 1);
    assert_eq!(saved.ledger().runs(), before.ledger().runs());
    assert_eq!(saved.ledger().tasks(), before.ledger().tasks());
    let answer_record = &saved.ledger().messages().messages()[&MessageId("planning-answer".into())];
    assert_eq!(answer_record.draft.body, ANSWER);
    assert_eq!(answer_record.draft.attribution, reference.attribution);
    assert!(!answer_record.received);
    assert_eq!(answer_record.processing, MessageProcessing::Pending);
    assert!(matches!(
        saved.ledger().messages().messages()[&MessageId(QUESTION.into())].processing,
        MessageProcessing::Resolved { .. }
    ));
    let after = registry_snapshot(fixture.store.root())?;
    let replay = exchange(
        &fixture,
        PLANNING_MODE,
        vec![call(2, "manager_resolve", arguments)],
    )?;
    assert_eq!(tool_data(&replay[1])?["historical"], true);
    assert_eq!(registry_snapshot(fixture.store.root())?, after);
    assert_eq!(fixture.store.load(&fixture.id)?, saved);
    Ok(())
}

#[test]
fn manager_planning_stdio_read_mode_rejects_resolve_without_side_effects() -> TestResult {
    let fixture = Fixture::new()?;
    let reference = question(&fixture)?;
    let arguments = resolve_arguments(&fixture, &reference)?;
    let before = registry_snapshot(fixture.store.root())?;
    let responses = exchange(&fixture, MODE, vec![call(2, "manager_resolve", arguments)])?;
    assert_eq!(responses[1]["error"]["code"], -32602);
    assert_eq!(responses[1]["error"]["message"], "Unknown tool");
    assert_eq!(registry_snapshot(fixture.store.root())?, before);
    Ok(())
}

#[test]
fn manager_planning_stdio_new_processing_id_cannot_repeat_answer() -> TestResult {
    let fixture = Fixture::new()?;
    let reference = question(&fixture)?;
    let mut arguments = resolve_arguments(&fixture, &reference)?;
    let first = exchange(
        &fixture,
        PLANNING_MODE,
        vec![call(2, "manager_resolve", arguments.clone())],
    )?;
    let _ = tool_data(&first[1])?;
    let before = registry_snapshot(fixture.store.root())?;
    arguments["processing_id"] = json!("different-process");
    arguments["answers"][0]["reply_id"] = json!("duplicate-answer");
    arguments["expected_ledger_revision"] =
        json!(fixture.store.load(&fixture.id)?.ledger().revision());
    let rejected = exchange(
        &fixture,
        PLANNING_MODE,
        vec![call(2, "manager_resolve", arguments)],
    )?;
    assert_eq!(rejected[1]["result"]["isError"], true);
    assert_eq!(registry_snapshot(fixture.store.root())?, before);
    Ok(())
}

#[test]
fn manager_planning_stdio_invalid_mode_never_starts_gui_or_creates_storage() -> TestResult {
    let fixture = Fixture::new()?;
    let before = registry_snapshot(fixture.store.root())?;
    let mut valid = fixture.arguments();
    valid[0] = PLANNING_MODE.into();
    let mut cases = vec![
        vec![PLANNING_MODE.into()],
        vec!["--manager-planning-mcp=true".into()],
    ];
    for extra in [
        MODE,
        PLANNING_MODE,
        "--computer-use-mcp",
        "--manager-session-probe",
    ] {
        let mut args = valid.clone();
        args.push(extra.into());
        cases.push(args);
    }
    let missing = fixture.temporary.path().join("missing planning registry");
    let mut missing_args = valid;
    missing_args[2] = missing.as_os_str().into();
    cases.push(missing_args);
    for (index, args) in cases.iter().enumerate() {
        let captured = run_case(fixture.temporary.path(), args, &[])?;
        assert_eq!(
            captured.status.code(),
            Some(2),
            "invalid planning CLI case {index}"
        );
        assert!(captured.stdout.is_empty());
        assert!(String::from_utf8_lossy(&captured.stderr).contains("[manager-mcp]"));
        assert!(!missing.exists());
        assert_eq!(registry_snapshot(fixture.store.root())?, before);
    }
    Ok(())
}

#[path = "plan.rs"]
mod plans;

#[path = "request.rs"]
mod requests;

#[path = "actor.rs"]
mod actor;
