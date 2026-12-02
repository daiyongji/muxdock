//! Minimal MCP `tools/call` adapter for Agent Bridge.
//!
//! This is a provider-neutral bridge tool. An Agent host can expose it through
//! its own MCP/SDK integration without teaching the integration about Broker
//! frames, room keys, or transport sequencing.

use std::collections::BTreeSet;

use muxdock_share_proto::execution::{CapabilityAdvertisementV1, ExecutionOperationV1};
use muxdock_share_proto::execution::{
    CapabilityCallArgsV1, CapabilityCallV1, CapabilityEventV1, CapabilityResultV1,
    ExecutionErrorCodeV1,
};
use serde_json::{Map, Value, json};

use crate::agent_bridge::ToolCall;

/// Stable MCP tool name exposed by the Host Agent adapter.
pub const TOOL_NAME: &str = "agent_bridge_execute";
pub const READ_FILE_TOOL_NAME: &str = "agent_bridge_read_file";
pub const WRITE_FILE_TOOL_NAME: &str = "agent_bridge_write_file";
pub const MCP_PROTOCOL_VERSION: &str = "2025-11-25";
const MCP_PREVIOUS_PROTOCOL_VERSION: &str = "2025-06-18";
/// Total accepted JSON-RPC requests retained for one MCP session.
pub const MCP_REQUESTS_PER_SESSION: usize = 1_024;
const JSONRPC_ID_MAX_BYTES: usize = 128;
const MCP_MAX_TIMEOUT_MS: u64 = 3_600_000;
const MCP_ARGUMENTS_MAX_BYTES: usize = 256 * 1024;
const MCP_READ_MAX_BYTES: usize = 128 * 1024;
const MCP_WRITE_MAX_BYTES: usize = 32 * 1024;

/// Parsed MCP invocation ready for [`crate::agent_bridge::ToolCall`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpToolCall {
    pub jsonrpc_id: Value,
    pub call: ToolCall,
    /// Omitted by legacy callers, which means `execute`.
    pub operation: ExecutionOperationV1,
}

/// Parsed typed file capability invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpCapabilityCall {
    pub jsonrpc_id: Value,
    pub call: CapabilityCallV1,
}

/// One bounded action emitted by the MCP lifecycle state machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum McpAction {
    Reply(Value),
    ToolCall(McpToolCall),
    CapabilityCall(McpCapabilityCall),
    Ignore,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum McpLifecycle {
    Fresh,
    AwaitInitialized,
    Ready,
}

/// Host-side MCP lifecycle and request deduplication.
pub struct McpHostSession {
    lifecycle: McpLifecycle,
    protocol: &'static str,
    run_id: String,
    seen_request_ids: BTreeSet<String>,
    pending: Option<PendingCall>,
}

struct PendingCall {
    run: String,
    request: String,
    rpc: Value,
    operation: Option<ExecutionOperationV1>,
}

#[derive(Clone, Copy)]
struct Envelope<'a> {
    id: Option<&'a Value>,
    method: &'a str,
    params: Option<&'a Map<String, Value>>,
}

fn parse_envelope(value: &Value) -> Result<Envelope<'_>, &'static str> {
    let object = value
        .as_object()
        .ok_or("JSON-RPC request must be an object")?;
    only_keys(object, &["jsonrpc", "id", "method", "params"])?;
    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err("JSON-RPC jsonrpc must be \"2.0\"");
    }
    let method = object
        .get("method")
        .and_then(Value::as_str)
        .filter(|method| !method.is_empty())
        .ok_or("JSON-RPC method must be a non-empty string")?;
    if object.get("id").is_some_and(Value::is_null) {
        return Err("JSON-RPC id must be a string or number");
    }
    let id = object.get("id");
    if let Some(id) = id {
        json_id(id).map_err(|_| "JSON-RPC id must be a string or number")?;
    }
    let params = match object.get("params") {
        None => None,
        Some(Value::Object(params)) => Some(params),
        Some(_) => return Err("JSON-RPC params must be an object"),
    };
    Ok(Envelope { id, method, params })
}

fn empty_params(params: Option<&Map<String, Value>>) -> Result<(), &'static str> {
    if params.is_some_and(|params| !params.is_empty()) {
        Err("MCP params must be an empty object")
    } else {
        Ok(())
    }
}

fn validate_initialize_params(params: &Map<String, Value>) -> Result<(), &'static str> {
    only_keys(
        params,
        &["protocolVersion", "capabilities", "clientInfo", "_meta"],
    )?;
    validate_meta(params)?;
    if let Some(value) = params.get("protocolVersion")
        && !value.is_string()
    {
        return Err("initialize protocolVersion must be a string");
    }
    for key in ["capabilities", "clientInfo"] {
        if let Some(value) = params.get(key)
            && !value.is_object()
        {
            return Err("initialize capabilities and clientInfo must be objects");
        }
    }
    Ok(())
}

fn validate_meta(params: &Map<String, Value>) -> Result<(), &'static str> {
    if let Some(meta) = params.get("_meta")
        && !meta.is_object()
    {
        return Err("MCP _meta must be an object");
    }
    Ok(())
}

fn only_keys(object: &Map<String, Value>, allowed: &[&str]) -> Result<(), &'static str> {
    if object.keys().any(|key| !allowed.contains(&key.as_str())) {
        Err("MCP request contains an unsupported field")
    } else {
        Ok(())
    }
}

fn validate_capability(
    call: &ToolCall,
    operation: ExecutionOperationV1,
    capabilities: Option<&CapabilityAdvertisementV1>,
) -> Result<(), &'static str> {
    let capabilities = capabilities.ok_or("Client Executor is not connected")?;
    let allowed = capabilities.capabilities.iter().any(|capability| {
        capability.capability_id == call.capability_id
            && capability.operations.contains(&operation)
            && call.timeout_ms <= capability.max_timeout_ms
    });
    allowed
        .then_some(())
        .ok_or("requested Client capability is unavailable")
}

