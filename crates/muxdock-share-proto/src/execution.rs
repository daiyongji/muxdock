//! Wire types for the Agent Bridge execution channel.
//!
//! Agent Bridge is separate from the host-authoritative terminal relay. The
//! Host Agent sends a capability-scoped request through the broker; the Client
//! Executor performs it locally or through one of its explicitly advertised
//! SSH targets and returns structured events through the same broker.

use serde::{Deserialize, Serialize};
use std::{collections::HashSet, error::Error, fmt};

/// Major version of the Agent Bridge execution protocol.
pub const AGENT_BRIDGE_PROTOCOL_VERSION: u16 = 1;

const ID_MAX_BYTES: usize = 128;
const LABEL_MAX_BYTES: usize = 256;
const CWD_MAX_BYTES: usize = 4096;
const ARG_MAX_BYTES: usize = 64 * 1024;
const ARGV_MAX_BYTES: usize = 256 * 1024;
/// Maximum bytes in one streaming output event.
pub const OUTPUT_CHUNK_MAX_BYTES: usize = 64 * 1024;
/// Maximum combined stdout and stderr bytes in a final result.
pub const RESULT_OUTPUT_MAX_BYTES: usize = 128 * 1024;
const ERROR_MESSAGE_MAX_BYTES: usize = 4096;
const MAX_TIMEOUT_MS: u64 = 60 * 60 * 1000;
const MAX_CAPABILITIES: usize = 64;
/// Maximum bytes returned by one read-file capability call.
pub const FILE_READ_MAX_BYTES: usize = 128 * 1024;
/// Maximum bytes accepted by one write-file capability call.
pub const FILE_WRITE_MAX_BYTES: usize = 32 * 1024;

/// A capability that the Client Executor has explicitly exposed to the Host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionCapabilityKindV1 {
    /// A local workspace selected by the Client user.
    LocalWorkspace,
    /// An SSH destination selected by the Client user.
    SshTarget,
}

/// An operation that a capability may accept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionOperationV1 {
    Execute,
    ReadFile,
    WriteFile,
}

/// One opaque capability advertised by a Client Executor.
///
/// The wire object deliberately contains no real local path, SSH address,
/// username, key, or credential. The Client maps the opaque ID to its local
/// policy and target. `label` is a user-facing description chosen by the
/// Client and must not be treated as an authority by the Host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionCapabilityV1 {
    pub capability_id: String,
    pub kind: ExecutionCapabilityKindV1,
    pub label: String,
    pub operations: Vec<ExecutionOperationV1>,
    pub max_timeout_ms: u64,
}

/// The Client's current capability set.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityAdvertisementV1 {
    pub protocol_version: u16,
    pub generation: u64,
    pub capabilities: Vec<ExecutionCapabilityV1>,
}

/// A structured program request. `cwd_relative` is interpreted relative to
/// the selected capability root; it is never an absolute filesystem path.
///
/// This is a portable lexical wire check only. The Client remains responsible
/// for enforcing the capability root with an OS sandbox or equivalent policy;
/// validating this field does not grant or enforce filesystem confinement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecuteRequestV1 {
    pub protocol_version: u16,
    pub request_id: String,
    pub run_id: String,
    pub capability_id: String,
    pub cwd_relative: String,
    pub argv: Vec<String>,
    pub timeout_ms: u64,
}

/// Typed, bounded arguments for one capability operation.
///
/// This intentionally does not use JSON or an unbounded key/value map: every
/// operation has a fixed schema and a byte bound before it can cross the Broker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CapabilityCallArgsV1 {
    Execute {
        cwd_relative: String,
        argv: Vec<String>,
    },
    ReadFile {
        path_relative: String,
        max_bytes: u64,
    },
    WriteFile {
        path_relative: String,
        bytes: Vec<u8>,
        overwrite: bool,
    },
}

/// Generic capability operation request. `ExecuteRequestV1` remains the
/// compatibility shape for the existing command route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityCallV1 {
    pub protocol_version: u16,
    pub request_id: String,
    pub run_id: String,
    pub capability_id: String,
    pub operation: ExecutionOperationV1,
    pub args: CapabilityCallArgsV1,
    pub timeout_ms: u64,
}

/// Bounded terminal value for non-command capability calls.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CapabilityResultV1 {
    Execute(ExecutionResultV1),
    ReadFile { bytes: Vec<u8>, eof: bool },
    WriteFile { bytes_written: u64 },
}

/// Generic terminal/progress event. Existing `ExecutionEventV1` converts to
/// the Execute variant without changing the established wire shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CapabilityEventV1 {
    Started {
        request_id: String,
        run_id: String,
        operation: ExecutionOperationV1,
    },
    Output {
        request_id: String,
        run_id: String,
        operation: ExecutionOperationV1,
        sequence: u64,
        stream: ExecutionOutputStreamV1,
        bytes: Vec<u8>,
    },
    Finished {
        request_id: String,
        run_id: String,
        operation: ExecutionOperationV1,
        result: Box<CapabilityResultV1>,
    },
    Failed {
        request_id: String,
        run_id: String,
        operation: ExecutionOperationV1,
        code: ExecutionErrorCodeV1,
        message: String,
    },
}

