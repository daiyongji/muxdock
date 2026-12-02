//! Explicit planning scope; fixture registries and in-memory stdio only.
use super::*;
use muxdock_core::manager::{Change, DecisionRequest, EventId, OperationId, TaskId, TaskSpec};
use muxdock_core::manager_messages::{
    MessageAttribution, MessageDirection, MessageDraft, MessageEvent, MessageId, MessageKind,
    MessageProcessing,
};
use muxdock_core::manager_workspace::{ManagerWorkspace, WorkspaceChange};
use muxdock_core::project_catalog::{
    CATALOG_VERSION, CatalogSource, ProjectCatalog, ProjectSpec, ProjectTargetSpec,
};

const ANSWER: &str = "  answer with exact whitespace\r\n\t中文\n";
struct PlanningFixture {
    base: Fixture,
    decisions: PlanningTools,
    arguments: Value,
}
impl PlanningFixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let base = Fixture::new()?;
        let saved = seed_question(&base)?;
        let question =
            saved.ledger().messages().messages()[&MessageId("question".into())].reference();
        let arguments = json!({
            "expected_configuration_revision":saved.revision(),
            "expected_ledger_revision":saved.ledger().revision(),
            "processing_id":"planning-process-1",
            "messages":[question],
            "answers":[{"question_id":"question","reply_id":"answer","body":ANSWER}]
        });
        let decisions = PlanningTools {
            decisions: ManagerDecisions::new(&base.store, base.id.clone())?,
            plans: ManagerPlanning::new(&base.store, base.id.clone())?,
            requests: ManagerRequests::new(&base.store, base.id.clone())?,
        };
        Ok(Self {
            base,
            decisions,
            arguments,
        })
    }
    fn snapshot(&self) -> Result<ManagerWorkspace, Box<dyn std::error::Error>> {
        Ok(self.base.store.load(&self.base.id)?)
    }
    fn fingerprint(&self) -> io::Result<(Vec<u8>, std::time::SystemTime)> {
        let file = self.base.file(&self.base.id);
        Ok((fs::read(&file)?, fs::metadata(file)?.modified()?))
    }
    fn exchange(&self, messages: &[Value]) -> Result<Vec<Value>, Box<dyn std::error::Error>> {
        let mut output = Vec::new();
        serve_scoped(
            &self.base.reader,
            Some(&self.decisions),
            Cursor::new(frames(messages)?),
            &mut output,
        )?;
        responses(&output)
    }
}
fn seed_question(f: &Fixture) -> Result<ManagerWorkspace, Box<dyn std::error::Error>> {
    let project = f.directory.path().join("project");
    fs::create_dir(&project)?;
    let catalog = ProjectCatalog {
        version: CATALOG_VERSION,
        source: CatalogSource::V2,
        ssh_hosts: vec![],
        projects: vec![ProjectSpec {
            id: "project".into(),
            name: "fixture".into(),
            target: ProjectTargetSpec::Local,
            path: project.to_str().ok_or("fixture path not UTF-8")?.into(),
        }],
    };
    let linked = f.store.revise(
        &f.id,
        0,
        &[WorkspaceChange::LinkProject {
            project_id: "project".into(),
            agent: None,
        }],
        &catalog,
    )?;
    f.store.transact(
        &f.id,
        linked.revision(),
        DecisionRequest {
            source_event: EventId("fixture-question".into()),
            operation_id: OperationId("fixture-question".into()),
            expected_revision: linked.ledger().revision(),
            rationale: "fixture inbox only".into(),
            changes: vec![
                Change::CreateTask {
                    id: TaskId("task".into()),
                    goal_id: None,
                    project_id: "project".into(),
                    spec: TaskSpec {
                        objective: "fixture".into(),
                        scope: "own temporary registry".into(),
                        acceptance: "protocol tests".into(),
                    },
                },
                Change::Message(MessageEvent::Append(MessageDraft {
                    id: MessageId("question".into()),
                    attribution: MessageAttribution {
                        task_id: TaskId("task".into()),
                        task_revision: 1,
                        run: None,
                    },
                    direction: MessageDirection::Inbox,
                    kind: MessageKind::Question,
                    body: "  original question\n".into(),
                })),
            ],
        },
    )?;
    Ok(f.store.load(&f.id)?)
}
fn frames(messages: &[Value]) -> serde_json::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    for message in messages {
        line(&mut bytes, message)?;
    }
    Ok(bytes)
}
fn resolve(id: i64, arguments: Value) -> Value {
    let mut params = json!({"name":RESOLVE_TOOL_NAME});
    params["arguments"] = arguments;
    request(id, "tools/call", params)
}
fn result(response: &Value) -> Result<Value, Box<dyn std::error::Error>> {
    assert_eq!(response["result"]["isError"], false);
    Ok(serde_json::from_str(
        response["result"]["content"][0]["text"]
            .as_str()
            .ok_or("tool content missing")?,
    )?)
}
fn ready_call(id: i64, arguments: Value) -> Vec<Value> {
    let mut messages = ready();
    messages.push(resolve(id, arguments));
    messages
}
fn assert_saved_once(f: &PlanningFixture) -> TestResult {
    let saved = f.snapshot()?;
    let ledger = saved.ledger();
    assert!(ledger.runs().is_empty());
    assert_eq!(ledger.messages().messages().len(), 2);
    let question = &ledger.messages().messages()[&MessageId("question".into())];
    assert_eq!(question.draft.body, "  original question\n");
    assert!(matches!(
        question.processing,
        MessageProcessing::Resolved { .. }
    ));
    let answer = &ledger.messages().messages()[&MessageId("answer".into())];
    assert_eq!(answer.draft.body, ANSWER);
    assert_eq!(answer.draft.direction, MessageDirection::Outbox);
    assert!(!answer.received);
    assert_eq!(answer.processing, MessageProcessing::Pending);
    assert_eq!(answer.draft.attribution, question.draft.attribution);
    Ok(())
}

