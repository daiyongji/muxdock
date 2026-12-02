//! Native direct executables only: no shell command strings or prompt argv.
use crate::manager_dispatcher::DispatchError;
use muxdock_core::manager::{Agent, Run};
use std::path::{Path, PathBuf};
use std::process::Command;

pub(super) fn program(agent: Agent) -> Result<PathBuf, DispatchError> {
    let name = match agent {
        Agent::ClaudeCode => "claude",
        Agent::Codex => "codex",
        Agent::OpenCode => {
            return Err(DispatchError::Blocked(
                "OpenCode command execution is not integrated",
            ));
        }
    };
    let mut roots: Vec<PathBuf> =
        std::env::var_os("PATH").map_or_default(|paths| std::env::split_paths(&paths).collect());
    if let Some(home) = dirs::home_dir() {
        roots.push(home.join(".local/bin"));
    }
    for root in roots {
        for candidate in candidates(&root, name) {
            if candidate.is_file() {
                return std::fs::canonicalize(candidate).map_err(DispatchError::Encoding);
            }
        }
    }
    Err(DispatchError::Blocked(
        "native Agent executable is unavailable",
    ))
}
#[cfg(windows)]
fn candidates(root: &Path, name: &str) -> Vec<PathBuf> {
    let mut found = vec![root.join(format!("{name}.exe"))];
    if name == "codex" {
        let (package, triple) = if std::env::consts::ARCH == "aarch64" {
            ("codex-win32-arm64", "aarch64-pc-windows-msvc")
        } else {
            ("codex-win32-x64", "x86_64-pc-windows-msvc")
        };
        for base in [
            format!("node_modules/@openai/codex/node_modules/@openai/{package}/vendor"),
            format!("node_modules/@openai/{package}/vendor"),
            "node_modules/@openai/codex/vendor".into(),
        ] {
            found.push(root.join(base).join(triple).join("bin/codex.exe"));
        }
    }
    found
}
#[cfg(not(windows))]
fn candidates(root: &Path, name: &str) -> Vec<PathBuf> {
    vec![root.join(name)]
}

pub(super) fn command(run: &Run) -> Result<Command, DispatchError> {
    match run.session.agent {
        Agent::ClaudeCode | Agent::Codex => Err(DispatchError::Blocked(
            "tasks require the desktop interactive terminal",
        )),
        Agent::OpenCode => Err(DispatchError::Blocked(
            "OpenCode command execution is not integrated",
        )),
    }
}

pub(super) fn input(run: &Run) -> Result<Vec<u8>, DispatchError> {
    if run.session.agent == Agent::ClaudeCode {
        let envelope = serde_json::json!({"type":"user", "session_id":run.session.native_session_id, "message":{"role":"user", "content":run.input}, "parent_tool_use_id":null});
        let mut bytes = serde_json::to_vec(&envelope)
            .map_err(|error| DispatchError::Encoding(std::io::Error::other(error)))?;
        bytes.push(b'\n');
        Ok(bytes)
    } else {
        Ok(run.input.as_bytes().to_vec())
    }
}