/// Cancel a previously accepted request.
///
/// Cancellation is best effort. If the Client has already lost the process or
/// result, it reports that outcome instead of allowing the Host to assume the
/// operation was undone.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelRequestV1 {
    pub protocol_version: u16,
    pub request_id: String,
    pub run_id: String,
}

/// Which output stream produced one event chunk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionOutputStreamV1 {
    Stdout,
    Stderr,
}

/// Why a request could not produce a normal process result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionErrorCodeV1 {
    InvalidRequest,
    CapabilityDenied,
    SpawnFailed,
    TimedOut,
    Cancelled,
    OutputLimit,
    ExecutorLost,
    Internal,
}

/// Process termination facts returned to the Host Agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionTerminationV1 {
    pub exit_code: Option<i32>,
    pub signal: Option<String>,
}

/// The bounded structured result that closes a tool request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExecutionResultV1 {
    pub termination: ExecutionTerminationV1,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub output_truncated: bool,
    pub duration_ms: u64,
}

/// A result or progress event correlated to exactly one request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExecutionEventV1 {
    Started {
        request_id: String,
        run_id: String,
    },
    Output {
        request_id: String,
        run_id: String,
        sequence: u64,
        stream: ExecutionOutputStreamV1,
        bytes: Vec<u8>,
    },
    Finished {
        request_id: String,
        run_id: String,
        result: Box<ExecutionResultV1>,
    },
    Failed {
        request_id: String,
        run_id: String,
        code: ExecutionErrorCodeV1,
        message: String,
    },
}

impl ExecutionEventV1 {
    /// Return the request correlation identifier carried by this event.
    #[must_use]
    pub fn request_id(&self) -> &str {
        match self {
            Self::Started { request_id, .. }
            | Self::Output { request_id, .. }
            | Self::Finished { request_id, .. }
            | Self::Failed { request_id, .. } => request_id,
        }
    }

    /// Return the Agent run correlation identifier carried by this event.
    #[must_use]
    pub fn run_id(&self) -> &str {
        match self {
            Self::Started { run_id, .. }
            | Self::Output { run_id, .. }
            | Self::Finished { run_id, .. }
            | Self::Failed { run_id, .. } => run_id,
        }
    }
}

/// Validation failures for Agent Bridge wire values.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecutionValidationError {
    ProtocolVersion,
    EmptyField(&'static str),
    FieldTooLarge(&'static str),
    InvalidRelativePath,
    EmptyArgv,
    TimeoutOutOfRange,
    EmptyOutput,
    InvalidSequence,
    MissingTermination,
    OperationMismatch,
    FileSizeOutOfRange,
}

impl fmt::Display for ExecutionValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ProtocolVersion => f.write_str("unsupported Agent Bridge protocol version"),
            Self::EmptyField(field) => write!(f, "{field} must not be empty"),
            Self::FieldTooLarge(field) => write!(f, "{field} exceeds its protocol limit"),
            Self::InvalidRelativePath => f.write_str("cwd_relative must be a safe relative path"),
            Self::EmptyArgv => f.write_str("argv must contain at least one argument"),
            Self::TimeoutOutOfRange => f.write_str("timeout_ms is outside the allowed range"),
            Self::EmptyOutput => f.write_str("output event bytes must not be empty"),
            Self::InvalidSequence => f.write_str("output sequence must be non-zero"),
            Self::MissingTermination => {
                f.write_str("execution termination must include an exit code or signal")
            }
            Self::OperationMismatch => {
                f.write_str("capability operation and arguments do not match")
            }
            Self::FileSizeOutOfRange => f.write_str("file capability size is outside its bound"),
        }
    }
}

impl Error for ExecutionValidationError {}

impl CapabilityAdvertisementV1 {
    /// Validate the capability list before it is advertised or accepted.
    ///
    /// # Errors
    ///
    /// Returns [`ExecutionValidationError`] when the protocol version or any
    /// advertised capability violates a wire bound.
    pub fn validate(&self) -> Result<(), ExecutionValidationError> {
        if self.protocol_version != AGENT_BRIDGE_PROTOCOL_VERSION {
            return Err(ExecutionValidationError::ProtocolVersion);
        }
        if self.generation == 0 {
            return Err(ExecutionValidationError::InvalidSequence);
        }
        if self.capabilities.len() > MAX_CAPABILITIES {
            return Err(ExecutionValidationError::FieldTooLarge("capabilities"));
        }
        let mut capability_ids = HashSet::with_capacity(self.capabilities.len());
        for capability in &self.capabilities {
            capability.validate()?;
            if !capability_ids.insert(&capability.capability_id) {
                return Err(ExecutionValidationError::EmptyField(
                    "duplicate capability_id",
                ));
            }
        }
        Ok(())
    }
}

