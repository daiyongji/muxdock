use crate::{
    ATTACHMENT_CREDIT_MAX_CHUNKS, ATTACHMENT_MAX_BYTES, BULK_CHUNK_MAX_BYTES,
    FILE_FETCH_TEXT_MAX_BYTES, SEALED_FRAME_MAX_BYTES, SNAPSHOT_FORMAT_VERSION,
    SNAPSHOT_MAX_COMPRESSED_BYTES, SNAPSHOT_MAX_DECODED_BYTES, VIEWER_INPUT_MAX_BYTES,
    error::AttachmentAbortReason,
    execution::{
        CapabilityAdvertisementV1, CapabilityCallV1, CapabilityEventV1, ExecuteRequestV1,
        ExecutionEventV1,
    },
    ids::{ClientId, RequestId, SnapshotId, TransferId},
};
use serde::{Deserialize, Serialize};
use std::{error::Error as StdError, fmt};

/// Maximum UTF-8 bytes in a transcript binding (a Claude session id or a
/// Codex thread id).
pub const TRANSCRIPT_BINDING_MAX_BYTES: usize = 128;

/// Maximum UTF-8 bytes in a transcript read failure reason.
pub const TRANSCRIPT_REASON_MAX_BYTES: usize = 256;

const SESSION_TITLE_MAX_BYTES: usize = 1024;
const TOOL_NAME_MAX_BYTES: usize = 64;
const PROJECT_PATH_MAX_BYTES: usize = 8192;
const HOST_LABEL_MAX_BYTES: usize = 512;
const MODEL_NAME_MAX_BYTES: usize = 256;
const EFFORT_NAME_MAX_BYTES: usize = 64;
const GIT_NAME_MAX_BYTES: usize = 1024;
const ATTACHMENT_NAME_MAX_BYTES: usize = 255;
const MIME_MAX_BYTES: usize = 127;
const RESULT_REFERENCE_MAX_BYTES: usize = 4096;
const TERMINAL_DIMENSION_MAX: u16 = 4096;

/// One position in the globally ordered host terminal event stream.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct TerminalSeq(u64);

impl TerminalSeq {
    pub const ZERO: Self = Self(0);

    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }

    /// Return the next terminal event position without wrapping.
    ///
    /// # Errors
    ///
    /// Returns [`ValidationError::SequenceExhausted`] at `u64::MAX`.
    pub fn checked_next(self) -> Result<Self, ValidationError> {
        self.0
            .checked_add(1)
            .map(Self)
            .ok_or(ValidationError::SequenceExhausted)
    }
}

/// Authenticated sender identity carried outside ciphertext.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SenderId {
    Host,
    Joiner(ClientId),
}

/// Broker-visible sealed route.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SealedRoute {
    SessionInfo,
    HostOutput,
    TerminalResize,
    TerminalSnapshotBegin,
    TerminalSnapshotChunk,
    TerminalSnapshotFinish,
    TerminalSnapshotAck,
    ViewerInput,
    AttachmentOffer,
    AttachmentChunk,
    AttachmentFinish,
    AttachmentAck,
    AttachmentResult,
    FileFetchRequest,
    FileFetchResponse,
    ExecutionCapabilities,
    ExecutionRequest,
    ExecutionEvent,
    CapabilityRequest,
    CapabilityEvent,
    TranscriptRequest,
    TranscriptResponse,
}

/// Route-specific clear metadata authenticated as AEAD AAD.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteMetadataV1 {
    SessionInfo,
    HostOutput {
        terminal_seq: TerminalSeq,
        plaintext_len: u32,
    },
    TerminalResize {
        terminal_seq: TerminalSeq,
    },
    TerminalSnapshotBegin {
        snapshot_id: SnapshotId,
        target_client_id: ClientId,
        base_terminal_seq: TerminalSeq,
        format_version: u16,
        compressed_size: u64,
    },
    TerminalSnapshotChunk {
        snapshot_id: SnapshotId,
        target_client_id: ClientId,
        chunk_index: u32,
        plaintext_len: u32,
    },
    TerminalSnapshotFinish {
        snapshot_id: SnapshotId,
        target_client_id: ClientId,
        total_chunks: u32,
    },
    TerminalSnapshotAck {
        snapshot_id: SnapshotId,
        base_terminal_seq: TerminalSeq,
    },
    ViewerInput {
        plaintext_len: u32,
    },
    AttachmentOffer {
        transfer_id: TransferId,
        declared_size: u64,
    },
    AttachmentChunk {
        transfer_id: TransferId,
        client_id: ClientId,
        chunk_index: u32,
        plaintext_len: u32,
    },
    AttachmentFinish {
        transfer_id: TransferId,
        client_id: ClientId,
    },
    AttachmentAck {
        transfer_id: TransferId,
        client_id: ClientId,
        next_chunk_index: u32,
        credit_chunks: u32,
    },
    AttachmentResult {
        transfer_id: TransferId,
        client_id: ClientId,
    },
    FileFetchRequest {
        transfer_id: TransferId,
    },
    FileFetchResponse {
        transfer_id: TransferId,
        client_id: ClientId,
        declared_size: Option<u64>,
    },
    /// Client Executor capability advertisement delivered to the Host Agent.
    ExecutionCapabilities,
    /// Host Agent request delivered to one selected Client Executor.
    ExecutionRequest {
        target_client_id: ClientId,
    },
    /// Client Executor progress/completion event delivered to the Host Agent.
    ExecutionEvent,
    /// Generic typed capability request delivered to one selected Executor.
    CapabilityRequest {
        target_client_id: ClientId,
    },
    /// Generic typed capability event delivered to the Host Agent.
    CapabilityEvent,
    /// Session Connect transcript request delivered to the host (ADR-0287).
    TranscriptRequest,
    /// Session Connect transcript answer delivered to the joiner that asked.
    TranscriptResponse {
        target_client_id: ClientId,
    },
}

impl RouteMetadataV1 {
    #[must_use]
    pub const fn route(&self) -> SealedRoute {
        match self {
            Self::SessionInfo => SealedRoute::SessionInfo,
            Self::HostOutput { .. } => SealedRoute::HostOutput,
            Self::TerminalResize { .. } => SealedRoute::TerminalResize,
            Self::TerminalSnapshotBegin { .. } => SealedRoute::TerminalSnapshotBegin,
            Self::TerminalSnapshotChunk { .. } => SealedRoute::TerminalSnapshotChunk,
            Self::TerminalSnapshotFinish { .. } => SealedRoute::TerminalSnapshotFinish,
            Self::TerminalSnapshotAck { .. } => SealedRoute::TerminalSnapshotAck,
            Self::ViewerInput { .. } => SealedRoute::ViewerInput,
            Self::AttachmentOffer { .. } => SealedRoute::AttachmentOffer,
            Self::AttachmentChunk { .. } => SealedRoute::AttachmentChunk,
            Self::AttachmentFinish { .. } => SealedRoute::AttachmentFinish,
            Self::AttachmentAck { .. } => SealedRoute::AttachmentAck,
            Self::AttachmentResult { .. } => SealedRoute::AttachmentResult,
            Self::FileFetchRequest { .. } => SealedRoute::FileFetchRequest,
            Self::FileFetchResponse { .. } => SealedRoute::FileFetchResponse,
            Self::ExecutionCapabilities => SealedRoute::ExecutionCapabilities,
            Self::ExecutionRequest { .. } => SealedRoute::ExecutionRequest,
            Self::ExecutionEvent => SealedRoute::ExecutionEvent,
            Self::CapabilityRequest { .. } => SealedRoute::CapabilityRequest,
            Self::CapabilityEvent => SealedRoute::CapabilityEvent,
            Self::TranscriptRequest => SealedRoute::TranscriptRequest,
            Self::TranscriptResponse { .. } => SealedRoute::TranscriptResponse,
        }
    }

