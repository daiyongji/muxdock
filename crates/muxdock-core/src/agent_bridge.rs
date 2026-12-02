//! Provider-neutral Host Agent tool-call types for Agent Bridge.
//!
//! This layer intentionally does not know Claude, Codex, MCP, or SDK wire
//! formats. Provider adapters convert their native tool call into
//! [`ToolCall`], await a `ToolResult`, and render it back into their native
//! result shape.

use muxdock_share_proto::{
    execution::{
        AGENT_BRIDGE_PROTOCOL_VERSION, ExecuteRequestV1, ExecutionErrorCodeV1,
        ExecutionOperationV1, ExecutionResultV1,
    },
    execution_state::{ToolOutcome, ToolReply},
};

/// One provider-neutral request for a Client capability.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolCall {
    pub run_id: String,
    pub request_id: String,
    pub capability_id: String,
    pub cwd_relative: String,
    pub argv: Vec<String>,
    pub timeout_ms: u64,
    /// Optional operation selected by an MCP caller. The initial wire slice
    /// supports execute; the field is retained for future operation routes.
    pub operation: Option<ExecutionOperationV1>,
}

impl ToolCall {
    /// Convert a provider-neutral call into the authenticated Bridge request.
    #[must_use]
    pub fn into_request(self) -> ExecuteRequestV1 {
        ExecuteRequestV1 {
            protocol_version: AGENT_BRIDGE_PROTOCOL_VERSION,
            request_id: self.request_id,
            run_id: self.run_id,
            capability_id: self.capability_id,
            cwd_relative: self.cwd_relative,
            argv: self.argv,
            timeout_ms: self.timeout_ms,
        }
    }
}

/// Provider-neutral result returned to the waiting Host Agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolResult {
    pub run_id: String,
    pub request_id: String,
    pub status: ToolResultStatus,
}

/// Completion state that a provider adapter maps to its native tool result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolResultStatus {
    Completed(ExecutionResultV1),
    Failed {
        code: ExecutionErrorCodeV1,
        message: String,
    },
    Unknown,
}

impl ToolResult {
    /// Convert a correlated Bridge reply into a provider-neutral result.
    #[must_use]
    pub fn from_reply(reply: ToolReply) -> Self {
        let status = match reply.outcome {
            ToolOutcome::Finished(result) => ToolResultStatus::Completed(*result),
            ToolOutcome::Failed { code, message } => ToolResultStatus::Failed { code, message },
            ToolOutcome::Unknown => ToolResultStatus::Unknown,
        };
        Self {
            run_id: reply.run_id,
            request_id: reply.request_id,
            status,
        }
    }

    /// Return the completed process facts when available.
    #[must_use]
    pub fn completed(&self) -> Option<&ExecutionResultV1> {
        match &self.status {
            ToolResultStatus::Completed(result) => Some(result),
            ToolResultStatus::Failed { .. } | ToolResultStatus::Unknown => None,
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use muxdock_share_proto::execution::{ExecutionEventV1, ExecutionTerminationV1};

    #[test]
    fn tool_call_freezes_provider_neutral_request_identity() {
        let call = ToolCall {
            run_id: "run-1".into(),
            request_id: "req-1".into(),
            capability_id: "ssh-1".into(),
            cwd_relative: "src".into(),
            argv: vec!["git".into(), "status".into()],
            timeout_ms: 1_000,
            operation: Some(ExecutionOperationV1::Execute),
        };
        let request = call.into_request();
        assert_eq!(request.protocol_version, AGENT_BRIDGE_PROTOCOL_VERSION);
        assert_eq!(request.request_id, "req-1");
        assert_eq!(request.run_id, "run-1");
    }

    #[test]
    fn tool_result_maps_finished_reply_without_losing_identity() {
        let result = ToolResult::from_reply(ToolReply {
            run_id: "run-2".into(),
            request_id: "req-2".into(),
            outcome: ToolOutcome::Finished(Box::new(ExecutionResultV1 {
                termination: ExecutionTerminationV1 {
                    exit_code: Some(0),
                    signal: None,
                },
                stdout: b"ok".to_vec(),
                stderr: Vec::new(),
                output_truncated: false,
                duration_ms: 2,
            })),
        });
        assert_eq!(result.run_id, "run-2");
        assert_eq!(result.request_id, "req-2");
        assert_eq!(result.completed().unwrap().stdout, b"ok");
    }

    #[test]
    fn unknown_reply_stays_unknown() {
        let result = ToolResult::from_reply(ToolReply {
            run_id: "run-3".into(),
            request_id: "req-3".into(),
            outcome: ToolOutcome::Unknown,
        });
        assert_eq!(result.status, ToolResultStatus::Unknown);
        assert!(result.completed().is_none());
    }

    #[test]
    fn provider_result_does_not_depend_on_event_rendering() {
        let event = ExecutionEventV1::Started {
            request_id: "req".into(),
            run_id: "run".into(),
        };
        assert_eq!(event.request_id(), "req");
    }
}
