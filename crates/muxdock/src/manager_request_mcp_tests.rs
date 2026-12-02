//! Outbox intent admission and recovery through bounded MCP transport.
use super::*;

const FOLLOW_UP_BODY: &str = "  follow-up 中文🙂\r\n\tkeep original whitespace\n";

fn outbox(id: i64, arguments: Value) -> Value {
    let mut params = json!({"name":REQUEST_TOOL_NAME});
    params["arguments"] = arguments;
    request(id, "tools/call", params)
}

fn arguments(f: &PlanningFixture, request_id: &str) -> Result<Value, Box<dyn std::error::Error>> {
    let saved = f.snapshot()?;
    Ok(json!({
        "request_id":request_id,
        "expected_configuration_revision":saved.revision(),
        "expected_ledger_revision":saved.ledger().revision(),
        "message":{"kind":"follow_up","task_id":"task","task_revision":1,
            "previous":f.arguments["messages"][0],"body":FOLLOW_UP_BODY}
    }))
}

fn ready_request(args: Value) -> Vec<Value> {
    let mut messages = ready();
    messages.push(outbox(2, args));
    messages
}

#[test]
fn manager_request_mcp_read_mode_and_notifications_never_create_requests() -> TestResult {
    let f = PlanningFixture::new()?;
    let args = arguments(&f, "permission-request")?;
    let before = f.fingerprint()?;
    let read = f.base.exchange(&ready_request(args.clone()))?;
    assert_eq!(read[1]["error"]["message"], "Unknown tool");
    let mut notification = outbox(5, args.clone());
    notification
        .as_object_mut()
        .ok_or("request object")?
        .remove("id");
    let mut input = vec![outbox(3, args)];
    input.extend(ready());
    input.push(notification);
    input.push(request(4, "tools/list", json!({})));
    let responses = f.exchange(&input)?;
    assert_eq!(responses[0]["error"]["code"], -32002);
    assert_eq!(responses.len(), 3);
    let tools = responses[2]["result"]["tools"].as_array().ok_or("tools")?;
    let tool = tools
        .iter()
        .find(|tool| tool["name"] == REQUEST_TOOL_NAME)
        .ok_or("request tool")?;
    assert_eq!(tool["annotations"]["readOnlyHint"], false);
    assert_eq!(tool["annotations"]["idempotentHint"], true);
    assert_eq!(f.fingerprint()?, before);
    Ok(())
}

#[test]
fn manager_request_mcp_returns_host_message_ref_and_replays_without_processing_inbox() -> TestResult
{
    let f = PlanningFixture::new()?;
    let args = arguments(&f, "stable-request")?;
    let before = f.snapshot()?;
    let first = result(&f.exchange(&ready_request(args.clone()))?[1])?;
    assert_eq!(first["historical"], false);
    assert_eq!(
        first["message"]["id"],
        "manager-request-message:stable-request"
    );
    assert_eq!(first["kind"], "follow_up");
    assert_eq!(first["delivery_attempted"], false);
    let saved = f.snapshot()?;
    assert_eq!(saved.ledger().tasks(), before.ledger().tasks());
    assert_eq!(saved.ledger().runs(), before.ledger().runs());
    let message = &saved.ledger().messages().messages()
        [&MessageId("manager-request-message:stable-request".into())];
    assert_eq!(message.draft.body, FOLLOW_UP_BODY);
    assert!(!message.received);
    assert_eq!(message.processing, MessageProcessing::Pending);
    assert_eq!(saved.ledger().messages().pending_inbox(16).len(), 1);
    let fingerprint = f.fingerprint()?;
    let mut recovered = result(&f.exchange(&ready_request(args))?[1])?;
    assert_eq!(recovered["historical"], true);
    recovered["historical"] = json!(false);
    assert_eq!(recovered, first);
    assert_eq!(f.fingerprint()?, fingerprint);
    Ok(())
}