#[test]
fn manager_resolve_mcp_mode_controls_advertisement_and_initialization_description() -> TestResult {
    let f = PlanningFixture::new()?;
    let before = f.fingerprint()?;
    let mut input = ready();
    input.push(request(2, "tools/list", json!({})));
    let read = f.base.exchange(&input)?;
    let planning = f.exchange(&input)?;
    assert_eq!(
        read[0]["result"]["serverInfo"]["name"],
        "muxdock-manager-read"
    );
    assert_eq!(
        planning[0]["result"]["serverInfo"]["name"],
        "muxdock-manager-planning"
    );
    assert!(
        planning[0]["result"]["instructions"]
            .as_str()
            .ok_or("instructions missing")?
            .contains("outbox")
    );
    assert_eq!(
        read[1]["result"]["tools"]
            .as_array()
            .ok_or("tools missing")?
            .len(),
        1
    );
    let tools = planning[1]["result"]["tools"]
        .as_array()
        .ok_or("tools missing")?;
    assert_eq!(tools.len(), 4);
    assert_eq!(tools[0]["name"], TOOL_NAME);
    assert_eq!(tools[1]["name"], RESOLVE_TOOL_NAME);
    assert_eq!(
        tools[1]["annotations"],
        json!({"readOnlyHint":false,"destructiveHint":true,"idempotentHint":true,"openWorldHint":false})
    );
    let denied = f.base.exchange(&ready_call(3, f.arguments.clone()))?;
    assert_eq!(denied[1]["error"]["message"], "Unknown tool");
    assert_eq!(f.fingerprint()?, before);
    Ok(())
}

#[test]
fn manager_resolve_mcp_commits_once_and_reopens_same_processing_without_delivery() -> TestResult {
    let f = PlanningFixture::new()?;
    let other_before = fs::read(f.base.file(&f.base.other_id))?;
    let first = f.exchange(&ready_call(2, f.arguments.clone()))?;
    let first = result(&first[1])?;
    assert_eq!(first["historical"], false);
    assert_eq!(first["disposition"], "saved");
    assert_eq!(first["delivery_attempted"], false);
    assert_eq!(first["processing_id"], "planning-process-1");
    assert_saved_once(&f)?;
    let saved = f.fingerprint()?;
    let reopened = PlanningTools {
        decisions: ManagerDecisions::new(&f.base.store, f.base.id.clone())?,
        plans: ManagerPlanning::new(&f.base.store, f.base.id.clone())?,
        requests: ManagerRequests::new(&f.base.store, f.base.id.clone())?,
    };
    let mut output = Vec::new();
    serve_scoped(
        &f.base.reader,
        Some(&reopened),
        Cursor::new(frames(&ready_call(99, f.arguments.clone()))?),
        &mut output,
    )?;
    let second = result(&responses(&output)?[1])?;
    assert_eq!(second["historical"], true);
    for field in [
        "ledger_revision",
        "processing_id",
        "resolved",
        "queued_answers",
        "disposition",
        "delivery_attempted",
    ] {
        assert_eq!(second[field], first[field]);
    }
    assert_eq!(f.fingerprint()?, saved);
    assert_saved_once(&f)?;
    assert_eq!(fs::read(f.base.file(&f.base.other_id))?, other_before);
    let mut input = ready();
    input.push(call(2, json!({"view":"overview"})));
    let overview = result(&f.exchange(&input)?[1])?;
    assert_eq!(overview["snapshot_only"], true);
    assert_eq!(overview["data"]["pending_inbox"], 0);
    assert_eq!(overview["data"]["unreceived_outbox"], 1);
    Ok(())
}

