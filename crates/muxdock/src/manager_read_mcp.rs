//! Fixed-scope Manager MCP over bounded newline-delimited stdio.
//! The default scope is read-only. Explicit planning adds bounded ledger-only
//! goal/task plans, message resolution and outbox requests. Native input, receipt
//! bridging and computer use remain outside this protocol.

use std::collections::BTreeSet;
use std::io::{self, BufRead, Write};

use muxdock_platform::manager_decisions::{ManagerDecisions, ResolveRequest};
use muxdock_platform::manager_planning::{ManagerPlanning, PlanRequest};
use muxdock_platform::manager_read::{ManagerReader, ReadQuery};
use muxdock_platform::manager_requests::{ManagerRequests, OutboxRequest};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

const MAX_INPUT_BYTES: usize = 64 * 1024;
const MAX_SCANNED_BYTES: usize = MAX_INPUT_BYTES * 2 + 1;
const MAX_OUTPUT_BYTES: usize = 2 * 1024 * 1024;
const MAX_REQUESTS: usize = 16_384;
const LATEST_PROTOCOL: &str = "2025-11-25";
const PREVIOUS_PROTOCOL: &str = "2025-06-18";
const TOOL_NAME: &str = "manager_read";
const RESOLVE_TOOL_NAME: &str = "manager_resolve";
const PLAN_TOOL_NAME: &str = "manager_plan";
const REQUEST_TOOL_NAME: &str = "manager_request";

/// Ledger-only capabilities granted together by the explicit CLI mode.
pub struct PlanningTools {
    pub decisions: ManagerDecisions,
    pub plans: ManagerPlanning,
    pub requests: ManagerRequests,
}

#[derive(Default, PartialEq, Eq)]
enum Lifecycle {
    #[default]
    Fresh,
    AwaitInitialized,
    Ready,
}

#[derive(Default)]
struct Protocol {
    lifecycle: Lifecycle,
    request_ids: BTreeSet<[u8; 32]>,
    negotiated: Option<&'static str>,
}

enum Frame {
    Message(Vec<u8>),
    Oversized,
    Incomplete,
    Eof,
}

/// CLI calls this only after constructing the fixed reader in its headless
/// branch. Error details are deliberately absent from stdout and stderr.
#[must_use]
pub fn run(reader: &ManagerReader) -> i32 {
    let input = io::stdin();
    let output = io::stdout();
    if serve(reader, input.lock(), output.lock()).is_ok() {
        0
    } else {
        eprintln!("Manager read MCP transport ended with an error.");
        1
    }
}

/// Only the explicit planning CLI mode provides this fixed ledger scope.
/// It does not bind or wake a native Manager session.
#[must_use]
pub fn run_planning(reader: &ManagerReader, planning: &PlanningTools) -> i32 {
    let input = io::stdin();
    let output = io::stdout();
    if serve_scoped(reader, Some(planning), input.lock(), output.lock()).is_ok() {
        0
    } else {
        eprintln!("Manager planning MCP transport ended with an error.");
        1
    }
}

/// Input retention is capped at 64 KiB, with at most another 64 KiB discarded
/// to find the frame boundary. An unbounded line terminates this connection.
/// This is a byte bound, not a timeout for a stalled stdin or filesystem read.
pub fn serve(reader: &ManagerReader, input: impl BufRead, output: impl Write) -> io::Result<()> {
    serve_scoped(reader, None, input, output)
}

fn serve_scoped(
    reader: &ManagerReader,
    planning: Option<&PlanningTools>,
    mut input: impl BufRead,
    mut output: impl Write,
) -> io::Result<()> {
    let mut protocol = Protocol::default();
    loop {
        let response = match read_frame(&mut input)? {
            Frame::Message(bytes) => protocol.handle(reader, planning, &bytes)?,
            Frame::Oversized => Some(error(None, -32600, "Input frame exceeds limit")),
            Frame::Incomplete => Some(error(None, -32700, "Incomplete input frame")),
            Frame::Eof => return Ok(()),
        };
        if let Some(mut response) = response {
            // The older revision follows JSON-RPC's null ID for parse errors;
            // 2025-11-25 explicitly permits omitting an unreadable response ID.
            if protocol.negotiated == Some(PREVIOUS_PROTOCOL)
                && response.get("error").is_some()
                && response.get("id").is_none()
            {
                response["id"] = Value::Null;
            }
            write_response(&mut output, &response)?;
        }
    }
}