    /// Validate route-specific broker-visible metadata bounds.
    ///
    /// # Errors
    ///
    /// Returns [`ValidationError`] when any route field violates its wire
    /// bounds or invariants.
    pub fn validate(&self) -> Result<(), ValidationError> {
        match self {
            Self::HostOutput {
                terminal_seq,
                plaintext_len,
            } => {
                require_event_seq(*terminal_seq)?;
                validate_len(*plaintext_len, BULK_CHUNK_MAX_BYTES)
            }
            Self::TerminalResize { terminal_seq } => require_event_seq(*terminal_seq),
            Self::TerminalSnapshotBegin {
                format_version,
                compressed_size,
                ..
            } => {
                if *format_version != SNAPSHOT_FORMAT_VERSION
                    || *compressed_size == 0
                    || *compressed_size > SNAPSHOT_MAX_COMPRESSED_BYTES
                {
                    return Err(ValidationError::InvalidSnapshot);
                }
                Ok(())
            }
            Self::TerminalSnapshotChunk { plaintext_len, .. }
            | Self::AttachmentChunk { plaintext_len, .. } => {
                validate_len(*plaintext_len, BULK_CHUNK_MAX_BYTES)
            }
            Self::TerminalSnapshotFinish { total_chunks, .. } => {
                if *total_chunks == 0 {
                    return Err(ValidationError::InvalidSnapshot);
                }
                Ok(())
            }
            Self::ViewerInput { plaintext_len } => {
                validate_len(*plaintext_len, VIEWER_INPUT_MAX_BYTES)
            }
            Self::AttachmentOffer { declared_size, .. }
            | Self::FileFetchResponse {
                declared_size: Some(declared_size),
                ..
            } => {
                if *declared_size > ATTACHMENT_MAX_BYTES {
                    return Err(ValidationError::AttachmentTooLarge);
                }
                Ok(())
            }
            Self::AttachmentAck { credit_chunks, .. } => {
                if *credit_chunks > ATTACHMENT_CREDIT_MAX_CHUNKS {
                    return Err(ValidationError::InvalidAttachment);
                }
                Ok(())
            }
            Self::SessionInfo
            | Self::TerminalSnapshotAck { .. }
            | Self::AttachmentFinish { .. }
            | Self::AttachmentResult { .. }
            | Self::FileFetchRequest { .. }
            | Self::FileFetchResponse {
                declared_size: None,
                ..
            }
            | Self::ExecutionCapabilities
            | Self::ExecutionRequest { .. }
            | Self::ExecutionEvent
            | Self::CapabilityRequest { .. }
            | Self::CapabilityEvent
            | Self::TranscriptRequest
            | Self::TranscriptResponse { .. } => Ok(()),
        }
    }

    #[must_use]
    pub const fn target_client_id(&self) -> Option<ClientId> {
        match self {
            Self::TerminalSnapshotBegin {
                target_client_id, ..
            }
            | Self::TerminalSnapshotChunk {
                target_client_id, ..
            }
            | Self::TerminalSnapshotFinish {
                target_client_id, ..
            }
            | Self::AttachmentChunk {
                client_id: target_client_id,
                ..
            }
            | Self::AttachmentFinish {
                client_id: target_client_id,
                ..
            }
            | Self::AttachmentAck {
                client_id: target_client_id,
                ..
            }
            | Self::AttachmentResult {
                client_id: target_client_id,
                ..
            }
            | Self::FileFetchResponse {
                client_id: target_client_id,
                ..
            }
            | Self::ExecutionRequest { target_client_id }
            | Self::CapabilityRequest { target_client_id }
            | Self::TranscriptResponse { target_client_id } => Some(*target_client_id),
            _ => None,
        }
    }
}

/// User-facing attachment type. It never carries a local source path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentKindV1 {
    File,
    Image,
}

/// Host result for one completed attachment transfer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttachmentResultV1 {
    Accepted { reference: String },
    Rejected { reason: AttachmentAbortReason },
}

/// Host-side interpretation of one encrypted clickable path token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileFetchKindV1 {
    FileUri,
    AbsWindows,
    AbsPosix,
    Tilde,
    Relative,
    Filename,
}

/// Host response to one encrypted file-fetch request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileFetchResponseV1 {
    Offered {
        declared_size: u64,
        display_name: String,
        mime: Option<String>,
    },
    Rejected {
        reason: AttachmentAbortReason,
    },
}

/// The shared Agent's status as the host's Agent Dock sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentStatusV1 {
    Idle,
    Busy,
    Waiting,
}

/// The range part of a transcript answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TranscriptReadV1 {
    /// At most the requested bytes from the requested offset (empty at or
    /// past the end), and the file's length when it was read.
    Bytes { file_len: u64, bytes: Vec<u8> },
    /// The transcript file does not exist yet.
    Missing,
    /// The host knows no transcript id for the shared session.
    Unbound,
    /// The request named another transcript id than the host's current one;
    /// nothing was read.
    BindingChanged,
    /// Anything else, with a short reason.
    Failed { reason: String },
}

/// A joiner's Session Connect question about the shared transcript (ADR-0287).
///
/// It asks for status, and for a byte range when `max_bytes > 0`. The host
/// derives the file from its own state; the joiner never names a path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptRequestV1 {
    pub request_id: RequestId,
    /// The transcript id the joiner expects; `None` reads whatever the host
    /// is bound to.
    pub binding: Option<String>,
    pub offset: u64,
    /// At most [`BULK_CHUNK_MAX_BYTES`]; 0 asks for status and length only.
    pub max_bytes: u32,
}

impl TranscriptRequestV1 {
    /// Validate the request's bounds.
    ///
    /// # Errors
    ///
    /// Returns [`ValidationError`] for an oversized range or binding.
    pub fn validate(&self) -> Result<(), ValidationError> {
        validate_transcript_binding(self.binding.as_deref())?;
        let max_bytes =
            usize::try_from(self.max_bytes).map_err(|_| ValidationError::PayloadTooLarge)?;
        if max_bytes > BULK_CHUNK_MAX_BYTES {
            return Err(ValidationError::PayloadTooLarge);
        }
        Ok(())
    }
}

/// The host's answer to one [`TranscriptRequestV1`], delivered only to the
/// joiner that asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptResponseV1 {
    pub request_id: RequestId,
    /// The host's current transcript id for the shared session.
    pub binding: Option<String>,
    /// `None` when the host cannot tell.
    pub status: Option<AgentStatusV1>,
    /// Milliseconds since anyone typed into the shared session at the host.
    pub input_idle_ms: Option<u64>,
    pub read: TranscriptReadV1,
}

