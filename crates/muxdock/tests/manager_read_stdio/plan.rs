//! Real stdio planning calls; every child and registry belongs to this fixture.
use super::*;

fn plan_arguments(
    fixture: &Fixture,
    planning_id: &str,
    operations: Value,
) -> Result<Value, Box<dyn std::error::Error>> {
    let saved = fixture.store.load(&fixture.id)?;
    let mut args = json!({
        "planning_id":planning_id,
        "expected_configuration_revision":saved.revision(),
        "expected_ledger_revision":saved.ledger().revision(),
    });
    args["operations"] = operations;
    Ok(args)
}

#[test]
fn manager_plan_stdio_reconnect_recovers_original_task_revision_without_changing_runs() -> TestResult
{
    let fixture = Fixture::new()?;
    let reference = question(&fixture)?;
    let before = fixture.store.load(&fixture.id)?;
    let mut arguments = plan_arguments(
        &fixture,
        "stdio-plan",
        json!([
            {"kind":"create_goal","goal_id":"planned-goal","objective":"planned goal","acceptance":"persisted"},
            {"kind":"create_task","task_id":"planned-task","goal_id":"planned-goal","project_id":"project","spec":{"objective":"  exact planned task 中文🙂\n","scope":"own fixture","acceptance":"no native action"}}
        ]),
    )?;
    arguments["messages"] = json!([reference]);
    arguments["answers"] =
        json!([{"question_id":QUESTION,"reply_id":"planned-answer","body":ANSWER}]);
    let saved_response = exchange(
        &fixture,
        PLANNING_MODE,
        vec![call(2, "manager_plan", arguments.clone())],
    )?;
    let first = tool_data(&saved_response[1])?;
    assert_eq!(first["historical"], false);
    assert_eq!(first["operations"][1]["task_revision"], 1);
    assert_eq!(first["delivery_attempted"], false);
    let saved = fixture.store.load(&fixture.id)?;
    assert_eq!(saved.ledger().runs(), before.ledger().runs());
    assert_eq!(
        saved.ledger().tasks()[&TaskId("planned-task".into())].revisions[0].objective,
        "  exact planned task 中文🙂\n"
    );
    let answer = &saved.ledger().messages().messages()[&MessageId("planned-answer".into())];
    assert!(!answer.received);
    assert_eq!(answer.processing, MessageProcessing::Pending);
    assert_eq!(answer.draft.body, ANSWER);
    let later = plan_arguments(
        &fixture,
        "later-stdio-plan",
        json!([
            {"kind":"revise_task","task_id":"planned-task","expected_task_revision":1,"spec":{"objective":"later revision","scope":"later scope","acceptance":"later checks"}}
        ]),
    )?;
    let later_response = exchange(
        &fixture,
        PLANNING_MODE,
        vec![call(2, "manager_plan", later)],
    )?;
    assert_eq!(
        tool_data(&later_response[1])?["operations"][0]["task_revision"],
        2
    );
    let committed = registry_snapshot(fixture.store.root())?;
    let replay = exchange(
        &fixture,
        PLANNING_MODE,
        vec![call(2, "manager_plan", arguments)],
    )?;
    let mut recovered = tool_data(&replay[1])?;
    assert_eq!(recovered["historical"], true);
    recovered["historical"] = json!(false);
    assert_eq!(recovered, first);
    assert_eq!(registry_snapshot(fixture.store.root())?, committed);
    assert_eq!(
        fixture.store.load(&fixture.id)?.ledger().runs(),
        before.ledger().runs()
    );
    Ok(())
}

#[test]
fn manager_plan_stdio_read_mode_and_forbidden_operation_leave_registry_unchanged() -> TestResult {
    let fixture = Fixture::new()?;
    let arguments = plan_arguments(
        &fixture,
        "private-plan-token",
        json!([
            {"kind":"create_goal","goal_id":"private-goal","objective":"private goal text","acceptance":"saved"}
        ]),
    )?;
    let before = registry_snapshot(fixture.store.root())?;
    let readonly = exchange(
        &fixture,
        MODE,
        vec![call(2, "manager_plan", arguments.clone())],
    )?;
    assert_eq!(readonly[1]["error"]["message"], "Unknown tool");
    let mut forbidden = arguments;
    forbidden["operations"][0] = json!({"kind":"prepare_run","input":"private-native-token"});
    let rejected = exchange(
        &fixture,
        PLANNING_MODE,
        vec![call(2, "manager_plan", forbidden)],
    )?;
    assert_eq!(rejected[1]["error"]["code"], -32602);
    let encoded = serde_json::to_string(&rejected)?;
    assert!(!encoded.contains("private-plan-token") && !encoded.contains("private-native-token"));
    assert_eq!(registry_snapshot(fixture.store.root())?, before);
    Ok(())
}

#[test]
fn manager_plan_stdio_duplicate_inbox_under_new_id_rolls_back_goal_and_reply() -> TestResult {
    let fixture = Fixture::new()?;
    let reference = question(&fixture)?;
    let mut arguments = plan_arguments(
        &fixture,
        "first-plan",
        json!([
            {"kind":"create_goal","goal_id":"first-plan-goal","objective":"first goal","acceptance":"saved"}
        ]),
    )?;
    arguments["messages"] = json!([reference]);
    arguments["answers"] =
        json!([{"question_id":QUESTION,"reply_id":"first-plan-answer","body":ANSWER}]);
    let first = exchange(
        &fixture,
        PLANNING_MODE,
        vec![call(2, "manager_plan", arguments.clone())],
    )?;
    tool_data(&first[1])?;
    let before = registry_snapshot(fixture.store.root())?;
    arguments["planning_id"] = json!("second-plan");
    arguments["expected_ledger_revision"] =
        json!(fixture.store.load(&fixture.id)?.ledger().revision());
    arguments["operations"][0]["goal_id"] = json!("must-not-be-created");
    arguments["answers"][0]["reply_id"] = json!("must-not-be-queued");
    let second = exchange(
        &fixture,
        PLANNING_MODE,
        vec![call(2, "manager_plan", arguments)],
    )?;
    assert_eq!(second[1]["result"]["isError"], true);
    assert_eq!(registry_snapshot(fixture.store.root())?, before);
    Ok(())
}