impl ExecutionCapabilityV1 {
    /// Validate one opaque capability.
    ///
    /// # Errors
    ///
    /// Returns [`ExecutionValidationError`] when an identifier, label,
    /// operation list, or timeout is invalid.
    pub fn validate(&self) -> Result<(), ExecutionValidationError> {
        validate_text(&self.capability_id, "capability_id", ID_MAX_BYTES, true)?;
        validate_text(&self.label, "label", LABEL_MAX_BYTES, true)?;
        if self.operations.is_empty() {
            return Err(ExecutionValidationError::EmptyField("operations"));
        }
        if self.operations.len() > 3 {
            return Err(ExecutionValidationError::FieldTooLarge("operations"));
        }
        let mut operations = HashSet::with_capacity(self.operations.len());
        if self
            .operations
            .iter()
            .any(|operation| !operations.insert(*operation))
        {
            return Err(ExecutionValidationError::EmptyField("duplicate operation"));
        }
        if self.max_timeout_ms == 0 || self.max_timeout_ms > MAX_TIMEOUT_MS {
            return Err(ExecutionValidationError::TimeoutOutOfRange);
        }
        Ok(())
    }
}

impl ExecuteRequestV1 {
    /// Validate a request without resolving the capability on the Client.
    ///
    /// # Errors
    ///
    /// Returns [`ExecutionValidationError`] when the request contains an
    /// unsupported version, unsafe path, oversized argv, or invalid timeout.
    pub fn validate(&self) -> Result<(), ExecutionValidationError> {
        if self.protocol_version != AGENT_BRIDGE_PROTOCOL_VERSION {
            return Err(ExecutionValidationError::ProtocolVersion);
        }
        validate_text(&self.request_id, "request_id", ID_MAX_BYTES, true)?;
        validate_text(&self.run_id, "run_id", ID_MAX_BYTES, true)?;
        validate_text(&self.capability_id, "capability_id", ID_MAX_BYTES, true)?;
        validate_relative_path(&self.cwd_relative)?;
        if self.argv.is_empty() {
            return Err(ExecutionValidationError::EmptyArgv);
        }
        if self.argv.len() > 256 {
            return Err(ExecutionValidationError::FieldTooLarge("argv"));
        }
        let mut total = 0_usize;
        for (index, arg) in self.argv.iter().enumerate() {
            validate_text(arg, "argv item", ARG_MAX_BYTES, index == 0)?;
            total = total
                .checked_add(arg.len())
                .and_then(|n| n.checked_add(1))
                .ok_or(ExecutionValidationError::FieldTooLarge("argv"))?;
        }
        if total > ARGV_MAX_BYTES {
            return Err(ExecutionValidationError::FieldTooLarge("argv"));
        }
        if self.timeout_ms == 0 || self.timeout_ms > MAX_TIMEOUT_MS {
            return Err(ExecutionValidationError::TimeoutOutOfRange);
        }
        Ok(())
    }
}

impl CapabilityCallV1 {
    /// Validate the generic operation and its typed, bounded arguments.
    ///
    /// # Errors
    /// Returns a validation error when the operation and typed arguments do
    /// not match or exceed protocol bounds.
    pub fn validate(&self) -> Result<(), ExecutionValidationError> {
        if self.protocol_version != AGENT_BRIDGE_PROTOCOL_VERSION {
            return Err(ExecutionValidationError::ProtocolVersion);
        }
        validate_text(&self.request_id, "request_id", ID_MAX_BYTES, true)?;
        validate_text(&self.run_id, "run_id", ID_MAX_BYTES, true)?;
        validate_text(&self.capability_id, "capability_id", ID_MAX_BYTES, true)?;
        if self.timeout_ms == 0 || self.timeout_ms > MAX_TIMEOUT_MS {
            return Err(ExecutionValidationError::TimeoutOutOfRange);
        }
        match (&self.operation, &self.args) {
            (
                ExecutionOperationV1::Execute,
                CapabilityCallArgsV1::Execute { cwd_relative, argv },
            ) => {
                validate_relative_path(cwd_relative)?;
                validate_argv(argv)
            }
            (
                ExecutionOperationV1::ReadFile,
                CapabilityCallArgsV1::ReadFile {
                    path_relative,
                    max_bytes,
                },
            ) => {
                validate_file_relative_path(path_relative)?;
                if *max_bytes == 0 || *max_bytes > FILE_READ_MAX_BYTES as u64 {
                    return Err(ExecutionValidationError::FileSizeOutOfRange);
                }
                Ok(())
            }
            (
                ExecutionOperationV1::WriteFile,
                CapabilityCallArgsV1::WriteFile {
                    path_relative,
                    bytes,
                    ..
                },
            ) => {
                validate_file_relative_path(path_relative)?;
                if bytes.len() > FILE_WRITE_MAX_BYTES {
                    return Err(ExecutionValidationError::FileSizeOutOfRange);
                }
                Ok(())
            }
            _ => Err(ExecutionValidationError::OperationMismatch),
        }
    }
}

impl CapabilityResultV1 {
    /// # Errors
    /// Returns a validation error when the result exceeds its operation bound.
    pub fn validate(&self) -> Result<(), ExecutionValidationError> {
        match self {
            Self::Execute(result) => result.validate(),
            Self::ReadFile { bytes, .. } => {
                if bytes.len() > FILE_READ_MAX_BYTES {
                    Err(ExecutionValidationError::FileSizeOutOfRange)
                } else {
                    Ok(())
                }
            }
            Self::WriteFile { bytes_written } => {
                if *bytes_written > FILE_WRITE_MAX_BYTES as u64 {
                    Err(ExecutionValidationError::FileSizeOutOfRange)
                } else {
                    Ok(())
                }
            }
        }
    }
}

