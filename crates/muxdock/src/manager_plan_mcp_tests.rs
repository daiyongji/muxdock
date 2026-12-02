//! Goal/task planning through the actual bounded MCP request path.
use super::*;

fn plan(id: i64, arguments: Value) -> Value {
    let mut params = json!({"name":PLAN_TOOL_NAME});
    params["arguments"] = arguments;
    request(id, "tools/call", params)
}

fn arguments(
    f: &PlanningFixture,
    identity: &str,
    operations: Value,
) -> Result<Value, Box<dyn std::error::Error>> {
    let saved = f.snapshot()?;
    let mut args = json!({
        "planning_id":identity,
        "expected_configuration_revision":saved.revision(),
        "expected_ledger_revision":saved.ledger().revision(),
    });
    args["operations"] = operations;
    Ok(args)
}

fn goal(id: &str) -> Value {
    json!({"kind":"create_goal","goal_id":id,"objective":"  exact goal 中文\n","acceptance":"tests"})
}

fn spec(objective: &str) -> Value {
    json!({"objective":objective,"scope":"original scope","acceptance":"saved plan only"})
}

fn exchange(f: &PlanningFixture, args: Value) -> Result<Value, Box<dyn std::error::Error>> {
    let mut input = ready();
    input.push(plan(2, args));
    let responses = f.exchange(&input)?;
    result(&responses[1])
}

#[test]
fn manager_plan_mcp_saves_four_operations_and_returns_original_result_after_later_revision()
-> TestResult {
    let f = PlanningFixture::new()?;
    let before = f.snapshot()?;
    let other_before = fs::read(f.base.file(&f.base.other_id))?;
    let mut args = arguments(
        &f,
        "plan-once",
        json!([
            goal("new-goal"),
            {"kind":"create_task","task_id":"new-task","goal_id":"new-goal","project_id":"project","spec":spec("  new task🙂\n")},
            {"kind":"revise_task","task_id":"task","expected_task_revision":1,"spec":spec("revised task")},
            {"kind":"revise_task_dependencies","task_id":"new-task","expected_task_revision":1,"dependencies":[{"kind":"accepted_task_revision","task_id":"task","task_revision":2}]}
        ]),
    )?;
    args["messages"] = f.arguments["messages"].clone();
    args["answers"] = f.arguments["answers"].clone();
    let first = exchange(&f, args.clone())?;
    assert_eq!(first["historical"], false);
    assert_eq!(first["delivery_attempted"], false);
    assert_eq!(first["disposition"], "saved");
    assert_eq!(first["operations"][1]["task_revision"], 1);
    assert_eq!(first["operations"][2]["task_revision"], 2);
    assert_eq!(first["operations"][3]["task_revision"], 2);
    let saved = f.snapshot()?;
    assert_eq!(saved.ledger().revision(), before.ledger().revision() + 1);
    assert_eq!(saved.ledger().runs(), before.ledger().runs());
    assert_eq!(
        saved.ledger().tasks()[&TaskId("new-task".into())].revisions[0].objective,
        "  new task🙂\n"
    );
    assert_eq!(
        saved.ledger().messages().messages()[&MessageId("answer".into())]
            .draft
            .body,
        ANSWER
    );
    let later = arguments(
        &f,
        "later-plan",
        json!([
            {"kind":"revise_task","task_id":"task","expected_task_revision":2,"spec":spec("later revision")}
        ]),
    )?;
    exchange(&f, later)?;
    let after = f.fingerprint()?;
    let mut historical = exchange(&f, args)?;
    assert_eq!(historical["historical"], true);
    historical["historical"] = json!(false);
    assert_eq!(historical, first);
    assert_eq!(
        f.snapshot()?.ledger().tasks()[&TaskId("task".into())]
            .revisions
            .len(),
        3
    );
    assert_eq!(f.fingerprint()?, after);
    assert_eq!(fs::read(f.base.file(&f.base.other_id))?, other_before);
    Ok(())
}

#[test]
fn manager_plan_mcp_read_scope_and_notifications_cannot_plan() -> TestResult {
    let f = PlanningFixture::new()?;
    let args = arguments(&f, "read-denied", json!([goal("not-created")]))?;
    let before = f.fingerprint()?;
    let mut input = ready();
    input.push(plan(2, args.clone()));
    let denied = f.base.exchange(&input)?;
    assert_eq!(denied[1]["error"]["message"], "Unknown tool");
    let mut notification = plan(3, args.clone());
    notification
        .as_object_mut()
        .ok_or("request missing")?
        .remove("id");
    let mut input = vec![plan(40, args)];
    input.extend(ready());
    input.push(notification);
    input.push(request(4, "tools/list", json!({})));
    let responses = f.exchange(&input)?;
    assert_eq!(responses[0]["error"]["code"], -32002);
    assert_eq!(responses.len(), 3);
    let advertised = responses[2]["result"]["tools"].as_array().ok_or("tools")?;
    let tool = advertised
        .iter()
        .find(|tool| tool["name"] == PLAN_TOOL_NAME)
        .ok_or("plan not advertised")?;
    assert_eq!(tool["annotations"]["readOnlyHint"], false);
    assert_eq!(tool["annotations"]["idempotentHint"], true);
    assert_eq!(f.fingerprint()?, before);
    Ok(())
}