#[test]
fn manager_request_mcp_output_failure_stops_later_calls_and_recovers_same_message() -> TestResult {
    for failure in [ResponseFailure::PartialWrite, ResponseFailure::Flush] {
        let f = PlanningFixture::new()?;
        let args = arguments(&f, "lost-output")?;
        let mut later = args.clone();
        later["request_id"] = json!("must-not-run");
        later["expected_ledger_revision"] = json!(f.snapshot()?.ledger().revision() + 1);
        let mut input = ready_request(args.clone());
        input.push(outbox(3, later));
        let mut writer = FailingResponse {
            failure,
            flushed: 0,
            partial: false,
            bytes: vec![],
        };
        assert!(
            serve_scoped(
                &f.base.reader,
                Some(&f.decisions),
                Cursor::new(frames(&input)?),
                &mut writer
            )
            .is_err()
        );
        assert_eq!(writer.flushed, 1);
        assert_eq!(f.snapshot()?.ledger().messages().messages().len(), 2);
        let before = f.fingerprint()?;
        let recovered = result(&f.exchange(&ready_request(args))?[1])?;
        assert_eq!(recovered["historical"], true);
        assert_eq!(
            recovered["message"]["id"],
            "manager-request-message:lost-output"
        );
        assert_eq!(recovered["message"]["sequence"], 2);
        assert_eq!(recovered["delivery_attempted"], false);
        assert_eq!(f.fingerprint()?, before);
    }
    Ok(())
}

#[test]
fn manager_request_mcp_schema_and_parser_reject_claimed_authority_and_echo_no_secrets() -> TestResult
{
    let f = PlanningFixture::new()?;
    let base = arguments(&f, "private-request-token")?;
    let mut cases = Vec::new();
    for pointer in [
        "",
        "/message",
        "/message/previous",
        "/message/previous/attribution",
    ] {
        let mut args = base.clone();
        args.pointer_mut(pointer).ok_or("request object")?["evidence"] =
            json!("private-storage-path");
        cases.push(args);
    }
    for field in [
        "message_id",
        "manager_id",
        "root",
        "source_event",
        "worker_acknowledged",
    ] {
        let mut args = base.clone();
        args[field] = json!("private-storage-path");
        cases.push(args);
    }
    let mut args = base.clone();
    args["message"]["kind"] = json!("confirm_stopped");
    cases.push(args);
    let mut args = base;
    args["message"]["run"] = json!({"run_id":"run","task_revision":1,"launch_id":"launch","evidence":"private-storage-path"});
    cases.push(args);
    let before = f.fingerprint()?;
    let mut input = ready();
    for (index, args) in cases.into_iter().enumerate() {
        input.push(outbox(i64::try_from(index)? + 2, args));
    }
    let responses = f.exchange(&input)?;
    assert!(
        responses[1..]
            .iter()
            .all(|value| value["error"]["code"] == -32602)
    );
    let encoded = serde_json::to_string(&responses)?;
    assert!(
        !encoded.contains("private-request-token") && !encoded.contains("private-storage-path")
    );
    assert_eq!(f.fingerprint()?, before);
    let schema = outbox_schema();
    assert_eq!(schema["additionalProperties"], false);
    let variants = schema["properties"]["message"]["oneOf"]
        .as_array()
        .ok_or("variants")?;
    assert_eq!(variants.len(), 2);
    for variant in variants {
        assert_eq!(variant["additionalProperties"], false);
        let fields = variant["properties"].as_object().ok_or("properties")?;
        assert!(!fields.contains_key("message_id") && !fields.contains_key("evidence"));
    }
    assert_eq!(
        variants[1]["properties"]["run"]["additionalProperties"],
        false
    );
    assert_eq!(
        variants[0]["properties"]["previous"]["anyOf"][0]["additionalProperties"],
        false
    );
    Ok(())
}

#[test]
fn manager_request_mcp_fresh_resolve_answers_cannot_preempt_host_request_message_ids() -> TestResult
{
    let f = PlanningFixture::new()?;
    let before = f.fingerprint()?;
    let mut args = f.arguments.clone();
    args["answers"][0]["reply_id"] = json!("manager-request-message:reserved-request");
    let responses = f.exchange(&ready_call(2, args))?;
    assert_eq!(responses[1]["result"]["isError"], true);
    assert_eq!(f.fingerprint()?, before);
    let requested = result(&f.exchange(&ready_request(arguments(&f, "reserved-request")?))?[1])?;
    assert_eq!(
        requested["message"]["id"],
        "manager-request-message:reserved-request"
    );
    assert_eq!(requested["historical"], false);
    Ok(())
}