fn read_frame(input: &mut impl BufRead) -> io::Result<Frame> {
    let mut bytes = Vec::new();
    let mut scanned = 0;
    let mut oversized = false;
    loop {
        let available = input.fill_buf()?;
        if available.is_empty() {
            return Ok(if scanned == 0 {
                Frame::Eof
            } else if oversized {
                Frame::Oversized
            } else {
                Frame::Incomplete
            });
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let consumed = newline.map_or(available.len(), |index| index + 1);
        if consumed > MAX_SCANNED_BYTES - scanned {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "input drain limit",
            ));
        }
        scanned += consumed;
        if !oversized {
            let content = newline.unwrap_or(consumed);
            if content > MAX_INPUT_BYTES - bytes.len() {
                oversized = true;
                bytes.clear();
            } else {
                bytes.extend_from_slice(&available[..content]);
            }
        }
        input.consume(consumed);
        if newline.is_some() {
            return Ok(if oversized {
                Frame::Oversized
            } else {
                Frame::Message(bytes)
            });
        }
    }
}

impl Protocol {
    fn handle(
        &mut self,
        reader: &ManagerReader,
        planning: Option<&PlanningTools>,
        bytes: &[u8],
    ) -> io::Result<Option<Value>> {
        let Ok(request) = serde_json::from_slice::<Value>(bytes) else {
            return Ok(Some(error(None, -32700, "Parse error")));
        };
        let Some(object) = request.as_object() else {
            // Batch requests are not supported by either negotiated revision.
            return Ok(Some(error(None, -32600, "Invalid request")));
        };
        if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
            return Ok(Some(error(None, -32600, "Invalid request")));
        }
        let Some(method) = object.get("method").and_then(Value::as_str) else {
            // This server never issues requests. Ignore unsolicited responses.
            if !object.contains_key("method")
                && (object.contains_key("result") || object.contains_key("error"))
            {
                return Ok(None);
            }
            return Ok(Some(error(None, -32600, "Invalid request")));
        };
        let params = object.get("params");
        let Some(id) = object.get("id") else {
            if method == "notifications/initialized"
                && self.lifecycle == Lifecycle::AwaitInitialized
                && empty_params(params)
                && only_keys(object, &["jsonrpc", "method", "params"])
            {
                self.lifecycle = Lifecycle::Ready;
            }
            // Notifications never run a query and never receive a response.
            return Ok(None);
        };
        if !valid_id(id) {
            return Ok(Some(error(None, -32600, "Invalid request ID")));
        }
        if !only_keys(object, &["jsonrpc", "id", "method", "params"])
            || params.is_some_and(|value| !value.is_object())
            || method.is_empty()
        {
            return Ok(Some(error(Some(id), -32600, "Invalid request")));
        }
        let identity: [u8; 32] =
            Sha256::digest(serde_json::to_vec(id).map_err(io::Error::other)?).into();
        if self.request_ids.contains(&identity) {
            return Ok(Some(error(Some(id), -32600, "Request ID already used")));
        }
        if self.request_ids.len() == MAX_REQUESTS {
            return Err(io::Error::other("session request limit"));
        }
        self.request_ids.insert(identity);
        Ok(Some(self.request(reader, planning, id, method, params)))
    }

    fn request(
        &mut self,
        reader: &ManagerReader,
        planning: Option<&PlanningTools>,
        id: &Value,
        method: &str,
        params: Option<&Value>,
    ) -> Value {
        match method {
            "initialize" => self.initialize(id, params, planning.is_some()),
            "ping" if empty_params(params) => ok(id, json!({})),
            "ping" => error(Some(id), -32602, "Invalid params"),
            "tools/list" | "tools/call" if self.lifecycle != Lifecycle::Ready => {
                error(Some(id), -32002, "Server not initialized")
            }
            "tools/list" if empty_params(params) => {
                let mut tools = vec![tool_spec()];
                if planning.is_some() {
                    tools.push(resolve_tool_spec());
                    tools.push(plan_tool_spec());
                    tools.push(outbox_tool_spec());
                }
                ok(id, json!({"tools":tools}))
            }
            "tools/list" => error(Some(id), -32602, "Invalid params"),
            "tools/call" => call_tool(reader, planning, id, params),
            _ => error(Some(id), -32601, "Method not found"),
        }
    }

    fn initialize(&mut self, id: &Value, params: Option<&Value>, planning: bool) -> Value {
        if self.lifecycle != Lifecycle::Fresh {
            return error(Some(id), -32600, "Session already initialized");
        }
        let Some(params) = params.and_then(Value::as_object) else {
            return error(Some(id), -32602, "Invalid initialize params");
        };
        let Some(requested) = params
            .get("protocolVersion")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
        else {
            return error(Some(id), -32602, "Invalid initialize params");
        };
        let client = params.get("clientInfo").and_then(Value::as_object);
        if !only_keys(
            params,
            &["protocolVersion", "capabilities", "clientInfo", "_meta"],
        ) || !params.get("capabilities").is_some_and(Value::is_object)
            || !client.is_some_and(|client| {
                ["name", "version"].into_iter().all(|key| {
                    client
                        .get(key)
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.is_empty())
                })
            })
            || !valid_meta(params)
        {
            return error(Some(id), -32602, "Invalid initialize params");
        }
        let protocol = if requested == PREVIOUS_PROTOCOL {
            PREVIOUS_PROTOCOL
        } else {
            LATEST_PROTOCOL
        };
        self.lifecycle = Lifecycle::AwaitInitialized;
        self.negotiated = Some(protocol);
        let (name, instructions) = if planning {
            (
                "muxdock-manager-planning",
                "One fixed Manager ledger. Read saved snapshots, create goals/tasks, revise task requirements/dependencies, resolve pending messages and save replies, or queue follow-up/cancellation requests in the outbox. No native Manager session identity, input, wake, launch or stopped-activity permission is granted.",
            )
        } else {
            (
                "muxdock-manager-read",
                "Read-only persisted snapshots of one fixed Manager. Reads never acknowledge messages, bridge receipts, wake agents, send input or confirm stopped activity.",
            )
        };
        ok(
            id,
            json!({
                "protocolVersion": protocol,
                "capabilities": {"tools": {}},
                "serverInfo": {"name":name, "version":env!("CARGO_PKG_VERSION")},
                "instructions":instructions
            }),
        )
    }
}

