//! Bounded endpoint state for the Agent Bridge request/result loop.
//!
//! These state machines consume already authenticated messages. They never
//! open files, spawn commands, grant OS permissions, reconnect, or retry.
//! An executor must enforce its local policy and isolation separately before
//! acting on an admitted request. State is scoped to one room lifetime.

use std::{
    collections::{BTreeMap, BTreeSet},
    error::Error,
    fmt,
};

use sha2::{Digest, Sha256};

use crate::{
    execution::{
        CapabilityAdvertisementV1, CapabilityCallV1, CapabilityEventV1, ExecuteRequestV1,
        ExecutionErrorCodeV1, ExecutionEventV1, ExecutionOperationV1, ExecutionOutputStreamV1,
        ExecutionResultV1, FILE_READ_MAX_BYTES, FILE_WRITE_MAX_BYTES, RESULT_OUTPUT_MAX_BYTES,
    },
    ids::ClientId,
};

/// Bound both request tombstones and cached results for one room lifetime.
pub const REQUESTS_PER_ROOM: usize = 32;

/// Endpoint admission and result-correlation failures, without request content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BridgeStateError {
    InvalidPayload,
    CapabilityDenied,
    Capacity,
    Busy,
    Closed,
    WrongExecutor,
    WrongRequest,
    DuplicateRequest,
    RequestConflict,
    InvalidOrder,
    OutputLimit,
    OutputMismatch,
}

impl fmt::Display for BridgeStateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidPayload => "invalid Agent Bridge payload",
            Self::CapabilityDenied => "Client capability does not permit this request",
            Self::Capacity => "Agent Bridge room request limit reached",
            Self::Busy => "Agent Bridge already has a pending request",
            Self::Closed => "Agent Bridge room is closed",
            Self::WrongExecutor => "result is not from the bound Client Executor",
            Self::WrongRequest => "result does not match the original run and request",
            Self::DuplicateRequest => "request ID has already been used in this room",
            Self::RequestConflict => "request ID was reused with different contents",
            Self::InvalidOrder => "invalid execution event order",
            Self::OutputLimit => "execution output exceeds the endpoint limit",
            Self::OutputMismatch => "completion differs from observed output",
        })
    }
}

impl Error for BridgeStateError {}

/// Provider-independent result for a waiting native tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolReply {
    pub run_id: String,
    pub request_id: String,
    pub outcome: ToolOutcome,
}

/// Unknown completion is distinct from command failure or successful stopping.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolOutcome {
    Finished(Box<ExecutionResultV1>),
    Failed {
        code: ExecutionErrorCodeV1,
        message: String,
    },
    Unknown,
}

struct PendingCall {
    run_id: String,
    request_id: String,
    operation: ExecutionOperationV1,
    read_max_bytes: Option<u64>,
    write_bytes_len: Option<usize>,
    started: bool,
    next_sequence: u64,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

impl PendingCall {
    fn new(call: &CapabilityCallV1) -> Self {
        let (read_max_bytes, write_bytes_len) = match &call.args {
            crate::execution::CapabilityCallArgsV1::ReadFile { max_bytes, .. } => {
                (Some(*max_bytes), None)
            }
            crate::execution::CapabilityCallArgsV1::WriteFile { bytes, .. } => {
                (None, Some(bytes.len()))
            }
            crate::execution::CapabilityCallArgsV1::Execute { .. } => (None, None),
        };
        Self {
            run_id: call.run_id.clone(),
            request_id: call.request_id.clone(),
            operation: call.operation,
            read_max_bytes,
            write_bytes_len,
            started: false,
            next_sequence: 1,
            stdout: Vec::new(),
            stderr: Vec::new(),
        }
    }

    fn reply(self, outcome: ToolOutcome) -> ToolReply {
        ToolReply {
            run_id: self.run_id,
            request_id: self.request_id,
            outcome,
        }
    }