impl CapabilityEventV1 {
    #[must_use]
    pub fn request_id(&self) -> &str {
        match self {
            Self::Started { request_id, .. }
            | Self::Output { request_id, .. }
            | Self::Finished { request_id, .. }
            | Self::Failed { request_id, .. } => request_id,
        }
    }

    #[must_use]
    pub fn run_id(&self) -> &str {
        match self {
            Self::Started { run_id, .. }
            | Self::Output { run_id, .. }
            | Self::Finished { run_id, .. }
            | Self::Failed { run_id, .. } => run_id,
        }
    }

    #[must_use]
    pub fn operation(&self) -> ExecutionOperationV1 {
        match self {
            Self::Started { operation, .. }
            | Self::Output { operation, .. }
            | Self::Finished { operation, .. }
            | Self::Failed { operation, .. } => *operation,
        }
    }

    /// # Errors
    /// Returns a validation error when the event correlation or result is
    /// malformed or exceeds its operation bound.
    pub fn validate(&self) -> Result<(), ExecutionValidationError> {
        validate_text(self.request_id(), "request_id", ID_MAX_BYTES, true)?;
        validate_text(self.run_id(), "run_id", ID_MAX_BYTES, true)?;
        match self {
            Self::Started { operation, .. } => {
                if matches!(
                    *operation,
                    ExecutionOperationV1::Execute
                        | ExecutionOperationV1::ReadFile
                        | ExecutionOperationV1::WriteFile
                ) {
                    Ok(())
                } else {
                    Err(ExecutionValidationError::OperationMismatch)
                }
            }
            Self::Output {
                operation,
                sequence,
                bytes,
                ..
            } => {
                if *operation != ExecutionOperationV1::Execute || *sequence == 0 {
                    return Err(ExecutionValidationError::OperationMismatch);
                }
                if bytes.is_empty() {
                    return Err(ExecutionValidationError::EmptyOutput);
                }
                if bytes.len() > OUTPUT_CHUNK_MAX_BYTES {
                    return Err(ExecutionValidationError::FieldTooLarge("output chunk"));
                }
                Ok(())
            }
            Self::Finished {
                operation, result, ..
            } => {
                result.validate()?;
                validate_operation_result(*operation, result)
            }
            Self::Failed { message, .. } => {
                validate_text(message, "error message", ERROR_MESSAGE_MAX_BYTES, true)
            }
        }
    }
}

fn validate_operation_result(
    operation: ExecutionOperationV1,
    result: &CapabilityResultV1,
) -> Result<(), ExecutionValidationError> {
    let matches = matches!(
        (operation, result),
        (
            ExecutionOperationV1::Execute,
            CapabilityResultV1::Execute(_)
        ) | (
            ExecutionOperationV1::ReadFile,
            CapabilityResultV1::ReadFile { .. }
        ) | (
            ExecutionOperationV1::WriteFile,
            CapabilityResultV1::WriteFile { .. }
        )
    );
    matches
        .then_some(())
        .ok_or(ExecutionValidationError::OperationMismatch)
}

fn validate_argv(argv: &[String]) -> Result<(), ExecutionValidationError> {
    if argv.is_empty() {
        return Err(ExecutionValidationError::EmptyArgv);
    }
    if argv.len() > 256 {
        return Err(ExecutionValidationError::FieldTooLarge("argv"));
    }
    let mut total = 0_usize;
    for (index, arg) in argv.iter().enumerate() {
        validate_text(arg, "argv item", ARG_MAX_BYTES, index == 0)?;
        total = total
            .checked_add(arg.len())
            .and_then(|n| n.checked_add(1))
            .ok_or(ExecutionValidationError::FieldTooLarge("argv"))?;
    }
    if total > ARGV_MAX_BYTES {
        return Err(ExecutionValidationError::FieldTooLarge("argv"));
    }
    Ok(())
}

impl From<ExecuteRequestV1> for CapabilityCallV1 {
    fn from(request: ExecuteRequestV1) -> Self {
        Self {
            protocol_version: request.protocol_version,
            request_id: request.request_id,
            run_id: request.run_id,
            capability_id: request.capability_id,
            operation: ExecutionOperationV1::Execute,
            args: CapabilityCallArgsV1::Execute {
                cwd_relative: request.cwd_relative,
                argv: request.argv,
            },
            timeout_ms: request.timeout_ms,
        }
    }
}

impl TryFrom<CapabilityCallV1> for ExecuteRequestV1 {
    type Error = ExecutionValidationError;

    fn try_from(call: CapabilityCallV1) -> Result<Self, Self::Error> {
        call.validate()?;
        let CapabilityCallV1 {
            protocol_version,
            request_id,
            run_id,
            capability_id,
            args: CapabilityCallArgsV1::Execute { cwd_relative, argv },
            timeout_ms,
            ..
        } = call
        else {
            return Err(ExecutionValidationError::OperationMismatch);
        };
        Ok(Self {
            protocol_version,
            request_id,
            run_id,
            capability_id,
            cwd_relative,
            argv,
            timeout_ms,
        })
    }
}