fn call_tool(
    reader: &ManagerReader,
    planning: Option<&PlanningTools>,
    id: &Value,
    params: Option<&Value>,
) -> Value {
    let Some(params) = params.and_then(Value::as_object) else {
        return error(Some(id), -32602, "Invalid tool params");
    };
    if !only_keys(params, &["name", "arguments", "_meta"]) || !valid_meta(params) {
        return error(Some(id), -32602, "Invalid tool params");
    }
    let name = params.get("name").and_then(Value::as_str);
    if name != Some(TOOL_NAME)
        && !(matches!(
            name,
            Some(RESOLVE_TOOL_NAME | PLAN_TOOL_NAME | REQUEST_TOOL_NAME)
        ) && planning.is_some())
    {
        return error(Some(id), -32602, "Unknown tool");
    }
    let Some(arguments) = params.get("arguments").filter(|args| args.is_object()) else {
        return error(Some(id), -32602, "Invalid tool arguments");
    };
    if let Some(planning) = planning {
        if name == Some(RESOLVE_TOOL_NAME) {
            return resolve_tool(&planning.decisions, id, arguments);
        }
        if name == Some(PLAN_TOOL_NAME) {
            return plan_tool(&planning.plans, id, arguments);
        }
        if name == Some(REQUEST_TOOL_NAME) {
            return outbox_tool(&planning.requests, id, arguments);
        }
    }
    let Ok(query) = serde_json::from_value::<ReadQuery>(arguments.clone()) else {
        return error(Some(id), -32602, "Invalid tool arguments");
    };
    match reader.read(query) {
        Ok(view) => serde_json::to_string(&view).map_or_else(
            |_| tool_error(id, "unavailable"),
            |text| {
                ok(
                    id,
                    json!({"content":[{"type":"text","text":text}],"isError":false}),
                )
            },
        ),
        Err(failure) => tool_error(id, failure.code()),
    }
}