    fn accept(
        &mut self,
        event: &ExecutionEventV1,
    ) -> Result<Option<ToolOutcome>, BridgeStateError> {
        if event.run_id() != self.run_id || event.request_id() != self.request_id {
            return Err(BridgeStateError::WrongRequest);
        }
        match event {
            ExecutionEventV1::Started { .. } => {
                if self.started {
                    return Err(BridgeStateError::InvalidOrder);
                }
                self.started = true;
                Ok(None)
            }
            ExecutionEventV1::Output {
                sequence,
                stream,
                bytes,
                ..
            } => {
                if !self.started || *sequence != self.next_sequence {
                    return Err(BridgeStateError::InvalidOrder);
                }
                let next = sequence
                    .checked_add(1)
                    .ok_or(BridgeStateError::InvalidOrder)?;
                if self
                    .stdout
                    .len()
                    .saturating_add(self.stderr.len())
                    .saturating_add(bytes.len())
                    > RESULT_OUTPUT_MAX_BYTES
                {
                    return Err(BridgeStateError::OutputLimit);
                }
                match stream {
                    ExecutionOutputStreamV1::Stdout => self.stdout.extend_from_slice(bytes),
                    ExecutionOutputStreamV1::Stderr => self.stderr.extend_from_slice(bytes),
                }
                self.next_sequence = next;
                Ok(None)
            }
            ExecutionEventV1::Finished { result, .. } => {
                if !self.started {
                    return Err(BridgeStateError::InvalidOrder);
                }
                // Streaming may be omitted, but every observed byte must agree
                // with the final bounded result supplied to the waiting Agent.
                if !result.stdout.starts_with(&self.stdout)
                    || !result.stderr.starts_with(&self.stderr)
                {
                    return Err(BridgeStateError::OutputMismatch);
                }
                Ok(Some(ToolOutcome::Finished(result.clone())))
            }
            ExecutionEventV1::Failed { code, message, .. } => {
                if *code == ExecutionErrorCodeV1::ExecutorLost {
                    Ok(Some(ToolOutcome::Unknown))
                } else {
                    Ok(Some(ToolOutcome::Failed {
                        code: *code,
                        message: message.clone(),
                    }))
                }
            }
        }
    }
}

/// Host-side request correlation bound to a single authenticated Executor.
pub struct HostSession {
    executor: ClientId,
    capabilities: CapabilityAdvertisementV1,
    seen: BTreeSet<String>,
    pending: Option<PendingCall>,
    closed: bool,
}

impl HostSession {
    /// Pin the Executor identity and its capability advertisement for this room.
    ///
    /// # Errors
    /// Returns an error when the advertisement is invalid.
    pub fn new(
        executor: ClientId,
        capabilities: CapabilityAdvertisementV1,
    ) -> Result<Self, BridgeStateError> {
        capabilities
            .validate()
            .map_err(|_| BridgeStateError::InvalidPayload)?;
        Ok(Self {
            executor,
            capabilities,
            seen: BTreeSet::new(),
            pending: None,
            closed: false,
        })
    }

    /// Return the Client capability advertisement without exposing its local
    /// path, address, username, or credentials.
    #[must_use]
    pub const fn capabilities(&self) -> &CapabilityAdvertisementV1 {
        &self.capabilities
    }

    /// Reserve a request before sending it. A failed send must close the session.
    ///
    /// # Errors
    /// Rejects closed/busy rooms, reused IDs, invalid requests and denied capabilities.
    pub fn begin(&mut self, request: &ExecuteRequestV1) -> Result<(), BridgeStateError> {
        self.begin_call(&request.clone().into())
    }

    /// Reserve one typed capability operation while preserving the same
    /// request/run correlation and room bounds as Execute.
    ///
    /// # Errors
    /// Rejects closed/busy rooms, reused IDs, invalid operations, and denied
    /// capabilities.
    pub fn begin_call(&mut self, call: &CapabilityCallV1) -> Result<(), BridgeStateError> {
        if self.closed {
            return Err(BridgeStateError::Closed);
        }
        validate_capability_call(&self.capabilities, call)?;
        if self.seen.contains(&call.request_id) {
            return Err(BridgeStateError::DuplicateRequest);
        }
        if self.pending.is_some() {
            return Err(BridgeStateError::Busy);
        }
        if self.seen.len() >= REQUESTS_PER_ROOM {
            return Err(BridgeStateError::Capacity);
        }
        self.seen.insert(call.request_id.clone());
        self.pending = Some(PendingCall::new(call));
        Ok(())
    }

    /// Consume an authenticated event and return at most one correlated tool reply.
    ///
    /// # Errors
    /// Rejects other Executors/runs/requests, duplicate or unordered events and
    /// excessive or contradictory output without advancing the pending call.
    pub fn receive(
        &mut self,
        executor: ClientId,
        event: &ExecutionEventV1,
    ) -> Result<Option<ToolReply>, BridgeStateError> {
        if self.closed {
            return Err(BridgeStateError::Closed);
        }
        if executor != self.executor {
            return Err(BridgeStateError::WrongExecutor);
        }
        event
            .validate()
            .map_err(|_| BridgeStateError::InvalidPayload)?;
        let pending = self
            .pending
            .as_mut()
            .ok_or(BridgeStateError::WrongRequest)?;
        if pending.operation != ExecutionOperationV1::Execute {
            return Err(BridgeStateError::InvalidPayload);
        }
        let Some(outcome) = pending.accept(event)? else {
            return Ok(None);
        };
        let pending = self.pending.take().ok_or(BridgeStateError::WrongRequest)?;
        Ok(Some(pending.reply(outcome)))
    }

