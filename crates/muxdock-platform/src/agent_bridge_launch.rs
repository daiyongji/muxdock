//! Native Agent Bridge provider launch configuration.
//!
//! A Host-side desktop Bridge owns a loopback attachment endpoint.  This
//! module connects that endpoint to the provider's MCP client without putting
//! the attachment bearer in argv or in a provider configuration file.  Claude
//! Code consumes an isolated `--mcp-config` JSON file; Codex accepts one-shot
//! `--config` (`-c`) TOML overrides.  The returned artifact must be retained
//! for the lifetime of the child process so Claude's temporary config remains
//! available.

use std::fmt;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::json;
use tempfile::TempDir;

use crate::pty::SpawnConfig;

/// Environment key carrying the loopback attachment endpoint.
pub const ATTACH_ENDPOINT_ENV: &str = "MUXDOCK_AGENT_BRIDGE_ENDPOINT";
/// Environment key carrying the loopback attachment bearer.
pub const ATTACH_TOKEN_ENV: &str = "MUXDOCK_AGENT_BRIDGE_TOKEN";
/// Argument consumed by MuxDock's local attachment proxy.
pub const ATTACH_ARG: &str = "--agent-bridge-attach";
/// Stable provider-visible MCP server name.
pub const SERVER_NAME: &str = "muxdock-agent-bridge";

/// Build the command used by the in-process Bridge smoke test.
///
/// This deliberately returns a direct argv rather than a shell command.  The
/// executable is absolute on Windows so PATH lookup cannot select a different
/// command, while the Unix variant uses the system POSIX shell only for its
/// portable `printf` builtin.
#[must_use]
pub fn smoke_test_argv() -> Vec<String> {
    #[cfg(windows)]
    {
        vec![
            r"C:\Windows\System32\cmd.exe".to_owned(),
            "/D".to_owned(),
            "/C".to_owned(),
            "echo".to_owned(),
            "bridge".to_owned(),
        ]
    }
    #[cfg(not(windows))]
    {
        vec![
            "/bin/sh".to_owned(),
            "-c".to_owned(),
            "printf bridge".to_owned(),
        ]
    }
}

/// Parse a command line into literal argv entries.
///
/// Quotes group whitespace and are removed; backslashes are always preserved,
/// which keeps Windows paths intact.  This is intentionally not a shell
/// parser: there are no escapes, substitutions, pipes, redirections, or other
/// shell operators.  Empty quoted arguments are retained.
pub fn parse_literal_argv(input: &str) -> Result<Vec<String>, String> {
    const MAX_INPUT_BYTES: usize = 64 * 1024;
    const MAX_ARGS: usize = 128;
    const MAX_ARG_BYTES: usize = 16 * 1024;

    if input.len() > MAX_INPUT_BYTES {
        return Err("Command line is too long (maximum 64 KiB).".to_owned());
    }

    let mut args = Vec::new();
    let mut current = String::new();
    let mut quote = None;
    let mut in_token = false;

    for ch in input.chars() {
        if let Some(expected) = quote {
            if ch == expected {
                quote = None;
            } else {
                current.push(ch);
            }
            in_token = true;
            if current.len() > MAX_ARG_BYTES {
                return Err("Command argument is too long (maximum 16 KiB).".to_owned());
            }
            continue;
        }

        match ch {
            '\'' | '"' => {
                quote = Some(ch);
                in_token = true;
            }
            c if c.is_whitespace() => {
                if in_token {
                    if args.len() >= MAX_ARGS {
                        return Err("Command has too many arguments (maximum 128).".to_owned());
                    }
                    args.push(std::mem::take(&mut current));
                    in_token = false;
                }
            }
            c if c.is_control() => {
                return Err("Command contains a control character.".to_owned());
            }
            c => {
                current.push(c);
                in_token = true;
                if current.len() > MAX_ARG_BYTES {
                    return Err("Command argument is too long (maximum 16 KiB).".to_owned());
                }
            }
        }
    }

    if quote.is_some() {
        return Err("Command has an unterminated quote.".to_owned());
    }
    if in_token {
        if args.len() >= MAX_ARGS {
            return Err("Command has too many arguments (maximum 128).".to_owned());
        }
        args.push(current);
    }
    Ok(args)
}