fn resolve_tool(planning: &ManagerDecisions, id: &Value, arguments: &Value) -> Value {
    let Ok(request) = serde_json::from_value::<ResolveRequest>(arguments.clone()) else {
        return error(Some(id), -32602, "Invalid tool arguments");
    };
    match planning.resolve(request) {
        Ok(result) => serde_json::to_string(&result).map_or_else(
            |_| tool_error(id, "unavailable"),
            |text| {
                ok(
                    id,
                    json!({"content":[{"type":"text","text":text}],"isError":false}),
                )
            },
        ),
        Err(failure) => tool_error(id, failure.code()),
    }
}

fn plan_tool(plans: &ManagerPlanning, id: &Value, arguments: &Value) -> Value {
    let Ok(request) = serde_json::from_value::<PlanRequest>(arguments.clone()) else {
        return error(Some(id), -32602, "Invalid tool arguments");
    };
    match plans.plan(request) {
        Ok(result) => serde_json::to_string(&result).map_or_else(
            |_| tool_error(id, "unavailable"),
            |text| {
                ok(
                    id,
                    json!({"content":[{"type":"text","text":text}],"isError":false}),
                )
            },
        ),
        Err(failure) => tool_error(id, failure.code()),
    }
}

fn outbox_tool(requests: &ManagerRequests, id: &Value, arguments: &Value) -> Value {
    let Ok(request) = serde_json::from_value::<OutboxRequest>(arguments.clone()) else {
        return error(Some(id), -32602, "Invalid tool arguments");
    };
    match requests.request(request) {
        Ok(result) => serde_json::to_string(&result).map_or_else(
            |_| tool_error(id, "unavailable"),
            |text| {
                ok(
                    id,
                    json!({"content":[{"type":"text","text":text}],"isError":false}),
                )
            },
        ),
        Err(failure) => tool_error(id, failure.code()),
    }
}

fn outbox_tool_spec() -> Value {
    json!({
        "name":REQUEST_TOOL_NAME,
        "title":"Queue Manager follow-up or cancellation request",
        "description":"Save a follow-up message or original-Run cancellation request in the fixed Manager outbox. The host derives its stable message ID. Read the exact saved Task/Run/message references first. Reuse the same request_id after an uncertain response to recover the original MessageRef; a different body or kind under that ID does not create another request. Saving never sends input, interrupts a process, acknowledges a worker, accepts a task, or confirms stopped activity.",
        "inputSchema":outbox_schema(),
        "annotations":{"readOnlyHint":false,"destructiveHint":true,"idempotentHint":true,"openWorldHint":false}
    })
}

