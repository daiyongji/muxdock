//! Embedded Orchestrator web workbench.
//!
//! The desktop application uses [`server::start`] to host the loopback-only web
//! service in the desktop process. The command-line binary remains a small,
//! backwards-compatible validation entry point and uses the same library.

mod api;
pub mod server;
mod snapshot;

use std::ffi::OsString;
use std::path::PathBuf;

use muxdock_core::manager_workspace::ManagerId;
use muxdock_platform::manager_workspace_store::FileManagerWorkspaces;

/// Configuration for one local Orchestrator web host.
pub struct Options {
    pub(crate) store: FileManagerWorkspaces,
    pub(crate) manager: Option<ManagerId>,
    pub(crate) catalog: Option<PathBuf>,
    pub(crate) port: u16,
}

impl Options {
    /// Parse the legacy command-line options used by the validation binary.
    ///
    /// # Errors
    ///
    /// Returns an error when an option is malformed, duplicated, uses a relative
    /// path, or selects an unavailable Orchestrator directory.
    pub fn parse(args: Vec<OsString>) -> Result<Self, &'static str> {
        let mut registry = None;
        let mut directory = None;
        let mut catalog = None;
        let mut port = None;
        let mut args = args.into_iter();
        while let Some(arg) = args.next() {
            let value = args.next().ok_or("Each option requires a value.")?;
            if arg == "--registry" && registry.is_none() {
                registry = Some(absolute(value)?);
            } else if (arg == "--orchestrator-directory" || arg == "--manager-directory")
                && directory.is_none()
            {
                directory = Some(absolute(value)?);
            } else if arg == "--projects-file" && catalog.is_none() {
                catalog = Some(absolute(value)?);
            } else if arg == "--port" && port.is_none() {
                port = Some(
                    value
                        .to_str()
                        .and_then(|p| p.parse::<u16>().ok())
                        .ok_or("Invalid port.")?,
                );
            } else {
                return Err("Unknown, duplicate or mixed options.");
            }
        }
        if registry.is_some() && directory.is_some() {
            return Err("Choose --orchestrator-directory or --registry.");
        }
        let (store, manager) = if let Some(directory) = directory {
            let (store, summary) = FileManagerWorkspaces::open_manager_directory(&directory)
                .map_err(|_| "Orchestrator directory is unavailable.")?
                .ok_or(
                    "No Orchestrator exists in that directory. Create it in the web interface first.",
                )?;
            (store, Some(summary.id))
        } else {
            (
                registry
                    .map(FileManagerWorkspaces::at)
                    .or_else(FileManagerWorkspaces::in_app_data)
                    .ok_or("Orchestrator storage location is unavailable.")?,
                None,
            )
        };
        Ok(Self {
            store,
            manager,
            catalog: catalog
                .or_else(|| muxdock_platform::paths::config_dir().map(|p| p.join("projects.toml"))),
            port: port.unwrap_or(0),
        })
    }

    /// Select the normal application registry and catalog without performing
    /// any storage initialization.
    ///
    /// # Errors
    ///
    /// Returns an error when the platform cannot provide the application data
    /// directory used for the Orchestrator registry.
    pub fn application_default() -> Result<Self, &'static str> {
        Self::parse(Vec::new())
    }
}

fn absolute(value: OsString) -> Result<PathBuf, &'static str> {
    let path = PathBuf::from(value);
    if path.is_absolute() {
        Ok(path)
    } else {
        Err("Paths must be absolute.")
    }
}

#[cfg(test)]
mod tests;