fn validate_capability_call(
    call: &CapabilityCallV1,
    capabilities: Option<&CapabilityAdvertisementV1>,
) -> Result<(), &'static str> {
    let capabilities = capabilities.ok_or("Client Executor is not connected")?;
    let allowed = capabilities.capabilities.iter().any(|capability| {
        capability.capability_id == call.capability_id
            && capability.operations.contains(&call.operation)
            && call.timeout_ms <= capability.max_timeout_ms
    });
    if allowed {
        Ok(())
    } else {
        Err("requested Client capability is unavailable")
    }
}

impl McpHostSession {
    /// Create a bounded MCP session with a stable Agent run identity.
    #[must_use]
    pub fn new(run_id: impl Into<String>) -> Self {
        Self {
            lifecycle: McpLifecycle::Fresh,
            protocol: MCP_PROTOCOL_VERSION,
            run_id: run_id.into(),
            seen_request_ids: BTreeSet::new(),
            pending: None,
        }
    }

    /// Whether the client has completed the MCP initialization handshake.
    #[must_use]
    pub fn is_initialized(&self) -> bool {
        self.lifecycle == McpLifecycle::Ready
    }

    /// Consume one JSON-RPC request or notification.
    ///
    /// # Errors
    /// Returns a JSON-RPC error response for invalid lifecycle, duplicate,
    /// malformed, or unknown requests. Notifications produce `Ignore`.
    pub fn handle(
        &mut self,
        request: &Value,
        capabilities: Option<&CapabilityAdvertisementV1>,
    ) -> Result<McpAction, Value> {
        let envelope = parse_envelope(request).map_err(|error| rpc_error(None, -32600, error))?;
        let Some(id) = envelope.id else {
            if envelope.method == "notifications/initialized" {
                empty_params(envelope.params).map_err(|error| rpc_error(None, -32602, error))?;
                if self.lifecycle == McpLifecycle::AwaitInitialized {
                    self.lifecycle = McpLifecycle::Ready;
                }
            }
            return Ok(McpAction::Ignore);
        };
        let identity = json_id(id).map_err(|error| rpc_error(None, -32600, &error))?;
        if self.seen_request_ids.contains(&identity) {
            return Err(rpc_error(
                Some(id.clone()),
                -32600,
                "duplicate MCP request id",
            ));
        }
        if self.seen_request_ids.len() >= MCP_REQUESTS_PER_SESSION {
            return Err(rpc_error(
                Some(id.clone()),
                -32000,
                "MCP session request limit reached",
            ));
        }
        let action = self.handle_request(request, &envelope, capabilities)?;
        self.seen_request_ids.insert(identity);
        Ok(action)
    }

    #[allow(clippy::too_many_lines)]
    fn handle_request(
        &mut self,
        request: &Value,
        envelope: &Envelope<'_>,
        capabilities: Option<&CapabilityAdvertisementV1>,
    ) -> Result<McpAction, Value> {
        let id = envelope.id.cloned();
        let Some(id) = id else {
            return Ok(McpAction::Ignore);
        };
        let parameter_error = |message: &str| rpc_error(Some(id.clone()), -32602, message);
        let method = envelope.method;
        match method {
            "initialize" => {
                if self.lifecycle != McpLifecycle::Fresh {
                    return Err(rpc_error(
                        Some(id),
                        -32600,
                        "MCP session is already initialized",
                    ));
                }
                let params = envelope
                    .params
                    .ok_or_else(|| parameter_error("initialize params are required"))?;
                validate_initialize_params(params).map_err(parameter_error)?;
                let requested = params.get("protocolVersion").and_then(Value::as_str);
                let protocol = match requested {
                    None | Some(MCP_PROTOCOL_VERSION) => MCP_PROTOCOL_VERSION,
                    Some(MCP_PREVIOUS_PROTOCOL_VERSION) => MCP_PREVIOUS_PROTOCOL_VERSION,
                    Some(_) => {
                        return Err(rpc_error(
                            Some(id),
                            -32602,
                            "unsupported MCP protocol version",
                        ));
                    }
                };
                self.protocol = protocol;
                self.lifecycle = McpLifecycle::AwaitInitialized;
                Ok(McpAction::Reply(initialize_response(
                    &id,
                    Some(self.protocol),
                )))
            }
            "ping" => {
                empty_params(envelope.params).map_err(parameter_error)?;
                Ok(McpAction::Reply(
                    json!({"jsonrpc":"2.0","id":id,"result":{}}),
                ))
            }
            "tools/list" => {
                empty_params(envelope.params).map_err(parameter_error)?;
                if self.lifecycle != McpLifecycle::Ready {
                    return Err(rpc_error(
                        Some(id),
                        -32002,
                        "MCP session is not initialized",
                    ));
                }
                Ok(McpAction::Reply(tools_list_response_with_capabilities(
                    &id,
                    capabilities,
                )))
            }
            "tools/call" => {
                if self.lifecycle != McpLifecycle::Ready {
                    return Err(rpc_error(
                        Some(id),
                        -32002,
                        "MCP session is not initialized",
                    ));
                }
                if self.pending.is_some() {
                    return Err(rpc_error(
                        Some(id),
                        -32000,
                        "another Agent Bridge tool call is pending",
                    ));
                }
                let tool_name = envelope
                    .params
                    .and_then(|params| params.get("name"))
                    .and_then(Value::as_str);
                if matches!(tool_name, Some(READ_FILE_TOOL_NAME | WRITE_FILE_TOOL_NAME)) {
                    let call = parse_capability_call_with_run_id(request, Some(&self.run_id))
                        .map_err(|error| rpc_error(Some(id.clone()), -32602, &error))?;
                    validate_capability_call(&call.call, capabilities).map_err(parameter_error)?;
                    self.pending = Some(PendingCall {
                        run: call.call.run_id.clone(),
                        request: call.call.request_id.clone(),
                        rpc: id,
                        operation: Some(call.call.operation),
                    });
                    Ok(McpAction::CapabilityCall(call))
                } else {
                    let call = parse_tools_call_with_run_id(request, Some(&self.run_id))
                        .map_err(|error| rpc_error(Some(id.clone()), -32602, &error))?;
                    let operation = call.call.operation.unwrap_or(ExecutionOperationV1::Execute);
                    validate_capability(&call.call, operation, capabilities)
                        .map_err(parameter_error)?;
                    self.pending = Some(PendingCall {
                        run: call.call.run_id.clone(),
                        request: call.call.request_id.clone(),
                        rpc: id,
                        operation: Some(operation),
                    });
                    Ok(McpAction::ToolCall(call))
                }
            }
            _ => Err(rpc_error(Some(id), -32601, "MCP method not found")),
        }
    }

