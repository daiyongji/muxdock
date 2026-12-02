//! WSL backend for `DirSource`. Shells out to `wsl.exe`:
//!
//! - `wsl.exe -l -q` lists installed distros (output is **UTF-16 LE**).
//! - `wsl.exe -d <distro> -- ls -1 -A --color=never -- <path>` lists a
//!   remote directory.
//!
//! Both calls go through a `CommandRunner` trait so tests can supply
//! canned output without needing wsl.exe to be installed.

use super::{BrowseError, DirEntry, DirSource};
use crate::configure_background_command;

pub trait CommandRunner: Send {
    /// Run `program` with `args`. Returns `(exit_ok, stdout_bytes, stderr_string)`.
    /// On Windows (`wsl.exe`), stdout may be UTF-16 LE — callers decode.
    ///
    /// # Errors
    /// Returns the underlying `std::io::Error` if the process cannot be
    /// spawned (e.g. `wsl.exe` is missing on PATH).
    fn run(&self, program: &str, args: &[String]) -> std::io::Result<(bool, Vec<u8>, String)>;
}

/// Default runner that actually invokes `std::process::Command`.
#[derive(Default)]
pub struct SystemRunner;

impl CommandRunner for SystemRunner {
    fn run(&self, program: &str, args: &[String]) -> std::io::Result<(bool, Vec<u8>, String)> {
        let mut command = std::process::Command::new(program);
        command.args(args);
        configure_background_command(&mut command);
        let output = command.output()?;
        Ok((
            output.status.success(),
            output.stdout,
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ))
    }
}

/// Public convenience over `SystemRunner`. Returns empty on any failure.
#[must_use]
pub fn list_distros() -> Vec<String> {
    list_distros_with(&SystemRunner)
}

