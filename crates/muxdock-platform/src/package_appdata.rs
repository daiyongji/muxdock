//! MuxDock's own AppData folders in a packaged (Microsoft Store MSIX) run
//! (ADR-0286).
//!
//! A packaged process that creates a new folder directly under Roaming or
//! Local AppData gets it in the package's private `LocalCache`, while writes
//! inside a folder that already exists in the real profile stay real.
//! Processes started from executables outside the package (`cmd.exe`, shells,
//! Agents, editors) have no package identity and always use the real profile.
//! MuxDock's config, data and cache are read by those programs ("Open settings
//! file", attachments, Agent configuration), so the first level is created by
//! `cmd.exe` outside the package before MuxDock writes into it. Unpackaged
//! builds (MSI, Portable, macOS, Linux) never take this path.

use std::io;
use std::path::{Path, PathBuf};

/// The folder reaches `cmd.exe` through the environment, so no path character
/// can change how its command line parses; `%VAR%` expands in one pass.
#[cfg(windows)]
const DIR_ENV: &str = "MUXDOCK_OUTSIDE_PACKAGE_DIR";
#[cfg(windows)]
const MKDIR_ARGS: &str = r#"/d /c mkdir "%MUXDOCK_OUTSIDE_PACKAGE_DIR%""#;

/// A real AppData folder whose new first-level children Windows redirects.
#[derive(Debug, Clone, PartialEq, Eq)]
struct VirtualizedRoot {
    path: PathBuf,
    /// The matching folder name inside the package's `LocalCache`.
    cache_name: &'static str,
}

/// The current package and where its private AppData copy lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Package {
    family_name: String,
    local_app_data: PathBuf,
    roots: Vec<VirtualizedRoot>,
}

impl Package {
    pub(crate) fn new(family_name: String, roaming: PathBuf, local: PathBuf) -> Self {
        Self {
            family_name,
            local_app_data: local.clone(),
            roots: vec![
                VirtualizedRoot {
                    path: roaming,
                    cache_name: "Roaming",
                },
                VirtualizedRoot {
                    path: local,
                    cache_name: "Local",
                },
            ],
        }
    }

    /// Windows also redirects new folders under `Local\Microsoft` and
    /// `Roaming\Microsoft`; MuxDock never creates folders there.
    fn root_of(&self, dir: &Path) -> Option<&VirtualizedRoot> {
        let parent = dir.parent()?;
        dir.file_name()?;
        self.roots
            .iter()
            .find(|root| same_folder(parent, &root.path))
    }

    /// True when a packaged process creating `dir` would get a private copy.
    pub(crate) fn redirects(&self, dir: &Path) -> bool {
        self.root_of(dir).is_some()
    }

    /// Where Windows keeps `dir` when this package created it privately.
    pub(crate) fn private_copy(&self, dir: &Path) -> Option<PathBuf> {
        let root = self.root_of(dir)?;
        Some(
            plain_path(&self.local_app_data)
                .join("Packages")
                .join(&self.family_name)
                .join("LocalCache")
                .join(root.cache_name)
                .join(dir.file_name()?),
        )
    }
}

/// Create MuxDock's user config, data and cache folders outside the package
/// when this process runs packaged and they do not exist yet. Call once at
/// startup, after the app scope is chosen and before anything writes app data.
/// Failures are logged: MuxDock still runs, with its data kept private.
pub fn prepare_user_dirs() {
    if crate::app_scope::is_isolated() {
        return;
    }
    let Some(package) = current_package() else {
        return;
    };
    let mut seen: Vec<PathBuf> = Vec::new();
    let dirs = [
        crate::paths::config_dir(),
        crate::paths::data_dir(),
        crate::paths::cache_dir(),
    ];
    for dir in dirs.into_iter().flatten() {
        if seen.iter().any(|done| same_folder(done, &dir)) || !package.redirects(&dir) {
            continue;
        }
        seen.push(dir.clone());
        if let Some(private) = package.private_copy(&dir).filter(|path| path.exists()) {
            eprintln!(
                "[muxdock-platform] {} is kept in this package's private copy {}; \
                 editors, shells and Agents do not see it",
                dir.display(),
                private.display()
            );
            continue;
        }
        if dir.exists() {
            continue;
        }
        if let Err(error) = create_outside(&package, &dir) {
            eprintln!(
                "[muxdock-platform] could not create {} outside the package: {error}",
                dir.display()
            );
        }
    }
}