    /// Complete the one pending MCP tool call with a provider-neutral result.
    ///
    /// # Errors
    /// Returns an error when no call is pending or the result has another
    /// request identity.
    pub fn complete(&mut self, result: &crate::agent_bridge::ToolResult) -> Result<Value, String> {
        let Some(pending) = &self.pending else {
            return Err("MCP has no pending Agent Bridge call".into());
        };
        if pending.run != result.run_id || pending.request != result.request_id {
            return Err("MCP Agent Bridge result run and request IDs do not match".into());
        }
        let response = render_tools_result(&pending.rpc, result);
        self.pending = None;
        Ok(response)
    }

    /// Complete a typed file capability call after validating full identity
    /// and operation correlation. A lost Executor is explicitly non-retryable.
    /// # Errors
    /// Returns an error when the operation, correlation identity, or terminal
    /// event is invalid.
    pub fn complete_capability(&mut self, event: &CapabilityEventV1) -> Result<Value, String> {
        let Some(pending) = &self.pending else {
            return Err("MCP has no pending Agent Bridge capability call".into());
        };
        if pending.operation != Some(event.operation())
            || pending.run != event.run_id()
            || pending.request != event.request_id()
        {
            return Err("MCP capability result identity does not match".into());
        }
        event
            .validate()
            .map_err(|error| format!("invalid MCP capability result: {error}"))?;
        let response = render_capability_result(&pending.rpc, event)?;
        self.pending = None;
        Ok(response)
    }
}

fn rpc_error(id: Option<Value>, code: i64, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id.unwrap_or(Value::Null),"error":{"code":code,"message":message}})
}

fn render_capability_result(id: &Value, event: &CapabilityEventV1) -> Result<Value, String> {
    let (structured, text, is_error) = match event {
        CapabilityEventV1::Finished { result, .. } => match result.as_ref() {
            CapabilityResultV1::ReadFile { bytes, eof } => {
                let encoded = encode_base64(bytes);
                let structured = json!({"content_base64": encoded, "eof": eof});
                let text = serde_json::to_string(&structured)
                    .map_err(|_| "MCP read result serialization failed".to_owned())?;
                (structured, text, false)
            }
            CapabilityResultV1::WriteFile { bytes_written } => {
                let structured = json!({"bytes_written": bytes_written});
                let text = serde_json::to_string(&structured)
                    .map_err(|_| "MCP write result serialization failed".to_owned())?;
                (structured, text, false)
            }
            CapabilityResultV1::Execute(_) => {
                return Err("MCP capability result operation does not match file tool".into());
            }
        },
        CapabilityEventV1::Failed { code, message, .. } => {
            let text = if *code == ExecutionErrorCodeV1::ExecutorLost {
                "execution outcome is unknown; do not retry automatically".to_owned()
            } else {
                format!("capability execution failed ({code:?}): {message}")
            };
            (Value::Null, text, true)
        }
        CapabilityEventV1::Started { .. } | CapabilityEventV1::Output { .. } => {
            return Err("MCP capability result is not terminal".into());
        }
    };
    Ok(json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "content": [{"type": "text", "text": text}],
            "structuredContent": structured,
            "isError": is_error,
        }
    }))
}

fn encode_base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut output = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let first = chunk[0];
        output.push(TABLE[(first >> 2) as usize] as char);
        let second = chunk.get(1).copied();
        output.push(
            TABLE[((first & 3) << 4 | second.map_or(0, |value| value >> 4)) as usize] as char,
        );
        match second {
            Some(second) => {
                let third = chunk.get(2).copied();
                output.push(
                    TABLE[((second & 15) << 2 | third.map_or(0, |value| value >> 6)) as usize]
                        as char,
                );
                match third {
                    Some(third) => output.push(TABLE[(third & 63) as usize] as char),
                    None => output.push('='),
                }
            }
            None => output.push_str("=="),
        }
    }
    output
}

/// Parse one MCP JSON-RPC `tools/call` request.
///
/// # Errors
/// Returns a safe protocol error when the method, id, tool name, arguments,
/// argv, or required correlation fields are invalid.
pub fn parse_tools_call(request: &Value) -> Result<McpToolCall, String> {
    parse_tools_call_with_run_id(request, None)
}

