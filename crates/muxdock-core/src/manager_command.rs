//! Owned requests use either stdio or an interactive startup prompt. These facts
//! never grant later automatic TUI input, acceptance or complete cessation.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommandInputPhase {
    Prepared,
    Writing,
    Written,
    Uncertain,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NativeCommandState {
    pub phase: CommandInputPhase,
    pub pid: Option<u32>,
    pub native_session_id: Option<String>,
    pub exited: bool,
    pub exit_code: Option<i32>,
    pub failure: Option<String>,
}
impl Default for NativeCommandState {
    fn default() -> Self {
        Self {
            phase: CommandInputPhase::Prepared,
            pid: None,
            native_session_id: None,
            exited: false,
            exit_code: None,
            failure: None,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum NativeCommandEvent {
    BeginLaunchPrompt,
    ChildSpawned { pid: u32 },
    BeginWrite,
    Written,
    Uncertain { reason: String },
    SessionBound { session_id: String },
    Started,
    Result { report: String, is_error: bool },
    Failed { reason: String },
    Exited { code: Option<i32> },
}
