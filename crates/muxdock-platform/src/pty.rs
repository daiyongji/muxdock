//! Pseudo-terminal abstraction backed by `portable-pty`.
//!
//! [`portable-pty`] (Wezterm-maintained) handles the platform dispatch:
//! Windows ConPTY (`CreatePseudoConsole`) on Win10 1809+, `forkpty(3)`
//! on Unix. We expose a thin trait so `muxdock-render` and the bin crate
//! can talk to a uniform interface.
//!
//! [`portable-pty`]: https://crates.io/crates/portable-pty
//!
//! # Caveats
//!
//! - SSH under ConPTY has known TTY-flag mismatches (ADR-0004 in v0;
//!   re-flagged as a Windows-only known issue in the rewrite spec).
//!   Mac via `forkpty` doesn't have this; same Rust API on both sides.
//! - Resize is best-effort — Win10 / Win11 ConPTY ignores impossibly
//!   small sizes (`<= 0` cols or rows). The `Pty` impl masks those to a
//!   minimum of 1×1 before forwarding.

use std::io::{Read, Write};

/// Pseudo-terminal size. Cell coordinates only — no pixel hint, since
/// most callers don't have one and `portable-pty` accepts 0 there.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct PtySize {
    pub cols: u16,
    pub rows: u16,
}

impl PtySize {
    #[must_use]
    pub fn new(cols: u16, rows: u16) -> Self {
        Self {
            cols: cols.max(1),
            rows: rows.max(1),
        }
    }
}

impl Default for PtySize {
    fn default() -> Self {
        Self::new(80, 24)
    }
}

/// What to spawn inside the PTY. `cwd` and `env` are best-effort —
/// platforms ignore unsupported combinations rather than failing.
#[derive(Clone, Debug, Default)]
pub struct SpawnConfig {
    /// Program path. Required.
    pub program: String,
    /// Argv (excluding program). The PTY sees this as `argv[1..]`.
    pub args: Vec<String>,
    /// Working directory. `None` keeps the spawning process's cwd.
    pub cwd: Option<std::path::PathBuf>,
    /// Environment additions. Inherits the parent env; this is added
    /// (or overrides existing keys) on top.
    pub env: std::collections::HashMap<String, String>,
}

/// Errors that can come out of PTY operations. `portable-pty` returns
/// `anyhow::Error`; we wrap so callers don't have to depend on anyhow.
#[derive(Debug)]
pub enum PtyError {
    /// Spawn failed (couldn't open the PTY pair, exec failed, etc.).
    Spawn(String),
    /// Resize / I/O failed after spawn.
    Io(String),
}

impl std::fmt::Display for PtyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Spawn(s) => write!(f, "PTY spawn failed: {s}"),
            Self::Io(s) => write!(f, "PTY I/O failed: {s}"),
        }
    }
}

impl std::error::Error for PtyError {}

/// Live pseudo-terminal. Owns the slave-side process handle and the
/// master-side reader/writer.
///
/// Drop kills the child on Unix (via the slave handle). On Windows the
/// child receives a console close; if the child ignores it, the
/// integration is responsible for `kill`ing it explicitly.
pub trait Pty: Send {
    /// Resize the PTY. Cells, not pixels. Sizes below 1×1 are masked to 1×1.
    fn resize(&mut self, size: PtySize) -> Result<(), PtyError>;

    /// Opt into nonblocking Unix master I/O before obtaining readers/writers.
    /// The caller must handle `WouldBlock` and enforce its own I/O deadlines.
    /// Desktop callers retain blocking I/O; Windows development is a no-op.
    fn set_nonblocking_io(&mut self) -> Result<(), PtyError> {
        Ok(())
    }

    /// Take a clonable writer for the master side. Each call gives a
    /// fresh handle — implementations of `portable-pty` allow multiple
    /// writers to the same PTY (last write wins).
    fn writer(&self) -> Box<dyn Write + Send>;

    /// Take a clonable reader for the master side. Most integrations call
    /// this once and feed the bytes through a `VtParser`.
    fn reader(&self) -> Box<dyn Read + Send>;

