//! Typed commands and events carried exclusively inside the encrypted channel.

use crate::{snapshot::SnapshotPayload, upload};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tool {
    Claude,
    Codex,
    OpenCode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParticipantRole {
    Engineer,
    Observer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Starting,
    Running,
    Exited,
    Interrupted,
    Archived,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectDto {
    pub project_id: String,
    pub name: String,
    pub path: String,
    pub allowed_tools: Vec<Tool>,
    pub max_sessions: u32,
    pub max_sessions_per_participant: u32,
    pub draining: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParticipantDto {
    pub participant_id: String,
    pub project_id: String,
    pub nickname: String,
    pub role: ParticipantRole,
    pub revoked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionDto {
    pub session_id: String,
    pub project_id: String,
    pub owner_id: String,
    pub run_id: String,
    pub title: String,
    pub tool: Tool,
    pub status: SessionStatus,
    pub controller_id: Option<String>,
    /// Exact ephemeral connection holding input, even across the same device identity.
    #[serde(default)]
    pub controller_connection_id: Option<String>,
    pub control_generation: u64,
    pub cols: u16,
    pub rows: u16,
    pub created_at_ms: u64,
    /// Explicit provider-native ID only; never guessed from project, slot or date.
    pub native_session_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InviteDto {
    pub invite_id: String,
    pub project_id: String,
    pub role: ParticipantRole,
    pub expires_at_ms: u64,
    pub remaining_uses: u32,
    pub revoked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolStatus {
    pub tool: Tool,
    pub installed: bool,
    pub executable: Option<String>,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostStatus {
    pub host_id: String,
    pub version: String,
    pub draining: bool,
    pub tools: Vec<ToolStatus>,
}

// Commands contain capabilities and therefore deliberately do not implement Debug.
#[derive(Clone, Serialize, Deserialize)]
pub struct Request {
    pub id: String,
    pub command: Command,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Command {
    JoinProject {
        project_id: String,
        nickname: String,
        invite_secret: String,
    },
    Reconnect {
        project_id: String,
        participant_secret: String,
    },
    AdminAuth {
        admin_secret: String,
    },
    ListProjects,
    ListSessions {
        project_id: String,
    },
    ListParticipants {
        project_id: String,
    },
    ListInvites {
        project_id: String,
    },
    GetHostStatus,
    /// Look up a completed mutation for the authenticated actor; never resubmit it.
    GetOperation {
        operation_id: String,
    },
    CreateSession {
        project_id: String,
        operation_id: String,
        tool: Tool,
        title: String,
        cols: u16,
        rows: u16,
    },
    RenameSession {
        session_id: String,
        run_id: String,
        operation_id: String,
        title: String,
    },
    StopSession {
        session_id: String,
        run_id: String,
        operation_id: String,
    },
    ResumeSession {
        session_id: String,
        run_id: String,
        operation_id: String,
    },
    ArchiveSession {
        session_id: String,
        run_id: String,
        operation_id: String,
    },
    Attach {
        session_id: String,
        run_id: String,
    },
    Detach {
        session_id: String,
        run_id: String,
    },
    Input {
        session_id: String,
        run_id: String,
        control_generation: u64,
        bytes: Vec<u8>,
    },
    Resize {
        session_id: String,
        run_id: String,
        control_generation: u64,
        cols: u16,
        rows: u16,
    },
    RequestControl {
        session_id: String,
        run_id: String,
    },
    GrantControl {
        session_id: String,
        run_id: String,
        participant_id: String,
        control_generation: u64,
    },
    ReclaimControl {
        session_id: String,
        run_id: String,
        control_generation: u64,
    },
    AddProject {
        name: String,
        path: String,
        allowed_tools: Vec<Tool>,
        max_sessions: u32,
        max_sessions_per_participant: u32,
    },
    CreateInvite {
        project_id: String,
        role: ParticipantRole,
        expires_at_ms: u64,
        uses: u32,
    },
    RevokeInvite {
        project_id: String,
        invite_id: String,
    },
    RevokeParticipant {
        project_id: String,
        participant_id: String,
    },
    TransferSession {
        session_id: String,
        run_id: String,
        participant_id: String,
    },
    SetDraining {
        draining: bool,
    },
    /// Start writing one file into the project's upload directory. Needs the
    /// same live input control as `Input`; the Host picks a free file name.
    /// Only Hosts that report `upload_max_bytes` understand upload commands.
    UploadBegin {
        session_id: String,
        run_id: String,
        control_generation: u64,
        upload_id: String,
        name: String,
        size: u64,
    },
    /// The next bytes of `upload_id`, in order; `data` is standard base64.
    UploadChunk {
        upload_id: String,
        offset: u64,
        data: String,
    },
    /// Check size and SHA-256 (lowercase hex), then move the file into place.
    UploadFinish {
        upload_id: String,
        sha256: String,
    },
    UploadAbort {
        upload_id: String,
    },
    /// Session Connect (ADR-0287): the session's transcript status and, when
    /// `max_bytes > 0`, up to `max_bytes` of its transcript from `offset`.
    /// A Host bound to another id than `binding` reads nothing. Only Hosts
    /// that report `transcript_read` understand it.
    ReadTranscript {
        session_id: String,
        run_id: String,
        #[serde(default)]
        binding: Option<String>,
        offset: u64,
        max_bytes: u32,
    },
}

#[derive(Clone, Serialize, Deserialize)]
pub struct Response {
    pub id: String,
    pub result: Result<ApiResult, ApiError>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ApiResult {
    Ok,
    Authenticated {
        participant: ParticipantDto,
        participant_secret: String,
        /// Largest file this Host accepts through `UploadBegin`; 0 (what an
        /// older Host implies) means it has no upload commands at all.
        #[serde(default)]
        upload_max_bytes: u64,
        /// The Host answers `ReadTranscript`; false from an older Host, which
        /// drops the connection on a command it cannot parse (ADR-0287).
        #[serde(default)]
        transcript_read: bool,
    },
    AdminAuthenticated,
    Projects {
        projects: Vec<ProjectDto>,
    },
    Project {
        project: ProjectDto,
    },
    Sessions {
        sessions: Vec<SessionDto>,
    },
    Session {
        session: SessionDto,
    },
    Participants {
        participants: Vec<ParticipantDto>,
    },
    Invites {
        invites: Vec<InviteDto>,
    },
    InviteCreated {
        invite: InviteDto,
        invite_secret: String,
    },
    HostStatus {
        status: HostStatus,
    },
    /// The uploaded file's project-relative path, e.g. `.muxdock/upload/a.png`.
    Uploaded {
        path: String,
    },
    /// The answer to `ReadTranscript`.
    Transcript {
        /// The Host's current transcript id for the session (Claude session
        /// id, Codex thread id), if it has one.
        binding: Option<String>,
        /// The Agent's status, when the Host can tell.
        status: Option<AgentStatusDto>,
        /// Milliseconds since the last accepted `Input` for the session.
        input_idle_ms: Option<u64>,
        read: TranscriptReadDto,
    },
}

/// An Agent's status as its transcript source reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentStatusDto {
    Idle,
    Busy,
    Waiting,
}

/// Longest `TranscriptReadDto::Failed` reason in bytes.
pub const TRANSCRIPT_REASON_MAX_BYTES: usize = 256;

/// The range part of `ApiResult::Transcript`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TranscriptReadDto {
    /// Up to `max_bytes` from the requested offset (none at or past the
    /// end) as standard base64, and the file's length when it was read.
    Bytes { file_len: u64, bytes_b64: String },
    /// The transcript file does not exist yet.
    Missing,
    /// The Host has no transcript id for the session.
    Unbound,
    /// The request named another id than the Host's current one.
    BindingChanged,
    /// Anything else, with a reason of at most
    /// [`TRANSCRIPT_REASON_MAX_BYTES`].
    Failed { reason: String },
}

impl TranscriptReadDto {
    /// A `Bytes` read carrying `bytes`.
    #[must_use]
    pub fn bytes(file_len: u64, bytes: &[u8]) -> Self {
        Self::Bytes {
            file_len,
            bytes_b64: STANDARD.encode(bytes),
        }
    }

    /// A `Failed` read whose reason is cut to
    /// [`TRANSCRIPT_REASON_MAX_BYTES`] at a character boundary.
    #[must_use]
    pub fn failed(reason: &str) -> Self {
        let mut end = reason.len().min(TRANSCRIPT_REASON_MAX_BYTES);
        while !reason.is_char_boundary(end) {
            end -= 1;
        }
        Self::Failed {
            reason: reason[..end].to_owned(),
        }
    }

    /// The bytes of a `Bytes` read, or `None` if they are not standard
    /// base64 of at most [`crate::TRANSCRIPT_READ_MAX_BYTES`].
    #[must_use]
    pub fn decode_bytes(bytes_b64: &str) -> Option<Vec<u8>> {
        if bytes_b64.len() > crate::TRANSCRIPT_READ_MAX_BYTES.div_ceil(3) * 4 {
            return None;
        }
        let bytes = STANDARD.decode(bytes_b64).ok()?;
        (bytes.len() <= crate::TRANSCRIPT_READ_MAX_BYTES).then_some(bytes)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiError {
    pub code: ErrorCode,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    Unauthorized,
    Forbidden,
    NotFound,
    Conflict,
    InvalidRequest,
    QuotaExceeded,
    Draining,
    ToolUnavailable,
    Unavailable,
    Internal,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    CatalogChanged {
        project_id: String,
    },
    SessionChanged {
        session: SessionDto,
    },
    TerminalBootstrap {
        session_id: String,
        run_id: String,
        snapshot: SnapshotPayload,
    },
    TerminalOutput {
        session_id: String,
        run_id: String,
        terminal_seq: u64,
        bytes: Vec<u8>,
    },
    TerminalResized {
        session_id: String,
        run_id: String,
        terminal_seq: u64,
        cols: u16,
        rows: u16,
    },
    ControlRequested {
        session_id: String,
        run_id: String,
        participant_id: String,
    },
    SessionExited {
        session_id: String,
        run_id: String,
        exit_code: Option<u32>,
    },
    AccessRevoked {
        project_id: String,
    },
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HostMessage {
    Response { response: Response },
    Event { event: Event },
}

pub const ID_MAX_BYTES: usize = 128;
pub const NICKNAME_MAX_BYTES: usize = 96;
pub const TITLE_MAX_BYTES: usize = 256;
pub const PATH_MAX_BYTES: usize = 8192;
pub const TERMINAL_MAX_COLS: u16 = 500;
pub const TERMINAL_MAX_ROWS: u16 = 300;

impl Request {
    /// Validate allocation and display limits before executing any command.
    /// This does not authorize a command: the Host must check its connection's
    /// authenticated identity, project membership, owner, run and control epoch.
    /// # Errors
    /// Returns `InvalidRequest` for malformed or oversized fields.
    #[allow(
        clippy::too_many_lines,
        reason = "Keep the exhaustive wire-command validation table auditable in one place"
    )]
    pub fn validate(&self) -> Result<(), ApiError> {
        let valid = valid_id(&self.id)
            && match &self.command {
                Command::JoinProject {
                    project_id,
                    nickname,
                    invite_secret,
                } => {
                    valid_id(project_id)
                        && valid_text(nickname, NICKNAME_MAX_BYTES, false)
                        && valid_secret(invite_secret)
                }
                Command::Reconnect {
                    project_id,
                    participant_secret,
                } => valid_id(project_id) && valid_secret(participant_secret),
                Command::AdminAuth { admin_secret } => valid_secret(admin_secret),
                Command::GetOperation { operation_id } => valid_id(operation_id),
                Command::ListProjects | Command::GetHostStatus | Command::SetDraining { .. } => {
                    true
                }
                Command::ListSessions { project_id }
                | Command::ListParticipants { project_id }
                | Command::ListInvites { project_id } => valid_id(project_id),
                Command::CreateSession {
                    project_id,
                    operation_id,
                    title,
                    cols,
                    rows,
                    ..
                } => {
                    valid_id(project_id)
                        && valid_id(operation_id)
                        && valid_text(title, TITLE_MAX_BYTES, true)
                        && valid_size(*cols, *rows)
                }
                Command::RenameSession {
                    session_id,
                    run_id,
                    operation_id,
                    title,
                } => {
                    valid_id(session_id)
                        && valid_id(run_id)
                        && valid_id(operation_id)
                        && valid_text(title, TITLE_MAX_BYTES, false)
                }
                Command::StopSession {
                    session_id,
                    run_id,
                    operation_id,
                }
                | Command::ResumeSession {
                    session_id,
                    run_id,
                    operation_id,
                }
                | Command::ArchiveSession {
                    session_id,
                    run_id,
                    operation_id,
                } => valid_id(session_id) && valid_id(run_id) && valid_id(operation_id),
                Command::Attach { session_id, run_id }
                | Command::Detach { session_id, run_id }
                | Command::RequestControl { session_id, run_id }
                | Command::ReclaimControl {
                    session_id, run_id, ..
                } => valid_id(session_id) && valid_id(run_id),
                Command::Input {
                    session_id,
                    run_id,
                    bytes,
                    ..
                } => {
                    valid_id(session_id)
                        && valid_id(run_id)
                        && !bytes.is_empty()
                        && bytes.len() <= crate::INPUT_MAX_BYTES
                }
                Command::Resize {
                    session_id,
                    run_id,
                    cols,
                    rows,
                    ..
                } => valid_id(session_id) && valid_id(run_id) && valid_size(*cols, *rows),
                Command::GrantControl {
                    session_id,
                    run_id,
                    participant_id,
                    ..
                }
                | Command::TransferSession {
                    session_id,
                    run_id,
                    participant_id,
                } => valid_id(session_id) && valid_id(run_id) && valid_id(participant_id),
                Command::AddProject {
                    name,
                    path,
                    allowed_tools,
                    max_sessions,
                    max_sessions_per_participant,
                } => {
                    valid_text(name, TITLE_MAX_BYTES, false)
                        && valid_text(path, PATH_MAX_BYTES, false)
                        && !allowed_tools.is_empty()
                        && allowed_tools.len() <= 3
                        && *max_sessions > 0
                        && *max_sessions <= 1024
                        && *max_sessions_per_participant > 0
                        && *max_sessions_per_participant <= *max_sessions
                }
                Command::CreateInvite {
                    project_id,
                    expires_at_ms,
                    uses,
                    ..
                } => valid_id(project_id) && *expires_at_ms > 0 && *uses > 0 && *uses <= 1_000_000,
                Command::RevokeInvite {
                    project_id,
                    invite_id,
                } => valid_id(project_id) && valid_id(invite_id),
                Command::RevokeParticipant {
                    project_id,
                    participant_id,
                } => valid_id(project_id) && valid_id(participant_id),
                Command::UploadBegin {
                    session_id,
                    run_id,
                    upload_id,
                    name,
                    size,
                    ..
                } => {
                    valid_id(session_id)
                        && valid_id(run_id)
                        && valid_id(upload_id)
                        && upload::valid_upload_name(name)
                        && *size <= upload::UPLOAD_MAX_BYTES
                }
                Command::UploadChunk {
                    upload_id, data, ..
                } => valid_id(upload_id) && upload::valid_chunk_encoding(data),
                Command::UploadFinish { upload_id, sha256 } => {
                    valid_id(upload_id) && upload::valid_sha256(sha256)
                }
                Command::UploadAbort { upload_id } => valid_id(upload_id),
                Command::ReadTranscript {
                    session_id,
                    run_id,
                    binding,
                    max_bytes,
                    ..
                } => {
                    valid_id(session_id)
                        && valid_id(run_id)
                        && binding
                            .as_ref()
                            .is_none_or(|id| !id.is_empty() && id.len() <= ID_MAX_BYTES)
                        && usize::try_from(*max_bytes)
                            .is_ok_and(|max| max <= crate::TRANSCRIPT_READ_MAX_BYTES)
                }
            };
        if valid {
            Ok(())
        } else {
            Err(ApiError {
                code: ErrorCode::InvalidRequest,
                message: "command contains invalid or oversized fields".into(),
            })
        }
    }
}

fn valid_secret(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}
fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= ID_MAX_BYTES
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.:".contains(&b))
}
fn valid_text(value: &str, max: usize, empty: bool) -> bool {
    (empty || !value.trim().is_empty())
        && value.len() <= max
        && !value.chars().any(char::is_control)
}
fn valid_size(cols: u16, rows: u16) -> bool {
    (1..=TERMINAL_MAX_COLS).contains(&cols) && (1..=TERMINAL_MAX_ROWS).contains(&rows)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn rejects_input_and_geometry_that_could_exhaust_host_resources() {
        let mut request = Request {
            id: "r1".into(),
            command: Command::Input {
                session_id: "s1".into(),
                run_id: "run1".into(),
                control_generation: 1,
                bytes: vec![b'a'; crate::INPUT_MAX_BYTES + 1],
            },
        };
        assert!(request.validate().is_err());
        request.command = Command::Resize {
            session_id: "s1".into(),
            run_id: "run1".into(),
            control_generation: 1,
            cols: u16::MAX,
            rows: u16::MAX,
        };
        assert!(request.validate().is_err());
        request.command = Command::Resize {
            session_id: "s1".into(),
            run_id: "run1".into(),
            control_generation: 1,
            cols: 120,
            rows: 40,
        };
        assert!(request.validate().is_ok());
    }

    #[test]
    fn nickname_is_display_only_and_cannot_inject_terminal_control_characters() {
        let mut request = Request {
            id: "r1".into(),
            command: Command::JoinProject {
                project_id: "p1".into(),
                nickname: "engineer\x1b[2J".into(),
                invite_secret: "11".repeat(32),
            },
        };
        assert!(request.validate().is_err());
        request.command = Command::JoinProject {
            project_id: "p1".into(),
            nickname: "工程师".into(),
            invite_secret: "11".repeat(32),
        };
        assert!(request.validate().is_ok());
    }

    fn read_transcript(binding: Option<&str>, max_bytes: usize) -> Request {
        Request {
            id: "r1".into(),
            command: Command::ReadTranscript {
                session_id: "s1".into(),
                run_id: "run1".into(),
                binding: binding.map(str::to_owned),
                offset: u64::MAX,
                max_bytes: u32::try_from(max_bytes).unwrap_or(u32::MAX),
            },
        }
    }

    #[test]
    fn transcript_reads_are_bounded() {
        let max = crate::TRANSCRIPT_READ_MAX_BYTES;
        assert!(read_transcript(None, 0).validate().is_ok());
        assert!(read_transcript(Some("abc"), max).validate().is_ok());
        assert!(read_transcript(Some("abc"), max + 1).validate().is_err());
        assert!(read_transcript(Some(""), 0).validate().is_err());
        let longest = "a".repeat(ID_MAX_BYTES);
        assert!(read_transcript(Some(&longest), 0).validate().is_ok());
        let too_long = "a".repeat(ID_MAX_BYTES + 1);
        assert!(read_transcript(Some(&too_long), 0).validate().is_err());
        let mut bad_session = read_transcript(None, 0);
        if let Command::ReadTranscript { session_id, .. } = &mut bad_session.command {
            *session_id = "../s1".into();
        }
        assert!(bad_session.validate().is_err());
    }

    #[test]
    fn transcript_command_and_result_round_trip() {
        let request = read_transcript(Some("abc"), 4096);
        let json = serde_json::to_string(&request).unwrap();
        let back: Request = serde_json::from_str(&json).unwrap();
        let Command::ReadTranscript {
            binding,
            offset,
            max_bytes,
            ..
        } = back.command
        else {
            unreachable!("decoded another command from {json}")
        };
        assert_eq!(
            (binding.as_deref(), offset, max_bytes),
            (Some("abc"), u64::MAX, 4096)
        );
        // A status request may leave the binding out.
        let status: Request = serde_json::from_str(
            r#"{"id":"r2","command":{"type":"read_transcript","session_id":"s1","run_id":"run1","offset":0,"max_bytes":0}}"#,
        )
        .unwrap();
        assert!(matches!(
            status.command,
            Command::ReadTranscript { binding: None, .. }
        ));

        for read in [
            TranscriptReadDto::bytes(10, b"{\"a\":1}\n"),
            TranscriptReadDto::Missing,
            TranscriptReadDto::Unbound,
            TranscriptReadDto::BindingChanged,
            TranscriptReadDto::failed("disk"),
        ] {
            let result = ApiResult::Transcript {
                binding: Some("abc".into()),
                status: Some(AgentStatusDto::Busy),
                input_idle_ms: Some(1500),
                read: read.clone(),
            };
            let json = serde_json::to_string(&result).unwrap();
            assert!(json.contains(r#""status":"busy""#), "{json}");
            let Ok(ApiResult::Transcript {
                binding,
                status,
                input_idle_ms,
                read: back,
            }) = serde_json::from_str::<ApiResult>(&json)
            else {
                unreachable!("decoded another result from {json}")
            };
            assert_eq!(binding.as_deref(), Some("abc"));
            assert_eq!(status, Some(AgentStatusDto::Busy));
            assert_eq!(input_idle_ms, Some(1500));
            assert_eq!(back, read);
        }
        let TranscriptReadDto::Bytes { bytes_b64, .. } = TranscriptReadDto::bytes(3, b"abc") else {
            unreachable!()
        };
        assert_eq!(
            TranscriptReadDto::decode_bytes(&bytes_b64).as_deref(),
            Some(&b"abc"[..])
        );
        assert_eq!(TranscriptReadDto::decode_bytes("not base64!"), None);
    }

    #[test]
    fn failure_reasons_are_cut_at_a_character_boundary() {
        let TranscriptReadDto::Failed { reason } =
            TranscriptReadDto::failed(&"界".repeat(TRANSCRIPT_REASON_MAX_BYTES))
        else {
            unreachable!()
        };
        assert!(reason.len() <= TRANSCRIPT_REASON_MAX_BYTES);
        assert!(reason.len() > TRANSCRIPT_REASON_MAX_BYTES - 3);
        assert!(reason.chars().all(|c| c == '界'));
    }

    #[test]
    fn an_older_host_reports_no_transcript_reads() {
        let json = r#"{"type":"authenticated","participant":{"participant_id":"p","project_id":"x","nickname":"carol","role":"engineer","revoked":false},"participant_secret":"","upload_max_bytes":5}"#;
        let Ok(ApiResult::Authenticated {
            transcript_read,
            upload_max_bytes,
            ..
        }) = serde_json::from_str::<ApiResult>(json)
        else {
            unreachable!("not an authentication result")
        };
        assert!(!transcript_read);
        assert_eq!(upload_max_bytes, 5);
    }
}
