//! Private Host state, local runner transport and independent runner services.
//!
//! Production runners use Unix sockets inside an owner-only directory. Windows
//! development uses loopback TCP; the runner protocol must authenticate a secret
//! before servicing any request on either transport. These helpers deliberately
//! do not accept arbitrary remote command lines or elevate privileges.

use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::Duration,
};

/// Supervisor identity belongs to the Host/runner service, never to an Agent.
pub const SERVICE_LOCAL_ENV_KEYS: &[&str] = &[
    "NOTIFY_SOCKET",
    "LISTEN_PID",
    "LISTEN_FDS",
    "LISTEN_FDNAMES",
    "INVOCATION_ID",
    "JOURNAL_STREAM",
    "SYSTEMD_EXEC_PID",
    "MAINPID",
    "MANAGERPID",
    "WATCHDOG_PID",
    "WATCHDOG_USEC",
    "WATCHDOG_DEVICE",
];

#[cfg(unix)]
type PlatformListener = std::os::unix::net::UnixListener;
#[cfg(unix)]
type PlatformStream = std::os::unix::net::UnixStream;
#[cfg(not(unix))]
type PlatformListener = std::net::TcpListener;
#[cfg(not(unix))]
type PlatformStream = std::net::TcpStream;

/// OS boot identity for rejecting stale runner records after a machine restart.
/// Returns `None` when the platform does not expose a supported boot identity.
#[must_use]
pub fn machine_boot_id() -> Option<String> {
    machine_boot_id_platform()
}

#[cfg(target_os = "linux")]
fn machine_boot_id_platform() -> Option<String> {
    let value = fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
    let value = value.trim();
    if value.is_empty()
        || value.len() > 64
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
    {
        return None;
    }
    Some(value.to_owned())
}

#[cfg(not(target_os = "linux"))]
fn machine_boot_id_platform() -> Option<String> {
    None
}

/// Create a private state directory, rejecting symlinks and reparse points.
/// Existing directories are restricted to the owner as well.
pub fn ensure_private_dir(path: &Path) -> io::Result<()> {
    require_absolute(path)?;
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            reject_link(&metadata)?;
            if !metadata.is_dir() {
                return Err(invalid("Host state path must be a directory"));
            }
            check_owner(&metadata)?;
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let parent = path.parent().ok_or_else(|| invalid("missing parent"))?;
            if !parent.exists() {
                ensure_private_dir(parent)?;
            }
            reject_ancestor_links(parent)?;
            match create_private_dir(path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                    return ensure_private_dir(path);
                }
                Err(error) => return Err(error),
            }
        }
        Err(error) => return Err(error),
    }
    reject_ancestor_links(path)?;
    restrict_permissions(path, true)
}

/// Replace a private state file atomically, syncing its bytes before rename.
/// The parent directory is restricted before a temporary file is created.
pub fn write_private_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    require_absolute(path)?;
    let parent = path.parent().ok_or_else(|| invalid("missing parent"))?;
    ensure_private_dir(parent)?;
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            reject_link(&metadata)?;
            check_owner(&metadata)?;
            if !metadata.is_file() {
                return Err(invalid("Host state target must be a regular file"));
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let mut temporary = tempfile::NamedTempFile::new_in(parent)?;
    restrict_permissions(temporary.path(), false)?;
    temporary.write_all(bytes)?;
    temporary.as_file().sync_all()?;
    temporary.persist(path).map_err(|error| error.error)?;
    sync_directory(parent)
}

fn require_absolute(path: &Path) -> io::Result<()> {
    if !path.is_absolute()
        || path
            .components()
            .any(|part| part == std::path::Component::ParentDir)
    {
        return Err(invalid(
            "Host state paths must be absolute without parent traversal",
        ));
    }
    Ok(())
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

fn reject_ancestor_links(path: &Path) -> io::Result<()> {
    for ancestor in path.ancestors() {
        reject_link(&fs::symlink_metadata(ancestor)?)?;
    }
    Ok(())
}

fn reject_link(metadata: &fs::Metadata) -> io::Result<()> {
    if metadata.file_type().is_symlink() || is_reparse_point(metadata) {
        return Err(invalid(
            "Host state cannot contain a symlink or reparse point",
        ));
    }
    Ok(())
}

#[cfg(windows)]
fn is_reparse_point(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    metadata.file_attributes() & 0x400 != 0
}

#[cfg(not(windows))]
fn is_reparse_point(_metadata: &fs::Metadata) -> bool {
    false
}

#[cfg(unix)]
fn check_owner(metadata: &fs::Metadata) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    if metadata.uid() != rustix::process::geteuid().as_raw() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "Host state belongs to another user",
        ));
    }
    Ok(())
}

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)] // Shares the fallible Unix ownership-check contract.
fn check_owner(_metadata: &fs::Metadata) -> io::Result<()> {
    Ok(())
}

