//! Explicit, fixed-scope Manager MCP launch arguments.
//!
//! The launcher separately selects read-only or limited inbox planning access.
//! Invalid or mixed arguments exit before GUI/configuration initialization.
//! Tool arguments cannot change this scope. Opening performs only reads.

use std::ffi::{OsStr, OsString};
use std::path::PathBuf;

use crate::manager_read_mcp::PlanningTools;
use muxdock_core::manager_workspace::ManagerId;
use muxdock_platform::manager_decisions::ManagerDecisions;
use muxdock_platform::manager_planning::ManagerPlanning;
use muxdock_platform::manager_read::ManagerReader;
use muxdock_platform::manager_requests::ManagerRequests;
use muxdock_platform::manager_workspace_store::FileManagerWorkspaces;

const MODE_ARG: &str = "--manager-read-mcp";
const PLANNING_ARG: &str = "--manager-planning-mcp";
const REGISTRY_ARG: &str = "--manager-registry";
const ID_ARG: &str = "--manager-id";
const USAGE: &str = "expected exactly one of --manager-read-mcp or --manager-planning-mcp, with --manager-registry <absolute existing directory> --manager-id <Manager ID>";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    Read,
    Planning,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Config {
    mode: Mode,
    registry: PathBuf,
    manager_id: ManagerId,
}

pub struct Opened {
    pub reader: ManagerReader,
    pub planning: Option<PlanningTools>,
}

/// Arguments exclude the executable path. None preserves ordinary application
/// startup only when no reserved Manager MCP option was supplied.
pub fn parse(args: &[OsString]) -> Result<Option<Config>, &'static str> {
    if !args.iter().any(|arg| is_reserved(arg)) {
        return Ok(None);
    }
    let mut mode = None;
    let mut registry = None;
    let mut manager_id = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if (arg == MODE_ARG || arg == PLANNING_ARG) && mode.is_none() {
            mode = Some(if arg == MODE_ARG {
                Mode::Read
            } else {
                Mode::Planning
            });
        } else if arg == REGISTRY_ARG && registry.is_none() {
            let path = PathBuf::from(args.next().ok_or(USAGE)?);
            if !path.is_absolute() {
                return Err("Manager registry must be an absolute existing directory");
            }
            registry = Some(path);
        } else if arg == ID_ARG && manager_id.is_none() {
            let value = args.next().and_then(|value| value.to_str()).ok_or(USAGE)?;
            manager_id = Some(ManagerId::new(value.to_owned()).map_err(|_| "invalid Manager ID")?);
        } else {
            return Err(USAGE);
        }
    }
    Ok(Some(Config {
        mode: mode.ok_or(USAGE)?,
        registry: registry.ok_or(USAGE)?,
        manager_id: manager_id.ok_or(USAGE)?,
    }))
}

fn is_reserved(arg: &OsStr) -> bool {
    is_reserved_bytes(arg.as_encoded_bytes())
}

fn is_reserved_bytes(arg: &[u8]) -> bool {
    arg.starts_with(b"--manager-read-")
        || arg == b"--manager-planning"
        || arg.starts_with(b"--manager-planning-")
        || arg == REGISTRY_ARG.as_bytes()
        || arg.starts_with(b"--manager-registry=")
        || arg == ID_ARG.as_bytes()
        || arg.starts_with(b"--manager-id=")
}

impl Config {
    pub fn open(self) -> Result<Opened, &'static str> {
        let root =
            std::fs::canonicalize(self.registry).map_err(|_| "Manager registry is unavailable")?;
        if !root.is_dir() {
            return Err("Manager registry is unavailable");
        }
        let store = FileManagerWorkspaces::at(root);
        store
            .load(&self.manager_id)
            .map_err(|_| "Manager workspace is unavailable")?;
        let planning = if self.mode == Mode::Planning {
            Some(PlanningTools {
                decisions: ManagerDecisions::new(&store, self.manager_id.clone())
                    .map_err(|_| "Manager planning scope is unavailable")?,
                plans: ManagerPlanning::new(&store, self.manager_id.clone())
                    .map_err(|_| "Manager planning scope is unavailable")?,
                requests: ManagerRequests::new(&store, self.manager_id.clone())
                    .map_err(|_| "Manager planning scope is unavailable")?,
            })
        } else {
            None
        };
        Ok(Opened {
            reader: ManagerReader::new(store, self.manager_id),
            planning,
        })
    }
}