#[test]
fn manager_resolve_mcp_rejects_scope_effects_and_unknown_fields_at_every_layer() -> TestResult {
    let f = PlanningFixture::new()?;
    let before = f.fingerprint()?;
    let mut cases = Vec::new();
    for field in [
        "manager_id",
        "root",
        "changes",
        "evidence",
        "origin",
        "native_input",
    ] {
        let mut args = f.arguments.clone();
        args[field] = json!("private-forbidden-value");
        cases.push(args);
    }
    for layer in ["message", "attribution", "run", "answer"] {
        let mut args = f.arguments.clone();
        match layer {
            "message" => args["messages"][0]["evidence"] = json!("private-forbidden-value"),
            "attribution" => {
                args["messages"][0]["attribution"]["origin"] = json!("private-forbidden-value");
            }
            "run" => {
                args["messages"][0]["attribution"]["run"] = json!({"run_id":"none","task_revision":1,"launch_id":"none","generation":"private-forbidden-value"});
            }
            _ => args["answers"][0]["send"] = json!("private-forbidden-value"),
        }
        cases.push(args);
    }
    let mut input = ready();
    for (index, arguments) in cases.into_iter().enumerate() {
        input.push(resolve(i64::try_from(index)? + 2, arguments));
    }
    let output = f.exchange(&input)?;
    for response in &output[1..] {
        assert_eq!(response["error"]["code"], -32602);
    }
    assert!(!serde_json::to_string(&output)?.contains("private-forbidden-value"));
    assert_eq!(f.fingerprint()?, before);
    Ok(())
}

#[test]
fn manager_resolve_mcp_notifications_and_uninitialized_calls_never_process_inbox() -> TestResult {
    let f = PlanningFixture::new()?;
    let before = f.fingerprint()?;
    let mut notification = resolve(77, f.arguments.clone());
    notification
        .as_object_mut()
        .ok_or("request not object")?
        .remove("id");
    let output = f.exchange(&[
        resolve(2, f.arguments.clone()),
        initialize(1, LATEST_PROTOCOL),
        resolve(3, f.arguments.clone()),
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
        notification,
        request(
            Value::Null,
            "tools/call",
            json!({"name":RESOLVE_TOOL_NAME,"arguments":f.arguments}),
        ),
        request(4, "ping", json!({})),
    ])?;
    assert_eq!(output.len(), 5);
    assert_eq!(output[0]["error"]["code"], -32002);
    assert_eq!(output[2]["error"]["code"], -32002);
    assert_eq!(output[3]["error"]["code"], -32600);
    assert_eq!(output[4]["result"], json!({}));
    assert_eq!(f.fingerprint()?, before);
    Ok(())
}

#[test]
fn manager_resolve_mcp_safe_errors_keep_stale_conflicting_and_corrupt_state_unchanged() -> TestResult
{
    let f = PlanningFixture::new()?;
    let before = f.fingerprint()?;
    for field in [
        "expected_configuration_revision",
        "expected_ledger_revision",
    ] {
        let mut args = f.arguments.clone();
        args[field] = json!(0);
        let output = f.exchange(&ready_call(2, args))?;
        assert_eq!(output[1]["result"]["isError"], true);
        let expected = if field == "expected_configuration_revision" {
            "stale_configuration"
        } else {
            "stale_ledger"
        };
        assert_eq!(
            output[1]["result"]["content"][0]["text"],
            json!({"error":expected}).to_string()
        );
        assert_eq!(f.fingerprint()?, before);
    }
    f.exchange(&ready_call(2, f.arguments.clone()))?;
    let saved = f.fingerprint()?;
    let snapshot = f.snapshot()?;
    let mut conflict = f.arguments.clone();
    conflict["processing_id"] = json!("different-process");
    conflict["expected_ledger_revision"] = json!(snapshot.ledger().revision());
    let output = f.exchange(&ready_call(3, conflict))?;
    assert_eq!(output[1]["result"]["isError"], true);
    assert_eq!(f.fingerprint()?, saved);
    fs::write(f.base.file(&f.base.id), b"{private-storage-secret")?;
    let output = f.exchange(&ready_call(4, f.arguments.clone()))?;
    assert_eq!(
        output[1]["result"]["content"][0]["text"],
        "{\"error\":\"unavailable\"}"
    );
    let text = serde_json::to_string(&output)?;
    assert!(!text.contains("private-storage-secret") && !text.contains("planning-process-1"));
    assert_eq!(
        fs::read(f.base.file(&f.base.id))?,
        b"{private-storage-secret"
    );
    Ok(())
}