/// Providers with native MCP launch configuration supported by this helper.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentBridgeProvider {
    /// Claude Code's `--mcp-config <path>` launch flag.
    ClaudeCode,
    /// Codex's one-shot `-c key=<TOML>` overrides.
    Codex,
}

/// Errors produced before the provider command is changed.
#[derive(Debug)]
pub enum AgentBridgeLaunchError {
    InvalidInput(&'static str),
    Io(std::io::Error),
    Json(serde_json::Error),
}

impl fmt::Display for AgentBridgeLaunchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidInput(message) => f.write_str(message),
            Self::Io(error) => write!(f, "Agent Bridge launch artifact failed: {error}"),
            Self::Json(error) => write!(f, "Agent Bridge MCP config failed: {error}"),
        }
    }
}

impl std::error::Error for AgentBridgeLaunchError {}

impl From<std::io::Error> for AgentBridgeLaunchError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<serde_json::Error> for AgentBridgeLaunchError {
    fn from(error: serde_json::Error) -> Self {
        Self::Json(error)
    }
}

/// Resources created for one provider launch.
///
/// Keep this value alongside the live PTY/session.  Dropping it removes the
/// Claude MCP file; Codex has no temporary file and therefore returns `None`
/// from [`Self::mcp_config_path`].
#[derive(Debug)]
pub struct AgentBridgeLaunchArtifact {
    _directory: Option<TempDir>,
    config_path: Option<PathBuf>,
}

impl AgentBridgeLaunchArtifact {
    /// The temporary Claude config path, if this was a Claude launch.
    #[must_use]
    pub fn mcp_config_path(&self) -> Option<&Path> {
        self.config_path.as_deref()
    }
}

/// Add the MuxDock Agent Bridge MCP server to a provider launch.
///
/// `endpoint` and `token` are copied only into the child environment.  The
/// token is intentionally not accepted as a config/argv field and never gets
/// serialized into the Claude JSON artifact or Codex TOML overrides.
///
/// The caller must retain the returned artifact until after the provider child
/// exits.  The command is left untouched when validation or artifact creation
/// fails.
pub fn configure_agent_bridge(
    command: &mut SpawnConfig,
    provider: AgentBridgeProvider,
    muxdock_executable: &Path,
    endpoint: &str,
    token: &str,
) -> Result<AgentBridgeLaunchArtifact, AgentBridgeLaunchError> {
    if !muxdock_executable.is_absolute() || !muxdock_executable.is_file() {
        return Err(AgentBridgeLaunchError::InvalidInput(
            "Agent Bridge MuxDock executable must be an absolute existing file",
        ));
    }
    if endpoint.trim().is_empty() || token.is_empty() {
        return Err(AgentBridgeLaunchError::InvalidInput(
            "Agent Bridge attachment endpoint and token are required",
        ));
    }
    if has_reserved_provider_args(&command.args, provider) {
        return Err(AgentBridgeLaunchError::InvalidInput(
            "Agent Bridge provider MCP configuration is already present",
        ));
    }
    let executable = canonical_launch_path(muxdock_executable)?;
    let executable_text = path_text(&executable)?;

    // Validate and stage all provider-specific data before mutating SpawnConfig.
    let (artifact, provider_args) = match provider {
        AgentBridgeProvider::ClaudeCode => {
            let directory = tempfile::Builder::new()
                .prefix("muxdock-agent-bridge-")
                .tempdir()?;
            let config_path = directory.path().join("mcp.json");
            let config = json!({
                "mcpServers": {
                    SERVER_NAME: {
                        "type": "stdio",
                        "command": executable,
                        "args": [ATTACH_ARG],
                    }
                }
            });
            let bytes = serde_json::to_vec_pretty(&config)?;
            fs::write(&config_path, bytes)?;
            let config_arg = path_text(&config_path)?;
            (
                AgentBridgeLaunchArtifact {
                    _directory: Some(directory),
                    config_path: Some(config_path),
                },
                vec!["--mcp-config".to_owned(), config_arg],
            )
        }
        AgentBridgeProvider::Codex => (
            AgentBridgeLaunchArtifact {
                _directory: None,
                config_path: None,
            },
            vec![
                "-c".to_owned(),
                format!(
                    "mcp_servers.{SERVER_NAME}.command={}",
                    toml_basic_string_text(&executable_text)
                ),
                "-c".to_owned(),
                format!(
                    "mcp_servers.{SERVER_NAME}.args=[{}]",
                    toml_basic_string_text(ATTACH_ARG)
                ),
                "-c".to_owned(),
                format!(
                    "mcp_servers.{SERVER_NAME}.env_vars=[{},{}]",
                    toml_basic_string_text(ATTACH_ENDPOINT_ENV),
                    toml_basic_string_text(ATTACH_TOKEN_ENV)
                ),
            ],
        ),
    };

    command.args.extend(provider_args);
    command
        .env
        .insert(ATTACH_ENDPOINT_ENV.to_owned(), endpoint.to_owned());
    command
        .env
        .insert(ATTACH_TOKEN_ENV.to_owned(), token.to_owned());
    Ok(artifact)
}