#[cfg(unix)]
fn create_private_dir(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(path)
}

#[cfg(not(unix))]
fn create_private_dir(path: &Path) -> io::Result<()> {
    fs::create_dir(path)
}

#[cfg(unix)]
fn restrict_permissions(path: &Path, directory: bool) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(
        path,
        fs::Permissions::from_mode(if directory { 0o700 } else { 0o600 }),
    )
}

#[cfg(windows)]
#[allow(unsafe_code)] // Win32 owns the temporary security descriptor until LocalFree.
fn restrict_permissions(path: &Path, directory: bool) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::{
        Win32::{
            Foundation::{HLOCAL, LocalFree},
            Security::{
                Authorization::{
                    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
                },
                DACL_SECURITY_INFORMATION, PROTECTED_DACL_SECURITY_INFORMATION,
                PSECURITY_DESCRIPTOR, SetFileSecurityW,
            },
        },
        core::{PCWSTR, w},
    };
    // OWNER RIGHTS grants access to the object's owner, with no inherited ACEs.
    // Directory ACEs propagate to child files/directories before secrets exist.
    let descriptor_text = if directory {
        w!("D:P(A;OICI;FA;;;OW)")
    } else {
        w!("D:P(A;;FA;;;OW)")
    };
    let mut descriptor = PSECURITY_DESCRIPTOR::default();
    let wide_path: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            descriptor_text,
            SDDL_REVISION_1,
            &raw mut descriptor,
            None,
        )
        .map_err(io::Error::other)?;
        let result = SetFileSecurityW(
            PCWSTR(wide_path.as_ptr()),
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            descriptor,
        )
        .ok()
        .map_err(io::Error::other);
        let _ = LocalFree(Some(HLOCAL(descriptor.0)));
        result
    }
}

#[cfg(not(any(unix, windows)))]
fn restrict_permissions(_path: &Path, _directory: bool) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "private state permissions are unsupported",
    ))
}

#[cfg(unix)]
fn sync_directory(path: &Path) -> io::Result<()> {
    fs::File::open(path)?.sync_all()
}

#[cfg(not(unix))]
#[allow(clippy::unnecessary_wraps)] // Directory fsync is available only on Unix.
fn sync_directory(_path: &Path) -> io::Result<()> {
    Ok(())
}

/// Local-only runner listener. Authentication belongs to the runner protocol.
pub struct LocalListener {
    inner: PlatformListener,
    endpoint: String,
    socket_path: Option<PathBuf>,
}

impl LocalListener {
    /// Bind a new socket. An existing Unix socket is never unlinked implicitly.
    pub fn bind(path: &Path) -> io::Result<Self> {
        require_absolute(path)?;
        let parent = path
            .parent()
            .ok_or_else(|| invalid("missing socket parent"))?;
        ensure_private_dir(parent)?;
        Self::bind_platform(path)
    }

    #[cfg(unix)]
    fn bind_platform(path: &Path) -> io::Result<Self> {
        let text = path
            .to_str()
            .ok_or_else(|| invalid("socket path must be UTF-8"))?;
        let inner = PlatformListener::bind(path)?;
        restrict_permissions(path, false)?;
        Ok(Self {
            inner,
            endpoint: format!("unix:{text}"),
            socket_path: Some(path.to_owned()),
        })
    }

    #[cfg(not(unix))]
    fn bind_platform(_path: &Path) -> io::Result<Self> {
        let inner = PlatformListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
        let endpoint = format!("tcp:{}", inner.local_addr()?);
        Ok(Self {
            inner,
            endpoint,
            socket_path: None,
        })
    }

    #[must_use]
    pub fn endpoint(&self) -> String {
        self.endpoint.clone()
    }

    /// Accept one connection as a blocking stream.
    ///
    /// On macOS (and Windows) an accepted socket inherits the listener's
    /// non-blocking mode, which Linux does not do. The runner's listener is
    /// non-blocking, so on macOS a reply larger than the socket buffer failed
    /// with `WouldBlock` halfway and the client read a truncated frame.
    pub fn accept(&self) -> io::Result<LocalStream> {
        let (inner, _) = self.inner.accept()?;
        inner.set_nonblocking(false)?;
        Ok(LocalStream { inner })
    }

    pub fn set_nonblocking(&self, nonblocking: bool) -> io::Result<()> {
        self.inner.set_nonblocking(nonblocking)
    }

