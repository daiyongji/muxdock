//! Authenticated, bounded, single-request local runner IPC.

use muxdock_project_proto::snapshot::SnapshotPayload;
use muxdock_share_proto::snapshot::TerminalBootstrapV1;
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, path::PathBuf};

pub const IPC_VERSION: u16 = 1;
pub const REQUEST_MAX_BYTES: usize = 512 * 1024;
pub const RESPONSE_MAX_BYTES: usize = 64 * 1024 * 1024;
pub const INPUT_MAX_BYTES: usize = 64 * 1024;
pub const READ_MAX_BYTES: usize = 256 * 1024;
pub const LEASE_MAX_MS: u64 = 30_000;

/// Host writes this once before starting a unique run. Never log this object:
/// its environment and IPC secret can contain credentials.
#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunnerConfig {
    pub session_id: String,
    pub run_id: String,
    pub project_id: String,
    pub project_path: PathBuf,
    pub program: String,
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    pub cols: u16,
    pub rows: u16,
    pub ipc_secret: String,
    /// Only an exact provider launch/resume ID is accepted. No directory scan.
    pub native_session_id: Option<String>,
    #[serde(default)]
    pub native_tool: Option<NativeTool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NativeTool {
    ClaudeCode,
    Codex,
    OpenCode,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunnerDescriptor {
    pub protocol_version: u16,
    pub run_id: String,
    pub session_id: String,
    pub project_id: String,
    pub instance_id: String,
    pub boot_id: Option<String>,
    pub runner_pid: u32,
    pub child_pid: Option<u32>,
    pub endpoint: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunnerRequest {
    pub protocol_version: u16,
    pub run_id: String,
    pub ipc_secret: String,
    pub host_generation: u64,
    pub command: RunnerCommand,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum RunnerCommand {
    /// Higher generation fences the previous Host and clears its input lease.
    BindHost,
    /// Generation must increase on controller transfer; same generation renews.
    /// Zero deadline revokes the lease. Absolute UTC milliseconds, at most 30 s.
    SetController {
        generation: u64,
        lease_until_ms: u64,
    },
    Input {
        controller_generation: u64,
        data: Vec<u8>,
    },
    Resize {
        controller_generation: u64,
        cols: u16,
        rows: u16,
    },
    /// Kill the owned PTY child. Status remains stopping until exit is observed.
    Stop,
    Status,
    /// Full terminal state as JSON; kept for controllers before ADR-0273.
    Snapshot,
    /// Terminal state already compressed for the project channel (ADR-0273).
    CompressedSnapshot,
    Read {
        after_seq: u64,
        max_bytes: usize,
    },
    /// Only accepted after the child has exited; archival files remain.
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunState {
    Running,
    Stopping,
    Exited,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunnerStatus {
    pub run_id: String,
    pub instance_id: String,
    pub boot_id: Option<String>,
    pub child_pid: Option<u32>,
    pub started_at_ms: u64,
    pub exited_at_ms: Option<u64>,
    pub exit_code: Option<i32>,
    pub state: RunState,
    pub native_session_id: Option<String>,
    pub last_seq: u64,
    pub host_generation: u64,
    pub controller_generation: u64,
}

/// A terminal bootstrap as the Host forwards it, plus the sequence it was cut at.
///
/// The runner compresses its own state, so an attach moves about 0.1 MB
/// instead of the ~14 MB JSON of a long session (ADR-0273). An exited run
/// keeps the same value in [`COMPRESSED_SNAPSHOT_FILE`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompressedSnapshot {
    pub base_terminal_seq: u64,
    pub payload: SnapshotPayload,
}

/// Final terminal state of an exited run (runners since ADR-0273).
pub const COMPRESSED_SNAPSHOT_FILE: &str = "snapshot.compressed.json";
/// Final terminal state written by runners before ADR-0273.
pub const LEGACY_SNAPSHOT_FILE: &str = "snapshot.json";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunnerEvent {
    pub seq: u64,
    pub event: TerminalEvent,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum TerminalEvent {
    Output { data: Vec<u8> },
    Resize { cols: u16, rows: u16 },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum RunnerReply {
    Ok,
    Status {
        status: RunnerStatus,
    },
    Snapshot {
        snapshot: Box<TerminalBootstrapV1>,
    },
    CompressedSnapshot {
        snapshot: CompressedSnapshot,
    },
    Events {
        events: Vec<RunnerEvent>,
        last_seq: u64,
        has_more: bool,
    },
    Gap {
        last_seq: u64,
    },
    Error {
        code: String,
        message: String,
    },
}

impl RunnerReply {
    pub(crate) fn error(code: &str, message: impl Into<String>) -> Self {
        Self::Error {
            code: code.into(),
            message: message.into(),
        }
    }
}