/// Parse a call with a session-scoped fallback run ID.
///
/// # Errors
/// Returns the same validation errors as [`parse_tools_call`].
#[allow(clippy::too_many_lines)]
pub fn parse_tools_call_with_run_id(
    request: &Value,
    session_run_id: Option<&str>,
) -> Result<McpToolCall, String> {
    let envelope = parse_envelope(request).map_err(ToOwned::to_owned)?;
    if envelope.method != "tools/call" {
        return Err("Agent Bridge MCP request must be JSON-RPC tools/call".into());
    }
    let jsonrpc_id = envelope
        .id
        .cloned()
        .ok_or_else(|| "Agent Bridge MCP request requires an id".to_owned())?;
    let params = envelope
        .params
        .ok_or_else(|| "Agent Bridge MCP request requires params".to_owned())?;
    only_keys(params, &["name", "arguments", "_meta"]).map_err(ToOwned::to_owned)?;
    validate_meta(params).map_err(ToOwned::to_owned)?;
    if params.get("name").and_then(Value::as_str) != Some(TOOL_NAME) {
        return Err("unknown Agent Bridge MCP tool".into());
    }
    let arguments = params
        .get("arguments")
        .and_then(Value::as_object)
        .ok_or_else(|| "Agent Bridge MCP tool arguments are required".to_owned())?;
    if serde_json::to_vec(arguments)
        .map_err(|_| "Agent Bridge MCP arguments are too large".to_owned())?
        .len()
        > MCP_ARGUMENTS_MAX_BYTES
    {
        return Err("Agent Bridge MCP arguments are too large".into());
    }
    if serde_json::to_vec(arguments)
        .map_err(|_| "Agent Bridge MCP arguments are too large".to_owned())?
        .len()
        > MCP_ARGUMENTS_MAX_BYTES
    {
        return Err("Agent Bridge MCP arguments are too large".to_owned());
    }
    only_keys(
        arguments,
        &[
            "operation",
            "run_id",
            "capability_id",
            "cwd_relative",
            "argv",
            "timeout_ms",
        ],
    )
    .map_err(ToOwned::to_owned)?;
    let raw_request_id = json_id(&jsonrpc_id)?;
    let supplied_run_id = arguments
        .get("run_id")
        .filter(|value| !value.is_null())
        .map(|_| required_string(arguments, "run_id"))
        .transpose()?;
    let run_id = match (session_run_id, supplied_run_id) {
        (Some(expected), supplied) => {
            if expected.is_empty()
                || supplied
                    .as_deref()
                    .is_some_and(|supplied| supplied != expected)
            {
                return Err("Agent Bridge MCP run_id does not match the Host session".into());
            }
            expected.to_owned()
        }
        (None, Some(supplied)) => supplied,
        (None, None) => return Err("Agent Bridge MCP run_id is required".into()),
    };
    let request_id = format!("{run_id}:{raw_request_id}");
    let capability_id = required_string(arguments, "capability_id")?;
    let cwd_relative = match arguments.get("cwd_relative") {
        None => String::new(),
        Some(Value::String(value)) => value.clone(),
        Some(_) => return Err("Agent Bridge MCP cwd_relative must be a string".into()),
    };
    let argv = arguments
        .get("argv")
        .and_then(Value::as_array)
        .ok_or_else(|| "Agent Bridge MCP argv is required".to_owned())?
        .iter()
        .map(|value| {
            value
                .as_str()
                .map(ToOwned::to_owned)
                .ok_or_else(|| "Agent Bridge MCP argv must contain strings".to_owned())
        })
        .collect::<Result<Vec<_>, _>>()?;
    let timeout_ms = arguments
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .ok_or_else(|| "Agent Bridge MCP timeout_ms is required".to_owned())?;
    let operation = match arguments.get("operation") {
        None => ExecutionOperationV1::Execute,
        Some(Value::String(value)) => match value.as_str() {
            "execute" => ExecutionOperationV1::Execute,
            "read_file" => ExecutionOperationV1::ReadFile,
            "write_file" => ExecutionOperationV1::WriteFile,
            _ => return Err("Agent Bridge MCP operation is unsupported".to_owned()),
        },
        Some(_) => return Err("Agent Bridge MCP operation must be a string".to_owned()),
    };
    if operation != ExecutionOperationV1::Execute {
        return Err(
            "Agent Bridge MCP operation is not available in this protocol slice".to_owned(),
        );
    }
    let call = ToolCall {
        run_id,
        request_id,
        capability_id,
        cwd_relative,
        argv,
        timeout_ms,
        operation: Some(operation),
    };
    call.clone()
        .into_request()
        .validate()
        .map_err(|error| format!("invalid Agent Bridge request: {error}"))?;
    Ok(McpToolCall {
        jsonrpc_id,
        call,
        operation,
    })
}

#[allow(clippy::too_many_lines)]
fn parse_capability_call_with_run_id(
    request: &Value,
    session_run_id: Option<&str>,
) -> Result<McpCapabilityCall, String> {
    let envelope = parse_envelope(request).map_err(ToOwned::to_owned)?;
    if envelope.method != "tools/call" {
        return Err("Agent Bridge MCP request must be JSON-RPC tools/call".into());
    }
    let jsonrpc_id = envelope
        .id
        .cloned()
        .ok_or_else(|| "Agent Bridge MCP request requires an id".to_owned())?;
    let params = envelope
        .params
        .ok_or_else(|| "Agent Bridge MCP request requires params".to_owned())?;
    only_keys(params, &["name", "arguments", "_meta"]).map_err(ToOwned::to_owned)?;
    validate_meta(params).map_err(ToOwned::to_owned)?;
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .ok_or_else(|| "Agent Bridge MCP tool name is required".to_owned())?;
    let operation = match name {
        READ_FILE_TOOL_NAME => ExecutionOperationV1::ReadFile,
        WRITE_FILE_TOOL_NAME => ExecutionOperationV1::WriteFile,
        _ => return Err("unknown Agent Bridge MCP file tool".into()),
    };
    let arguments = params
        .get("arguments")
        .and_then(Value::as_object)
        .ok_or_else(|| "Agent Bridge MCP tool arguments are required".to_owned())?;
    only_keys(
        arguments,
        &[
            "run_id",
            "capability_id",
            "path_relative",
            "max_bytes",
            "content_base64",
            "overwrite",
            "timeout_ms",
        ],
    )
    .map_err(ToOwned::to_owned)?;
    let supplied_run_id = arguments
        .get("run_id")
        .filter(|value| !value.is_null())
        .map(|_| required_string(arguments, "run_id"))
        .transpose()?;
    let run_id = match (session_run_id, supplied_run_id) {
        (Some(expected), supplied) => {
            if expected.is_empty()
                || supplied
                    .as_deref()
                    .is_some_and(|supplied| supplied != expected)
            {
                return Err("Agent Bridge MCP run_id does not match the Host session".into());
            }
            expected.to_owned()
        }
        (None, Some(supplied)) => supplied,
        (None, None) => return Err("Agent Bridge MCP run_id is required".into()),
    };
    let capability_id = required_string(arguments, "capability_id")?;
    let path_relative = required_string(arguments, "path_relative")?;
    let timeout_ms = arguments
        .get("timeout_ms")
        .and_then(Value::as_u64)
        .ok_or_else(|| "Agent Bridge MCP timeout_ms is required".to_owned())?;
    let args = match operation {
        ExecutionOperationV1::ReadFile => {
            let max_bytes = arguments
                .get("max_bytes")
                .and_then(Value::as_u64)
                .ok_or_else(|| "Agent Bridge MCP max_bytes is required".to_owned())?;
            if max_bytes == 0 || max_bytes > MCP_READ_MAX_BYTES as u64 {
                return Err("Agent Bridge MCP max_bytes exceeds the read limit".into());
            }
            CapabilityCallArgsV1::ReadFile {
                path_relative,
                max_bytes,
            }
        }
        ExecutionOperationV1::WriteFile => {
            let content = arguments
                .get("content_base64")
                .and_then(Value::as_str)
                .ok_or_else(|| "Agent Bridge MCP content_base64 is required".to_owned())?;
            if content.len() > MCP_WRITE_MAX_BYTES.div_ceil(3) * 4 {
                return Err("Agent Bridge MCP content exceeds the write limit".into());
            }
            let bytes = decode_base64(content)?;
            if bytes.len() > MCP_WRITE_MAX_BYTES {
                return Err("Agent Bridge MCP content exceeds the write limit".into());
            }
            let overwrite = arguments
                .get("overwrite")
                .and_then(Value::as_bool)
                .ok_or_else(|| "Agent Bridge MCP overwrite must be a boolean".to_owned())?;
            CapabilityCallArgsV1::WriteFile {
                path_relative,
                bytes,
                overwrite,
            }
        }
        ExecutionOperationV1::Execute => unreachable!(),
    };
    let call = CapabilityCallV1 {
        protocol_version: muxdock_share_proto::execution::AGENT_BRIDGE_PROTOCOL_VERSION,
        request_id: format!("{run_id}:{}", json_id(&jsonrpc_id)?),
        run_id,
        capability_id,
        operation,
        args,
        timeout_ms,
    };
    call.validate()
        .map_err(|error| format!("invalid Agent Bridge capability call: {error}"))?;
    Ok(McpCapabilityCall { jsonrpc_id, call })
}