fn has_reserved_provider_args(args: &[String], provider: AgentBridgeProvider) -> bool {
    match provider {
        AgentBridgeProvider::ClaudeCode => args.iter().any(|arg| {
            let key = arg.split_once('=').map_or(arg.as_str(), |(key, _)| key);
            matches!(key, "--mcp-config" | "--strict-mcp-config")
        }),
        AgentBridgeProvider::Codex => args.iter().enumerate().any(|(index, arg)| {
            (arg == "-c" || arg == "--config")
                && args
                    .get(index + 1)
                    .is_some_and(|next| is_bridge_config_key(next.as_str()))
                || is_bridge_config_key(arg)
        }),
    }
}

fn is_bridge_config_key(value: &str) -> bool {
    let prefix = format!("mcp_servers.{SERVER_NAME}.");
    value.strip_prefix(&prefix).is_some_and(|field| {
        field.starts_with("command=")
            || field.starts_with("args=")
            || field.starts_with("env_vars=")
    })
}

fn canonical_launch_path(path: &Path) -> Result<PathBuf, AgentBridgeLaunchError> {
    let canonical = fs::canonicalize(path)?;
    #[cfg(windows)]
    if let Some(value) = canonical
        .to_str()
        .and_then(|value| value.strip_prefix(r"\\?\"))
    {
        if let Some(unc) = value.strip_prefix(r"UNC\") {
            return Ok(PathBuf::from(format!(r"\\{unc}")));
        }
        return Ok(PathBuf::from(value));
    }
    Ok(canonical)
}

fn path_text(path: &Path) -> Result<String, AgentBridgeLaunchError> {
    path.to_str()
        .filter(|value| !value.contains('\0'))
        .map(str::to_owned)
        .ok_or(AgentBridgeLaunchError::InvalidInput(
            "Agent Bridge executable/config path is not exact UTF-8",
        ))
}

fn toml_basic_string_text(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len() + 2);
    encoded.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => encoded.push_str("\\\\"),
            '"' => encoded.push_str("\\\""),
            '\n' => encoded.push_str("\\n"),
            '\r' => encoded.push_str("\\r"),
            '\t' => encoded.push_str("\\t"),
            ch if ch.is_control() => {
                let _ = write!(encoded, "\\u{:04x}", ch as u32);
            }
            ch => encoded.push(ch),
        }
    }
    encoded.push('"');
    encoded
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

    use super::*;
    use std::collections::HashMap;

    fn command() -> SpawnConfig {
        SpawnConfig {
            program: "claude".into(),
            args: vec!["--continue".into()],
            env: HashMap::from([("PRESERVED".into(), "yes".into())]),
            ..SpawnConfig::default()
        }
    }

    fn executable(root: &Path) -> PathBuf {
        let path = root.join("muxdock agent.exe");
        fs::write(&path, b"fixture").expect("fixture executable");
        path
    }

    #[test]
    fn claude_uses_isolated_mcp_config_and_environment_only_for_secret() {
        let root = tempfile::tempdir().expect("temp root");
        let exe = executable(root.path());
        let mut command = command();
        let artifact = configure_agent_bridge(
            &mut command,
            AgentBridgeProvider::ClaudeCode,
            &exe,
            "127.0.0.1:4567",
            "secret-token",
        )
        .expect("configure Claude");
        let config_path = artifact.mcp_config_path().expect("Claude config");
        let config = fs::read_to_string(config_path).expect("read config");
        assert!(config.contains(SERVER_NAME));
        assert!(config.contains(ATTACH_ARG));
        assert!(!config.contains("secret-token"));
        assert_eq!(
            command.args,
            vec!["--continue", "--mcp-config", config_path.to_str().unwrap()]
        );
        assert_eq!(
            command.env.get(ATTACH_ENDPOINT_ENV),
            Some(&"127.0.0.1:4567".to_owned())
        );
        assert_eq!(
            command.env.get(ATTACH_TOKEN_ENV),
            Some(&"secret-token".to_owned())
        );
        assert!(!command.args.iter().any(|arg| arg.contains("secret-token")));
    }

    #[test]
    fn codex_uses_toml_overrides_and_never_puts_token_in_argv() {
        let root = tempfile::tempdir().expect("temp root");
        let exe = executable(root.path());
        let mut command = command();
        let artifact = configure_agent_bridge(
            &mut command,
            AgentBridgeProvider::Codex,
            &exe,
            "127.0.0.1:4567",
            "secret-token",
        )
        .expect("configure Codex");
        assert!(artifact.mcp_config_path().is_none());
        assert!(
            command
                .args
                .iter()
                .any(|arg| arg.starts_with("mcp_servers."))
        );
        assert!(command.args.iter().all(|arg| !arg.contains("secret-token")));
        assert_eq!(
            command.env.get(ATTACH_TOKEN_ENV),
            Some(&"secret-token".to_owned())
        );
        // Backslashes in a Windows path must be escaped inside the TOML value.
        if exe.to_string_lossy().contains('\\') {
            assert!(command.args.iter().any(|arg| arg.contains("\\\\")));
        }
        let env_vars = command
            .args
            .windows(2)
            .find_map(|window| {
                (window[0] == "-c" && window[1].contains("env_vars=")).then_some(window[1].as_str())
            })
            .expect("Codex env_vars override");
        assert!(env_vars.contains(ATTACH_ENDPOINT_ENV));
        assert!(env_vars.contains(ATTACH_TOKEN_ENV));

        let generated_toml = command
            .args
            .windows(2)
            .filter(|pair| pair[0] == "-c")
            .map(|pair| pair[1].as_str())
            .collect::<Vec<_>>()
            .join("\n")
            .parse::<toml_edit::DocumentMut>()
            .expect("Codex overrides are valid TOML");
        let env_vars = generated_toml["mcp_servers"][SERVER_NAME]["env_vars"]
            .as_array()
            .expect("Codex env_vars array");
        assert_eq!(
            env_vars
                .iter()
                .filter_map(|value| value.as_str())
                .collect::<Vec<_>>(),
            vec![ATTACH_ENDPOINT_ENV, ATTACH_TOKEN_ENV]
        );
    }

    #[test]
    fn literal_argv_preserves_windows_backslashes_and_empty_quoted_args() {
        assert_eq!(
            parse_literal_argv("\"C:\\Program Files\\Codex\\codex.exe\" --cwd \"\" \"a b\"")
                .expect("parse argv"),
            vec![r"C:\Program Files\Codex\codex.exe", "--cwd", "", "a b",]
        );
    }

    #[test]
    fn literal_argv_rejects_unterminated_quotes_and_bounds() {
        assert!(parse_literal_argv(r#"codex "unterminated"#).is_err());
        assert!(parse_literal_argv(&"x ".repeat(33_000)).is_err());
        let oversized = "x ".repeat(129);
        assert!(parse_literal_argv(&oversized).is_err());
    }

    #[test]
    fn smoke_test_argv_is_platform_direct_and_literal() {
        let argv = smoke_test_argv();
        assert!(!argv.is_empty());
        #[cfg(windows)]
        assert_eq!(
            argv,
            vec![r"C:\Windows\System32\cmd.exe", "/D", "/C", "echo", "bridge"]
        );
        #[cfg(not(windows))]
        assert_eq!(argv, vec!["/bin/sh", "-c", "printf bridge"]);
    }

    #[test]
    fn rejects_conflicting_configuration_without_mutating_command() {
        let root = tempfile::tempdir().expect("temp root");
        let exe = executable(root.path());
        let mut command = command();
        command.args.push("--mcp-config".into());
        let before = command.clone();
        assert!(
            configure_agent_bridge(
                &mut command,
                AgentBridgeProvider::ClaudeCode,
                &exe,
                "endpoint",
                "token",
            )
            .is_err()
        );
        assert_eq!(command.args, before.args);
        assert_eq!(command.env, before.env);
    }
}