impl TranscriptResponseV1 {
    /// Validate the answer's bounds.
    ///
    /// # Errors
    ///
    /// Returns [`ValidationError`] for an oversized range, binding or reason,
    /// or a range longer than the file it claims to come from.
    pub fn validate(&self) -> Result<(), ValidationError> {
        validate_transcript_binding(self.binding.as_deref())?;
        match &self.read {
            TranscriptReadV1::Bytes { file_len, bytes } => {
                if bytes.len() > BULK_CHUNK_MAX_BYTES {
                    return Err(ValidationError::PayloadTooLarge);
                }
                if u64::try_from(bytes.len()).unwrap_or(u64::MAX) > *file_len {
                    return Err(ValidationError::InvalidTranscript);
                }
                Ok(())
            }
            TranscriptReadV1::Failed { reason } => {
                validate_text(reason, TRANSCRIPT_REASON_MAX_BYTES, false)
            }
            TranscriptReadV1::Missing
            | TranscriptReadV1::Unbound
            | TranscriptReadV1::BindingChanged => Ok(()),
        }
    }
}

fn validate_transcript_binding(binding: Option<&str>) -> Result<(), ValidationError> {
    binding.map_or(Ok(()), |binding| {
        validate_text(binding, TRANSCRIPT_BINDING_MAX_BYTES, false)
    })
}

/// Host kind shown on a joined Live Share Agent Dock card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionTargetKindV1 {
    Local,
    Ssh,
    Wsl,
    Container,
}

/// Linked-worktree identity carried with a shared session's git summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionWorktreeInfoV1 {
    pub name: String,
    pub repo: String,
}

/// Bounded git summary for a shared session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionGitInfoV1 {
    pub branch: String,
    pub dirty: bool,
    pub changed: u32,
    pub staged: u32,
    pub insertions: u32,
    pub deletions: u32,
    pub ahead: u32,
    pub behind: u32,
    pub worktree: Option<SessionWorktreeInfoV1>,
}

/// Session-scoped context usage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionUsageV1 {
    pub used_tokens: u64,
    pub limit_tokens: u64,
}

/// Account subscription quota displayed on a shared Agent Dock card.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct SessionSubscriptionUsageV1 {
    pub five_hour_pct: Option<f32>,
    pub week_pct: Option<f32>,
    pub five_hour_resets_at: Option<i64>,
    pub week_resets_at: Option<i64>,
}

impl SessionSubscriptionUsageV1 {
    fn validate(self) -> Result<(), ValidationError> {
        if [self.five_hour_pct, self.week_pct]
            .into_iter()
            .flatten()
            .any(|percent| !percent.is_finite() || !(0.0..=100.0).contains(&percent))
        {
            return Err(ValidationError::InvalidQuota);
        }
        Ok(())
    }
}

/// End-to-end encrypted identity and telemetry rendered for a joined session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionMetadataV1 {
    pub project_path: String,
    pub host_label: String,
    pub target_kind: SessionTargetKindV1,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub git: Option<SessionGitInfoV1>,
    pub usage: Option<SessionUsageV1>,
    pub subscription: Option<SessionSubscriptionUsageV1>,
}

impl Default for SessionMetadataV1 {
    fn default() -> Self {
        Self {
            project_path: String::new(),
            host_label: "localhost".to_owned(),
            target_kind: SessionTargetKindV1::Local,
            model: None,
            effort: None,
            git: None,
            usage: None,
            subscription: None,
        }
    }
}

impl SessionMetadataV1 {
    /// Validate every bounded text field before sealing or after opening.
    ///
    /// # Errors
    ///
    /// Returns [`ValidationError`] when a string is empty where prohibited,
    /// contains NUL, or exceeds its protocol limit.
    pub fn validate(&self) -> Result<(), ValidationError> {
        validate_text(&self.project_path, PROJECT_PATH_MAX_BYTES, true)?;
        validate_text(&self.host_label, HOST_LABEL_MAX_BYTES, false)?;
        if let Some(model) = &self.model {
            validate_text(model, MODEL_NAME_MAX_BYTES, false)?;
        }
        if let Some(effort) = &self.effort {
            validate_text(effort, EFFORT_NAME_MAX_BYTES, false)?;
        }
        if let Some(git) = &self.git {
            validate_text(&git.branch, GIT_NAME_MAX_BYTES, false)?;
            if let Some(worktree) = &git.worktree {
                validate_text(&worktree.name, GIT_NAME_MAX_BYTES, false)?;
                validate_text(&worktree.repo, GIT_NAME_MAX_BYTES, false)?;
            }
        }
        if let Some(subscription) = self.subscription {
            subscription.validate()?;
        }
        Ok(())
    }
}

/// End-to-end encrypted sharing payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SealedPayloadV1 {
    SessionInfo {
        title: String,
        tool: String,
        metadata: Box<SessionMetadataV1>,
    },
    /// One frame of the room's output stream (ADR-0257): raw DEFLATE bytes
    /// ending in a sync flush. `reset` starts a fresh decompressor;
    /// `decoded_len` is the exact length of the terminal output.
    HostOutput {
        terminal_seq: TerminalSeq,
        reset: bool,
        decoded_len: u32,
        bytes: Vec<u8>,
    },
    TerminalResize {
        terminal_seq: TerminalSeq,
        cols: u16,
        rows: u16,
    },
    TerminalSnapshotBegin {
        snapshot_id: SnapshotId,
        base_terminal_seq: TerminalSeq,
        format_version: u16,
        compressed_size: u64,
        decoded_size: u64,
        sha256: [u8; 32],
    },
    TerminalSnapshotChunk {
        snapshot_id: SnapshotId,
        chunk_index: u32,
        bytes: Vec<u8>,
    },
    TerminalSnapshotFinish {
        snapshot_id: SnapshotId,
        total_chunks: u32,
    },
    TerminalSnapshotAck {
        snapshot_id: SnapshotId,
        base_terminal_seq: TerminalSeq,
    },
    ViewerInput {
        bytes: Vec<u8>,
    },
    AttachmentOffer {
        transfer_id: TransferId,
        kind: AttachmentKindV1,
        declared_size: u64,
        display_name: String,
        mime: Option<String>,
    },
    AttachmentChunk {
        transfer_id: TransferId,
        chunk_index: u32,
        bytes: Vec<u8>,
    },
    AttachmentFinish {
        transfer_id: TransferId,
        total_size: u64,
        total_chunks: u32,
        sha256: [u8; 32],
    },
    AttachmentAck {
        transfer_id: TransferId,
        next_chunk_index: u32,
        credit_chunks: u32,
    },
    AttachmentResult {
        transfer_id: TransferId,
        result: AttachmentResultV1,
    },
    FileFetchRequest {
        transfer_id: TransferId,
        kind: FileFetchKindV1,
        text: String,
    },
    FileFetchResponse {
        transfer_id: TransferId,
        response: FileFetchResponseV1,
    },
    ExecutionCapabilities {
        advertisement: Box<CapabilityAdvertisementV1>,
    },
    ExecutionRequest {
        request: Box<ExecuteRequestV1>,
    },
    ExecutionEvent {
        event: Box<ExecutionEventV1>,
    },
    CapabilityRequest {
        call: Box<CapabilityCallV1>,
    },
    CapabilityEvent {
        event: Box<CapabilityEventV1>,
    },
    TranscriptRequest {
        request: TranscriptRequestV1,
    },
    TranscriptResponse {
        response: TranscriptResponseV1,
    },
}

