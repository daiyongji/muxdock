pub mod add_dialog;
pub mod claude_code;
pub mod codex;
pub mod config;
pub mod path_encoding;
pub mod session;

#[cfg(feature = "opencode")]
pub mod opencode;

pub use add_dialog::{BrowserState, BrowserStatus, SshMode, SshModeOpt, last_path_segment};
pub use claude_code::ClaudeCodeReader;
pub use codex::CodexReader;
pub use config::{Project, ProjectConfig, ProjectTarget, parse_projects};
pub use path_encoding::{encode_project_path, encoded_matches_path};
pub use session::{AgentTool, SessionEntry, SessionReadError, SessionReader};

#[cfg(feature = "opencode")]
pub use opencode::OpenCodeReader;