#[allow(clippy::chunks_exact_to_as_chunks)]
fn decode_base64(value: &str) -> Result<Vec<u8>, String> {
    if !value.len().is_multiple_of(4) {
        return Err("Agent Bridge MCP content_base64 is malformed".into());
    }
    let mut output = Vec::with_capacity(value.len() / 4 * 3);
    let bytes = value.as_bytes();
    for chunk in bytes.chunks_exact(4) {
        let a = base64_digit(chunk[0])?;
        let b = base64_digit(chunk[1])?;
        let c = if chunk[2] == b'=' {
            0
        } else {
            base64_digit(chunk[2])?
        };
        let d = if chunk[3] == b'=' {
            0
        } else {
            base64_digit(chunk[3])?
        };
        output.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            output.push((b << 4) | (c >> 2));
        }
        if chunk[3] != b'=' {
            output.push((c << 6) | d);
        }
        if chunk[2] == b'=' && chunk[3] != b'=' {
            return Err("Agent Bridge MCP content_base64 is malformed".into());
        }
    }
    Ok(output)
}

fn base64_digit(value: u8) -> Result<u8, String> {
    match value {
        b'A'..=b'Z' => Ok(value - b'A'),
        b'a'..=b'z' => Ok(value - b'a' + 26),
        b'0'..=b'9' => Ok(value - b'0' + 52),
        b'+' => Ok(62),
        b'/' => Ok(63),
        _ => Err("Agent Bridge MCP content_base64 is malformed".into()),
    }
}

#[must_use]
pub fn initialize_response(id: &Value, requested_protocol: Option<&str>) -> Value {
    json!({
        "jsonrpc": "2.0", "id": id,
        "result": {
            "protocolVersion": requested_protocol.unwrap_or(MCP_PROTOCOL_VERSION),
            "capabilities": {"tools": {"listChanged": true}},
            "serverInfo": {"name": "muxdock-agent-bridge", "version": env!("CARGO_PKG_VERSION")}
        }
    })
}

#[must_use]
pub fn tools_list_response(id: &Value) -> Value {
    tools_list_response_with_capabilities(id, None)
}

/// Render `tools/list` while including opaque, Client-advertised capability IDs.
#[must_use]
pub fn tools_list_response_with_capabilities(
    id: &Value,
    capabilities: Option<&muxdock_share_proto::execution::CapabilityAdvertisementV1>,
) -> Value {
    let tools = capabilities.map_or_else(Vec::new, tool_specs);
    json!({"jsonrpc":"2.0","id":id,"result":{"tools":tools}})
}

fn tool_specs(capabilities: &CapabilityAdvertisementV1) -> Vec<Value> {
    let mut tools = Vec::new();
    for operation in [
        ExecutionOperationV1::Execute,
        ExecutionOperationV1::ReadFile,
        ExecutionOperationV1::WriteFile,
    ] {
        if capabilities.capabilities.iter().any(|capability| {
            !capability.capability_id.is_empty() && capability.operations.contains(&operation)
        }) {
            tools.push(match operation {
                ExecutionOperationV1::Execute => tool_spec(capabilities),
                ExecutionOperationV1::ReadFile | ExecutionOperationV1::WriteFile => {
                    file_tool_spec(capabilities, operation)
                }
            });
        }
    }
    tools
}