impl SealedPayloadV1 {
    #[must_use]
    pub const fn route(&self) -> SealedRoute {
        match self {
            Self::SessionInfo { .. } => SealedRoute::SessionInfo,
            Self::HostOutput { .. } => SealedRoute::HostOutput,
            Self::TerminalResize { .. } => SealedRoute::TerminalResize,
            Self::TerminalSnapshotBegin { .. } => SealedRoute::TerminalSnapshotBegin,
            Self::TerminalSnapshotChunk { .. } => SealedRoute::TerminalSnapshotChunk,
            Self::TerminalSnapshotFinish { .. } => SealedRoute::TerminalSnapshotFinish,
            Self::TerminalSnapshotAck { .. } => SealedRoute::TerminalSnapshotAck,
            Self::ViewerInput { .. } => SealedRoute::ViewerInput,
            Self::AttachmentOffer { .. } => SealedRoute::AttachmentOffer,
            Self::AttachmentChunk { .. } => SealedRoute::AttachmentChunk,
            Self::AttachmentFinish { .. } => SealedRoute::AttachmentFinish,
            Self::AttachmentAck { .. } => SealedRoute::AttachmentAck,
            Self::AttachmentResult { .. } => SealedRoute::AttachmentResult,
            Self::FileFetchRequest { .. } => SealedRoute::FileFetchRequest,
            Self::FileFetchResponse { .. } => SealedRoute::FileFetchResponse,
            Self::ExecutionCapabilities { .. } => SealedRoute::ExecutionCapabilities,
            Self::ExecutionRequest { .. } => SealedRoute::ExecutionRequest,
            Self::ExecutionEvent { .. } => SealedRoute::ExecutionEvent,
            Self::CapabilityRequest { .. } => SealedRoute::CapabilityRequest,
            Self::CapabilityEvent { .. } => SealedRoute::CapabilityEvent,
            Self::TranscriptRequest { .. } => SealedRoute::TranscriptRequest,
            Self::TranscriptResponse { .. } => SealedRoute::TranscriptResponse,
        }
    }

    /// Validate encrypted payload bounds and internal invariants.
    ///
    /// # Errors
    ///
    /// Returns [`ValidationError`] when any payload field violates its wire
    /// bounds or invariants.
    // Keeping the exhaustive schema match together makes wire review safer.
    #[allow(clippy::too_many_lines)]
    pub fn validate(&self) -> Result<(), ValidationError> {
        match self {
            Self::SessionInfo {
                title,
                tool,
                metadata,
            } => {
                validate_text(title, SESSION_TITLE_MAX_BYTES, true)?;
                validate_text(tool, TOOL_NAME_MAX_BYTES, false)?;
                metadata.validate()
            }
            Self::HostOutput {
                terminal_seq,
                decoded_len,
                bytes,
                ..
            } => {
                require_event_seq(*terminal_seq)?;
                validate_len(*decoded_len, BULK_CHUNK_MAX_BYTES)?;
                validate_bytes(bytes, BULK_CHUNK_MAX_BYTES)
            }
            Self::TerminalResize {
                terminal_seq,
                cols,
                rows,
            } => {
                require_event_seq(*terminal_seq)?;
                if *cols == 0
                    || *rows == 0
                    || *cols > TERMINAL_DIMENSION_MAX
                    || *rows > TERMINAL_DIMENSION_MAX
                {
                    return Err(ValidationError::InvalidDimensions);
                }
                Ok(())
            }
            Self::TerminalSnapshotBegin {
                format_version,
                compressed_size,
                decoded_size,
                ..
            } => {
                if *format_version != SNAPSHOT_FORMAT_VERSION
                    || *compressed_size == 0
                    || *compressed_size > SNAPSHOT_MAX_COMPRESSED_BYTES
                    || *decoded_size == 0
                    || *decoded_size > SNAPSHOT_MAX_DECODED_BYTES
                {
                    return Err(ValidationError::InvalidSnapshot);
                }
                Ok(())
            }
            Self::TerminalSnapshotChunk { bytes, .. } | Self::AttachmentChunk { bytes, .. } => {
                validate_bytes(bytes, BULK_CHUNK_MAX_BYTES)
            }
            Self::TerminalSnapshotFinish { total_chunks, .. } => {
                if *total_chunks == 0 {
                    return Err(ValidationError::InvalidSnapshot);
                }
                Ok(())
            }
            Self::ViewerInput { bytes } => validate_bytes(bytes, VIEWER_INPUT_MAX_BYTES),
            Self::AttachmentOffer {
                declared_size,
                display_name,
                mime,
                ..
            } => {
                if *declared_size > ATTACHMENT_MAX_BYTES {
                    return Err(ValidationError::AttachmentTooLarge);
                }
                validate_text(display_name, ATTACHMENT_NAME_MAX_BYTES, false)?;
                if mime
                    .as_deref()
                    .is_some_and(|mime| validate_text(mime, MIME_MAX_BYTES, false).is_err())
                {
                    return Err(ValidationError::InvalidAttachment);
                }
                Ok(())
            }
            Self::AttachmentFinish {
                total_size,
                total_chunks,
                ..
            } => {
                if *total_size > ATTACHMENT_MAX_BYTES {
                    return Err(ValidationError::AttachmentTooLarge);
                }
                let chunk_size = u64::try_from(BULK_CHUNK_MAX_BYTES)
                    .map_err(|_| ValidationError::InvalidAttachment)?;
                let expected = total_size.div_ceil(chunk_size);
                if u64::from(*total_chunks) != expected {
                    return Err(ValidationError::InvalidAttachment);
                }
                Ok(())
            }
            Self::AttachmentAck { credit_chunks, .. } => {
                if *credit_chunks > ATTACHMENT_CREDIT_MAX_CHUNKS {
                    return Err(ValidationError::InvalidAttachment);
                }
                Ok(())
            }
            Self::AttachmentResult { result, .. } => match result {
                AttachmentResultV1::Accepted { reference } => {
                    validate_text(reference, RESULT_REFERENCE_MAX_BYTES, false)
                }
                AttachmentResultV1::Rejected { .. } => Ok(()),
            },
            Self::FileFetchRequest { text, .. } => {
                validate_text(text, FILE_FETCH_TEXT_MAX_BYTES, false)
            }
            Self::FileFetchResponse { response, .. } => match response {
                FileFetchResponseV1::Offered {
                    declared_size,
                    display_name,
                    mime,
                } => {
                    if *declared_size > ATTACHMENT_MAX_BYTES {
                        return Err(ValidationError::AttachmentTooLarge);
                    }
                    validate_text(display_name, ATTACHMENT_NAME_MAX_BYTES, false)?;
                    if mime
                        .as_deref()
                        .is_some_and(|mime| validate_text(mime, MIME_MAX_BYTES, false).is_err())
                    {
                        return Err(ValidationError::InvalidAttachment);
                    }
                    Ok(())
                }
                FileFetchResponseV1::Rejected { .. } => Ok(()),
            },
            Self::TerminalSnapshotAck { .. } => Ok(()),
            Self::ExecutionCapabilities { advertisement } => advertisement
                .validate()
                .map_err(|_| ValidationError::InvalidExecution),
            Self::ExecutionRequest { request } => request
                .validate()
                .map_err(|_| ValidationError::InvalidExecution),
            Self::ExecutionEvent { event } => event
                .validate()
                .map_err(|_| ValidationError::InvalidExecution),
            Self::CapabilityRequest { call } => call
                .validate()
                .map_err(|_| ValidationError::InvalidExecution),
            Self::CapabilityEvent { event } => event
                .validate()
                .map_err(|_| ValidationError::InvalidExecution),
            Self::TranscriptRequest { request } => request.validate(),
            Self::TranscriptResponse { response } => response.validate(),
        }
    }