#[test]
fn manager_resolve_mcp_schema_has_strict_objects_and_no_generic_effects() -> TestResult {
    let schema = resolve_schema();
    let message = &schema["properties"]["messages"]["items"];
    let attribution = &message["properties"]["attribution"];
    let run = &attribution["properties"]["run"]["anyOf"][0];
    let answer = &schema["properties"]["answers"]["items"];
    for object in [&schema, message, attribution, run, answer] {
        assert_eq!(object["type"], "object");
        assert_eq!(object["additionalProperties"], false);
        let properties = object["properties"]
            .as_object()
            .ok_or("properties missing")?;
        for field in [
            "manager_id",
            "root",
            "changes",
            "evidence",
            "origin",
            "native_input",
        ] {
            assert!(!properties.contains_key(field));
        }
    }
    assert_eq!(schema["properties"]["messages"]["maxItems"], 16);
    assert_eq!(schema["properties"]["answers"]["maxItems"], 16);
    assert_eq!(schema["properties"]["processing_id"]["maxLength"], 128);
    assert_eq!(answer["properties"]["reply_id"]["maxLength"], 256);
    assert_eq!(
        answer["properties"]["reply_id"]["not"]["pattern"],
        "^(run-receipt-notification:|manager-request-message:)"
    );
    assert!(serde_json::from_value::<ResolveRequest>(json!({})).is_err());
    Ok(())
}

#[derive(Clone, Copy)]
enum ResponseFailure {
    PartialWrite,
    Flush,
}
struct FailingResponse {
    failure: ResponseFailure,
    flushed: usize,
    partial: bool,
    bytes: Vec<u8>,
}
impl Write for FailingResponse {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.flushed > 0 && matches!(self.failure, ResponseFailure::PartialWrite) {
            if self.partial {
                return Err(io::Error::other("fixture response write failed"));
            }
            self.partial = true;
            let count = bytes.len().min(3);
            self.bytes.extend_from_slice(&bytes[..count]);
            return Ok(count);
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        if self.flushed > 0 && matches!(self.failure, ResponseFailure::Flush) {
            return Err(io::Error::other("fixture response flush failed"));
        }
        self.flushed += 1;
        Ok(())
    }
}

#[test]
fn manager_resolve_mcp_response_failure_after_commit_recovers_without_duplicate_processing()
-> TestResult {
    for failure in [ResponseFailure::PartialWrite, ResponseFailure::Flush] {
        let f = PlanningFixture::new()?;
        let mut output = FailingResponse {
            failure,
            flushed: 0,
            partial: false,
            bytes: vec![],
        };
        let mut input = ready_call(2, f.arguments.clone());
        input.push(request(3, "ping", json!({})));
        assert!(
            serve_scoped(
                &f.base.reader,
                Some(&f.decisions),
                Cursor::new(frames(&input)?),
                &mut output
            )
            .is_err()
        );
        assert_eq!(output.flushed, 1);
        assert_saved_once(&f)?;
        let saved = f.fingerprint()?;
        let reopened = PlanningTools {
            decisions: ManagerDecisions::new(&f.base.store, f.base.id.clone())?,
            plans: ManagerPlanning::new(&f.base.store, f.base.id.clone())?,
            requests: ManagerRequests::new(&f.base.store, f.base.id.clone())?,
        };
        let mut recovered = Vec::new();
        serve_scoped(
            &f.base.reader,
            Some(&reopened),
            Cursor::new(frames(&ready_call(92, f.arguments.clone()))?),
            &mut recovered,
        )?;
        let recovered = responses(&recovered)?;
        let result = result(&recovered[1])?;
        assert_eq!(result["historical"], true);
        assert_eq!(result["delivery_attempted"], false);
        assert_eq!(f.fingerprint()?, saved);
        assert_saved_once(&f)?;
    }
    Ok(())
}

#[path = "manager_plan_mcp_tests.rs"]
mod plans;

#[path = "manager_request_mcp_tests.rs"]
mod requests;