fn outbox_schema() -> Value {
    let resolve = resolve_schema();
    let reference = resolve["properties"]["messages"]["items"].clone();
    let run = reference["properties"]["attribution"]["properties"]["run"]["anyOf"][0].clone();
    let id = json!({"type":"string","minLength":1,"maxLength":256,"description":"At most 256 UTF-8 bytes."});
    let body = json!({"type":"string","minLength":1,"maxLength":65536,"description":"Exact nonblank text, at most 64 KiB encoded as UTF-8."});
    let follow = strict_object(
        json!({
            "kind":{"const":"follow_up"},"task_id":id,"task_revision":{"type":"integer","minimum":1},
            "run":{"anyOf":[run,{"type":"null"}]},"previous":{"anyOf":[reference,{"type":"null"}]},"body":body
        }),
        &["kind", "task_id", "task_revision", "body"],
    );
    let cancel = strict_object(
        json!({"kind":{"const":"cancel_request"},"run":run,"body":body}),
        &["kind", "run", "body"],
    );
    strict_object(
        json!({
            "request_id":resolve["properties"]["processing_id"],
            "expected_configuration_revision":{"type":"integer","minimum":0},
            "expected_ledger_revision":{"type":"integer","minimum":0},
            "message":{"oneOf":[follow,cancel]}
        }),
        &[
            "request_id",
            "expected_configuration_revision",
            "expected_ledger_revision",
            "message",
        ],
    )
}

fn plan_tool_spec() -> Value {
    json!({
        "name":PLAN_TOOL_NAME,
        "title":"Save Manager goal and task plan",
        "description":"Atomically create goals/tasks or revise task requirements/dependencies in the fixed Manager ledger. Optionally resolve original inbox messages and save answers in the same transaction. Read current project membership IDs before creating a task. Reuse the same planning_id after an uncertain response to recover the original saved result. This does not prepare Runs, send input, accept work, cancel, retire, change membership/budgets, or launch an Agent.",
        "inputSchema":plan_schema(),
        "annotations":{"readOnlyHint":false,"destructiveHint":true,"idempotentHint":true,"openWorldHint":false}
    })
}

fn plan_schema() -> Value {
    let id = json!({"type":"string","minLength":1,"maxLength":256,"description":"At most 256 UTF-8 bytes."});
    let text = json!({"type":"string","minLength":1,"maxLength":65536,"description":"Nonblank text, at most 64 KiB encoded as UTF-8; stored exactly."});
    let revision = json!({"type":"integer","minimum":1});
    let spec = strict_object(
        json!({"objective":text,"scope":text,"acceptance":text}),
        &["objective", "scope", "acceptance"],
    );
    let dependency = strict_object(
        json!({"kind":{"const":"accepted_task_revision"},"task_id":id,"task_revision":revision}),
        &["kind", "task_id", "task_revision"],
    );
    let operations = json!({"oneOf":[
        strict_object(json!({"kind":{"const":"create_goal"},"goal_id":id,"objective":text,"acceptance":text}), &["kind","goal_id","objective","acceptance"]),
        strict_object(json!({"kind":{"const":"create_task"},"task_id":id,"goal_id":{"anyOf":[id,{"type":"null"}]},"project_id":id,"spec":spec}), &["kind","task_id","project_id","spec"]),
        strict_object(json!({"kind":{"const":"revise_task"},"task_id":id,"expected_task_revision":revision,"spec":spec}), &["kind","task_id","expected_task_revision","spec"]),
        strict_object(json!({"kind":{"const":"revise_task_dependencies"},"task_id":id,"expected_task_revision":revision,"dependencies":{"type":"array","maxItems":16,"items":dependency}}), &["kind","task_id","expected_task_revision","dependencies"])
    ]});
    let resolve = resolve_schema();
    let mut messages = resolve["properties"]["messages"].clone();
    messages["minItems"] = json!(0);
    messages["default"] = json!([]);
    strict_object(
        json!({
            "planning_id":resolve["properties"]["processing_id"],
            "expected_configuration_revision":{"type":"integer","minimum":0},
            "expected_ledger_revision":{"type":"integer","minimum":0},
            "operations":{"type":"array","minItems":1,"maxItems":16,"items":operations},
            "messages":messages,
            "answers":resolve["properties"]["answers"]
        }),
        &[
            "planning_id",
            "expected_configuration_revision",
            "expected_ledger_revision",
            "operations",
        ],
    )
}