#[test]
fn manager_plan_mcp_rejects_non_plan_operations_and_unknown_nested_fields() -> TestResult {
    let f = PlanningFixture::new()?;
    let base = arguments(
        &f,
        "strict-plan",
        json!([
            {"kind":"create_task","task_id":"new-task","project_id":"project","spec":spec("new task")},
            {"kind":"revise_task_dependencies","task_id":"task","expected_task_revision":1,"dependencies":[{"kind":"accepted_task_revision","task_id":"new-task","task_revision":1}]}
        ]),
    )?;
    let before = f.fingerprint()?;
    let mut input = ready();
    let mut cases = Vec::new();
    for kind in [
        "prepare_run",
        "send",
        "accept_task",
        "cancel",
        "retire",
        "link_project",
        "set_native_launch_budget",
    ] {
        let mut args = base.clone();
        args["operations"][0]["kind"] = json!(kind);
        cases.push(args);
    }
    for pointer in [
        "",
        "/operations/0",
        "/operations/0/spec",
        "/operations/1/dependencies/0",
    ] {
        let mut args = base.clone();
        args.pointer_mut(pointer).ok_or("missing object")?["evidence"] =
            json!("private-path-token");
        cases.push(args);
    }
    for field in ["manager_id", "root", "session_id", "source_event"] {
        let mut args = base.clone();
        args[field] = json!("private-path-token");
        cases.push(args);
    }
    for (index, args) in cases.into_iter().enumerate() {
        input.push(plan(i64::try_from(index)? + 2, args));
    }
    let responses = f.exchange(&input)?;
    assert!(
        responses[1..]
            .iter()
            .all(|value| value["error"]["code"] == -32602)
    );
    assert!(!serde_json::to_string(&responses)?.contains("private-path-token"));
    assert_eq!(f.fingerprint()?, before);
    let schema = plan_schema();
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(schema["properties"]["operations"]["maxItems"], 16);
    assert_eq!(schema["properties"]["messages"]["minItems"], 0);
    let variants = schema["properties"]["operations"]["items"]["oneOf"]
        .as_array()
        .ok_or("variants")?;
    assert_eq!(variants.len(), 4);
    assert!(
        variants
            .iter()
            .all(|variant| variant["additionalProperties"] == false)
    );
    assert_eq!(
        variants[1]["properties"]["spec"]["additionalProperties"],
        false
    );
    assert_eq!(
        variants[3]["properties"]["dependencies"]["items"]["additionalProperties"],
        false
    );
    Ok(())
}

#[test]
fn manager_plan_mcp_new_id_cannot_repeat_inbox_resolution_with_a_new_goal_or_reply() -> TestResult {
    let f = PlanningFixture::new()?;
    let mut first = arguments(&f, "resolve-once", json!([goal("first-goal")]))?;
    first["messages"] = f.arguments["messages"].clone();
    first["answers"] = f.arguments["answers"].clone();
    exchange(&f, first)?;
    let before = f.fingerprint()?;
    let mut duplicate = arguments(&f, "different-plan", json!([goal("smuggled-goal")]))?;
    duplicate["messages"] = f.arguments["messages"].clone();
    duplicate["answers"] = f.arguments["answers"].clone();
    duplicate["answers"][0]["reply_id"] = json!("smuggled-reply");
    let mut input = ready();
    input.push(plan(2, duplicate));
    let responses = f.exchange(&input)?;
    assert_eq!(responses[1]["result"]["isError"], true);
    assert_eq!(f.fingerprint()?, before);
    Ok(())
}

#[test]
fn manager_plan_mcp_lost_output_stops_connection_and_recovers_original_plan() -> TestResult {
    for failure in [ResponseFailure::PartialWrite, ResponseFailure::Flush] {
        let f = PlanningFixture::new()?;
        let args = arguments(&f, "output-recovery", json!([goal("committed-goal")]))?;
        let mut later = args.clone();
        later["planning_id"] = json!("must-not-run");
        later["expected_ledger_revision"] = json!(f.snapshot()?.ledger().revision() + 1);
        later["operations"] = json!([goal("must-not-exist")]);
        let mut input = ready();
        input.push(plan(2, args.clone()));
        input.push(plan(3, later));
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
        assert_eq!(f.snapshot()?.ledger().goals().len(), 1);
        let before = f.fingerprint()?;
        let recovered = exchange(&f, args)?;
        assert_eq!(recovered["historical"], true);
        assert_eq!(recovered["delivery_attempted"], false);
        assert_eq!(f.fingerprint()?, before);
    }
    Ok(())
}

#[test]
fn manager_plan_mcp_errors_do_not_echo_source_text_or_storage_path() -> TestResult {
    let f = PlanningFixture::new()?;
    let mut args = arguments(&f, "private-planning-token", json!([goal("private-goal")]))?;
    args["expected_configuration_revision"] = json!(999);
    let mut input = ready();
    input.push(plan(2, args.clone()));
    let before = f.fingerprint()?;
    let responses = f.exchange(&input)?;
    assert_eq!(
        responses[1]["result"]["content"][0]["text"],
        "{\"error\":\"stale_configuration\"}"
    );
    assert_eq!(f.fingerprint()?, before);
    fs::write(f.base.file(&f.base.id), b"{private-storage-content")?;
    let responses = f.exchange(&input)?;
    let encoded = serde_json::to_string(&responses)?;
    for private in [
        "private-planning-token",
        "private-storage-content",
        "private-goal",
    ] {
        assert!(!encoded.contains(private));
    }
    assert_eq!(
        responses[1]["result"]["content"][0]["text"],
        "{\"error\":\"unavailable\"}"
    );
    Ok(())
}