impl From<ExecutionEventV1> for CapabilityEventV1 {
    fn from(event: ExecutionEventV1) -> Self {
        match event {
            ExecutionEventV1::Started { request_id, run_id } => Self::Started {
                request_id,
                run_id,
                operation: ExecutionOperationV1::Execute,
            },
            ExecutionEventV1::Output {
                request_id,
                run_id,
                sequence,
                stream,
                bytes,
            } => Self::Output {
                request_id,
                run_id,
                operation: ExecutionOperationV1::Execute,
                sequence,
                stream,
                bytes,
            },
            ExecutionEventV1::Finished {
                request_id,
                run_id,
                result,
            } => Self::Finished {
                request_id,
                run_id,
                operation: ExecutionOperationV1::Execute,
                result: Box::new(CapabilityResultV1::Execute(*result)),
            },
            ExecutionEventV1::Failed {
                request_id,
                run_id,
                code,
                message,
            } => Self::Failed {
                request_id,
                run_id,
                operation: ExecutionOperationV1::Execute,
                code,
                message,
            },
        }
    }
}

impl TryFrom<CapabilityEventV1> for ExecutionEventV1 {
    type Error = ExecutionValidationError;

    fn try_from(event: CapabilityEventV1) -> Result<Self, Self::Error> {
        event.validate()?;
        match event {
            CapabilityEventV1::Started {
                request_id,
                run_id,
                operation: ExecutionOperationV1::Execute,
            } => Ok(Self::Started { request_id, run_id }),
            CapabilityEventV1::Finished {
                request_id,
                run_id,
                operation: ExecutionOperationV1::Execute,
                result,
            } => match *result {
                CapabilityResultV1::Execute(result) => Ok(Self::Finished {
                    request_id,
                    run_id,
                    result: Box::new(result),
                }),
                _ => Err(ExecutionValidationError::OperationMismatch),
            },
            CapabilityEventV1::Output {
                request_id,
                run_id,
                operation: ExecutionOperationV1::Execute,
                sequence,
                stream,
                bytes,
            } => Ok(Self::Output {
                request_id,
                run_id,
                sequence,
                stream,
                bytes,
            }),
            CapabilityEventV1::Failed {
                request_id,
                run_id,
                operation: ExecutionOperationV1::Execute,
                code,
                message,
            } => Ok(Self::Failed {
                request_id,
                run_id,
                code,
                message,
            }),
            _ => Err(ExecutionValidationError::OperationMismatch),
        }
    }
}

impl ExecutionEventV1 {
    /// Validate a progress or completion event before delivery to the Agent.
    ///
    /// # Errors
    ///
    /// Returns [`ExecutionValidationError`] when correlation, sequence,
    /// output, or completion bounds are invalid.
    pub fn validate(&self) -> Result<(), ExecutionValidationError> {
        match self {
            Self::Started { request_id, run_id } => {
                validate_text(request_id, "request_id", ID_MAX_BYTES, true)?;
                validate_text(run_id, "run_id", ID_MAX_BYTES, true)
            }
            Self::Output {
                request_id,
                run_id,
                sequence,
                bytes,
                ..
            } => {
                validate_text(request_id, "request_id", ID_MAX_BYTES, true)?;
                validate_text(run_id, "run_id", ID_MAX_BYTES, true)?;
                if *sequence == 0 {
                    return Err(ExecutionValidationError::InvalidSequence);
                }
                if bytes.is_empty() {
                    return Err(ExecutionValidationError::EmptyOutput);
                }
                if bytes.len() > OUTPUT_CHUNK_MAX_BYTES {
                    return Err(ExecutionValidationError::FieldTooLarge("output chunk"));
                }
                Ok(())
            }
            Self::Finished {
                request_id,
                run_id,
                result,
            } => {
                validate_text(request_id, "request_id", ID_MAX_BYTES, true)?;
                validate_text(run_id, "run_id", ID_MAX_BYTES, true)?;
                result.validate()
            }
            Self::Failed {
                request_id,
                run_id,
                message,
                ..
            } => {
                validate_text(request_id, "request_id", ID_MAX_BYTES, true)?;
                validate_text(run_id, "run_id", ID_MAX_BYTES, true)?;
                validate_text(message, "error message", ERROR_MESSAGE_MAX_BYTES, true)
            }
        }
    }
}

impl CancelRequestV1 {
    /// Validate a cancellation request before it is sent to the Client.
    ///
    /// # Errors
    ///
    /// Returns [`ExecutionValidationError`] when the version or either
    /// correlation identifier is invalid.
    pub fn validate(&self) -> Result<(), ExecutionValidationError> {
        if self.protocol_version != AGENT_BRIDGE_PROTOCOL_VERSION {
            return Err(ExecutionValidationError::ProtocolVersion);
        }
        validate_text(&self.request_id, "request_id", ID_MAX_BYTES, true)?;
        validate_text(&self.run_id, "run_id", ID_MAX_BYTES, true)
    }
}

impl ExecutionResultV1 {
    /// Validate the bounded result carried to the Host Agent.
    ///
    /// # Errors
    ///
    /// Returns [`ExecutionValidationError`] when termination facts are absent
    /// or combined output exceeds the result bound.
    pub fn validate(&self) -> Result<(), ExecutionValidationError> {
        if self.termination.exit_code.is_none() && self.termination.signal.is_none() {
            return Err(ExecutionValidationError::MissingTermination);
        }
        if let Some(signal) = &self.termination.signal {
            validate_text(signal, "signal", 128, true)?;
        }
        if self.stdout.len().saturating_add(self.stderr.len()) > RESULT_OUTPUT_MAX_BYTES {
            return Err(ExecutionValidationError::FieldTooLarge(
                "execution result output",
            ));
        }
        Ok(())
    }
}

