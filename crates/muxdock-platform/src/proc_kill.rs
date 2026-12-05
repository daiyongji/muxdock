//! Bound a blocking child-process read with a kill-after-deadline watchdog.
//!
//! Periodic SSH probes (the dock helper RPC, the raw-`ssh` status/git/search
//! ticks) do blocking reads on a child's stdout. When the SSH transport stays
//! healthy but the remote side wedges, the read blocks forever — leaking the
//! `ssh.exe` and (on app exit) deadlocking the tokio runtime Drop that joins
//! the stuck `spawn_blocking` thread. `arm_kill` kills the child by pid after a
//! deadline, EOF-ing the read so the call returns and the thread unwinds.

use std::process::{Command, Output, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

/// Configure a captured/background child so Windows does not create a visible
/// console window for it. This is a no-op on other platforms.
///
/// GUI-subsystem builds have no parent console to inherit. Without
/// `CREATE_NO_WINDOW`, every periodic `ssh.exe`, `git.exe`, or `wsl.exe`
/// invocation can briefly create its own console window.
pub fn configure_background_command(cmd: &mut Command) {
    configure_background_command_platform(cmd);
}

#[cfg(windows)]
fn configure_background_command_platform(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn configure_background_command_platform(_cmd: &mut Command) {}

/// Configure a captured background child to run with no console at all. This
/// is a no-op on other platforms.
///
/// `CREATE_NO_WINDOW` still starts a hidden `conhost.exe` for every child, so
/// each poll costs two process starts. `DETACHED_PROCESS` starts none. Use it
/// only for programs that never need a console and that start their own
/// children without one: Git for Windows does exactly that when it has no
/// console (it passes `DETACHED_PROCESS` itself). Do not use it for `ssh`,
/// whose `ProxyCommand` children may open a visible console (ADR-0218).
pub fn configure_detached_command(cmd: &mut Command) {
    configure_detached_command_platform(cmd);
}

#[cfg(windows)]
fn configure_detached_command_platform(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    cmd.creation_flags(DETACHED_PROCESS);
}

#[cfg(not(windows))]
fn configure_detached_command_platform(_cmd: &mut Command) {}

/// Force-terminate a process by OS pid. Best-effort; failures are ignored
/// (the process may already be gone, or be unkillable — nothing we can do).
#[cfg(windows)]
pub fn kill_pid(pid: u32) {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_TERMINATE, TerminateProcess};
    #[allow(unsafe_code)] // Win32 FFI: force-terminate a wedged child by pid.
    unsafe {
        if let Ok(handle) = OpenProcess(PROCESS_TERMINATE, false, pid) {
            let _ = TerminateProcess(handle, 1);
            let _ = CloseHandle(handle);
        }
    }
}

/// Unix (macOS Tier-1, Linux dev): SIGKILL via the system `kill`. muxdock-platform
/// carries no `libc`/`nix` dependency, so shell out.
#[cfg(not(windows))]
pub fn kill_pid(pid: u32) {
    let _ = Command::new("kill").arg("-9").arg(pid.to_string()).status();
}

/// Force-terminate a process and every process it started (UI test
/// instances: MuxDock and its terminals). Best-effort, like [`kill_pid`].
pub fn kill_process_tree(pid: u32) {
    kill_process_tree_platform(pid);
}

#[cfg(windows)]
fn kill_process_tree_platform(pid: u32) {
    let mut cmd = Command::new("taskkill");
    cmd.args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    configure_background_command(&mut cmd);
    let _ = cmd.status();
}

#[cfg(not(windows))]
fn kill_process_tree_platform(pid: u32) {
    let _ = Command::new("pkill")
        .args(["-9", "-P", &pid.to_string()])
        .status();
    kill_pid(pid);
}

/// Disarms the kill watchdog on drop. Bind it to a named variable that lives
/// across the blocking call (`let _kill = arm_kill(..)`); `let _ = arm_kill(..)`
/// disarms immediately and is useless.
pub struct KillGuard {
    tx: Option<mpsc::Sender<()>>,
    handle: Option<JoinHandle<()>>,
}

impl Drop for KillGuard {
    fn drop(&mut self) {
        // Drop the sender FIRST so the watchdog's recv_timeout returns
        // Disconnected and the thread exits, THEN join (joining before the
        // disconnect would block until the deadline).
        self.tx.take();
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

/// Spawn a watchdog that kills `pid` if the returned guard is not dropped
/// within `deadline`.
#[must_use]
pub fn arm_kill(pid: u32, deadline: Duration) -> KillGuard {
    let (tx, rx) = mpsc::channel::<()>();
    let handle = thread::spawn(move || {
        if rx.recv_timeout(deadline) == Err(RecvTimeoutError::Timeout) {
            kill_pid(pid);
        }
        // Disconnected (guard dropped) or a message → completed in time, no kill.
    });
    KillGuard {
        tx: Some(tx),
        handle: Some(handle),
    }
}

/// `Command::output()` with a deadline: if the child runs longer than
/// `deadline` it is killed (EOF-ing its piped stdout/stderr) and the partial
/// output is returned with the killed (non-success) status.
///
/// # Errors
/// Propagates spawn / IO errors from the underlying command.
pub fn output_with_deadline(mut cmd: Command, deadline: Duration) -> std::io::Result<Output> {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    configure_background_command(&mut cmd);
    let child = cmd.spawn()?;
    let _kill = arm_kill(child.id(), deadline);
    child.wait_with_output()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use std::time::Instant;

    /// A child that sleeps ~`secs` seconds, cross-platform. MUST be a *direct*
    /// binary (no `cmd /C` / `sh -c` wrapper): the watchdog kills `child.id()`,
    /// and a shell wrapper's grandchild would inherit the stdout pipe and keep
    /// it open after the shell dies — the read would never EOF and the test
    /// would hang. `ping`/`sleep` as the direct child own the pipe themselves.
    fn sleeper(secs: u32) -> Command {
        #[cfg(windows)]
        {
            // `ping -n N 127.0.0.1` waits ~(N-1)s between pings; +1 to cover `secs`.
            let mut c = Command::new("ping");
            c.args(["-n", &(secs + 1).to_string(), "127.0.0.1"]);
            c
        }
        #[cfg(not(windows))]
        {
            let mut c = Command::new("sleep");
            c.arg(secs.to_string());
            c
        }
    }

    /// A fast command that prints `hi` and exits on its own (never killed, so a
    /// `cmd /C` wrapper is fine here — no grandchild-pipe concern).
    fn echoer() -> Command {
        #[cfg(windows)]
        {
            let mut c = Command::new("cmd");
            c.args(["/C", "echo hi"]);
            c
        }
        #[cfg(not(windows))]
        {
            let mut c = Command::new("echo");
            c.arg("hi");
            c
        }
    }

    #[test]
    fn output_with_deadline_kills_a_slow_command() {
        let start = Instant::now();
        let out = output_with_deadline(sleeper(30), Duration::from_secs(1)).unwrap();
        let elapsed = start.elapsed();
        assert!(
            elapsed >= Duration::from_millis(800),
            "slow command should be killed at the ~1s deadline, not return early ({elapsed:?})"
        );
        assert!(
            elapsed < Duration::from_secs(8),
            "slow command should be killed near the deadline, took {elapsed:?}"
        );
        assert!(
            !out.status.success(),
            "a killed command must not report success"
        );
    }

    #[test]
    fn output_with_deadline_returns_fast_command_output() {
        let out = output_with_deadline(echoer(), Duration::from_secs(30)).unwrap();
        assert!(out.status.success());
        assert!(String::from_utf8_lossy(&out.stdout).contains("hi"));
    }
}