    /// Consume one authenticated terminal event for a typed non-command call.
    ///
    /// Execute events continue through [`Self::receive`]. File capability
    /// events are returned intact so the caller can map their typed result.
    ///
    /// # Errors
    /// Rejects closed sessions, foreign Executors, invalid event order, or
    /// mismatched run/request/operation identities.
    pub fn receive_call(
        &mut self,
        executor: ClientId,
        event: &CapabilityEventV1,
    ) -> Result<Option<CapabilityEventV1>, BridgeStateError> {
        if self.closed {
            return Err(BridgeStateError::Closed);
        }
        if executor != self.executor {
            return Err(BridgeStateError::WrongExecutor);
        }
        event
            .validate()
            .map_err(|_| BridgeStateError::InvalidPayload)?;
        let pending = self
            .pending
            .as_mut()
            .ok_or(BridgeStateError::WrongRequest)?;
        if pending.operation == ExecutionOperationV1::Execute
            || pending.run_id != event.run_id()
            || pending.request_id != event.request_id()
            || pending.operation != event.operation()
        {
            return Err(BridgeStateError::WrongRequest);
        }
        match event {
            CapabilityEventV1::Started { .. } => {
                if pending.started {
                    return Err(BridgeStateError::InvalidOrder);
                }
                pending.started = true;
                Ok(None)
            }
            CapabilityEventV1::Finished { .. } | CapabilityEventV1::Failed { .. } => {
                if !pending.started {
                    return Err(BridgeStateError::InvalidOrder);
                }
                if let CapabilityEventV1::Finished { result, .. } = event {
                    match (pending.operation, result.as_ref()) {
                        (
                            ExecutionOperationV1::ReadFile,
                            crate::execution::CapabilityResultV1::ReadFile { bytes, .. },
                        ) => {
                            if pending
                                .read_max_bytes
                                .is_none_or(|max| bytes.len() as u64 > max)
                            {
                                return Err(BridgeStateError::OutputLimit);
                            }
                            if bytes.len() > FILE_READ_MAX_BYTES {
                                return Err(BridgeStateError::OutputLimit);
                            }
                        }
                        (
                            ExecutionOperationV1::WriteFile,
                            crate::execution::CapabilityResultV1::WriteFile { bytes_written },
                        ) => {
                            if pending.write_bytes_len != usize::try_from(*bytes_written).ok()
                                || *bytes_written > FILE_WRITE_MAX_BYTES as u64
                            {
                                return Err(BridgeStateError::OutputMismatch);
                            }
                        }
                        (ExecutionOperationV1::Execute, _) => {
                            return Err(BridgeStateError::InvalidPayload);
                        }
                        _ => return Err(BridgeStateError::OutputMismatch),
                    }
                }
                self.pending.take();
                Ok(Some(event.clone()))
            }
            CapabilityEventV1::Output { .. } => Err(BridgeStateError::InvalidOrder),
        }
    }

    /// Resolve a lost connection, timeout or failed send as unknown, exactly once.
    /// This grants no retry and makes no claim about process termination.
    pub fn disconnect(&mut self) -> Option<ToolReply> {
        self.closed = true;
        self.pending
            .take()
            .map(|pending| pending.reply(ToolOutcome::Unknown))
    }
}

/// A duplicate must never reach the process launcher a second time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Admission {
    Execute,
    AlreadyAccepted,
    Replay(Box<ExecutionEventV1>),
    CapabilityReplay(Box<CapabilityEventV1>),
}

struct AcceptedRequest {
    fingerprint: [u8; 32],
    run_id: String,
    operation: ExecutionOperationV1,
    completion: Option<Box<CapabilityEventV1>>,
}

/// In-memory request deduplication for one Client Executor room.
///
/// `Execute` is only a protocol admission, not permission to spawn. The caller
/// must enforce Client-owned tool policy and isolation before creating a child.
/// A new room cannot recover these records or safely replay historical work.
pub struct ExecutorGate {
    capabilities: CapabilityAdvertisementV1,
    accepted: BTreeMap<String, AcceptedRequest>,
    closed: bool,
}

impl ExecutorGate {
    /// Fix the explicitly advertised capabilities for this room.
    ///
    /// # Errors
    /// Rejects an invalid capability advertisement.
    pub fn new(capabilities: CapabilityAdvertisementV1) -> Result<Self, BridgeStateError> {
        capabilities
            .validate()
            .map_err(|_| BridgeStateError::InvalidPayload)?;
        Ok(Self {
            capabilities,
            accepted: BTreeMap::new(),
            closed: false,
        })
    }