    /// Wake for the next runner request or the periodic lifecycle check.
    /// The loopback TCP fallback keeps its previous polling interval.
    pub fn wait_for_request(&self, timeout: Duration) -> io::Result<()> {
        #[cfg(unix)]
        {
            use rustix::event::{PollFd, PollFlags, Timespec, poll};
            let mut fds = [PollFd::new(&self.inner, PollFlags::IN)];
            let limit = Timespec::try_from(timeout).map_err(io::Error::other)?;
            match poll(&mut fds, Some(&limit)) {
                Ok(_) | Err(rustix::io::Errno::INTR) => {}
                Err(error) => return Err(error.into()),
            }
        }
        #[cfg(not(unix))]
        thread::sleep(timeout);
        Ok(())
    }
}

impl Drop for LocalListener {
    fn drop(&mut self) {
        if let Some(path) = &self.socket_path {
            let _ = fs::remove_file(path);
        }
    }
}

/// Blocking stream used by the authenticated runner protocol.
pub struct LocalStream {
    inner: PlatformStream,
}

impl LocalStream {
    #[cfg(unix)]
    pub fn connect(endpoint: &str) -> io::Result<Self> {
        let path = Path::new(
            endpoint
                .strip_prefix("unix:")
                .ok_or_else(|| invalid("expected Unix runner endpoint"))?,
        );
        require_absolute(path)?;
        Ok(Self {
            inner: PlatformStream::connect(path)?,
        })
    }

    #[cfg(not(unix))]
    pub fn connect(endpoint: &str) -> io::Result<Self> {
        let address: std::net::SocketAddr = endpoint
            .strip_prefix("tcp:")
            .ok_or_else(|| invalid("expected loopback runner endpoint"))?
            .parse()
            .map_err(|_| invalid("invalid runner socket address"))?;
        if !address.ip().is_loopback() {
            return Err(invalid("runner TCP transport is loopback-only"));
        }
        Ok(Self {
            inner: PlatformStream::connect_timeout(&address, Duration::from_secs(5))?,
        })
    }

    pub fn set_read_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.inner.set_read_timeout(timeout)
    }

    pub fn set_write_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.inner.set_write_timeout(timeout)
    }

    pub fn try_clone(&self) -> io::Result<Self> {
        Ok(Self {
            inner: self.inner.try_clone()?,
        })
    }
}

impl Read for LocalStream {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        self.inner.read(bytes)
    }
}

impl Write for LocalStream {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.inner.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Production services are independently owned by the user's systemd manager.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RunnerMode {
    SystemdUser,
    /// Explicit opt-in for local development and cross-platform tests only.
    Development,
}

