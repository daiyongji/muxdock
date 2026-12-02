//! Wire protocol shared between muxdock (client) and muxdock-helper (remote
//! server). See `docs/superpowers/specs/2026-05-26-N11-remote-helper-design.md`.

pub mod codec;

use serde::{Deserialize, Serialize};
use std::time::SystemTime;

pub const PROTOCOL_VERSION: u32 = 4;

/// Magic prefix for the helper's embedded protocol-version stamp.
///
/// Chosen to be unlikely to collide with other byte sequences. The stamp
/// is `STAMP_MAGIC` followed by the protocol version as 4 big-endian
/// bytes (see [`protocol_stamp`] / [`find_stamped_protocol`]).
pub const STAMP_MAGIC: &[u8; 12] = b"MUXDOCKHLPV1";
const LEGACY_STAMP_MAGIC: &[u8; 12] = b"DOYENHLPPROT";

/// The full protocol stamp bytes for the current `PROTOCOL_VERSION`.
///
/// `STAMP_MAGIC` + version as 4 big-endian bytes. The helper binary
/// embeds this (via a `#[used]` static) so `muxdock`'s build script can
/// verify the packaged helper speaks the protocol this build expects —
/// catching a stale helper at build time instead of at remote handshake.
#[must_use]
pub const fn protocol_stamp() -> [u8; 16] {
    let v = PROTOCOL_VERSION.to_be_bytes();
    let m = STAMP_MAGIC;
    [
        m[0], m[1], m[2], m[3], m[4], m[5], m[6], m[7], m[8], m[9], m[10], m[11], v[0], v[1], v[2],
        v[3],
    ]
}

/// Scan `haystack` (e.g. a decompressed helper binary) for the protocol
/// stamp and return the embedded protocol version. Returns `None` if no
/// stamp is found.
#[must_use]
pub fn find_stamped_protocol(haystack: &[u8]) -> Option<u32> {
    find_stamped_protocol_with_magic(haystack, STAMP_MAGIC.as_slice())
        .or_else(|| find_stamped_protocol_with_magic(haystack, LEGACY_STAMP_MAGIC.as_slice()))
}