fn tool_spec(capabilities: &CapabilityAdvertisementV1) -> Value {
    let capability_ids = capabilities
        .capabilities
        .iter()
        .filter(|capability| {
            !capability.capability_id.is_empty()
                && capability
                    .operations
                    .contains(&ExecutionOperationV1::Execute)
        })
        .map(|capability| capability.capability_id.clone())
        .collect::<Vec<_>>();
    let capability_description = capabilities
        .capabilities
        .iter()
        .filter(|capability| {
            !capability.capability_id.is_empty()
                && capability
                    .operations
                    .contains(&ExecutionOperationV1::Execute)
        })
        .map(|capability| {
            format!(
                "{}={} (max_timeout_ms={})",
                capability.capability_id, capability.label, capability.max_timeout_ms
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    let mut properties = json!({
            "run_id":{"type":"string","minLength":1,"maxLength":128,"description":"Optional Host session run ID; if supplied it must match this session."},
        "operation":{"type":"string","enum":["execute"],"default":"execute"},
        "capability_id":{"type":"string","minLength":1,"maxLength":128},
        "cwd_relative":{"type":"string","maxLength":4096,"default":""},
        "argv":{"type":"array","items":{"type":"string"},"minItems":1,"maxItems":256},
        "timeout_ms":{"type":"integer","minimum":1,"maximum":MCP_MAX_TIMEOUT_MS}
    });
    properties["capability_id"]["enum"] = json!(capability_ids);
    json!({
        "name": TOOL_NAME,
        "description": format!("Execute on one Client capability: {capability_description}"),
        "inputSchema": {
            "type":"object", "additionalProperties":false,
            "properties": properties,
            "required":["capability_id","argv","timeout_ms"]
        }
    })
}

fn file_tool_spec(
    capabilities: &CapabilityAdvertisementV1,
    operation: ExecutionOperationV1,
) -> Value {
    let capability_ids = capabilities
        .capabilities
        .iter()
        .filter(|capability| {
            !capability.capability_id.is_empty() && capability.operations.contains(&operation)
        })
        .map(|capability| capability.capability_id.clone())
        .collect::<Vec<_>>();
    let (name, description, properties, required) = match operation {
        ExecutionOperationV1::ReadFile => (
            READ_FILE_TOOL_NAME,
            "Read bounded bytes from a Client-approved relative path.",
            json!({
                "capability_id":{"type":"string","enum":capability_ids},
                "path_relative":{"type":"string","minLength":1,"maxLength":4096},
                "max_bytes":{"type":"integer","minimum":1,"maximum":MCP_READ_MAX_BYTES},
                "timeout_ms":{"type":"integer","minimum":1,"maximum":MCP_MAX_TIMEOUT_MS}
            }),
            json!(["capability_id", "path_relative", "max_bytes", "timeout_ms"]),
        ),
        ExecutionOperationV1::WriteFile => (
            WRITE_FILE_TOOL_NAME,
            "Write bounded base64 bytes to a Client-approved relative path.",
            json!({
                "capability_id":{"type":"string","enum":capability_ids},
                "path_relative":{"type":"string","minLength":1,"maxLength":4096},
                "content_base64":{"type":"string","maxLength":MCP_WRITE_MAX_BYTES * 2},
                "overwrite":{"type":"boolean"},
                "timeout_ms":{"type":"integer","minimum":1,"maximum":MCP_MAX_TIMEOUT_MS}
            }),
            json!([
                "capability_id",
                "path_relative",
                "content_base64",
                "overwrite",
                "timeout_ms"
            ]),
        ),
        ExecutionOperationV1::Execute => unreachable!(),
    };
    json!({"name":name,"description":description,"inputSchema":{"type":"object","additionalProperties":false,"properties":properties,"required":required}})
}

/// Render a provider-neutral result as an MCP JSON-RPC response.
#[must_use]
pub fn render_tools_result(id: &Value, result: &crate::agent_bridge::ToolResult) -> Value {
    let (text, is_error) = match &result.status {
        crate::agent_bridge::ToolResultStatus::Completed(process) => {
            let stdout = String::from_utf8_lossy(&process.stdout);
            let stderr = String::from_utf8_lossy(&process.stderr);
            (
                format!(
                    "exit_code={:?}\nstdout:\n{stdout}\nstderr:\n{stderr}",
                    process.termination.exit_code
                ),
                process.termination.exit_code != Some(0),
            )
        }
        crate::agent_bridge::ToolResultStatus::Failed { code, message } => {
            (format!("execution failed ({code:?}): {message}"), true)
        }
        crate::agent_bridge::ToolResultStatus::Unknown => (
            "execution outcome is unknown; do not retry automatically".to_owned(),
            true,
        ),
    };
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "content": [{"type": "text", "text": text}],
            "isError": is_error,
        }
    })
}

fn required_string(args: &serde_json::Map<String, Value>, key: &str) -> Result<String, String> {
    let value = args
        .get(key)
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("Agent Bridge MCP {key} is required"))?;
    Ok(value.to_owned())
}