fn validate_text(
    value: &str,
    field: &'static str,
    max_bytes: usize,
    non_empty: bool,
) -> Result<(), ExecutionValidationError> {
    if non_empty && value.is_empty() {
        return Err(ExecutionValidationError::EmptyField(field));
    }
    if value.len() > max_bytes || value.contains('\0') {
        return Err(ExecutionValidationError::FieldTooLarge(field));
    }
    Ok(())
}

fn validate_relative_path(value: &str) -> Result<(), ExecutionValidationError> {
    if value.len() > CWD_MAX_BYTES || value.contains('\0') {
        return Err(ExecutionValidationError::FieldTooLarge("cwd_relative"));
    }
    if value.is_empty() {
        return Ok(());
    }
    if value.split(['/', '\\']).any(|part| {
        part.is_empty()
            || part == "."
            || part == ".."
            || part.contains(':')
            || part.ends_with(['.', ' '])
            || is_windows_device_alias(part)
    }) || value.starts_with(['/', '\\'])
    {
        return Err(ExecutionValidationError::InvalidRelativePath);
    }
    Ok(())
}

fn validate_file_relative_path(value: &str) -> Result<(), ExecutionValidationError> {
    if value.is_empty() {
        return Err(ExecutionValidationError::EmptyField("path_relative"));
    }
    validate_relative_path(value)
}

