use std::time::SystemTime;

#[derive(Debug, Clone, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum AgentTool {
    ClaudeCode,
    Codex,
    OpenCode,
}

impl AgentTool {
    #[must_use]
    pub fn display_name(&self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex",
            Self::OpenCode => "OpenCode",
        }
    }

    #[must_use]
    pub fn icon(&self) -> &'static str {
        match self {
            Self::ClaudeCode => "\u{2726}",
            Self::Codex => "\u{25C6}",
            Self::OpenCode => "\u{25C7}",
        }
    }
}

#[derive(Debug, Clone)]
pub struct SessionEntry {
    pub id: String,
    pub tool: AgentTool,
    pub title: String,
    pub started_at: SystemTime,
    pub updated_at: SystemTime,
    pub size_bytes: u64,
}

pub trait SessionReader: Send + Sync {
    fn is_available(&self) -> bool;
    /// # Errors
    /// Returns `SessionReadError` if the session store cannot be read.
    fn list_sessions(&self, project_path: &str) -> Result<Vec<SessionEntry>, SessionReadError>;
    fn tool(&self) -> AgentTool;
}

#[derive(Debug)]
pub enum SessionReadError {
    Io(std::io::Error),
    Parse(String),
    NotAvailable,
}

impl std::fmt::Display for SessionReadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "IO error: {e}"),
            Self::Parse(msg) => write!(f, "parse error: {msg}"),
            Self::NotAvailable => write!(f, "tool not available"),
        }
    }
}

impl From<std::io::Error> for SessionReadError {
    fn from(e: std::io::Error) -> Self {
        Self::Io(e)
    }
}
