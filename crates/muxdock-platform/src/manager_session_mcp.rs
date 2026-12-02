//! Per-launch MCP configuration for a fresh Manager Claude child.
//! Only the explicit host planning server is added. No global configuration,
//! permission mode, prompt, controller permit or native-origin claim is written.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use muxdock_core::manager_session::ManagerSessionRef;
use muxdock_core::manager_workspace::ManagerId;
use serde::Serialize;

use crate::manager_dispatcher::DispatchError;
use crate::manager_native_transport::{launch_path, valid_uuid};
use crate::manager_store::write_document;
use crate::pty::SpawnConfig;

#[derive(Serialize)]
struct McpConfig {
    #[serde(rename = "mcpServers")]
    servers: BTreeMap<&'static str, StdioServer>,
}
#[derive(Serialize)]
struct StdioServer {
    #[serde(rename = "type")]
    transport: &'static str,
    command: String,
    args: Vec<String>,
}
#[derive(Serialize)]
struct LaunchIdentity<'a> {
    version: u32,
    manager_id: &'a ManagerId,
    session: &'a ManagerSessionRef,
    registry: &'a Path,
    executable: &'a Path,
}

/// The caller retains the original Manager lock after its start barrier.
/// Artifacts are new and retained for recovery inspection, never replayed or
/// removed on child exit. Their contents are configuration, not attestation.
#[cfg(test)]
pub fn configure(
    command: &mut SpawnConfig,
    registry: &Path,
    manager_id: &ManagerId,
    session: &ManagerSessionRef,
    host_mcp_executable: &Path,
) -> Result<PathBuf, DispatchError> {
    configure_in(
        command,
        registry,
        registry,
        manager_id,
        session,
        host_mcp_executable,
    )
}

pub fn configure_in(
    command: &mut SpawnConfig,
    registry: &Path,
    data_directory: &Path,
    manager_id: &ManagerId,
    session: &ManagerSessionRef,
    host_mcp_executable: &Path,
) -> Result<PathBuf, DispatchError> {
    if !registry.is_absolute()
        || !data_directory.is_absolute()
        || fs::canonicalize(data_directory).map_err(DispatchError::Encoding)? != data_directory
        || !host_mcp_executable.is_absolute()
        || fs::canonicalize(registry).map_err(DispatchError::Encoding)? != registry
        || !registry.is_dir()
        || !host_mcp_executable.is_file()
        || session.control_generation != 0
        || !valid_uuid(&session.native_session_id)
        || session.session_id.0.trim().is_empty()
        || session.launch_id.trim().is_empty()
        || command.args.iter().any(|arg| reserved_argument(arg))
    {
        return Err(DispatchError::Blocked(
            "invalid fresh Manager MCP configuration",
        ));
    }
    let executable = fs::canonicalize(host_mcp_executable).map_err(DispatchError::Encoding)?;
    let server = StdioServer {
        transport: "stdio",
        command: path_text(&launch_path(&executable))?,
        args: vec![
            "--manager-planning-mcp".into(),
            "--manager-registry".into(),
            path_text(registry)?,
            "--manager-id".into(),
            manager_id.as_str().to_owned(),
        ],
    };
    let parent = data_directory.join("native-manager");
    match fs::create_dir(&parent) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(DispatchError::Encoding(error)),
    }
    if !fs::symlink_metadata(&parent)
        .map_err(DispatchError::Encoding)?
        .file_type()
        .is_dir()
        || fs::canonicalize(&parent).map_err(DispatchError::Encoding)? != parent
    {
        return Err(DispatchError::Blocked(
            "Manager MCP artifact directory changed",
        ));
    }
    // The UUID, not the arbitrary logical session label, is the path component.
    let directory = parent.join(&session.native_session_id);
    fs::create_dir(&directory).map_err(DispatchError::Encoding)?;
    let config = directory.join("mcp.json");
    let config_arg = path_text(&launch_path(&config))?;
    write_document(
        &directory.join("identity.json"),
        &LaunchIdentity {
            version: 1,
            manager_id,
            session,
            registry,
            executable: &executable,
        },
        true,
    )?;
    write_document(
        &config,
        &McpConfig {
            servers: BTreeMap::from([("muxdock-manager", server)]),
        },
        true,
    )?;
    command.args.extend(["--mcp-config".into(), config_arg]);
    Ok(config)
}

fn path_text(path: &Path) -> Result<String, DispatchError> {
    path.to_str()
        .filter(|value| !value.contains('\0'))
        .map(str::to_owned)
        .ok_or(DispatchError::Blocked(
            "Manager MCP path is not exact UTF-8",
        ))
}
fn reserved_argument(argument: &str) -> bool {
    let name = argument.split_once('=').map_or(argument, |(name, _)| name);
    matches!(
        name,
        "--mcp-config"
            | "--strict-mcp-config"
            | "--session-id"
            | "--resume"
            | "-r"
            | "--continue"
            | "-c"
            | "--last"
            | "--fork-session"
    )
}

#[cfg(test)]
#[path = "manager_session_mcp_tests.rs"]
mod tests;
