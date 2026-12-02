use serde::{Deserialize, Serialize};
use std::{error::Error as StdError, fmt};

/// Stable machine-readable protocol error codes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProtocolErrorCode {
    ProtocolMismatch,
    InvalidRole,
    InvalidMessage,
    InvalidSequence,
    AuthenticationFailed,
    UnknownRoom,
    RoomClosed,
    HostUnavailable,
    TokenRevoked,
    InviteInvalid,
    InputDisabled,
    AttachmentInFlight,
    AttachmentTooLarge,
    AttachmentProtocolError,
    AttachmentWindowExceeded,
    BootstrapTimeout,
    BootstrapTooLarge,
    BootstrapOverflow,
    SnapshotIncompatible,
    SnapshotInvalid,
    RateLimited,
    FrameTooLarge,
    SlowConsumer,
    HostCongested,
    InternalError,
}

/// Stable reasons why a shared room closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoomCloseReason {
    HostStopped,
    HostDisconnected,
    HostReconnectTimeout,
    BrokerShutdown,
    IdleTimeout,
    RelayBackpressure,
    ProtocolError,
}

/// Stable attachment-transfer failure reasons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentAbortReason {
    Rejected,
    TooLarge,
    InvalidMetadata,
    InvalidChunk,
    WindowExceeded,
    IntegrityMismatch,
    Timeout,
    HostUnavailable,
    StagingFailed,
    IngestFailed,
    UnsupportedTarget,
    NotFound,
    NotRegularFile,
    UnsafeType,
    ReadFailed,
    ReceiverUnavailable,
    OpenFailed,
}

/// Stable terminal-bootstrap failure reasons.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BootstrapFailureReason {
    Timeout,
    TooLarge,
    BufferOverflow,
    Incompatible,
    Invalid,
}

/// A peer advertised a different major share-protocol version.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProtocolVersionError {
    pub expected: u16,
    pub received: u16,
}

impl fmt::Display for ProtocolVersionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "share protocol version mismatch (expected {}, received {})",
            self.expected, self.received
        )
    }
}

impl StdError for ProtocolVersionError {}

/// The operating-system random source failed.
#[derive(Debug)]
pub struct RandomError(getrandom::Error);

impl From<getrandom::Error> for RandomError {
    fn from(value: getrandom::Error) -> Self {
        Self(value)
    }
}

impl fmt::Display for RandomError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("operating-system random source failed")
    }
}

impl StdError for RandomError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        Some(&self.0)
    }
}

/// A fixed-width wire identifier was malformed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdParseError {
    InvalidLength,
    InvalidEncoding,
    NonCanonical,
}

impl fmt::Display for IdParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidLength => f.write_str("identifier has an invalid length"),
            Self::InvalidEncoding => f.write_str("identifier is not valid base64url"),
            Self::NonCanonical => f.write_str("identifier is not canonical base64url"),
        }
    }
}

impl StdError for IdParseError {}