fn find_stamped_protocol_with_magic(haystack: &[u8], magic: &[u8]) -> Option<u32> {
    haystack
        .windows(magic.len() + 4)
        .find(|w| &w[..magic.len()] == magic)
        .and_then(|w| {
            let v: [u8; 4] = w[magic.len()..magic.len() + 4].try_into().ok()?;
            Some(u32::from_be_bytes(v))
        })
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum Request {
    Hello {
        protocol_version: u32,
        muxdock_version: String,
    },
    ListClaudeSessions {
        project_path: String,
    },
    ListCodexSessions {
        project_path: String,
    },
    ListOpencodeSessions,
    Stat {
        path: String,
    },
    ListDir {
        path: String,
        hidden: bool,
    },
    UploadStart {
        path: String,
        size: u64,
        mode: u32,
    },
    UploadChunk {
        stream_id: u32,
    },
    UploadFinish {
        stream_id: u32,
        sha256: String,
    },
    DownloadStart {
        path: String,
    },
    DownloadNext {
        stream_id: u32,
        max_bytes: u32,
    },
    DockStats {
        project_path: String,
        session_id: String,
        model: String,
        /// Open-ended routing knobs (e.g. `tool` → which quota to compute).
        /// A map rather than typed fields so future knobs (window selection,
        /// reset opt-in, …) can be added WITHOUT a protocol bump: an older
        /// helper simply ignores keys it doesn't recognise. Reserve bumps for
        /// genuinely breaking wire changes. Absent for pre-`params` clients,
        /// in which case the helper falls back to its defaults.
        #[serde(default)]
        params: std::collections::BTreeMap<String, String>,
    },
    Shutdown,
}

/// `params` key on [`Request::DockStats`]: which tool's quota to compute.
///
/// Value is an [`AgentToolWire`] rendered as its `snake_case` serde name
/// (`claude_code` / `codex` / `opencode`). Absent → Claude Code.
pub const DOCK_PARAM_TOOL: &str = "tool";
/// `params` key on [`Request::DockStats`]: skip the `oauth/usage` fetch.
///
/// When set to `"1"` the helper SKIPs the rate-limited subscription fetch and
/// returns no quota (`five_hour_pct`/`week_pct` = `None`), still computing the
/// git and context stats. The client sets this when its shared per-host quota
/// cache is still fresh, so N sessions to one host trigger at most one
/// `oauth/usage` call per cache window. Additive (ADR-0013): an older helper
/// ignores it and fetches as before (correct, just no savings).
pub const DOCK_PARAM_SKIP_SUBSCRIPTION: &str = "skip_subscription";
/// Earliest acceptable Codex rollout start time, as Unix epoch milliseconds.
pub const DOCK_PARAM_CODEX_NOT_BEFORE_MS: &str = "codex_not_before_ms";
/// Comma-separated Codex session ids that existed before the launch.
pub const DOCK_PARAM_CODEX_BASELINE_IDS: &str = "codex_baseline_ids";
/// Earliest acceptable `OpenCode` root-session creation time, as Unix epoch ms.
pub const DOCK_PARAM_OPENCODE_NOT_BEFORE_MS: &str = "opencode_not_before_ms";
/// `OpenCode`'s current terminal title (`OpenCode` or `OC | <generated title>`).
pub const DOCK_PARAM_OPENCODE_TERMINAL_TITLE: &str = "opencode_terminal_title";
/// Resolved Codex session id returned by the helper.
pub const DOCK_EXTRA_CODEX_SESSION_ID: &str = "codex_session_id";
/// Resolved Codex rollout file size returned by the helper.
pub const DOCK_EXTRA_CODEX_ROLLOUT_SIZE: &str = "codex_rollout_size";
/// Latest user prompt (task) scraped from the resolved Codex rollout.
pub const DOCK_EXTRA_CODEX_TASK: &str = "codex_task";
/// Most recent tool call (`"<Tool> · <input>"`) from the Codex rollout.
pub const DOCK_EXTRA_CODEX_ACTION: &str = "codex_action";
/// Current user-facing thread name from Codex's session index.
pub const DOCK_EXTRA_CODEX_THREAD_NAME: &str = "codex_thread_name";
pub const DOCK_EXTRA_CODEX_MODEL: &str = "codex_model";
pub const DOCK_EXTRA_CODEX_EFFORT: &str = "codex_effort";
/// Resolved `OpenCode` session identity and Agent Dock fields. These use the
/// additive `extra` bag (ADR-0013), so old clients/helpers safely ignore them.
pub const DOCK_EXTRA_OPENCODE_SESSION_ID: &str = "opencode_session_id";
pub const DOCK_EXTRA_OPENCODE_UPDATED_AT_MS: &str = "opencode_updated_at_ms";
pub const DOCK_EXTRA_OPENCODE_SUMMARY: &str = "opencode_summary";
pub const DOCK_EXTRA_OPENCODE_TASK: &str = "opencode_task";
pub const DOCK_EXTRA_OPENCODE_ACTION: &str = "opencode_action";
pub const DOCK_EXTRA_OPENCODE_MODEL: &str = "opencode_model";
pub const DOCK_EXTRA_OPENCODE_EFFORT: &str = "opencode_effort";
/// Five-hour quota reset time, UTC epoch seconds (stringified) in the dock-stats
/// `extra` bag. Additive (ADR-0013) — no `PROTOCOL_VERSION` bump.
pub const DOCK_EXTRA_RESET_5H: &str = "reset_5h";
/// Seven-day quota reset time, UTC epoch seconds (stringified).
pub const DOCK_EXTRA_RESET_WEEK: &str = "reset_week";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Response {
    HelloOk {
        protocol_version: u32,
        helper_version: String,
    },
    Sessions {
        items: Vec<SessionMeta>,
    },
    Stat(StatMeta),
    DirEntries {
        items: Vec<DirEntryMeta>,
    },
    UploadStarted {
        stream_id: u32,
    },
    UploadAccepted {
        stream_id: u32,
    },
    UploadCommitted {
        stream_id: u32,
    },
    DownloadStarted {
        stream_id: u32,
        size: u64,
    },
    DownloadChunk {
        stream_id: u32,
        eof: bool,
    },
    DockStats(DockStatsWire),
    Error(ErrorPayload),
    ShutdownAck,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Notification {
    TransferProgress { stream_id: u32, bytes: u64 },
    Log { level: String, message: String },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionMeta {
    pub tool: AgentToolWire,
    pub id: String,
    pub title: String,
    pub started_at_ms: u64,
    pub updated_at_ms: u64,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AgentToolWire {
    ClaudeCode,
    Codex,
    OpenCode,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct StatMeta {
    pub path: String,
    pub is_dir: bool,
    pub size: u64,
    pub mode: u32,
    pub modified_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DirEntryMeta {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ErrorPayload {
    pub code: ErrorCode,
    pub message: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    ProtocolMismatch,
    NotFound,
    PermissionDenied,
    Io,
    BadRequest,
    Internal,
}

#[must_use]
pub fn system_time_to_ms(t: SystemTime) -> u64 {
    t.duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DockStatsWire {
    pub git: Option<GitInfoWire>,
    pub used_tokens: Option<u64>,
    pub limit_tokens: Option<u64>,
    pub five_hour_pct: Option<f32>,
    pub week_pct: Option<f32>,
    /// Open-ended extra fields (e.g. window reset timestamps, credits) the
    /// helper may add WITHOUT a protocol bump. An older client deserialises an
    /// absent map to empty and ignores it; a newer client reads keys it knows.
    /// Reserve protocol bumps for breaking changes to the typed fields above.
    #[serde(default)]
    pub extra: std::collections::BTreeMap<String, String>,
}

impl AgentToolWire {
    /// The serde `snake_case` name (`claude_code` / `codex` / `opencode`),
    /// used as the [`DOCK_PARAM_TOOL`] param value.
    #[must_use]
    pub fn as_param(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude_code",
            Self::Codex => "codex",
            Self::OpenCode => "opencode",
        }
    }

    /// Parse a [`DOCK_PARAM_TOOL`] value back into a tool. Unknown / absent
    /// values map to Claude Code (the original, default-supported tool).
    #[must_use]
    pub fn from_param(s: &str) -> Self {
        match s {
            "codex" => Self::Codex,
            "opencode" => Self::OpenCode,
            _ => Self::ClaudeCode,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GitInfoWire {
    pub branch: String,
    pub dirty: bool,
    pub changed: u32,
    pub staged: u32,
    pub insertions: u32,
    pub deletions: u32,
    pub ahead: u32,
    pub behind: u32,
    #[serde(default)]
    pub worktree: Option<WorktreeInfoWire>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct WorktreeInfoWire {
    pub name: String,
    pub repo: String,
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    #[test]
    fn protocol_version_is_stable() {
        assert_eq!(PROTOCOL_VERSION, 4);
    }

    #[test]
    fn protocol_stamp_round_trips() {
        let stamp = protocol_stamp();
        assert_eq!(find_stamped_protocol(&stamp), Some(PROTOCOL_VERSION));
    }

    #[test]
    fn stamp_found_when_embedded_in_surrounding_bytes() {
        let mut blob = vec![0xABu8; 1000];
        let stamp = protocol_stamp();
        blob.extend_from_slice(&stamp);
        blob.extend(std::iter::repeat_n(0xCD, 500));
        assert_eq!(find_stamped_protocol(&blob), Some(PROTOCOL_VERSION));
    }

    #[test]
    fn legacy_stamp_magic_still_scans() {
        let mut stamp = [0u8; 16];
        stamp[..LEGACY_STAMP_MAGIC.len()].copy_from_slice(LEGACY_STAMP_MAGIC);
        stamp[LEGACY_STAMP_MAGIC.len()..].copy_from_slice(&PROTOCOL_VERSION.to_be_bytes());
        assert_eq!(find_stamped_protocol(&stamp), Some(PROTOCOL_VERSION));
    }

    #[test]
    fn no_stamp_returns_none() {
        assert_eq!(find_stamped_protocol(&[0u8; 64]), None);
        assert_eq!(find_stamped_protocol(b"not a muxdock helper"), None);
    }

    #[test]
    fn hello_request_round_trips_through_json() {
        let req = Request::Hello {
            protocol_version: 2,
            muxdock_version: "0.0.0".into(),
        };
        let s = serde_json::to_string(&req).expect("serialize");
        let back: Request = serde_json::from_str(&s).expect("deserialize");
        assert_eq!(req, back);
    }

    #[test]
    fn dock_stats_request_roundtrips() {
        let mut params = std::collections::BTreeMap::new();
        params.insert(
            DOCK_PARAM_TOOL.to_string(),
            AgentToolWire::Codex.as_param().to_string(),
        );
        let req = Request::DockStats {
            project_path: "/home/u/proj".into(),
            session_id: "abc".into(),
            model: "claude-opus-4-8".into(),
            params,
        };
        let json = serde_json::to_string(&req).unwrap();
        assert_eq!(req, serde_json::from_str::<Request>(&json).unwrap());
    }

    #[test]
    fn dock_stats_request_defaults_params_for_old_client() {
        // A client that omits `params` must decode to an empty map, and the
        // helper's `from_param` then falls back to Claude Code.
        let json = r#"{"method":"dock_stats","project_path":"/p","session_id":"s","model":"m"}"#;
        let req: Request = serde_json::from_str(json).unwrap();
        let Request::DockStats { params, .. } = &req else {
            panic!("expected DockStats");
        };
        assert!(params.is_empty());
        assert_eq!(
            AgentToolWire::from_param(params.get(DOCK_PARAM_TOOL).map_or("", String::as_str)),
            AgentToolWire::ClaudeCode
        );
    }

    #[test]
    fn agent_tool_param_round_trips() {
        for t in [
            AgentToolWire::ClaudeCode,
            AgentToolWire::Codex,
            AgentToolWire::OpenCode,
        ] {
            assert_eq!(AgentToolWire::from_param(t.as_param()), t);
        }
        // Unknown value falls back to Claude Code.
        assert_eq!(AgentToolWire::from_param("nope"), AgentToolWire::ClaudeCode);
    }

    #[test]
    fn dock_stats_response_roundtrips() {
        let resp = Response::DockStats(DockStatsWire {
            git: Some(GitInfoWire {
                branch: "main".into(),
                dirty: true,
                changed: 1,
                staged: 2,
                insertions: 42,
                deletions: 10,
                ahead: 3,
                behind: 0,
                worktree: None,
            }),
            used_tokens: Some(45_200),
            limit_tokens: Some(200_000),
            five_hour_pct: Some(68.0),
            week_pct: Some(31.0),
            extra: std::collections::BTreeMap::new(),
        });
        let json = serde_json::to_string(&resp).unwrap();
        assert_eq!(resp, serde_json::from_str::<Response>(&json).unwrap());
    }

    #[test]
    fn dock_stats_response_decodes_without_extra() {
        // A response serialised by an older helper omits `extra`; it must
        // still decode (to an empty map).
        let json = r#"{"type":"dock_stats","git":null,"used_tokens":null,"limit_tokens":null,"five_hour_pct":null,"week_pct":null}"#;
        let resp: Response = serde_json::from_str(json).unwrap();
        let Response::DockStats(w) = resp else {
            panic!("expected DockStats");
        };
        assert!(w.extra.is_empty());
    }

    #[test]
    fn git_info_wire_decodes_without_worktree() {
        // A GitInfoWire serialised by a pre-v4 helper omits `worktree`; it must
        // still decode, defaulting the field to None (the #[serde(default)]).
        let json = r#"{"branch":"main","dirty":false,"changed":0,"staged":0,"insertions":0,"deletions":0,"ahead":0,"behind":0}"#;
        let w: GitInfoWire = serde_json::from_str(json).unwrap();
        assert!(w.worktree.is_none());
    }

    #[test]
    fn upload_start_request_json_shape_is_method_tagged() {
        let req = Request::UploadStart {
            path: "/srv/a.txt".into(),
            size: 42,
            mode: 0o644,
        };
        let v: serde_json::Value = serde_json::to_value(&req).unwrap();
        assert_eq!(v["method"], "upload_start");
        assert_eq!(v["path"], "/srv/a.txt");
        assert_eq!(v["size"], 42);
        assert_eq!(v["mode"], 0o644);
    }

    #[test]
    fn response_error_carries_typed_code() {
        let resp = Response::Error(ErrorPayload {
            code: ErrorCode::NotFound,
            message: "missing".into(),
        });
        let s = serde_json::to_string(&resp).unwrap();
        let back: Response = serde_json::from_str(&s).unwrap();
        assert_eq!(resp, back);
    }
}