/// Launch only the configured runner executable with validated fixed arguments.
/// Returns the child PID in development mode; systemd returns acceptance only.
pub fn start_session_runner(
    mode: RunnerMode,
    executable: &Path,
    state_dir: &Path,
    run_id: &str,
) -> io::Result<Option<u32>> {
    require_absolute(executable)?;
    require_absolute(state_dir)?;
    validate_run_id(run_id)?;
    if !executable.is_file() {
        return Err(invalid("runner executable does not exist"));
    }
    ensure_private_dir(state_dir)?;
    let mut command = runner_command(mode, executable, state_dir, run_id)?;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    crate::configure_background_command(&mut command);
    if mode == RunnerMode::SystemdUser {
        let output = crate::output_with_deadline(command, Duration::from_secs(15))?;
        if !output.status.success() {
            return Err(io::Error::other(format!(
                "systemd rejected runner service: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        return Ok(None);
    }
    let mut child = command.spawn()?;
    let pid = child.id();
    thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(Some(pid))
}

fn validate_run_id(run_id: &str) -> io::Result<()> {
    if run_id.len() != 32 || !run_id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(invalid("runner ID must contain exactly 32 hex digits"));
    }
    Ok(())
}

fn runner_command(
    mode: RunnerMode,
    executable: &Path,
    state_dir: &Path,
    run_id: &str,
) -> io::Result<Command> {
    let mut command = match mode {
        RunnerMode::Development => Command::new(executable),
        RunnerMode::SystemdUser => systemd_runner_command(executable, run_id)?,
    };
    command
        .arg("--state-dir")
        .arg(state_dir)
        .arg("--run-id")
        .arg(run_id);
    Ok(command)
}

#[cfg(target_os = "linux")]
#[allow(clippy::unnecessary_wraps)] // Other platforms reject the same fallible API.
fn systemd_runner_command(executable: &Path, run_id: &str) -> io::Result<Command> {
    let mut command = Command::new("systemd-run");
    command
        .arg("--user")
        .arg(format!("--unit=muxdock-session-{run_id}"))
        .arg("--collect")
        .arg("--property=KillMode=control-group")
        .arg("--")
        .arg(executable);
    Ok(command)
}

#[cfg(not(target_os = "linux"))]
fn systemd_runner_command(_executable: &Path, _run_id: &str) -> io::Result<Command> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "systemd runner mode requires Linux",
    ))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn private_state_replaces_files_and_rejects_directories_and_relative_paths() {
        let temporary = tempfile::tempdir().unwrap();
        let state = temporary
            .path()
            .canonicalize()
            .unwrap()
            .join("private")
            .join("state.json");
        write_private_atomic(&state, b"first").unwrap();
        write_private_atomic(&state, b"second").unwrap();
        assert_eq!(fs::read(&state).unwrap(), b"second");
        assert!(write_private_atomic(state.parent().unwrap(), b"bad").is_err());
        assert!(ensure_private_dir(Path::new("relative")).is_err());
    }

    #[test]
    fn local_transport_round_trip() {
        let temporary = tempfile::tempdir().unwrap();
        let listener =
            LocalListener::bind(&temporary.path().canonicalize().unwrap().join("runner.sock"))
                .unwrap();
        let endpoint = listener.endpoint();
        let worker = thread::spawn(move || {
            let mut stream = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut bytes = [0; 4];
            stream.read_exact(&mut bytes).unwrap();
            assert_eq!(&bytes, b"ping");
            stream.write_all(b"pong").unwrap();
        });
        let mut stream = LocalStream::connect(&endpoint).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream.write_all(b"ping").unwrap();
        let mut bytes = [0; 4];
        stream.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"pong");
        worker.join().unwrap();
    }

    #[test]
    fn accepted_stream_blocks_even_when_the_listener_does_not() {
        let temporary = tempfile::tempdir().unwrap();
        let listener =
            LocalListener::bind(&temporary.path().canonicalize().unwrap().join("runner.sock"))
                .unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = listener.endpoint();
        let reader = thread::spawn(move || {
            let mut stream = LocalStream::connect(&endpoint).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            // Let the writer fill the socket buffer before anything is read.
            thread::sleep(Duration::from_millis(200));
            let mut bytes = Vec::new();
            stream.read_to_end(&mut bytes).unwrap();
            bytes.len()
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let mut stream = loop {
            match listener.accept() {
                Err(error)
                    if error.kind() == io::ErrorKind::WouldBlock
                        && std::time::Instant::now() < deadline =>
                {
                    listener
                        .wait_for_request(Duration::from_millis(10))
                        .unwrap();
                }
                accepted => break accepted.unwrap(),
            }
        };
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let payload = vec![7_u8; 4 * 1024 * 1024];
        stream.write_all(&payload).unwrap();
        drop(stream);
        assert_eq!(reader.join().unwrap(), payload.len());
    }

    #[cfg(not(unix))]
    #[test]
    fn runner_tcp_endpoint_cannot_connect_to_remote_hosts() {
        let result = LocalStream::connect("tcp:203.0.113.1:12345");
        assert!(result.is_err_and(|error| error.kind() == io::ErrorKind::InvalidInput));
    }

    #[cfg(unix)]
    #[test]
    fn live_socket_cannot_be_replaced_by_another_listener() {
        use std::os::unix::fs::PermissionsExt;
        let temporary = tempfile::tempdir().unwrap();
        let path = temporary.path().canonicalize().unwrap().join("runner.sock");
        let listener = LocalListener::bind(&path).unwrap();
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert!(LocalListener::bind(&path).is_err());
        assert!(LocalStream::connect(&listener.endpoint()).is_ok());
        drop(listener);
        assert!(!path.exists());
    }

    #[test]
    fn runner_command_rejects_injected_ids_and_keeps_paths_as_arguments() {
        assert!(validate_run_id("../other").is_err());
        assert!(validate_run_id("abcd;touch-anything").is_err());
        let run_id = "0123456789abcdef0123456789abcdef";
        validate_run_id(run_id).unwrap();
        let command = runner_command(
            RunnerMode::Development,
            Path::new("runner with space"),
            Path::new("state with space"),
            run_id,
        )
        .unwrap();
        let args: Vec<_> = command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            ["--state-dir", "state with space", "--run-id", run_id]
        );
    }

    #[cfg(unix)]
    #[test]
    fn state_permissions_and_symlink_rejection() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let directory = root.join("private");
        let path = directory.join("secret");
        write_private_atomic(&path, b"secret").unwrap();
        assert_eq!(
            fs::metadata(&directory).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        let link = root.join("alias");
        symlink(&directory, &link).unwrap();
        assert!(write_private_atomic(&link.join("secret"), b"overwrite").is_err());
        assert_eq!(fs::read(&path).unwrap(), b"secret");
    }
}