fn json_id(value: &Value) -> Result<String, String> {
    match value {
        Value::String(value) if !value.is_empty() && value.len() <= JSONRPC_ID_MAX_BYTES => {
            Ok(format!("s:{value}"))
        }
        Value::Number(value) if value.is_i64() || value.is_u64() => Ok(format!("n:{value}")),
        _ => Err("Agent Bridge MCP id must be a string or number".into()),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::panic, clippy::unwrap_used)]
    use super::*;

    fn request() -> Value {
        json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {
                "name": TOOL_NAME,
                "arguments": {
                    "run_id": "run-1",
                    "capability_id": "ssh-1",
                    "cwd_relative": "src",
                    "argv": ["git", "status"],
                    "timeout_ms": 5000
                }
            }
        })
    }

    #[test]
    fn parses_tool_call_into_provider_neutral_request() {
        let parsed = parse_tools_call(&request()).unwrap();
        assert_eq!(parsed.jsonrpc_id, json!(7));
        assert_eq!(parsed.call.request_id, "run-1:n:7");
        assert_eq!(parsed.call.run_id, "run-1");
        assert_eq!(parsed.call.argv, vec!["git", "status"]);
        assert_eq!(parsed.operation, ExecutionOperationV1::Execute);
    }

    #[test]
    fn rejects_wrong_method_or_missing_correlation() {
        let mut value = request();
        value["method"] = json!("ping");
        assert!(parse_tools_call(&value).is_err());
        let mut value = request();
        value["params"]["arguments"]["run_id"] = Value::Null;
        assert!(parse_tools_call(&value).is_err());
        let parsed = parse_tools_call_with_run_id(&value, Some("session-run")).unwrap();
        assert_eq!(parsed.call.run_id, "session-run");
        assert_eq!(parsed.call.request_id, "session-run:n:7");
    }

    #[test]
    fn operation_is_optional_for_legacy_calls_but_non_execute_is_rejected() {
        let mut legacy = request();
        legacy["params"]["arguments"]
            .as_object_mut()
            .unwrap()
            .remove("operation");
        assert_eq!(
            parse_tools_call(&legacy).unwrap().operation,
            ExecutionOperationV1::Execute
        );
        let mut read = request();
        read["params"]["arguments"]["operation"] = json!("read_file");
        assert!(
            parse_tools_call(&read)
                .unwrap_err()
                .contains("not available")
        );
    }

    #[test]
    fn tools_list_filters_capabilities_without_execute_operation() {
        let response = tools_list_response_with_capabilities(
            &json!(1),
            Some(&CapabilityAdvertisementV1 {
                protocol_version: muxdock_share_proto::execution::AGENT_BRIDGE_PROTOCOL_VERSION,
                generation: 1,
                capabilities: vec![
                    muxdock_share_proto::execution::ExecutionCapabilityV1 {
                        capability_id: "read-only".into(),
                        kind: muxdock_share_proto::execution::ExecutionCapabilityKindV1::LocalWorkspace,
                        label: "Read only".into(),
                        operations: vec![ExecutionOperationV1::ReadFile],
                        max_timeout_ms: 10_000,
                    },
                    muxdock_share_proto::execution::ExecutionCapabilityV1 {
                        capability_id: "runner".into(),
                        kind: muxdock_share_proto::execution::ExecutionCapabilityKindV1::LocalWorkspace,
                        label: "Runner".into(),
                        operations: vec![ExecutionOperationV1::Execute],
                        max_timeout_ms: 10_000,
                    },
                ],
            }),
        );
        let tool = &response["result"]["tools"][0];
        assert_eq!(
            tool["inputSchema"]["properties"]["capability_id"]["enum"],
            json!(["runner"])
        );
        assert_eq!(
            tool["inputSchema"]["properties"]["operation"]["default"],
            "execute"
        );
    }

    #[test]
    fn oversized_arguments_are_rejected_before_argv_validation() {
        let mut value = request();
        value["params"]["arguments"]["extra"] = json!("x");
        value["params"]["arguments"]["argv"] = json!(["x".repeat(MCP_ARGUMENTS_MAX_BYTES)]);
        assert!(parse_tools_call(&value).unwrap_err().contains("too large"));
    }

    #[test]
    fn lifecycle_responses_advertise_one_strict_bridge_tool() {
        let init = initialize_response(&json!(1), Some("2025-03-26"));
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        let list = tools_list_response(&json!(2));
        assert_eq!(list["result"]["tools"], json!([]));
    }

    #[test]
    fn lifecycle_requires_initialize_and_serializes_tool_calls() {
        let mut session = McpHostSession::new("session-run");
        let list = json!({"jsonrpc":"2.0","id":1,"method":"tools/list"});
        assert!(
            matches!(session.handle(&list, None), Err(error) if error["error"]["code"] == -32002)
        );
        let init = json!({"jsonrpc":"2.0","id":2,"method":"initialize","params":{}});
        assert!(matches!(
            session.handle(&init, None),
            Ok(McpAction::Reply(_))
        ));
        let initialized = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
        assert!(matches!(
            session.handle(&initialized, None),
            Ok(McpAction::Ignore)
        ));
        let mut call = request();
        call["params"]["arguments"]["run_id"] = json!("session-run");
        let capabilities = CapabilityAdvertisementV1 {
            protocol_version: muxdock_share_proto::execution::AGENT_BRIDGE_PROTOCOL_VERSION,
            generation: 1,
            capabilities: vec![muxdock_share_proto::execution::ExecutionCapabilityV1 {
                capability_id: "ssh-1".into(),
                kind: muxdock_share_proto::execution::ExecutionCapabilityKindV1::SshTarget,
                label: "ssh".into(),
                operations: vec![ExecutionOperationV1::Execute],
                max_timeout_ms: 10_000,
            }],
        };
        let McpAction::ToolCall(parsed) = session.handle(&call, Some(&capabilities)).unwrap()
        else {
            panic!("expected MCP tool call")
        };
        assert_eq!(parsed.call.run_id, "session-run");
        assert!(
            matches!(session.handle(&call, Some(&capabilities)), Err(error) if error["error"]["code"] == -32600)
        );
    }

    #[test]
    fn strict_envelope_rejects_bad_types_and_supports_ping_without_initialization() {
        let mut session = McpHostSession::new("run");
        let ping = json!({"jsonrpc":"2.0","id":"p","method":"ping"});
        assert!(
            matches!(session.handle(&ping, None), Ok(McpAction::Reply(response)) if response["result"].is_object())
        );
        let mut bad = ping.clone();
        bad["params"] = json!("not-an-object");
        assert!(
            matches!(session.handle(&bad, None), Err(response) if response["error"]["code"] == -32600)
        );
        let mut bad = ping;
        bad["id"] = Value::Null;
        assert!(
            matches!(session.handle(&bad, None), Err(response) if response["error"]["code"] == -32600)
        );
    }

    #[test]
    fn reinitialize_and_run_id_changes_are_rejected_without_pending_side_effects() {
        let mut session = McpHostSession::new("run");
        let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}});
        assert!(matches!(
            session.handle(&init, None),
            Ok(McpAction::Reply(_))
        ));
        let again = json!({"jsonrpc":"2.0","id":2,"method":"initialize","params":{}});
        assert!(
            matches!(session.handle(&again, None), Err(response) if response["error"]["code"] == -32600)
        );
        let initialized = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
        assert!(matches!(
            session.handle(&initialized, None),
            Ok(McpAction::Ignore)
        ));
        let mut capabilities = CapabilityAdvertisementV1 {
            protocol_version: muxdock_share_proto::execution::AGENT_BRIDGE_PROTOCOL_VERSION,
            generation: 1,
            capabilities: vec![muxdock_share_proto::execution::ExecutionCapabilityV1 {
                capability_id: "local".into(),
                kind: muxdock_share_proto::execution::ExecutionCapabilityKindV1::LocalWorkspace,
                label: "local".into(),
                operations: vec![ExecutionOperationV1::Execute],
                max_timeout_ms: 10_000,
            }],
        };
        let mut call = request();
        call["params"]["arguments"]["run_id"] = json!("other");
        call["params"]["arguments"]["capability_id"] = json!("local");
        assert!(session.handle(&call, Some(&capabilities)).is_err());
        call["params"]["arguments"]["run_id"] = json!("run");
        assert!(matches!(
            session.handle(&call, Some(&capabilities)),
            Ok(McpAction::ToolCall(_))
        ));
        capabilities.generation = 2;
        assert!(session.handle(&call, Some(&capabilities)).is_err());
    }

    #[test]
    fn typed_ids_are_distinct_and_completion_mismatch_keeps_pending_call() {
        let mut numeric = request();
        let mut string = request();
        string["id"] = json!("7");
        assert_ne!(
            parse_tools_call(&numeric).unwrap().call.request_id,
            parse_tools_call(&string).unwrap().call.request_id
        );

        let mut session = McpHostSession::new("run-1");
        let init = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}});
        session.handle(&init, None).unwrap();
        session
            .handle(
                &json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
                None,
            )
            .unwrap();
        let capabilities = CapabilityAdvertisementV1 {
            protocol_version: muxdock_share_proto::execution::AGENT_BRIDGE_PROTOCOL_VERSION,
            generation: 1,
            capabilities: vec![muxdock_share_proto::execution::ExecutionCapabilityV1 {
                capability_id: "ssh-1".into(),
                kind: muxdock_share_proto::execution::ExecutionCapabilityKindV1::SshTarget,
                label: "ssh".into(),
                operations: vec![ExecutionOperationV1::Execute],
                max_timeout_ms: 10_000,
            }],
        };
        numeric["params"]["arguments"]["run_id"] = json!("run-1");
        let McpAction::ToolCall(call) = session.handle(&numeric, Some(&capabilities)).unwrap()
        else {
            panic!("expected tool call")
        };
        let mismatched = crate::agent_bridge::ToolResult {
            run_id: "other".into(),
            request_id: call.call.request_id.clone(),
            status: crate::agent_bridge::ToolResultStatus::Unknown,
        };
        assert!(session.complete(&mismatched).is_err());
        let matching = crate::agent_bridge::ToolResult {
            run_id: call.call.run_id,
            request_id: call.call.request_id,
            status: crate::agent_bridge::ToolResultStatus::Unknown,
        };
        assert!(session.complete(&matching).is_ok());
    }

    #[test]
    fn file_tools_parse_typed_bounded_calls_and_reject_bad_base64() {
        let read = json!({
            "jsonrpc":"2.0","id":8,"method":"tools/call",
            "params":{"name":READ_FILE_TOOL_NAME,"arguments":{
                "capability_id":"workspace","path_relative":"notes.md",
                "max_bytes":1024,"timeout_ms":1000
            }}
        });
        let parsed = parse_capability_call_with_run_id(&read, Some("run")).unwrap();
        assert_eq!(parsed.call.operation, ExecutionOperationV1::ReadFile);
        let write = json!({
            "jsonrpc":"2.0","id":9,"method":"tools/call",
            "params":{"name":WRITE_FILE_TOOL_NAME,"arguments":{
                "capability_id":"workspace","path_relative":"out.txt",
                "content_base64":"aGVsbG8=","overwrite":false,"timeout_ms":1000
            }}
        });
        let parsed = parse_capability_call_with_run_id(&write, Some("run")).unwrap();
        assert_eq!(parsed.call.operation, ExecutionOperationV1::WriteFile);
        assert_eq!(
            parsed.call.args,
            CapabilityCallArgsV1::WriteFile {
                path_relative: "out.txt".into(),
                bytes: b"hello".to_vec(),
                overwrite: false,
            }
        );
        let mut bad = write;
        bad["params"]["arguments"]["content_base64"] = json!("%%%=");
        assert!(parse_capability_call_with_run_id(&bad, Some("run")).is_err());
    }

    #[test]
    fn file_tool_completion_returns_structured_content_and_unknown_is_non_retryable() {
        let event = CapabilityEventV1::Finished {
            request_id: "run:s:n:8".into(),
            run_id: "run".into(),
            operation: ExecutionOperationV1::ReadFile,
            result: Box::new(CapabilityResultV1::ReadFile {
                bytes: b"hello".to_vec(),
                eof: true,
            }),
        };
        let response = render_capability_result(&json!(8), &event).unwrap();
        assert_eq!(response["result"]["structuredContent"]["eof"], true);
        assert_eq!(response["result"]["isError"], false);
        let failed = CapabilityEventV1::Failed {
            request_id: "run:s:n:8".into(),
            run_id: "run".into(),
            operation: ExecutionOperationV1::ReadFile,
            code: ExecutionErrorCodeV1::ExecutorLost,
            message: "disconnect".into(),
        };
        let response = render_capability_result(&json!(8), &failed).unwrap();
        assert_eq!(response["result"]["isError"], true);
        assert!(
            response["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("do not retry")
        );
    }

    #[test]
    fn tools_list_separates_operations_and_omits_empty_capability_ids() {
        let response = tools_list_response_with_capabilities(
            &json!(1),
            Some(&CapabilityAdvertisementV1 {
                protocol_version: muxdock_share_proto::execution::AGENT_BRIDGE_PROTOCOL_VERSION,
                generation: 1,
                capabilities: vec![
                    muxdock_share_proto::execution::ExecutionCapabilityV1 {
                        capability_id: String::new(),
                        kind: muxdock_share_proto::execution::ExecutionCapabilityKindV1::LocalWorkspace,
                        label: "bad".into(),
                        operations: vec![ExecutionOperationV1::ReadFile],
                        max_timeout_ms: 1000,
                    },
                    muxdock_share_proto::execution::ExecutionCapabilityV1 {
                        capability_id: "reader".into(),
                        kind: muxdock_share_proto::execution::ExecutionCapabilityKindV1::LocalWorkspace,
                        label: "reader".into(),
                        operations: vec![ExecutionOperationV1::ReadFile],
                        max_timeout_ms: 1000,
                    },
                ],
            }),
        );
        assert_eq!(response["result"]["tools"].as_array().unwrap().len(), 1);
        assert_eq!(response["result"]["tools"][0]["name"], READ_FILE_TOOL_NAME);
        assert_eq!(
            response["result"]["tools"][0]["inputSchema"]["properties"]["capability_id"]["enum"],
            json!(["reader"])
        );
    }

    #[test]
    fn renders_unknown_as_non_retryable_mcp_error() {
        let result = crate::agent_bridge::ToolResult {
            run_id: "run-1".into(),
            request_id: "7".into(),
            status: crate::agent_bridge::ToolResultStatus::Unknown,
        };
        let response = render_tools_result(&json!(7), &result);
        assert_eq!(response["result"]["isError"], true);
        assert!(
            response["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("do not retry")
        );
    }
}