#[cfg(test)]
#[path = "manager_planning_cli_tests.rs"]
mod planning_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(root: &std::path::Path) -> Vec<OsString> {
        vec![
            MODE_ARG.into(),
            REGISTRY_ARG.into(),
            root.as_os_str().to_owned(),
            ID_ARG.into(),
            "manager-cli-test".into(),
        ]
    }

    #[test]
    fn manager_read_cli_absent_preserves_existing_modes() {
        for args in [
            Vec::new(),
            vec!["--computer-use-mcp".into()],
            vec!["--manager-session-probe".into()],
        ] {
            assert_eq!(parse(&args), Ok(None));
        }
    }

    #[test]
    fn manager_read_cli_requires_explicit_scope_and_mode() {
        let root = std::env::temp_dir();
        let valid = arguments(&root);
        assert!(parse(&valid).is_ok_and(|config| config.is_some()));
        for index in [0, 1, 2, 3, 4] {
            let mut args = valid.clone();
            args.remove(index);
            assert!(parse(&args).is_err(), "missing argument {index}");
        }
    }

    #[test]
    fn manager_read_cli_rejects_mixed_duplicate_and_malformed_options() {
        let root = std::env::temp_dir();
        for extra in [
            MODE_ARG,
            REGISTRY_ARG,
            ID_ARG,
            "--computer-use-mcp",
            "--manager-session-probe",
            "--manager-read-mcp=true",
            "--manager-registry=ignored",
            "--manager-id=manager-other",
            "--",
            "unexpected",
        ] {
            let mut args = arguments(&root);
            args.push(extra.into());
            assert!(parse(&args).is_err(), "unexpected option {extra}");
        }
        for arg in [
            "--manager-read-mcp=true",
            "--manager-read-unknown",
            "--manager-id=manager-other",
            "--manager-registry=ignored",
        ] {
            assert!(parse(&[arg.into()]).is_err());
        }
    }

    #[test]
    fn manager_read_cli_validates_id_and_absolute_path_before_io() {
        let mut args = arguments(&std::env::temp_dir());
        for id in [
            "",
            "manager-",
            "../manager-escape",
            "manager-UPPER",
            "other",
        ] {
            args[4] = id.into();
            assert!(parse(&args).is_err());
        }
        args[4] = "manager-valid".into();
        args[2] = "relative-directory".into();
        assert!(parse(&args).is_err());
    }

    #[test]
    fn manager_read_cli_keeps_unicode_and_spaces_in_registry_path() {
        let root = std::env::temp_dir().join("Manager 只读");
        let config = parse(&arguments(&root))
            .expect("valid arguments")
            .expect("mode");
        assert_eq!(config.registry, root);
    }

    #[test]
    fn manager_read_cli_missing_registry_does_not_create_it()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let missing = root.path().join("missing-registry");
        let config = parse(&arguments(&missing))?.ok_or("missing mode")?;
        assert!(config.open().is_err());
        assert!(!missing.exists());
        Ok(())
    }

    #[test]
    fn manager_read_cli_existing_empty_registry_does_not_create_manager_or_lock()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let config = parse(&arguments(root.path()))?.ok_or("missing mode")?;
        assert!(config.open().is_err());
        assert_eq!(std::fs::read_dir(root.path())?.count(), 0);
        Ok(())
    }

    #[test]
    fn manager_read_cli_file_is_not_a_registry() -> Result<(), Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("registry-file");
        std::fs::write(&path, b"unchanged")?;
        let config = parse(&arguments(&path))?.ok_or("missing mode")?;
        assert!(config.open().is_err());
        assert_eq!(std::fs::read(&path)?, b"unchanged");
        Ok(())
    }
}
