//! Profile schema types — direct translation of `src/profile/profile.hpp`
//! at commit `0ae5368`. No parsing logic here; that lives in `loader`.

use std::collections::HashMap;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum TargetKind {
    #[default]
    Local,
    Ssh,
    Wsl,
    Container,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LocalTarget {
    pub cwd: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SshTarget {
    /// `~/.ssh/config` alias.
    pub host: String,
    pub cwd: String,
    pub forward_agent: bool,
    pub jump: Vec<String>,
    /// e.g. `"3000:localhost:3000"`.
    pub forward: Vec<String>,
    /// SSH port. `None` means default (22).
    pub port: Option<u16>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WslTarget {
    pub distro: String,
    pub cwd: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContainerTarget {
    pub image: String,
    pub cwd: String,
}

/// Where a profile launches into.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Local(LocalTarget),
    Ssh(SshTarget),
    Wsl(WslTarget),
    Container(ContainerTarget),
}

impl Default for Target {
    fn default() -> Self {
        Self::Local(LocalTarget::default())
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Default)]
pub enum AgentKind {
    ClaudeCode,
    OpenCode,
    Aider,
    #[default]
    Shell,
    Custom,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Agent {
    pub kind: AgentKind,
    pub args: Vec<String>,
    pub auto_resume: bool,
    pub mcp_config: Option<String>,
    pub env: HashMap<String, String>,
    /// Required when `kind == Custom`.
    pub command: Option<String>,
    /// References a provider id from providers.toml.
    pub provider: Option<String>,
    /// Model override; takes precedence over provider's `default_model`.
    pub model: Option<String>,
}

impl Default for Agent {
    fn default() -> Self {
        Self {
            kind: AgentKind::default(),
            args: Vec::new(),
            auto_resume: true,
            mcp_config: None,
            env: HashMap::new(),
            command: None,
            provider: None,
            model: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Split {
    /// `"up"` | `"down"` | `"left"` | `"right"`.
    pub dir: String,
    pub size: f64,
    pub run: String,
}

impl Default for Split {
    fn default() -> Self {
        Self {
            dir: "right".to_string(),
            size: 0.35,
            run: String::new(),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Startup {
    pub preflight: Vec<String>,
    pub splits: Vec<Split>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shell {
    pub program: String,
    pub args: Vec<String>,
}

impl Default for Shell {
    fn default() -> Self {
        Self {
            program: "pwsh".to_string(),
            args: Vec::new(),
        }
    }
}

/// One launchable profile.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Profile {
    /// Stable handle — defaults to `slugify(name)` if omitted.
    pub id: String,
    pub name: String,
    pub icon: String,
    pub color: String,
    pub target_kind: TargetKind,
    pub target: Target,
    pub agent: Agent,
    pub startup: Startup,
    pub shell: Option<Shell>,
    /// 1-based line of this profile's `[[profile]]` header in the source
    /// TOML. `0` for profiles constructed by tests / programmatically.
    /// Used by the command palette's "jump to config" shortcut.
    pub source_line: usize,
}