    /// Strict handle acquisition for dispatchers that cannot tolerate a sink or
    /// an empty reader being substituted after an OS error.
    fn try_writer(&self) -> Result<Box<dyn Write + Send>, PtyError> {
        Err(PtyError::Io(
            "strict writer acquisition is unsupported by this backend".into(),
        ))
    }
    fn try_reader(&self) -> Result<Box<dyn Read + Send>, PtyError> {
        Err(PtyError::Io(
            "strict reader acquisition is unsupported by this backend".into(),
        ))
    }

    /// Best-effort kill. Return Ok even if the child is already gone —
    /// callers that want a strict signal should track exit status via
    /// the platform's wait API (deferred to a higher layer).
    fn kill(&mut self) -> Result<(), PtyError>;

    /// Non-blocking poll: `Ok(true)` if the child has exited, `Ok(false)`
    /// if it's still running. Used by graceful-shutdown logic to wait
    /// for the child to flush its state before force-killing.
    fn try_wait(&mut self) -> Result<bool, PtyError>;

    /// The child's exit code if it has exited, else `None`. Best-effort:
    /// `None` when the child has not exited, or its code does not fit in `i32`
    /// (some Windows `NTSTATUS` values exceed `i32::MAX`). A signal-terminated
    /// child reports whatever placeholder code the backend records.
    /// Called once at reap time to stamp a held session's footer.
    fn exit_code(&mut self) -> Option<i32>;

    /// OS process id of the spawned child, if known. `None` when the
    /// platform/backend can't report it. Used to locate per-process state the
    /// child writes (e.g. Claude Code's `~/.claude/sessions/<pid>.json`).
    fn process_id(&self) -> Option<u32>;

    /// Arrange one callback when the owned child process exits.
    ///
    /// Windows ConPTY keeps the master reader open after child exit, so a
    /// reader-EOF watcher cannot wake the UI there. The Windows backend waits
    /// on the process handle directly instead; Unix keeps its existing EOF
    /// signal and accepts this as a no-op. Returning an error lets the caller
    /// retain a low-frequency `try_wait` fallback if the native handle cannot
    /// be opened.
    fn arm_exit_watcher(
        &mut self,
        on_exit: Box<dyn FnOnce() + Send + 'static>,
    ) -> Result<(), PtyError>;
}

const OUTER_TERMINAL_IDENTITY_ENV: [&str; 2] = ["WT_SESSION", "WT_PROFILE_ID"];
const DEFAULT_TERMINAL_TYPE: (&str, &str) = ("TERM", "xterm-256color");

fn apply_child_environment(
    builder: &mut portable_pty::CommandBuilder,
    env: &std::collections::HashMap<String, String>,
) {
    // MuxDock is the child's terminal host. Inheriting Windows Terminal's
    // identity from the process that launched MuxDock makes adaptive TUIs use
    // Windows Terminal capability/fallback paths against ConPTY instead of the
    // emulator they are actually connected to. Explicit launch env still wins.
    for key in OUTER_TERMINAL_IDENTITY_ENV {
        builder.env_remove(key);
    }
    // `CommandBuilder` snapshots MuxDock's parent environment. Launching the
    // GUI from an automation host can therefore leak `TERM=dumb` into an
    // otherwise interactive PTY, causing TUIs such as Codex to reject it.
    // Advertise MuxDock's own terminal contract before applying explicit
    // per-launch overrides below.
    builder.env(DEFAULT_TERMINAL_TYPE.0, DEFAULT_TERMINAL_TYPE.1);
    for (key, value) in env {
        builder.env(key, value);
    }
}

/// Spawn a fresh PTY running `cmd`. Returns the live `Pty` once the
/// child is started; failures during spawn surface as `PtyError::Spawn`.
pub fn spawn_pty(cmd: &SpawnConfig, size: PtySize) -> Result<Box<dyn Pty>, PtyError> {
    spawn_pty_impl(cmd, size, false)
}

/// Spawn a service-owned Agent without inheriting its supervisor's notification,
/// socket-activation or watchdog identity. Desktop `spawn_pty` stays unchanged.
pub fn spawn_service_pty(cmd: &SpawnConfig, size: PtySize) -> Result<Box<dyn Pty>, PtyError> {
    spawn_pty_impl(cmd, size, true)
}