    /// Record request identity before any execution, or return its existing state.
    ///
    /// # Errors
    /// Rejects changed contents under an old ID, denied capabilities, capacity,
    /// closed rooms, or malformed wire requests.
    pub fn admit(&mut self, request: &ExecuteRequestV1) -> Result<Admission, BridgeStateError> {
        match self.admit_call(&request.clone().into())? {
            Admission::Execute => Ok(Admission::Execute),
            Admission::AlreadyAccepted => Ok(Admission::AlreadyAccepted),
            Admission::CapabilityReplay(event) => {
                let event = ExecutionEventV1::try_from(*event)
                    .map_err(|_| BridgeStateError::InvalidPayload)?;
                Ok(Admission::Replay(Box::new(event)))
            }
            Admission::Replay(_) => Err(BridgeStateError::InvalidPayload),
        }
    }

    /// Admit a typed capability operation using the same bounded identity
    /// ledger as the legacy Execute request.
    ///
    /// # Errors
    /// Rejects changed contents under an old ID, denied capabilities, capacity,
    /// closed rooms, or malformed wire calls.
    pub fn admit_call(&mut self, call: &CapabilityCallV1) -> Result<Admission, BridgeStateError> {
        if self.closed {
            return Err(BridgeStateError::Closed);
        }
        validate_capability_call(&self.capabilities, call)?;
        let bytes = postcard::to_stdvec(call).map_err(|_| BridgeStateError::InvalidPayload)?;
        let fingerprint: [u8; 32] = Sha256::digest(bytes).into();
        if let Some(previous) = self.accepted.get(&call.request_id) {
            if previous.fingerprint != fingerprint {
                return Err(BridgeStateError::RequestConflict);
            }
            return Ok(previous
                .completion
                .as_ref()
                .map_or(Admission::AlreadyAccepted, |event| {
                    Admission::CapabilityReplay(event.clone())
                }));
        }
        if self.accepted.len() >= REQUESTS_PER_ROOM {
            return Err(BridgeStateError::Capacity);
        }
        self.accepted.insert(
            call.request_id.clone(),
            AcceptedRequest {
                fingerprint,
                run_id: call.run_id.clone(),
                operation: call.operation,
                completion: None,
            },
        );
        Ok(Admission::Execute)
    }

    /// Save the original completion before sending it; duplicates replay those bytes.
    ///
    /// # Errors
    /// Rejects nonterminal, foreign, conflicting or invalid completions.
    pub fn complete(&mut self, event: ExecutionEventV1) -> Result<(), BridgeStateError> {
        self.complete_call(event.into())
    }

    /// Save one generic terminal completion before sending it; duplicates
    /// replay the exact typed event without changing its operation.
    ///
    /// # Errors
    /// Rejects nonterminal, foreign, conflicting, or invalid completions.
    pub fn complete_call(&mut self, event: CapabilityEventV1) -> Result<(), BridgeStateError> {
        if self.closed {
            return Err(BridgeStateError::Closed);
        }
        event
            .validate()
            .map_err(|_| BridgeStateError::InvalidPayload)?;
        if !matches!(
            event,
            CapabilityEventV1::Finished { .. } | CapabilityEventV1::Failed { .. }
        ) {
            return Err(BridgeStateError::InvalidOrder);
        }
        let accepted = self
            .accepted
            .get_mut(event.request_id())
            .ok_or(BridgeStateError::WrongRequest)?;
        if accepted.run_id != event.run_id() || accepted.operation != event.operation() {
            return Err(BridgeStateError::WrongRequest);
        }
        if let Some(previous) = &accepted.completion {
            return if previous.as_ref() == &event {
                Ok(())
            } else {
                Err(BridgeStateError::RequestConflict)
            };
        }
        accepted.completion = Some(Box::new(event));
        Ok(())
    }

    /// Revoke future admission after transport loss, without claiming child exit.
    pub fn disconnect(&mut self) {
        self.closed = true;
    }
}

fn validate_capability_call(
    capabilities: &CapabilityAdvertisementV1,
    call: &CapabilityCallV1,
) -> Result<(), BridgeStateError> {
    call.validate()
        .map_err(|_| BridgeStateError::InvalidPayload)?;
    let allowed = capabilities.capabilities.iter().any(|capability| {
        capability.capability_id == call.capability_id
            && capability.operations.contains(&call.operation)
            && call.timeout_ms <= capability.max_timeout_ms
    });
    if allowed {
        Ok(())
    } else {
        Err(BridgeStateError::CapabilityDenied)
    }
}

#[cfg(test)]
#[path = "execution_state_tests.rs"]
mod tests;
