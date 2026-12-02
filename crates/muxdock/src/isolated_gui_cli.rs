//! Explicit startup scope for running the normal GUI with fresh app storage.
//!
//! Parse before any other mode or configuration lookup. This selects app data
//! and startup policy; it does not grant native input or act as an OS sandbox.

use std::ffi::OsString;
use std::path::PathBuf;

const ROOT_ARG: &str = "--isolated-gui-root";
const USAGE: &str = "expected only --isolated-gui-root <new absolute directory>";

#[derive(Debug, PartialEq, Eq)]
pub struct Config {
    root: PathBuf,
}

/// No filesystem access occurs while rejecting malformed or mixed modes.
pub fn parse(args: &[OsString]) -> Result<Option<Config>, &'static str> {
    let reserved = args.iter().any(|arg| {
        let bytes = arg.as_encoded_bytes();
        bytes.starts_with(b"--isolated-gui")
    });
    if !reserved {
        return Ok(None);
    }
    let [flag, root] = args else {
        return Err(USAGE);
    };
    if flag != ROOT_ARG {
        return Err(USAGE);
    }
    let root = PathBuf::from(root);
    if !root.is_absolute() {
        return Err("isolated GUI root must be a new absolute directory");
    }
    Ok(Some(Config { root }))
}

impl Config {
    pub fn install(self) -> std::io::Result<PathBuf> {
        muxdock_platform::app_scope::install_isolated(&self.root)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments() -> Vec<OsString> {
        vec![
            ROOT_ARG.into(),
            std::env::temp_dir()
                .join("muxdock-isolated-cli-unused")
                .into_os_string(),
        ]
    }

    #[test]
    fn isolated_gui_cli_preserves_other_modes_when_absent() {
        for args in [
            vec![],
            vec!["--computer-use-mcp".into()],
            vec!["--manager-session-probe".into()],
            vec!["--manager-read-mcp".into()],
            vec!["--manager-planning-mcp".into()],
            vec!["muxdock://live-share/example".into()],
        ] {
            assert_eq!(parse(&args), Ok(None));
        }
    }

    #[test]
    fn isolated_gui_cli_accepts_only_one_explicit_absolute_root() {
        let args = arguments();
        assert_eq!(
            parse(&args),
            Ok(Some(Config {
                root: PathBuf::from(&args[1]),
            }))
        );
        for args in [
            vec![ROOT_ARG.into()],
            vec![ROOT_ARG.into(), "".into()],
            vec![ROOT_ARG.into(), "relative-directory".into()],
            vec![ROOT_ARG.into(), "--computer-use-mcp".into()],
            vec!["--isolated-gui".into()],
            vec!["--isolated-gui-root=relative".into()],
            vec!["--isolated-gui-other".into()],
            vec!["--isolated-guiroot".into()],
            vec!["--isolated-guiRoot".into()],
        ] {
            assert!(parse(&args).is_err());
        }
    }

    #[test]
    fn isolated_gui_cli_rejects_every_mixed_mode_before_installation() {
        for extra in [
            ROOT_ARG,
            "--computer-use-mcp",
            "--manager-session-probe",
            "--manager-read-mcp",
            "--manager-planning-mcp",
            "--manager-registry",
            "--manager-id",
            "muxdock://live-share/example",
            "--",
            "unexpected",
        ] {
            let mut args = arguments();
            args.push(extra.into());
            assert!(parse(&args).is_err(), "accepted {extra}");
            args.rotate_right(1);
            assert!(parse(&args).is_err(), "accepted prefix {extra}");
        }
    }
}
