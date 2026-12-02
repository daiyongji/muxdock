//! Explicit Host configuration; remote participants cannot supply executables.

use muxdock_platform::host_service::RunnerMode;
use muxdock_project_proto::api::Tool;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolConfig {
    pub tool: Tool,
    pub program: PathBuf,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostConfig {
    pub broker_url: String,
    pub web_url: String,
    pub allowed_roots: Vec<PathBuf>,
    pub runner_executable: PathBuf,
    #[serde(default)]
    pub development_runner: bool,
    pub tools: Vec<ToolConfig>,
}

impl HostConfig {
    /// Load the owner-only configuration installed beside Host state.
    /// # Errors
    /// Fails on invalid configuration, inaccessible roots or unsafe endpoints.
    pub fn load(state_dir: &Path) -> io::Result<Self> {
        let text = fs::read_to_string(state_dir.join("config.toml"))?;
        let mut config: Self = toml::from_str(&text).map_err(io::Error::other)?;
        config.validate()?;
        Ok(config)
    }

    /// Validate once before accepting any remote requests.
    /// # Errors
    /// Rejects non-TLS remote endpoints and relative executable/root paths.
    pub fn validate(&mut self) -> io::Result<()> {
        validate_url(&self.broker_url, "wss", "ws")?;
        validate_url(&self.web_url, "https", "http")?;
        if self.allowed_roots.is_empty() || self.allowed_roots.len() > 64 {
            return Err(io::Error::other("configure 1..64 allowed project roots"));
        }
        for root in &mut self.allowed_roots {
            if !root.is_absolute() || !root.is_dir() {
                return Err(io::Error::other(
                    "project root must be an existing absolute directory",
                ));
            }
            *root = fs::canonicalize(&root)?;
        }
        if !self.runner_executable.is_absolute() || !self.runner_executable.is_file() {
            return Err(io::Error::other(
                "runner_executable must name an installed absolute executable",
            ));
        }
        for tool in &self.tools {
            if !tool.program.is_absolute() {
                return Err(io::Error::other("tool program must be an absolute path"));
            }
            if tool.args.len() > 128 || tool.env.len() > 128 {
                return Err(io::Error::other("tool configuration exceeds limit"));
            }
        }
        Ok(())
    }

    #[must_use]
    pub const fn runner_mode(&self) -> RunnerMode {
        if self.development_runner {
            RunnerMode::Development
        } else {
            RunnerMode::SystemdUser
        }
    }

    /// Resolve an administrator-selected project inside configured roots.
    /// # Errors
    /// Rejects nonexistent, nondirectory and escaped paths (including symlinks).
    pub fn project_path(&self, path: &str) -> io::Result<PathBuf> {
        let path = fs::canonicalize(path)?;
        if !path.is_dir() || !self.allowed_roots.iter().any(|root| path.starts_with(root)) {
            return Err(io::Error::other(
                "project directory is outside the allowed roots",
            ));
        }
        Ok(path)
    }
}

fn validate_url(text: &str, secure: &str, local: &str) -> io::Result<()> {
    let url = url::Url::parse(text).map_err(io::Error::other)?;
    let loopback = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
    if text.len() > 2048
        || (url.scheme() != secure && !(url.scheme() == local && loopback))
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(io::Error::other(
            "remote endpoints require TLS and cannot contain credentials/query/fragment",
        ));
    }
    Ok(())
}