    /// Validate an encrypted payload against its authenticated outer metadata.
    ///
    /// # Errors
    ///
    /// Returns [`ValidationError`] for an invalid payload, invalid metadata,
    /// route mismatch, or mismatch in any duplicated field.
    // Every duplicated outer/inner field is deliberately auditable in one match.
    #[allow(clippy::too_many_lines)]
    pub fn validate_against(&self, metadata: &RouteMetadataV1) -> Result<(), ValidationError> {
        self.validate()?;
        metadata.validate()?;
        if self.route() != metadata.route() {
            return Err(ValidationError::RouteMismatch);
        }

        let matches = match (self, metadata) {
            (Self::SessionInfo { .. }, RouteMetadataV1::SessionInfo)
            | (Self::ExecutionCapabilities { .. }, RouteMetadataV1::ExecutionCapabilities)
            | (Self::ExecutionRequest { .. }, RouteMetadataV1::ExecutionRequest { .. })
            | (Self::ExecutionEvent { .. }, RouteMetadataV1::ExecutionEvent)
            | (Self::CapabilityRequest { .. }, RouteMetadataV1::CapabilityRequest { .. })
            | (Self::CapabilityEvent { .. }, RouteMetadataV1::CapabilityEvent)
            | (Self::TranscriptRequest { .. }, RouteMetadataV1::TranscriptRequest)
            | (Self::TranscriptResponse { .. }, RouteMetadataV1::TranscriptResponse { .. }) => true,
            (
                Self::HostOutput {
                    terminal_seq,
                    bytes,
                    ..
                },
                RouteMetadataV1::HostOutput {
                    terminal_seq: outer_seq,
                    plaintext_len,
                },
            ) => terminal_seq == outer_seq && len_matches(bytes, *plaintext_len),
            (
                Self::TerminalResize { terminal_seq, .. },
                RouteMetadataV1::TerminalResize {
                    terminal_seq: outer_seq,
                },
            ) => terminal_seq == outer_seq,
            (
                Self::TerminalSnapshotBegin {
                    snapshot_id,
                    base_terminal_seq,
                    format_version,
                    compressed_size,
                    ..
                },
                RouteMetadataV1::TerminalSnapshotBegin {
                    snapshot_id: outer_id,
                    base_terminal_seq: outer_seq,
                    format_version: outer_version,
                    compressed_size: outer_size,
                    ..
                },
            ) => {
                snapshot_id == outer_id
                    && base_terminal_seq == outer_seq
                    && format_version == outer_version
                    && compressed_size == outer_size
            }
            (
                Self::TerminalSnapshotChunk {
                    snapshot_id,
                    chunk_index,
                    bytes,
                },
                RouteMetadataV1::TerminalSnapshotChunk {
                    snapshot_id: outer_id,
                    chunk_index: outer_index,
                    plaintext_len,
                    ..
                },
            ) => {
                snapshot_id == outer_id
                    && chunk_index == outer_index
                    && len_matches(bytes, *plaintext_len)
            }
            (
                Self::TerminalSnapshotFinish {
                    snapshot_id,
                    total_chunks,
                },
                RouteMetadataV1::TerminalSnapshotFinish {
                    snapshot_id: outer_id,
                    total_chunks: outer_chunks,
                    ..
                },
            ) => snapshot_id == outer_id && total_chunks == outer_chunks,
            (
                Self::TerminalSnapshotAck {
                    snapshot_id,
                    base_terminal_seq,
                },
                RouteMetadataV1::TerminalSnapshotAck {
                    snapshot_id: outer_id,
                    base_terminal_seq: outer_seq,
                },
            ) => snapshot_id == outer_id && base_terminal_seq == outer_seq,
            (Self::ViewerInput { bytes }, RouteMetadataV1::ViewerInput { plaintext_len }) => {
                len_matches(bytes, *plaintext_len)
            }
            (
                Self::AttachmentOffer {
                    transfer_id,
                    declared_size,
                    ..
                },
                RouteMetadataV1::AttachmentOffer {
                    transfer_id: outer_id,
                    declared_size: outer_size,
                },
            ) => transfer_id == outer_id && declared_size == outer_size,
            (
                Self::AttachmentChunk {
                    transfer_id,
                    chunk_index,
                    bytes,
                },
                RouteMetadataV1::AttachmentChunk {
                    transfer_id: outer_id,
                    chunk_index: outer_index,
                    plaintext_len,
                    ..
                },
            ) => {
                transfer_id == outer_id
                    && chunk_index == outer_index
                    && len_matches(bytes, *plaintext_len)
            }
            (
                Self::AttachmentFinish { transfer_id, .. },
                RouteMetadataV1::AttachmentFinish {
                    transfer_id: outer_id,
                    ..
                },
            )
            | (
                Self::AttachmentResult { transfer_id, .. },
                RouteMetadataV1::AttachmentResult {
                    transfer_id: outer_id,
                    ..
                },
            )
            | (
                Self::FileFetchRequest { transfer_id, .. },
                RouteMetadataV1::FileFetchRequest {
                    transfer_id: outer_id,
                },
            ) => transfer_id == outer_id,
            (
                Self::AttachmentAck {
                    transfer_id,
                    next_chunk_index,
                    credit_chunks,
                },
                RouteMetadataV1::AttachmentAck {
                    transfer_id: outer_id,
                    next_chunk_index: outer_index,
                    credit_chunks: outer_credit,
                    ..
                },
            ) => {
                transfer_id == outer_id
                    && next_chunk_index == outer_index
                    && credit_chunks == outer_credit
            }
            (
                Self::FileFetchResponse {
                    transfer_id,
                    response,
                },
                RouteMetadataV1::FileFetchResponse {
                    transfer_id: outer_id,
                    declared_size,
                    ..
                },
            ) => {
                transfer_id == outer_id
                    && match response {
                        FileFetchResponseV1::Offered {
                            declared_size: inner_size,
                            ..
                        } => declared_size.as_ref() == Some(inner_size),
                        FileFetchResponseV1::Rejected { .. } => declared_size.is_none(),
                    }
            }
            _ => false,
        };

        if matches {
            Ok(())
        } else {
            Err(ValidationError::MetadataMismatch)
        }
    }
}