fn resolve_tool_spec() -> Value {
    json!({
        "name":RESOLVE_TOOL_NAME,
        "title":"Resolve Manager inbox messages",
        "description":"Persist processing of selected pending inbox messages and optional answers in the fixed Manager ledger. Answers remain queued in the outbox. Reuse the same processing_id after an uncertain response to recover the saved result. This never sends native input, launches or wakes an Agent, or grants stopped-activity permission.",
        "inputSchema":resolve_schema(),
        "annotations":{"readOnlyHint":false,"destructiveHint":true,"idempotentHint":true,"openWorldHint":false}
    })
}

fn resolve_schema() -> Value {
    let id = json!({"type":"string","minLength":1});
    let revision = json!({"type":"integer","minimum":1});
    let run = strict_object(
        json!({"run_id":id,"task_revision":revision,"launch_id":id}),
        &["run_id", "task_revision", "launch_id"],
    );
    let attribution = strict_object(
        json!({"task_id":id,"task_revision":revision,"run":{"anyOf":[run,{"type":"null"}]}}),
        &["task_id", "task_revision"],
    );
    let message = strict_object(
        json!({"id":id,"sequence":revision,"attribution":attribution}),
        &["id", "sequence", "attribution"],
    );
    let reply_id = json!({"type":"string","minLength":1,"maxLength":256,
        "not":{"pattern":"^(run-receipt-notification:|manager-request-message:)"},
        "description":"For fresh answers, use a stable ID of at most 256 UTF-8 bytes; the run-receipt-notification: and manager-request-message: prefixes are reserved."});
    let answer = strict_object(
        json!({"question_id":id,"reply_id":reply_id,"body":{"type":"string","minLength":1,"maxLength":65536,
            "description":"Exact answer text, at most 64 KiB encoded as UTF-8; stored without trimming."}}),
        &["question_id", "reply_id", "body"],
    );
    strict_object(
        json!({
            "expected_configuration_revision":{"type":"integer","minimum":0},
            "expected_ledger_revision":{"type":"integer","minimum":0},
            "processing_id":{"type":"string","minLength":1,"maxLength":128,"pattern":"^[A-Za-z0-9_.-]+$"},
            "messages":{"type":"array","minItems":1,"maxItems":16,"items":message},
            "answers":{"type":"array","maxItems":16,"default":[],"items":answer}
        }),
        &[
            "expected_configuration_revision",
            "expected_ledger_revision",
            "processing_id",
            "messages",
        ],
    )
}

fn strict_object(properties: Value, required: &[&str]) -> Value {
    let mut schema = json!({"type":"object","additionalProperties":false,"required":required});
    schema["properties"] = properties;
    schema
}

fn only_keys(object: &Map<String, Value>, allowed: &[&str]) -> bool {
    object.keys().all(|key| allowed.contains(&key.as_str()))
}

fn valid_meta(object: &Map<String, Value>) -> bool {
    object.get("_meta").is_none_or(Value::is_object)
}

fn empty_params(params: Option<&Value>) -> bool {
    params.is_none_or(|value| {
        value
            .as_object()
            .is_some_and(|object| only_keys(object, &["_meta"]) && valid_meta(object))
    })
}

fn valid_id(id: &Value) -> bool {
    id.is_string() || id.is_i64() || id.is_u64()
}

fn ok(id: &Value, result: Value) -> Value {
    let mut response = json!({"jsonrpc":"2.0", "id":id});
    response["result"] = result;
    response
}

fn error(id: Option<&Value>, code: i64, message: &str) -> Value {
    let mut response = json!({"jsonrpc":"2.0", "error":{"code":code,"message":message}});
    if let Some(id) = id {
        response["id"] = id.clone();
    }
    response
}

fn tool_error(id: &Value, code: &str) -> Value {
    ok(
        id,
        json!({"content":[{"type":"text", "text":json!({"error":code}).to_string()}],"isError":true}),
    )
}