/// Inner — testable with a fake runner.
#[must_use]
pub fn list_distros_with(runner: &dyn CommandRunner) -> Vec<String> {
    let args = vec!["-l".to_string(), "-q".to_string()];
    let Ok((ok, stdout, _stderr)) = runner.run("wsl.exe", &args) else {
        return Vec::new();
    };
    if !ok {
        return Vec::new();
    }
    decode_utf16le_lines(&stdout)
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

pub struct WslDirSource<R: CommandRunner = SystemRunner> {
    pub distro: String,
    runner: R,
}

impl WslDirSource<SystemRunner> {
    #[must_use]
    pub fn new(distro: String) -> Self {
        Self {
            distro,
            runner: SystemRunner,
        }
    }
}

impl<R: CommandRunner> WslDirSource<R> {
    pub fn with_runner(distro: String, runner: R) -> Self {
        Self { distro, runner }
    }
}

impl<R: CommandRunner> DirSource for WslDirSource<R> {
    fn list(&mut self, path: &str) -> Result<Vec<DirEntry>, BrowseError> {
        let args = vec![
            "-d".to_string(),
            self.distro.clone(),
            "--".to_string(),
            "ls".to_string(),
            "-1".to_string(),
            "-A".to_string(),
            "--color=never".to_string(),
            "-p".to_string(),
            "--".to_string(),
            path.to_string(),
        ];
        let (ok, stdout, stderr) = match self.runner.run("wsl.exe", &args) {
            Ok(v) => v,
            Err(e) => {
                if e.kind() == std::io::ErrorKind::NotFound {
                    return Err(BrowseError::WslNotInstalled);
                }
                return Err(BrowseError::Io(e.to_string()));
            }
        };
        if !ok {
            let stderr_lc = stderr.to_lowercase();
            if stderr_lc.contains("no such file") {
                return Err(BrowseError::NotFound);
            }
            if stderr_lc.contains("permission denied") {
                return Err(BrowseError::PermissionDenied);
            }
            if stderr_lc.contains("there is no distribution")
                || (stderr_lc.contains("distribution") && stderr_lc.contains("not"))
            {
                return Err(BrowseError::WslDistroMissing(self.distro.clone()));
            }
            return Err(BrowseError::Io(stderr.trim().to_string()));
        }

        // wsl.exe `--` pipes a Unix ls's stdout as UTF-8.
        let text = String::from_utf8_lossy(&stdout);
        let mut out: Vec<DirEntry> = text
            .lines()
            .filter_map(|raw| {
                let line = raw.trim_end_matches('\r');
                // We asked for `-p`, so directories end with `/`.
                line.strip_suffix('/').map(|name| DirEntry {
                    name: name.to_string(),
                })
            })
            .collect();
        out.sort_by_key(|e| e.name.to_lowercase());
        Ok(out)
    }
}

fn decode_utf16le_lines(bytes: &[u8]) -> Vec<String> {
    if bytes.len() < 2 {
        return Vec::new();
    }
    // Strip BOM if present.
    let body = if bytes.starts_with(&[0xFF, 0xFE]) {
        &bytes[2..]
    } else {
        bytes
    };
    let words: Vec<u16> = body
        .as_chunks::<2>()
        .0
        .iter()
        .map(|bytes| u16::from_le_bytes(*bytes))
        .collect();
    let s = String::from_utf16_lossy(&words);
    s.split('\n').map(|s| s.trim().to_string()).collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    type RunnerResponse = std::io::Result<(bool, Vec<u8>, String)>;

    struct FakeRunner {
        responses: RefCell<Vec<RunnerResponse>>,
    }

    impl FakeRunner {
        fn ok(stdout: &[u8]) -> Self {
            Self {
                responses: RefCell::new(vec![Ok((true, stdout.to_vec(), String::new()))]),
            }
        }
        fn fail(stderr: &str) -> Self {
            Self {
                responses: RefCell::new(vec![Ok((false, Vec::new(), stderr.to_string()))]),
            }
        }
    }

    impl CommandRunner for FakeRunner {
        fn run(&self, _: &str, _: &[String]) -> std::io::Result<(bool, Vec<u8>, String)> {
            self.responses.borrow_mut().remove(0)
        }
    }

    fn utf16le(s: &str) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(&[0xFF, 0xFE]);
        for u in s.encode_utf16() {
            out.extend_from_slice(&u.to_le_bytes());
        }
        out
    }

    #[test]
    fn list_distros_decodes_utf16_lines() {
        let runner = FakeRunner::ok(&utf16le("Ubuntu\nDebian\n"));
        let distros = list_distros_with(&runner);
        assert_eq!(distros, vec!["Ubuntu", "Debian"]);
    }

    #[test]
    fn list_distros_handles_empty_output() {
        let runner = FakeRunner::ok(&utf16le(""));
        let distros = list_distros_with(&runner);
        assert!(distros.is_empty());
    }

    #[test]
    fn list_filters_files_and_keeps_dirs() {
        let runner = FakeRunner::ok(b"src/\nCargo.toml\ntarget/\n");
        let mut src = WslDirSource::with_runner("Ubuntu".into(), runner);
        let entries = src.list("/home/u/code").unwrap();
        let names: Vec<_> = entries.into_iter().map(|e| e.name).collect();
        assert_eq!(names, vec!["src", "target"]);
    }

    #[test]
    fn list_maps_no_such_file_to_not_found() {
        let runner = FakeRunner::fail("ls: cannot access '/nope': No such file or directory");
        let mut src = WslDirSource::with_runner("Ubuntu".into(), runner);
        assert_eq!(src.list("/nope").unwrap_err(), BrowseError::NotFound);
    }

    #[test]
    fn list_maps_permission_denied() {
        let runner = FakeRunner::fail("ls: cannot open '/root': Permission denied");
        let mut src = WslDirSource::with_runner("Ubuntu".into(), runner);
        assert_eq!(
            src.list("/root").unwrap_err(),
            BrowseError::PermissionDenied
        );
    }

    #[test]
    #[allow(clippy::panic)]
    fn list_maps_missing_distro() {
        let runner = FakeRunner::fail("There is no distribution with the supplied name.");
        let mut src = WslDirSource::with_runner("NoSuchDistro".into(), runner);
        match src.list("/home").unwrap_err() {
            BrowseError::WslDistroMissing(d) => assert_eq!(d, "NoSuchDistro"),
            other => panic!("unexpected: {other:?}"),
        }
    }
}