/// Payload schema or route-metadata validation failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ValidationError {
    EmptyPayload,
    PayloadTooLarge,
    InvalidText,
    InvalidDimensions,
    InvalidTerminalSequence,
    SequenceExhausted,
    InvalidSnapshot,
    InvalidAttachment,
    InvalidQuota,
    AttachmentTooLarge,
    InvalidExecution,
    InvalidTranscript,
    RouteMismatch,
    MetadataMismatch,
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyPayload => f.write_str("sealed payload must not be empty"),
            Self::PayloadTooLarge => f.write_str("sealed payload exceeds its route limit"),
            Self::InvalidText => f.write_str("sealed payload contains invalid bounded text"),
            Self::InvalidDimensions => f.write_str("terminal dimensions are invalid"),
            Self::InvalidTerminalSequence => f.write_str("terminal event sequence must be nonzero"),
            Self::SequenceExhausted => f.write_str("terminal event sequence is exhausted"),
            Self::InvalidSnapshot => f.write_str("terminal snapshot metadata is invalid"),
            Self::InvalidAttachment => f.write_str("attachment metadata is invalid"),
            Self::InvalidQuota => f.write_str("subscription quota metadata is invalid"),
            Self::AttachmentTooLarge => f.write_str("attachment exceeds the protocol size limit"),
            Self::InvalidExecution => f.write_str("Agent Bridge execution payload is invalid"),
            Self::InvalidTranscript => f.write_str("transcript range is longer than its file"),
            Self::RouteMismatch => f.write_str("sealed route does not match payload variant"),
            Self::MetadataMismatch => {
                f.write_str("broker-visible metadata does not match encrypted payload")
            }
        }
    }
}

impl StdError for ValidationError {}

/// Postcard payload codec failure.
#[derive(Debug)]
pub enum CodecError {
    TooLarge,
    InvalidPostcard(postcard::Error),
    InvalidPayload(ValidationError),
    TrailingData,
}

impl fmt::Display for CodecError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge => f.write_str("sealed plaintext exceeds the protocol limit"),
            Self::InvalidPostcard(_) => f.write_str("sealed plaintext is not valid postcard"),
            Self::InvalidPayload(error) => write!(f, "{error}"),
            Self::TrailingData => f.write_str("sealed plaintext contains trailing data"),
        }
    }
}

impl StdError for CodecError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::InvalidPostcard(error) => Some(error),
            Self::InvalidPayload(error) => Some(error),
            Self::TooLarge | Self::TrailingData => None,
        }
    }
}

/// Encode and validate one encrypted inner payload.
///
/// # Errors
///
/// Returns [`CodecError`] when validation fails, postcard serialization fails,
/// or the encoded plaintext exceeds the sealed-frame cap.
pub fn encode(payload: &SealedPayloadV1) -> Result<Vec<u8>, CodecError> {
    payload.validate().map_err(CodecError::InvalidPayload)?;
    let encoded = postcard::to_stdvec(payload).map_err(CodecError::InvalidPostcard)?;
    if encoded.len() > SEALED_FRAME_MAX_BYTES {
        return Err(CodecError::TooLarge);
    }
    Ok(encoded)
}

/// Decode and validate one encrypted inner payload.
///
/// # Errors
///
/// Returns [`CodecError`] for oversized, malformed, trailing, or
/// protocol-invalid plaintext.
pub fn decode(bytes: &[u8]) -> Result<SealedPayloadV1, CodecError> {
    if bytes.len() > SEALED_FRAME_MAX_BYTES {
        return Err(CodecError::TooLarge);
    }
    let (payload, trailing) =
        postcard::take_from_bytes::<SealedPayloadV1>(bytes).map_err(CodecError::InvalidPostcard)?;
    if !trailing.is_empty() {
        return Err(CodecError::TrailingData);
    }
    payload.validate().map_err(CodecError::InvalidPayload)?;
    Ok(payload)
}

fn require_event_seq(sequence: TerminalSeq) -> Result<(), ValidationError> {
    if sequence == TerminalSeq::ZERO {
        Err(ValidationError::InvalidTerminalSequence)
    } else {
        Ok(())
    }
}

fn validate_len(length: u32, max: usize) -> Result<(), ValidationError> {
    let length = usize::try_from(length).map_err(|_| ValidationError::PayloadTooLarge)?;
    if length == 0 {
        Err(ValidationError::EmptyPayload)
    } else if length > max {
        Err(ValidationError::PayloadTooLarge)
    } else {
        Ok(())
    }
}

fn validate_bytes(bytes: &[u8], max: usize) -> Result<(), ValidationError> {
    let length = u32::try_from(bytes.len()).map_err(|_| ValidationError::PayloadTooLarge)?;
    validate_len(length, max)
}

fn validate_text(text: &str, max: usize, allow_empty: bool) -> Result<(), ValidationError> {
    if (!allow_empty && text.is_empty()) || text.len() > max || text.contains('\0') {
        return Err(ValidationError::InvalidText);
    }
    Ok(())
}