fn is_windows_device_alias(part: &str) -> bool {
    let base = part.split('.').next().unwrap_or(part);
    if base.eq_ignore_ascii_case("con")
        || base.eq_ignore_ascii_case("prn")
        || base.eq_ignore_ascii_case("aux")
        || base.eq_ignore_ascii_case("nul")
        || base.eq_ignore_ascii_case("clock$")
    {
        return true;
    }
    let upper = base.as_bytes();
    upper.len() == 4
        && (upper[..3].eq_ignore_ascii_case(b"com") || upper[..3].eq_ignore_ascii_case(b"lpt"))
        && upper[3].is_ascii_digit()
        && upper[3] != b'0'
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn request(cwd_relative: &str) -> ExecuteRequestV1 {
        ExecuteRequestV1 {
            protocol_version: AGENT_BRIDGE_PROTOCOL_VERSION,
            request_id: "req-1".into(),
            run_id: "run-1".into(),
            capability_id: "workspace-1".into(),
            cwd_relative: cwd_relative.into(),
            argv: vec!["git".into(), "status".into()],
            timeout_ms: 30_000,
        }
    }

    #[test]
    fn request_accepts_capability_relative_path() {
        assert!(request("src/tools").validate().is_ok());
        assert!(request("").validate().is_ok());
    }

    #[test]
    fn request_rejects_absolute_or_parent_paths() {
        for path in [
            "/etc",
            r"\\server\share",
            "C:\\work",
            "src/../secrets",
            "src//tools",
        ] {
            assert_eq!(
                request(path).validate(),
                Err(ExecutionValidationError::InvalidRelativePath)
            );
        }
    }

    #[test]
    fn request_rejects_empty_argv() {
        let mut value = request("");
        value.argv.clear();
        assert_eq!(value.validate(), Err(ExecutionValidationError::EmptyArgv));
    }

    #[test]
    fn result_requires_termination_and_bounds_output() {
        let result = ExecutionResultV1 {
            termination: ExecutionTerminationV1 {
                exit_code: None,
                signal: None,
            },
            stdout: Vec::new(),
            stderr: Vec::new(),
            output_truncated: false,
            duration_ms: 1,
        };
        assert_eq!(
            result.validate(),
            Err(ExecutionValidationError::MissingTermination)
        );
    }

    #[test]
    fn event_round_trips_without_paths_or_credentials() {
        let event = ExecutionEventV1::Finished {
            request_id: "req-1".into(),
            run_id: "run-1".into(),
            result: Box::new(ExecutionResultV1 {
                termination: ExecutionTerminationV1 {
                    exit_code: Some(0),
                    signal: None,
                },
                stdout: b"ok\n".to_vec(),
                stderr: Vec::new(),
                output_truncated: false,
                duration_ms: 42,
            }),
        };
        event.validate().unwrap();
        let encoded = serde_json::to_vec(&event).unwrap();
        let decoded: ExecutionEventV1 = serde_json::from_slice(&encoded).unwrap();
        assert_eq!(decoded, event);
        let binary = postcard::to_stdvec(&event).unwrap();
        let binary_decoded: ExecutionEventV1 = postcard::from_bytes(&binary).unwrap();
        assert_eq!(binary_decoded, event);
        assert_eq!(event.request_id(), "req-1");
        assert_eq!(event.run_id(), "run-1");
    }

    fn capability(id: &str) -> ExecutionCapabilityV1 {
        ExecutionCapabilityV1 {
            capability_id: id.into(),
            kind: ExecutionCapabilityKindV1::LocalWorkspace,
            label: "workspace".into(),
            operations: vec![ExecutionOperationV1::Execute],
            max_timeout_ms: 30_000,
        }
    }

    #[test]
    fn advertisement_requires_nonzero_generation_and_unique_capabilities() {
        let mut advertisement = CapabilityAdvertisementV1 {
            protocol_version: AGENT_BRIDGE_PROTOCOL_VERSION,
            generation: 0,
            capabilities: vec![capability("one")],
        };
        assert_eq!(
            advertisement.validate(),
            Err(ExecutionValidationError::InvalidSequence)
        );
        advertisement.generation = 1;
        advertisement.capabilities.push(capability("one"));
        assert_eq!(
            advertisement.validate(),
            Err(ExecutionValidationError::EmptyField(
                "duplicate capability_id"
            ))
        );
    }

    #[test]
    fn capability_operations_are_unique_and_bounded() {
        let mut value = capability("one");
        value.operations = vec![ExecutionOperationV1::Execute, ExecutionOperationV1::Execute];
        assert_eq!(
            value.validate(),
            Err(ExecutionValidationError::EmptyField("duplicate operation"))
        );
        value.operations = vec![
            ExecutionOperationV1::Execute,
            ExecutionOperationV1::ReadFile,
            ExecutionOperationV1::WriteFile,
            ExecutionOperationV1::Execute,
        ];
        assert_eq!(
            value.validate(),
            Err(ExecutionValidationError::FieldTooLarge("operations"))
        );
    }

    #[test]
    fn argv_allows_empty_non_command_arguments_but_bounds_count() {
        let mut value = request("");
        value.argv = vec!["cmd".into(), String::new()];
        assert!(value.validate().is_ok());
        value.argv[0].clear();
        assert_eq!(
            value.validate(),
            Err(ExecutionValidationError::EmptyField("argv item"))
        );
        value.argv = (0..=256).map(|index| format!("arg-{index}")).collect();
        assert_eq!(
            value.validate(),
            Err(ExecutionValidationError::FieldTooLarge("argv"))
        );
    }

    #[test]
    fn relative_path_rejects_portable_and_windows_ambiguous_names() {
        for path in [
            "name:stream",
            "con.txt",
            "COM1.log",
            "folder/NUL",
            "folder/name. ",
            "folder/name./child",
        ] {
            assert_eq!(
                request(path).validate(),
                Err(ExecutionValidationError::InvalidRelativePath),
                "{path}"
            );
        }
    }

    #[test]
    fn generic_calls_are_typed_bounded_and_postcard_round_trip() {
        let calls = [
            CapabilityCallV1 {
                protocol_version: AGENT_BRIDGE_PROTOCOL_VERSION,
                request_id: "read-1".into(),
                run_id: "run-1".into(),
                capability_id: "workspace-1".into(),
                operation: ExecutionOperationV1::ReadFile,
                args: CapabilityCallArgsV1::ReadFile {
                    path_relative: "docs/readme.md".into(),
                    max_bytes: 4096,
                },
                timeout_ms: 5_000,
            },
            CapabilityCallV1 {
                protocol_version: AGENT_BRIDGE_PROTOCOL_VERSION,
                request_id: "write-1".into(),
                run_id: "run-1".into(),
                capability_id: "workspace-1".into(),
                operation: ExecutionOperationV1::WriteFile,
                args: CapabilityCallArgsV1::WriteFile {
                    path_relative: "docs/generated.txt".into(),
                    bytes: b"generated".to_vec(),
                    overwrite: true,
                },
                timeout_ms: 5_000,
            },
        ];
        for call in &calls {
            call.validate().unwrap();
            let bytes = postcard::to_stdvec(&call).unwrap();
            assert_eq!(
                postcard::from_bytes::<CapabilityCallV1>(&bytes).unwrap(),
                call.clone()
            );
        }
        let mut invalid = calls[0].clone();
        invalid.operation = ExecutionOperationV1::Execute;
        assert_eq!(
            invalid.validate(),
            Err(ExecutionValidationError::OperationMismatch)
        );
        if let CapabilityCallArgsV1::ReadFile { max_bytes, .. } = &mut invalid.args {
            *max_bytes = FILE_READ_MAX_BYTES as u64 + 1;
        }
        invalid.operation = ExecutionOperationV1::ReadFile;
        assert_eq!(
            invalid.validate(),
            Err(ExecutionValidationError::FileSizeOutOfRange)
        );

        let mut empty_path = calls[0].clone();
        empty_path.args = CapabilityCallArgsV1::ReadFile {
            path_relative: String::new(),
            max_bytes: 1,
        };
        assert_eq!(
            empty_path.validate(),
            Err(ExecutionValidationError::EmptyField("path_relative"))
        );

        let mut oversized_write = calls[1].clone();
        if let CapabilityCallArgsV1::WriteFile { bytes, .. } = &mut oversized_write.args {
            bytes.resize(FILE_WRITE_MAX_BYTES + 1, 0);
        }
        assert_eq!(
            oversized_write.validate(),
            Err(ExecutionValidationError::FileSizeOutOfRange)
        );

        let mismatched_result = CapabilityEventV1::Finished {
            request_id: "read-1".into(),
            run_id: "run-1".into(),
            operation: ExecutionOperationV1::ReadFile,
            result: Box::new(CapabilityResultV1::WriteFile { bytes_written: 1 }),
        };
        assert_eq!(
            mismatched_result.validate(),
            Err(ExecutionValidationError::OperationMismatch)
        );
        let invalid_output = CapabilityEventV1::Output {
            request_id: "read-1".into(),
            run_id: "run-1".into(),
            operation: ExecutionOperationV1::ReadFile,
            sequence: 1,
            stream: ExecutionOutputStreamV1::Stdout,
            bytes: vec![1],
        };
        assert_eq!(
            invalid_output.validate(),
            Err(ExecutionValidationError::OperationMismatch)
        );
    }

    #[test]
    fn execute_shapes_convert_to_generic_calls_and_events() {
        let request = request("");
        let call: CapabilityCallV1 = request.clone().into();
        assert_eq!(call.operation, ExecutionOperationV1::Execute);
        assert_eq!(ExecuteRequestV1::try_from(call).unwrap(), request);
        let event = ExecutionEventV1::Started {
            request_id: "req-1".into(),
            run_id: "run-1".into(),
        };
        let generic: CapabilityEventV1 = event.clone().into();
        assert_eq!(ExecutionEventV1::try_from(generic).unwrap(), event);
    }

    fn valid_event(event: ExecutionEventV1) -> ExecutionEventV1 {
        event.validate().unwrap();
        event
    }

    #[test]
    fn sealed_round_trip_covers_every_execution_event_variant() {
        use crate::{
            ids::{ClientId, RoomKey, SessionId},
            payload::{RouteMetadataV1, SealedPayloadV1},
            sealed::{self, Recipient, SequenceTracker},
        };

        let key = RoomKey::from_bytes([0x31; 32]);
        let sid = SessionId::from_bytes([0x32; 16]);
        let client_id = ClientId::from_bytes([0x33; 16]);
        let events = [
            valid_event(ExecutionEventV1::Started {
                request_id: "req".into(),
                run_id: "run".into(),
            }),
            valid_event(ExecutionEventV1::Output {
                request_id: "req".into(),
                run_id: "run".into(),
                sequence: 1,
                stream: ExecutionOutputStreamV1::Stdout,
                bytes: b"hello".to_vec(),
            }),
            valid_event(ExecutionEventV1::Finished {
                request_id: "req".into(),
                run_id: "run".into(),
                result: Box::new(ExecutionResultV1 {
                    termination: ExecutionTerminationV1 {
                        exit_code: Some(0),
                        signal: None,
                    },
                    stdout: b"done".to_vec(),
                    stderr: Vec::new(),
                    output_truncated: false,
                    duration_ms: 7,
                }),
            }),
            valid_event(ExecutionEventV1::Failed {
                request_id: "req".into(),
                run_id: "run".into(),
                code: ExecutionErrorCodeV1::SpawnFailed,
                message: "no executable".into(),
            }),
        ];

        let mut tracker = SequenceTracker::default();
        for (index, event) in events.into_iter().enumerate() {
            let payload = SealedPayloadV1::ExecutionEvent {
                event: Box::new(event),
            };
            let envelope = sealed::seal(
                &key,
                sid,
                crate::payload::SenderId::Joiner(client_id),
                u64::try_from(index + 1).unwrap(),
                RouteMetadataV1::ExecutionEvent,
                &payload,
            )
            .unwrap();
            let frame = sealed::encode(&envelope).unwrap();
            let decoded = sealed::decode(&frame).unwrap();
            assert_eq!(
                sealed::open(&key, sid, Recipient::Host, &mut tracker, &decoded).unwrap(),
                payload
            );
        }
    }

    #[test]
    fn sealed_round_trip_accepts_max_result_with_binary_output() {
        use crate::{
            ids::{ClientId, RoomKey, SessionId},
            payload::{RouteMetadataV1, SealedPayloadV1, SenderId},
            sealed::{self, Recipient, SequenceTracker},
        };

        let event = valid_event(ExecutionEventV1::Finished {
            request_id: "req".into(),
            run_id: "run".into(),
            result: Box::new(ExecutionResultV1 {
                termination: ExecutionTerminationV1 {
                    exit_code: Some(0),
                    signal: None,
                },
                stdout: (0..RESULT_OUTPUT_MAX_BYTES)
                    .map(|index| {
                        let value = u32::try_from(index).unwrap_or(u32::MAX);
                        u8::try_from(
                            (value.wrapping_mul(1_664_525).wrapping_add(1_013_904_223)) >> 24,
                        )
                        .unwrap()
                    })
                    .collect(),
                stderr: Vec::new(),
                output_truncated: false,
                duration_ms: 1,
            }),
        });
        let payload = SealedPayloadV1::ExecutionEvent {
            event: Box::new(event),
        };
        let sid = SessionId::from_bytes([0x41; 16]);
        let envelope = sealed::seal(
            &RoomKey::from_bytes([0x42; 32]),
            sid,
            SenderId::Joiner(ClientId::from_bytes([0x43; 16])),
            1,
            RouteMetadataV1::ExecutionEvent,
            &payload,
        )
        .unwrap();
        let frame = sealed::encode(&envelope).unwrap();
        let decoded = sealed::decode(&frame).unwrap();
        let opened = sealed::open(
            &RoomKey::from_bytes([0x42; 32]),
            sid,
            Recipient::Host,
            &mut SequenceTracker::default(),
            &decoded,
        )
        .unwrap();
        assert_eq!(opened, payload);
    }
}