fn write_response(output: &mut impl Write, response: &Value) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(response).map_err(io::Error::other)?;
    if bytes.len() >= MAX_OUTPUT_BYTES {
        let id = response.get("id");
        bytes = serde_json::to_vec(&error(id, -32000, "Response exceeds limit"))
            .map_err(io::Error::other)?;
    }
    bytes.push(b'\n');
    if bytes.len() > MAX_OUTPUT_BYTES {
        return Err(io::Error::other("response limit"));
    }
    output.write_all(&bytes)?;
    output.flush()
}

fn tool_spec() -> Value {
    json!({
        "name":TOOL_NAME,
        "title":"Read Manager snapshot",
        "description":"Query persisted state for the Manager fixed at process launch. This never processes messages or performs native activity.",
        "inputSchema":query_schema(),
        "annotations":{"readOnlyHint":true,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false}
    })
}

fn query_schema() -> Value {
    let id = json!({"type":"string"});
    let integer = json!({"type":"integer","minimum":0});
    let id_page = page_schema("after_id", id.clone());
    let message_page = page_schema("after_sequence", integer);
    let context_query = json!({"oneOf":[
        {"type":"object","additionalProperties":false,"required":["kind"],"properties":{"kind":{"const":"sources"},"revision":{"type":"integer","minimum":1}}},
        {"type":"object","additionalProperties":false,"required":["kind","revision","source_id"],"properties":{"kind":{"const":"source"},"revision":{"type":"integer","minimum":1},"source_id":{"type":"string"}}},
        {"type":"object","additionalProperties":false,"required":["kind","revision","query"],"properties":{"kind":{"const":"search"},"revision":{"type":"integer","minimum":1},"query":{"type":"string","maxLength":256},"limit":{"type":"integer","minimum":1,"maximum":32,"default":16}}}
    ]});
    let variants = [
        query_variant(
            "project_context",
            json!({"project_id":id,"query":context_query}),
            &["project_id", "query"],
        ),
        query_variant("overview", json!({}), &[]),
        query_variant("goals", json!({"page":id_page}), &[]),
        query_variant("goal", json!({"goal_id":id}), &["goal_id"]),
        query_variant(
            "tasks",
            json!({"goal_id":id,"project_id":id,"page":id_page}),
            &[],
        ),
        query_variant(
            "task",
            json!({"task_id":id,"spec_revision":{"type":"integer","minimum":1}}),
            &["task_id"],
        ),
        query_variant("runs", json!({"task_id":id,"page":id_page}), &["task_id"]),
        query_variant("run", json!({"run_id":id}), &["run_id"]),
        query_variant(
            "messages",
            json!({"task_id":id,"run_id":id,"page":message_page,
            "filter":{"type":"string","enum":["all","pending_inbox","unreceived_outbox","received_outbox_pending_processing"]}}),
            &[],
        ),
        query_variant("message", json!({"message_id":id}), &["message_id"]),
    ];
    json!({"type":"object","oneOf":variants})
}

fn page_schema(cursor: &str, cursor_schema: Value) -> Value {
    let mut properties = Map::new();
    properties.insert(
        "limit".into(),
        json!({"type":"integer","minimum":1,"maximum":32,"default":16}),
    );
    properties.insert(
        "expected_ledger_revision".into(),
        json!({"type":"integer","minimum":0}),
    );
    properties.insert(cursor.into(), cursor_schema);
    json!({"type":"object","additionalProperties":false,"properties":properties,
        "dependentRequired":{cursor:["expected_ledger_revision"]}})
}

fn query_variant(view: &str, fields: Value, required: &[&str]) -> Value {
    let mut properties = if let Value::Object(properties) = fields {
        properties
    } else {
        Map::new()
    };
    properties.insert("view".into(), json!({"const":view}));
    let mut required: Vec<_> = required.iter().map(|field| (*field).to_owned()).collect();
    required.push("view".into());
    json!({"type":"object","additionalProperties":false,"properties":properties,"required":required})
}

#[cfg(test)]
#[path = "manager_read_mcp_tests.rs"]
mod tests;