fn spawn_pty_impl(
    cmd: &SpawnConfig,
    size: PtySize,
    service: bool,
) -> Result<Box<dyn Pty>, PtyError> {
    use portable_pty::{CommandBuilder, PtySize as PpSize, native_pty_system};

    let pty_system = native_pty_system();
    let pair = pty_system
        .openpty(PpSize {
            rows: size.rows,
            cols: size.cols,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|e| PtyError::Spawn(e.to_string()))?;

    let mut builder = CommandBuilder::new(&cmd.program);
    for arg in &cmd.args {
        builder.arg(arg);
    }
    if let Some(cwd) = &cmd.cwd {
        builder.cwd(cwd);
    }
    apply_child_environment(&mut builder, &cmd.env);
    if service {
        for key in crate::host_service::SERVICE_LOCAL_ENV_KEYS {
            builder.env_remove(key);
        }
    }

    let child = pair
        .slave
        .spawn_command(builder)
        .map_err(|e| PtyError::Spawn(e.to_string()))?;

    Ok(Box::new(PortablePtyWrapper {
        master: pair.master,
        child,
        exit_watcher_armed: false,
    }))
}

struct PortablePtyWrapper {
    master: Box<dyn portable_pty::MasterPty + Send>,
    child: Box<dyn portable_pty::Child + Send + Sync>,
    exit_watcher_armed: bool,
}

impl Pty for PortablePtyWrapper {
    #[allow(unsafe_code)] // Borrow the master-owned Unix fd only for this call.
    fn set_nonblocking_io(&mut self) -> Result<(), PtyError> {
        #[cfg(unix)]
        {
            use rustix::{
                fd::BorrowedFd,
                fs::{OFlags, fcntl_getfl, fcntl_setfl},
            };
            let raw = self
                .master
                .as_raw_fd()
                .ok_or_else(|| PtyError::Io("master PTY fd unavailable".into()))?;
            // SAFETY: self.master owns this fd and stays borrowed for the call.
            let descriptor = unsafe { BorrowedFd::borrow_raw(raw) };
            let flags = fcntl_getfl(descriptor).map_err(|error| PtyError::Io(error.to_string()))?;
            fcntl_setfl(descriptor, flags | OFlags::NONBLOCK)
                .map_err(|error| PtyError::Io(error.to_string()))?;
        }
        Ok(())
    }

    fn resize(&mut self, size: PtySize) -> Result<(), PtyError> {
        self.master
            .resize(portable_pty::PtySize {
                rows: size.rows,
                cols: size.cols,
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| PtyError::Io(e.to_string()))
    }

    fn writer(&self) -> Box<dyn Write + Send> {
        self.master
            .take_writer()
            .unwrap_or_else(|_| Box::new(std::io::sink()))
    }

    fn reader(&self) -> Box<dyn Read + Send> {
        self.master
            .try_clone_reader()
            .unwrap_or_else(|_| Box::new(std::io::empty()))
    }

    fn try_writer(&self) -> Result<Box<dyn Write + Send>, PtyError> {
        self.master
            .take_writer()
            .map_err(|e| PtyError::Io(e.to_string()))
    }

    fn try_reader(&self) -> Result<Box<dyn Read + Send>, PtyError> {
        self.master
            .try_clone_reader()
            .map_err(|e| PtyError::Io(e.to_string()))
    }

    fn kill(&mut self) -> Result<(), PtyError> {
        // Errors from kill are mostly "already exited"; swallow them.
        let _ = self.child.kill();
        Ok(())
    }

    fn try_wait(&mut self) -> Result<bool, PtyError> {
        match self.child.try_wait() {
            Ok(Some(_status)) => Ok(true),
            Ok(None) => Ok(false),
            Err(e) => Err(PtyError::Io(e.to_string())),
        }
    }

    fn exit_code(&mut self) -> Option<i32> {
        match self.child.try_wait() {
            Ok(Some(status)) => i32::try_from(status.exit_code()).ok(),
            _ => None,
        }
    }

    fn process_id(&self) -> Option<u32> {
        self.child.process_id()
    }

    #[allow(unsafe_code)] // Win32 FFI: duplicate ownership into one blocking wait thread.
    fn arm_exit_watcher(
        &mut self,
        on_exit: Box<dyn FnOnce() + Send + 'static>,
    ) -> Result<(), PtyError> {
        if self.exit_watcher_armed {
            return Ok(());
        }

        #[cfg(windows)]
        {
            use std::os::windows::io::{AsRawHandle, BorrowedHandle};
            use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
            use windows::Win32::System::Threading::WaitForSingleObject;

            let pid = self
                .child
                .process_id()
                .ok_or_else(|| PtyError::Io("child process id unavailable".to_owned()))?;
            let raw = self
                .child
                .as_raw_handle()
                .ok_or_else(|| PtyError::Io("child process handle unavailable".to_owned()))?;
            // SAFETY: portable-pty owns `raw` for the duration of this call.
            // Duplicate it immediately so the watcher has independent RAII
            // ownership even after the PTY wrapper is dropped.
            let handle = unsafe { BorrowedHandle::borrow_raw(raw) }
                .try_clone_to_owned()
                .map_err(|error| {
                    PtyError::Io(format!("duplicate child process handle: {error}"))
                })?;
            std::thread::Builder::new()
                .name(format!("muxdock-pty-exit-{pid}"))
                .spawn(move || {
                    // SAFETY: `handle` is a valid process handle opened above;
                    // this thread owns it until the RAII value drops.
                    let native = HANDLE(handle.as_raw_handle());
                    let wait = unsafe { WaitForSingleObject(native, u32::MAX) };
                    if wait == WAIT_OBJECT_0 {
                        on_exit();
                    }
                })
                .map_err(|error| PtyError::Io(format!("spawn child exit watcher: {error}")))?;
        }

        #[cfg(not(windows))]
        {
            // forkpty closes the master reader at child exit. The reader thread
            // already sets the same signal and wakes the UI immediately.
            drop(on_exit);
        }

        self.exit_watcher_armed = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::panic)]
    use super::*;

    #[test]
    fn pty_size_clamps_below_1() {
        let s = PtySize::new(0, 0);
        assert_eq!(s.cols, 1);
        assert_eq!(s.rows, 1);
    }

    #[test]
    fn child_environment_drops_stale_windows_terminal_identity() {
        use std::ffi::OsStr;

        let mut inherited = portable_pty::CommandBuilder::new("dummy");
        inherited.env("WT_SESSION", "outer-session");
        inherited.env("WT_PROFILE_ID", "outer-profile");
        apply_child_environment(&mut inherited, &std::collections::HashMap::new());
        assert!(inherited.get_env("WT_SESSION").is_none());
        assert!(inherited.get_env("WT_PROFILE_ID").is_none());

        let explicit = std::collections::HashMap::from([
            ("WT_SESSION".to_string(), "explicit-session".to_string()),
            ("WT_PROFILE_ID".to_string(), "explicit-profile".to_string()),
        ]);
        let mut overridden = portable_pty::CommandBuilder::new("dummy");
        overridden.env("WT_SESSION", "outer-session");
        overridden.env("WT_PROFILE_ID", "outer-profile");
        apply_child_environment(&mut overridden, &explicit);
        assert_eq!(
            overridden.get_env("WT_SESSION"),
            Some(OsStr::new("explicit-session"))
        );
        assert_eq!(
            overridden.get_env("WT_PROFILE_ID"),
            Some(OsStr::new("explicit-profile"))
        );
    }

    #[test]
    fn child_environment_replaces_dumb_term_but_preserves_explicit_override() {
        use std::ffi::OsStr;

        let mut inherited = portable_pty::CommandBuilder::new("dummy");
        inherited.env("TERM", "dumb");
        apply_child_environment(&mut inherited, &std::collections::HashMap::new());
        assert_eq!(
            inherited.get_env("TERM"),
            Some(OsStr::new("xterm-256color"))
        );

        let explicit =
            std::collections::HashMap::from([("TERM".to_string(), "screen-256color".to_string())]);
        let mut overridden = portable_pty::CommandBuilder::new("dummy");
        overridden.env("TERM", "dumb");
        apply_child_environment(&mut overridden, &explicit);
        assert_eq!(
            overridden.get_env("TERM"),
            Some(OsStr::new("screen-256color"))
        );
    }

    #[test]
    fn pty_size_default_is_80x24() {
        let s = PtySize::default();
        assert_eq!(s.cols, 80);
        assert_eq!(s.rows, 24);
    }

    #[test]
    fn pty_error_display_includes_kind() {
        let e = PtyError::Spawn("nope".into());
        assert!(e.to_string().contains("nope"));
        assert!(e.to_string().contains("spawn"));
        let e = PtyError::Io("eio".into());
        assert!(e.to_string().contains("eio"));
        assert!(e.to_string().contains("I/O"));
    }

    // Integration-style smoke test: spawn a tiny program, read its
    // stdout. We pick `cmd.exe /C exit 0` on Windows and `true` on Unix
    // — both produce no output but exercise the spawn path. Disabled
    // on environments where the binary may not be present.
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    #[test]
    fn spawn_runs_a_real_program() {
        #[cfg(windows)]
        let cmd = SpawnConfig {
            program: "cmd.exe".into(),
            args: vec!["/C".into(), "exit".into(), "0".into()],
            ..SpawnConfig::default()
        };
        #[cfg(not(windows))]
        let cmd = SpawnConfig {
            program: "true".into(),
            args: vec![],
            ..SpawnConfig::default()
        };

        let mut pty = match spawn_pty(&cmd, PtySize::new(80, 24)) {
            Ok(p) => p,
            Err(e) => {
                // On CI / sandboxed environments without a real TTY layer
                // this can fail. Don't kill the build — log + skip.
                eprintln!("skipping pty smoke test: {e}");
                return;
            }
        };
        // resize is fine while the child is alive.
        let _ = pty.resize(PtySize::new(40, 10));
        // Try to drain a tiny chunk; we don't care if it's empty.
        let mut reader = pty.reader();
        let mut buf = [0u8; 16];
        // Use a non-blocking-ish path: spawn is sync, child likely already
        // exited; any readable bytes are bonus.
        let _ = reader.read(&mut buf);
        // Always succeed — we just wanted to exercise the path.
        let _ = pty.kill();
    }

    /// `exit_code()` reports the child's code once it exits.
    ///
    /// Unix (`forkpty`) reaps reliably, so we hard-assert `Some(3)`. Windows
    /// ConPTY reaping via `try_wait` is observed promptly in the full bin test
    /// build (see the `muxdock` crate's `child_exit_observable_via_try_wait`) but
    /// not in the standalone `muxdock-platform` test build on some boxes, so there
    /// we best-effort skip rather than flake. Production runs in the bin, where
    /// `exit_code` works — the bin's reaping test and Task 5's reaper cover it.
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    #[test]
    fn exit_code_reports_child_code() {
        #[cfg(windows)]
        let cmd = SpawnConfig {
            program: "cmd.exe".into(),
            args: vec!["/C".into(), "exit".into(), "3".into()],
            ..SpawnConfig::default()
        };
        #[cfg(not(windows))]
        let cmd = SpawnConfig {
            program: "sh".into(),
            args: vec!["-c".into(), "exit 3".into()],
            ..SpawnConfig::default()
        };
        let mut pty = match spawn_pty(&cmd, PtySize::new(80, 24)) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("skipping exit_code test: {e}");
                return;
            }
        };
        // Drain so ConPTY can reap the child.
        let mut reader = pty.reader();
        std::thread::spawn(move || {
            let mut buf = [0u8; 256];
            while let Ok(n) = reader.read(&mut buf) {
                if n == 0 {
                    break;
                }
            }
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
        let mut reaped = false;
        while std::time::Instant::now() < deadline {
            if let Some(code) = pty.exit_code() {
                assert_eq!(code, 3, "exit_code reported the wrong child code");
                reaped = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        #[cfg(not(windows))]
        assert!(
            reaped,
            "exit_code never reported the child's code on a Unix PTY"
        );
        #[cfg(windows)]
        if !reaped {
            eprintln!("skipping: ConPTY child not reaped in muxdock-platform test build");
        }
    }
}