/// `fs::create_dir` that a packaged process cannot turn into a private copy:
/// a folder Windows would redirect is created by `cmd.exe` outside the
/// package instead. Fails with `AlreadyExists` like `fs::create_dir`.
pub(crate) fn create_dir_exclusive(dir: &Path) -> io::Result<()> {
    match current_package() {
        Some(package) if package.redirects(dir) => create_outside(&package, dir),
        _ => std::fs::create_dir(dir),
    }
}

fn create_outside(package: &Package, dir: &Path) -> io::Result<()> {
    if dir.exists() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "folder already exists",
        ));
    }
    let status = run_outside_mkdir(dir)?;
    if !status.success() {
        if dir.exists() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "folder already exists",
            ));
        }
        return Err(io::Error::other(format!("cmd.exe mkdir failed: {status}")));
    }
    if !dir.exists() {
        return Err(io::Error::other(
            "cmd.exe mkdir succeeded but the folder is missing",
        ));
    }
    if package.private_copy(dir).is_some_and(|path| path.exists()) {
        return Err(io::Error::other(
            "cmd.exe created the folder inside the package's private copy",
        ));
    }
    Ok(())
}

/// The package this process runs in, if any.
fn current_package() -> Option<Package> {
    let family_name = package_family_name()?;
    Some(Package::new(
        family_name,
        dirs::config_dir()?,
        dirs::data_local_dir()?,
    ))
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn package_family_name() -> Option<String> {
    use windows::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS};
    use windows::Win32::Storage::Packaging::Appx::GetCurrentPackageFamilyName;
    use windows::core::PWSTR;

    let mut length = 0_u32;
    // SAFETY: with no buffer the call only reports the required length.
    // An unpackaged process gets APPMODEL_ERROR_NO_PACKAGE instead.
    let first = unsafe { GetCurrentPackageFamilyName(&raw mut length, None) };
    if first != ERROR_INSUFFICIENT_BUFFER || length == 0 {
        return None;
    }
    let mut buffer = vec![0_u16; length as usize];
    // SAFETY: the buffer holds exactly the `length` UTF-16 units requested.
    let second =
        unsafe { GetCurrentPackageFamilyName(&raw mut length, Some(PWSTR(buffer.as_mut_ptr()))) };
    if second != ERROR_SUCCESS {
        return None;
    }
    let end = buffer
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(buffer.len());
    Some(String::from_utf16_lossy(&buffer[..end]))
}

#[cfg(not(windows))]
fn package_family_name() -> Option<String> {
    None
}

#[cfg(windows)]
fn outside_mkdir_command(dir: &Path) -> std::process::Command {
    use std::os::windows::process::CommandExt;
    use std::process::Stdio;

    let system_root = std::env::var_os("SystemRoot").unwrap_or_else(|| r"C:\Windows".into());
    let mut command =
        std::process::Command::new(PathBuf::from(system_root).join(r"System32\cmd.exe"));
    command
        .raw_arg(MKDIR_ARGS)
        .env(DIR_ENV, plain_path(dir))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // One start on first launch only; no console, so no conhost (ADR-0218).
    crate::proc_kill::configure_detached_command(&mut command);
    command
}

#[cfg(windows)]
fn run_outside_mkdir(dir: &Path) -> io::Result<std::process::ExitStatus> {
    use std::time::{Duration, Instant};

    let mut child = outside_mkdir_command(dir).spawn()?;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "cmd.exe mkdir did not finish",
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(not(windows))]
fn run_outside_mkdir(_dir: &Path) -> io::Result<std::process::ExitStatus> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "only Windows packages redirect AppData",
    ))
}

/// Drop a `\\?\` prefix (from `fs::canonicalize`), which `cmd.exe` and the
/// package's `LocalCache` layout do not use, and which makes a path MuxDock
/// writes into `config.toml` hard to read.
#[must_use]
pub fn plain_path(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(rest) = text.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        return PathBuf::from(rest);
    }
    path.to_path_buf()
}

/// Windows folder names compare without case; trailing separators are noise.
fn same_folder(left: &Path, right: &Path) -> bool {
    let normalize = |path: &Path| {
        plain_path(path)
            .to_string_lossy()
            .trim_end_matches(['\\', '/'])
            .to_lowercase()
    };
    normalize(left) == normalize(right)
}

#[cfg(test)]
#[path = "package_appdata_tests.rs"]
mod tests;