fn len_matches(bytes: &[u8], expected: u32) -> bool {
    u32::try_from(bytes.len()).is_ok_and(|length| length == expected)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::{
        AttachmentKindV1, FileFetchKindV1, FileFetchResponseV1, RouteMetadataV1, SealedPayloadV1,
        SessionGitInfoV1, SessionMetadataV1, SessionSubscriptionUsageV1, SessionTargetKindV1,
        SessionUsageV1, TerminalSeq, ValidationError, decode, encode,
    };

    #[test]
    fn session_metadata_round_trip_preserves_agent_dock_identity() {
        let metadata = SessionMetadataV1 {
            project_path: "/git/muxdock".into(),
            host_label: "developer@nova".into(),
            target_kind: SessionTargetKindV1::Ssh,
            model: Some("claude-opus-4-8".into()),
            effort: Some("high".into()),
            git: Some(SessionGitInfoV1 {
                branch: "main".into(),
                dirty: true,
                changed: 2,
                staged: 1,
                insertions: 12,
                deletions: 4,
                ahead: 1,
                behind: 0,
                worktree: None,
            }),
            usage: Some(SessionUsageV1 {
                used_tokens: 42_000,
                limit_tokens: 200_000,
            }),
            subscription: Some(SessionSubscriptionUsageV1 {
                five_hour_pct: Some(23.5),
                week_pct: Some(61.0),
                five_hour_resets_at: Some(1_800_000_000),
                week_resets_at: Some(1_800_500_000),
            }),
        };
        let payload = SealedPayloadV1::SessionInfo {
            title: "Shared SSH session".into(),
            tool: "Claude Code".into(),
            metadata: Box::new(metadata),
        };

        payload
            .validate_against(&RouteMetadataV1::SessionInfo)
            .unwrap();
        assert_eq!(decode(&encode(&payload).unwrap()).unwrap(), payload);
    }

    #[test]
    fn execution_request_uses_targeted_route_and_rejects_other_routes() {
        let request = SealedPayloadV1::ExecutionRequest {
            request: Box::new(crate::execution::ExecuteRequestV1 {
                protocol_version: crate::execution::AGENT_BRIDGE_PROTOCOL_VERSION,
                request_id: "req-1".into(),
                run_id: "run-1".into(),
                capability_id: "workspace-1".into(),
                cwd_relative: "src".into(),
                argv: vec!["git".into(), "status".into()],
                timeout_ms: 30_000,
            }),
        };
        let target = crate::ids::ClientId::from_bytes([7; 16]);
        assert!(
            request
                .validate_against(&RouteMetadataV1::ExecutionRequest {
                    target_client_id: target,
                })
                .is_ok()
        );
        assert_eq!(
            request.validate_against(&RouteMetadataV1::ExecutionEvent),
            Err(ValidationError::RouteMismatch)
        );
        let encoded = encode(&request).unwrap();
        assert_eq!(decode(&encoded).unwrap(), request);
    }

    #[test]
    fn generic_capability_payload_round_trips_on_targeted_routes() {
        let target = crate::ids::ClientId::from_bytes([8; 16]);
        let payload = SealedPayloadV1::CapabilityRequest {
            call: Box::new(crate::execution::CapabilityCallV1 {
                protocol_version: crate::execution::AGENT_BRIDGE_PROTOCOL_VERSION,
                request_id: "read-1".into(),
                run_id: "run-1".into(),
                capability_id: "workspace-1".into(),
                operation: crate::execution::ExecutionOperationV1::ReadFile,
                args: crate::execution::CapabilityCallArgsV1::ReadFile {
                    path_relative: "notes.md".into(),
                    max_bytes: 1024,
                },
                timeout_ms: 5_000,
            }),
        };
        let metadata = RouteMetadataV1::CapabilityRequest {
            target_client_id: target,
        };
        assert!(payload.validate_against(&metadata).is_ok());
        assert_eq!(decode(&encode(&payload).unwrap()).unwrap(), payload);
    }

    #[test]
    fn session_metadata_rejects_invalid_bounded_fields() {
        let metadata = SessionMetadataV1 {
            project_path: "x".repeat(super::PROJECT_PATH_MAX_BYTES + 1),
            ..SessionMetadataV1::default()
        };
        assert!(matches!(
            metadata.validate(),
            Err(ValidationError::InvalidText)
        ));

        let metadata = SessionMetadataV1 {
            project_path: "/git/muxdock".into(),
            model: Some("claude\0opus".into()),
            ..SessionMetadataV1::default()
        };
        assert!(matches!(
            metadata.validate(),
            Err(ValidationError::InvalidText)
        ));

        for invalid in [-0.1, 100.1, f32::NAN, f32::INFINITY] {
            let metadata = SessionMetadataV1 {
                subscription: Some(SessionSubscriptionUsageV1 {
                    five_hour_pct: Some(invalid),
                    week_pct: None,
                    five_hour_resets_at: None,
                    week_resets_at: None,
                }),
                ..SessionMetadataV1::default()
            };
            assert!(matches!(
                metadata.validate(),
                Err(ValidationError::InvalidQuota)
            ));
        }
    }
    use super::{
        AgentStatusV1, TRANSCRIPT_BINDING_MAX_BYTES, TRANSCRIPT_REASON_MAX_BYTES, TranscriptReadV1,
        TranscriptRequestV1, TranscriptResponseV1,
    };
    use crate::{
        ATTACHMENT_MAX_BYTES, BULK_CHUNK_MAX_BYTES, VIEWER_INPUT_MAX_BYTES,
        ids::{ClientId, RequestId, TransferId},
    };

    #[test]
    fn viewer_input_rejects_empty_or_oversized_pty_bytes() {
        assert!(matches!(
            SealedPayloadV1::ViewerInput { bytes: Vec::new() }.validate(),
            Err(ValidationError::EmptyPayload)
        ));
        assert!(matches!(
            SealedPayloadV1::ViewerInput {
                bytes: vec![0; VIEWER_INPUT_MAX_BYTES + 1]
            }
            .validate(),
            Err(ValidationError::PayloadTooLarge)
        ));
    }

    #[test]
    fn payload_postcard_round_trip_preserves_raw_pty_bytes() {
        let payload = SealedPayloadV1::ViewerInput {
            bytes: b"\x1b[A\x00\xff".to_vec(),
        };
        assert_eq!(decode(&encode(&payload).unwrap()).unwrap(), payload);
    }

    #[test]
    fn attachment_offer_enforces_v1_size_name_and_mime_caps() {
        let transfer_id = TransferId::from_bytes([1; 16]);
        let valid = SealedPayloadV1::AttachmentOffer {
            transfer_id,
            kind: AttachmentKindV1::Image,
            declared_size: ATTACHMENT_MAX_BYTES,
            display_name: "shot.png".into(),
            mime: Some("image/png".into()),
        };
        valid.validate().unwrap();

        let oversized = SealedPayloadV1::AttachmentOffer {
            transfer_id,
            kind: AttachmentKindV1::File,
            declared_size: ATTACHMENT_MAX_BYTES + 1,
            display_name: "x".into(),
            mime: None,
        };
        assert!(matches!(
            oversized.validate(),
            Err(ValidationError::AttachmentTooLarge)
        ));
    }

    #[test]
    fn attachment_chunk_enforces_index_length_and_outer_inner_match() {
        let transfer_id = TransferId::from_bytes([2; 16]);
        let payload = SealedPayloadV1::AttachmentChunk {
            transfer_id,
            chunk_index: 7,
            bytes: vec![5; BULK_CHUNK_MAX_BYTES],
        };
        let metadata = RouteMetadataV1::AttachmentChunk {
            transfer_id,
            client_id: ClientId::from_bytes([9; 16]),
            chunk_index: 7,
            plaintext_len: u32::try_from(BULK_CHUNK_MAX_BYTES).unwrap(),
        };
        payload.validate_against(&metadata).unwrap();

        let wrong_index = RouteMetadataV1::AttachmentChunk {
            transfer_id,
            client_id: ClientId::from_bytes([9; 16]),
            chunk_index: 8,
            plaintext_len: u32::try_from(BULK_CHUNK_MAX_BYTES).unwrap(),
        };
        assert!(matches!(
            payload.validate_against(&wrong_index),
            Err(ValidationError::MetadataMismatch)
        ));
    }

    #[test]
    fn attachment_finish_round_trips_total_chunks_size_and_sha256() {
        let payload = SealedPayloadV1::AttachmentFinish {
            transfer_id: TransferId::from_bytes([3; 16]),
            total_size: u64::try_from(BULK_CHUNK_MAX_BYTES).unwrap() + 1,
            total_chunks: 2,
            sha256: [0xaa; 32],
        };
        payload.validate().unwrap();
        assert_eq!(decode(&encode(&payload).unwrap()).unwrap(), payload);
    }

    #[test]
    fn attachment_ack_rejects_invalid_credit_boundary() {
        let payload = SealedPayloadV1::AttachmentAck {
            transfer_id: TransferId::from_bytes([4; 16]),
            next_chunk_index: 0,
            credit_chunks: 65,
        };
        assert!(matches!(
            payload.validate(),
            Err(ValidationError::InvalidAttachment)
        ));
    }

    #[test]
    fn outer_route_must_match_payload_variant() {
        let payload = SealedPayloadV1::ViewerInput {
            bytes: b"x".to_vec(),
        };
        let metadata = RouteMetadataV1::SessionInfo;
        assert!(matches!(
            payload.validate_against(&metadata),
            Err(ValidationError::RouteMismatch)
        ));
    }

    #[test]
    fn file_fetch_request_enforces_bounded_nonempty_text() {
        let transfer_id = TransferId::from_bytes([5; 16]);
        let valid = SealedPayloadV1::FileFetchRequest {
            transfer_id,
            kind: FileFetchKindV1::AbsPosix,
            text: "x".repeat(crate::FILE_FETCH_TEXT_MAX_BYTES),
        };
        valid.validate().unwrap();
        assert_eq!(decode(&encode(&valid).unwrap()).unwrap(), valid);

        for text in [
            String::new(),
            "bad\0path".to_owned(),
            "x".repeat(crate::FILE_FETCH_TEXT_MAX_BYTES + 1),
        ] {
            assert!(matches!(
                SealedPayloadV1::FileFetchRequest {
                    transfer_id,
                    kind: FileFetchKindV1::Filename,
                    text,
                }
                .validate(),
                Err(ValidationError::InvalidText)
            ));
        }
    }

    #[test]
    fn file_fetch_response_requires_outer_offer_size_or_rejection_none() {
        let transfer_id = TransferId::from_bytes([6; 16]);
        let client_id = ClientId::from_bytes([7; 16]);
        let offered = SealedPayloadV1::FileFetchResponse {
            transfer_id,
            response: FileFetchResponseV1::Offered {
                declared_size: 42,
                display_name: "report.pdf".into(),
                mime: Some("application/pdf".into()),
            },
        };
        offered
            .validate_against(&RouteMetadataV1::FileFetchResponse {
                transfer_id,
                client_id,
                declared_size: Some(42),
            })
            .unwrap();
        assert!(matches!(
            offered.validate_against(&RouteMetadataV1::FileFetchResponse {
                transfer_id,
                client_id,
                declared_size: None,
            }),
            Err(ValidationError::MetadataMismatch)
        ));

        let rejected = SealedPayloadV1::FileFetchResponse {
            transfer_id,
            response: FileFetchResponseV1::Rejected {
                reason: crate::error::AttachmentAbortReason::NotFound,
            },
        };
        rejected
            .validate_against(&RouteMetadataV1::FileFetchResponse {
                transfer_id,
                client_id,
                declared_size: None,
            })
            .unwrap();
    }

    fn transcript_request(binding: Option<String>, max_bytes: u32) -> SealedPayloadV1 {
        SealedPayloadV1::TranscriptRequest {
            request: TranscriptRequestV1 {
                request_id: RequestId::from_bytes([3; 16]),
                binding,
                offset: 4096,
                max_bytes,
            },
        }
    }

    fn transcript_response(binding: Option<String>, read: TranscriptReadV1) -> SealedPayloadV1 {
        SealedPayloadV1::TranscriptResponse {
            response: TranscriptResponseV1 {
                request_id: RequestId::from_bytes([3; 16]),
                binding,
                status: Some(AgentStatusV1::Waiting),
                input_idle_ms: Some(1500),
                read,
            },
        }
    }

    #[test]
    fn transcript_payloads_round_trip_on_their_routes() {
        let request = transcript_request(Some("6c7f2da6".into()), 0);
        request
            .validate_against(&RouteMetadataV1::TranscriptRequest)
            .unwrap();
        assert_eq!(decode(&encode(&request).unwrap()).unwrap(), request);

        let target = ClientId::from_bytes([9; 16]);
        let metadata = RouteMetadataV1::TranscriptResponse {
            target_client_id: target,
        };
        assert_eq!(metadata.target_client_id(), Some(target));
        for read in [
            TranscriptReadV1::Bytes {
                file_len: 10,
                bytes: b"0123456789".to_vec(),
            },
            TranscriptReadV1::Bytes {
                file_len: 10,
                bytes: Vec::new(),
            },
            TranscriptReadV1::Missing,
            TranscriptReadV1::Unbound,
            TranscriptReadV1::BindingChanged,
            TranscriptReadV1::Failed {
                reason: "permission denied".into(),
            },
        ] {
            let response = transcript_response(Some("6c7f2da6".into()), read);
            response.validate_against(&metadata).unwrap();
            assert_eq!(decode(&encode(&response).unwrap()).unwrap(), response);
        }
        assert!(matches!(
            request.validate_against(&metadata),
            Err(ValidationError::RouteMismatch)
        ));
    }

    #[test]
    fn transcript_payloads_enforce_their_limits() {
        let full = u32::try_from(BULK_CHUNK_MAX_BYTES).unwrap();
        transcript_request(None, full).validate().unwrap();
        assert!(matches!(
            transcript_request(None, full + 1).validate(),
            Err(ValidationError::PayloadTooLarge)
        ));
        transcript_request(Some("x".repeat(TRANSCRIPT_BINDING_MAX_BYTES)), 1)
            .validate()
            .unwrap();
        for binding in [
            String::new(),
            "a\0b".to_owned(),
            "x".repeat(TRANSCRIPT_BINDING_MAX_BYTES + 1),
        ] {
            assert!(matches!(
                transcript_request(Some(binding.clone()), 1).validate(),
                Err(ValidationError::InvalidText)
            ));
            assert!(matches!(
                transcript_response(Some(binding), TranscriptReadV1::Missing).validate(),
                Err(ValidationError::InvalidText)
            ));
        }

        let chunk = vec![7; BULK_CHUNK_MAX_BYTES];
        let file_len = u64::try_from(chunk.len()).unwrap();
        transcript_response(
            None,
            TranscriptReadV1::Bytes {
                file_len,
                bytes: chunk.clone(),
            },
        )
        .validate()
        .unwrap();
        assert!(matches!(
            transcript_response(
                None,
                TranscriptReadV1::Bytes {
                    file_len: file_len + 1,
                    bytes: vec![7; BULK_CHUNK_MAX_BYTES + 1],
                },
            )
            .validate(),
            Err(ValidationError::PayloadTooLarge)
        ));
        assert!(matches!(
            transcript_response(
                None,
                TranscriptReadV1::Bytes {
                    file_len: file_len - 1,
                    bytes: chunk,
                },
            )
            .validate(),
            Err(ValidationError::InvalidTranscript)
        ));
        for reason in [String::new(), "x".repeat(TRANSCRIPT_REASON_MAX_BYTES + 1)] {
            assert!(matches!(
                transcript_response(None, TranscriptReadV1::Failed { reason }).validate(),
                Err(ValidationError::InvalidText)
            ));
        }
    }

    #[test]
    fn terminal_sequence_overflow_is_typed() {
        assert!(matches!(
            TerminalSeq::new(u64::MAX).checked_next(),
            Err(ValidationError::SequenceExhausted)
        ));
    }

    #[test]
    fn snapshot_target_is_available_without_decryption() {
        let target = ClientId::from_bytes([9; 16]);
        let metadata = RouteMetadataV1::TerminalSnapshotBegin {
            snapshot_id: crate::ids::SnapshotId::from_bytes([8; 16]),
            target_client_id: target,
            base_terminal_seq: TerminalSeq::ZERO,
            format_version: 1,
            compressed_size: 100,
        };
        assert_eq!(metadata.target_client_id(), Some(target));
    }
}
