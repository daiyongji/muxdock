//! Persistent remote shells for the periodic raw-`ssh` dock probes (ADR-0218).
//!
//! The fast SSH status tick used to start a new `ssh.exe` (plus its hidden
//! `conhost.exe`) for every probe: every `remote_status_secs` (4 s by default)
//! for every SSH agent pane, each paying a full SSH handshake. On Windows every
//! process start also costs kernel objects, and on some machines part of that is
//! never returned (measured 2026-11-10: ~2 File objects per process start, about
//! 3 GB of non-paged pool after five days of MuxDock polling).
//!
//! Instead, one `ssh` per host runs the user's shell reading commands from
//! stdin (`exec "${SHELL:-/bin/sh}" -s`). Each probe is written to it as
//!
//! ```sh
//! ( eval '<script>' ) </dev/null; printf '\n%s %s\n' '<marker>' "$?"
//! ```
//!
//! and the reply is read up to the marker line. The script runs in a subshell
//! with stdin from `/dev/null`, so it cannot change the shell's state or read
//! the next request, and a syntax error ends only the subshell. The marker
//! carries a per-shell random nonce and a sequence number, so transcript text
//! cannot end a reply early.
//!
//! Shells are checked out one request at a time, so concurrent probes to one
//! host use separate shells (at most [`MAX_SHELLS_PER_HOST`]). Shells idle for
//! longer than [`IDLE_TTL`] are closed. Closing MuxDock closes each shell's
//! stdin, so the remote shell and the local `ssh` exit on their own.

use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use crate::{arm_kill, configure_background_command};

/// Remote command that turns an `ssh` session into a persistent shell. The
/// user's login shell keeps the interpreter the one-shot `ssh host script`
/// used (`$SHELL -c script`), and the environment the outer shell set up (for
/// example `PATH` from `.bashrc`) is inherited.
pub const PERSISTENT_SHELL_COMMAND: &str = "exec \"${SHELL:-/bin/sh}\" -s";

/// A shell unused for this long is closed. Longer than the largest
/// `remote_status_secs` (120 s), so a slow tick still reuses its shell.
pub const IDLE_TTL: Duration = Duration::from_secs(180);

/// Upper bound on shells kept per host. A request that finds them all busy is
/// sent back to the caller's one-shot path.
pub const MAX_SHELLS_PER_HOST: usize = 3;

/// After a fresh shell fails in a way a one-shot `ssh` might not (the remote
/// shell rejected `-s`, a forced command, ...), the host uses one-shot `ssh`
/// for this long before a persistent shell is tried again.
pub const FALLBACK_COOLDOWN: Duration = Duration::from_secs(600);

const REAPER_PERIOD: Duration = Duration::from_secs(30);
const STDERR_KEEP_BYTES: usize = 8 * 1024;
const EXIT_WAIT: Duration = Duration::from_secs(2);
/// OpenSSH exits 255 when the connection or authentication fails.
const SSH_TRANSPORT_EXIT_CODE: i32 = 255;

/// The captured result of one script.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ShellOutput {
    /// The script's exit status, as `$?` of its subshell.
    pub exit_code: Option<i32>,
    pub stdout: Vec<u8>,
    /// Remote stderr seen while the script ran. The shell's stderr is a
    /// separate stream, so this is best effort and only meant for logs.
    pub stderr: Vec<u8>,
}

impl ShellOutput {
    #[must_use]
    pub fn success(&self) -> bool {
        self.exit_code == Some(0)
    }
}

/// How a pooled request ended.
#[derive(Debug)]
pub enum PooledRun {
    /// The script ran to completion; its own exit status is in the output.
    Done(ShellOutput),
    /// The pool cannot serve this host now: every shell is busy, or persistent
    /// shells are cooling down after one failed. Run the one-shot path.
    Fallback,
    /// `ssh` itself failed or the request timed out. A one-shot `ssh` would
    /// fail the same way, so the caller treats this as a failed probe.
    Failed(io::Error),
}

/// Run `script` on the host identified by `key` in a pooled persistent shell.
///
/// `spawn` builds the `ssh` command for a new shell; it must run
/// [`PERSISTENT_SHELL_COMMAND`] (or another shell reading stdin) on the
/// remote. The request is killed after `deadline`, as the one-shot path is.
#[must_use]
pub fn run_pooled(
    key: &str,
    spawn: impl Fn() -> Command,
    script: &str,
    deadline: Duration,
) -> PooledRun {
    POOL.run(key, spawn, script, deadline)
}

static POOL: LazyLock<Pool> = LazyLock::new(Pool::start);

#[derive(Default)]
struct HostState {
    idle: Vec<Shell>,
    /// Idle shells plus shells checked out by a running request.
    live: usize,
    fallback_until: Option<Instant>,
}

struct Pool {
    hosts: Mutex<HashMap<String, HostState>>,
}

enum Checkout {
    Reused(Shell),
    SpawnNew,
    Fallback,
}

impl Pool {
    fn start() -> Self {
        // The reaper only ever touches the static pool, so it can outlive any
        // caller; the thread is detached and ends with the process.
        let _ = thread::Builder::new()
            .name("remote-shell-reaper".into())
            .spawn(|| {
                loop {
                    thread::sleep(REAPER_PERIOD);
                    POOL.close_idle(Instant::now());
                }
            });
        Self {
            hosts: Mutex::new(HashMap::new()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<String, HostState>> {
        self.hosts.lock().unwrap_or_else(PoisonError::into_inner)
    }

    #[allow(clippy::significant_drop_tightening)] // `host` borrows the guard to the end.
    fn checkout(&self, key: &str, now: Instant) -> Checkout {
        let mut hosts = self.lock();
        let host = hosts.entry(key.to_owned()).or_default();
        if host.fallback_until.is_some_and(|until| now < until) {
            return Checkout::Fallback;
        }
        host.fallback_until = None;
        if let Some(shell) = host.idle.pop() {
            return Checkout::Reused(shell);
        }
        if host.live >= MAX_SHELLS_PER_HOST {
            return Checkout::Fallback;
        }
        host.live += 1;
        Checkout::SpawnNew
    }

    fn check_in(&self, key: &str, mut shell: Shell) {
        shell.last_used = Instant::now();
        self.lock()
            .entry(key.to_owned())
            .or_default()
            .idle
            .push(shell);
    }

    #[allow(clippy::significant_drop_tightening)] // `host` borrows the guard to the end.
    fn forget(&self, key: &str, fallback: bool) {
        let mut hosts = self.lock();
        let host = hosts.entry(key.to_owned()).or_default();
        host.live = host.live.saturating_sub(1);
        if fallback {
            host.fallback_until = Some(Instant::now() + FALLBACK_COOLDOWN);
        }
    }

    fn close_idle(&self, now: Instant) {
        let expired: Vec<Shell> = {
            let mut hosts = self.lock();
            let mut expired = Vec::new();
            for host in hosts.values_mut() {
                let (keep, old): (Vec<_>, Vec<_>) = std::mem::take(&mut host.idle)
                    .into_iter()
                    .partition(|shell| now.saturating_duration_since(shell.last_used) < IDLE_TTL);
                host.live = host.live.saturating_sub(old.len());
                host.idle = keep;
                expired.extend(old);
            }
            hosts.retain(|_, host| {
                host.live > 0 || host.fallback_until.is_some_and(|until| now < until)
            });
            expired
        };
        for shell in expired {
            shell.close();
        }
    }

    fn run(
        &self,
        key: &str,
        spawn: impl Fn() -> Command,
        script: &str,
        deadline: Duration,
    ) -> PooledRun {
        // A reused shell may have died while idle (network change, remote
        // reboot). That is found only when it is used, so retry once on a
        // fresh shell before reporting the host as failed.
        for _ in 0..2 {
            let (shell, fresh) = match self.checkout(key, Instant::now()) {
                Checkout::Fallback => return PooledRun::Fallback,
                Checkout::Reused(shell) => (shell, false),
                Checkout::SpawnNew => match Shell::spawn(spawn()) {
                    Ok(shell) => (shell, true),
                    Err(error) => {
                        self.forget(key, false);
                        return PooledRun::Failed(error);
                    }
                },
            };
            match shell.request(script, deadline) {
                Ok((shell, output)) => {
                    self.check_in(key, shell);
                    return PooledRun::Done(output);
                }
                Err(failure) => {
                    let verdict = classify_failure(fresh, &failure);
                    self.forget(key, verdict == FailureVerdict::FallBack);
                    match verdict {
                        FailureVerdict::RetryFresh => {}
                        FailureVerdict::FallBack => return PooledRun::Fallback,
                        FailureVerdict::Fail => return PooledRun::Failed(failure.error),
                    }
                }
            }
        }
        PooledRun::Failed(io::Error::other("persistent shell failed twice"))
    }
}

struct RequestFailure {
    error: io::Error,
    timed_out: bool,
    ssh_exit_code: Option<i32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FailureVerdict {
    /// A reused shell broke: try once more on a new one.
    RetryFresh,
    /// A fresh shell connected but could not serve requests: use one-shot.
    FallBack,
    /// Timeout or transport failure: a one-shot would fail as well.
    Fail,
}

fn classify_failure(fresh: bool, failure: &RequestFailure) -> FailureVerdict {
    if failure.timed_out {
        FailureVerdict::Fail
    } else if !fresh {
        FailureVerdict::RetryFresh
    } else if failure.ssh_exit_code == Some(SSH_TRANSPORT_EXIT_CODE) {
        FailureVerdict::Fail
    } else {
        FailureVerdict::FallBack
    }
}

struct Shell {
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
    stderr: Arc<Mutex<Vec<u8>>>,
    nonce: String,
    seq: u64,
    last_used: Instant,
}

impl Shell {
    fn spawn(mut command: Command) -> io::Result<Self> {
        let nonce = random_nonce()?;
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        configure_background_command(&mut command);
        let mut child = command.spawn()?;
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::other("persistent shell pipes were not created"));
        };
        let stderr_buffer = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&stderr_buffer);
        let spawned = thread::Builder::new()
            .name("remote-shell-stderr".into())
            .spawn(move || drain_stderr(stderr, &sink));
        if let Err(error) = spawned {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        Ok(Self {
            child,
            stdin,
            stdout,
            stderr: stderr_buffer,
            nonce,
            seq: 0,
            last_used: Instant::now(),
        })
    }

    fn request(
        mut self,
        script: &str,
        deadline: Duration,
    ) -> Result<(Self, ShellOutput), RequestFailure> {
        self.seq += 1;
        let marker = format!("__MUXDOCK_SHELL_END_{}_{}__", self.nonce, self.seq);
        lock_bytes(&self.stderr).clear();
        let started = Instant::now();
        let result = {
            let _kill = arm_kill(self.child.id(), deadline);
            self.stdin
                .write_all(wrap_request(script, &marker).as_bytes())
                .and_then(|()| self.stdin.flush())
                .and_then(|()| read_reply(&mut self.stdout, &marker))
        };
        match result {
            Ok((stdout, exit_code)) => {
                let stderr = std::mem::take(&mut *lock_bytes(&self.stderr));
                Ok((
                    self,
                    ShellOutput {
                        exit_code,
                        stdout,
                        stderr,
                    },
                ))
            }
            Err(error) => {
                let timed_out = started.elapsed() >= deadline;
                let ssh_exit_code = self.finish();
                Err(RequestFailure {
                    error,
                    timed_out,
                    ssh_exit_code,
                })
            }
        }
    }

    /// End the shell: EOF on stdin lets the remote shell and `ssh` exit; a
    /// child still running after [`EXIT_WAIT`] is killed. Returns `ssh`'s exit
    /// code when it ended on its own.
    fn finish(self) -> Option<i32> {
        let Self {
            mut child, stdin, ..
        } = self;
        drop(stdin);
        let started = Instant::now();
        loop {
            match child.try_wait() {
                Ok(Some(status)) => return status.code(),
                Ok(None) if started.elapsed() < EXIT_WAIT => {
                    thread::sleep(Duration::from_millis(20));
                }
                Ok(None) | Err(_) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
            }
        }
    }

    fn close(self) {
        let _ = self.finish();
    }
}

fn lock_bytes(buffer: &Mutex<Vec<u8>>) -> MutexGuard<'_, Vec<u8>> {
    buffer.lock().unwrap_or_else(PoisonError::into_inner)
}

fn drain_stderr(mut stderr: impl Read, sink: &Mutex<Vec<u8>>) {
    let mut chunk = [0_u8; 4096];
    loop {
        match stderr.read(&mut chunk) {
            Ok(0) | Err(_) => return,
            Ok(read) => {
                let mut buffer = lock_bytes(sink);
                buffer.extend_from_slice(&chunk[..read]);
                if buffer.len() > STDERR_KEEP_BYTES {
                    let excess = buffer.len() - STDERR_KEEP_BYTES;
                    buffer.drain(..excess);
                }
            }
        }
    }
}

fn random_nonce() -> io::Result<String> {
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).map_err(io::Error::other)?;
    Ok(bytes
        .iter()
        .fold(String::with_capacity(32), |mut hex, byte| {
            use std::fmt::Write as _;
            let _ = write!(hex, "{byte:02x}");
            hex
        }))
}

/// Quote `text` as one single-quoted POSIX shell word.
fn single_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

/// The line written to the shell for one script.
fn wrap_request(script: &str, marker: &str) -> String {
    format!(
        "( eval {} ) </dev/null; printf '\\n%s %s\\n' '{marker}' \"$?\"\n",
        single_quote(script)
    )
}

/// Read until the marker line and split it into the script's stdout and exit
/// code. `printf` puts a newline before the marker, which is not part of the
/// script's output.
fn read_reply(stdout: &mut impl Read, marker: &str) -> io::Result<(Vec<u8>, Option<i32>)> {
    let needle = format!("\n{marker} ");
    let mut buffer = Vec::new();
    let mut chunk = vec![0_u8; 64 * 1024];
    loop {
        if let Some(reply) = parse_reply(&buffer, needle.as_bytes()) {
            return Ok(reply);
        }
        let read = stdout.read(&mut chunk)?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "persistent shell closed before the reply ended",
            ));
        }
        buffer.extend_from_slice(&chunk[..read]);
    }
}

fn parse_reply(buffer: &[u8], needle: &[u8]) -> Option<(Vec<u8>, Option<i32>)> {
    let start = find(buffer, needle)?;
    let code_start = start + needle.len();
    let code_len = buffer[code_start..]
        .iter()
        .position(|&byte| byte == b'\n')?;
    let code = std::str::from_utf8(&buffer[code_start..code_start + code_len])
        .ok()
        .and_then(|text| text.trim().parse::<i32>().ok());
    Some((buffer[..start].to_vec(), code))
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
    use super::*;

    #[test]
    fn single_quote_survives_embedded_quotes() {
        assert_eq!(single_quote("a'b"), "'a'\\''b'");
        assert_eq!(single_quote(""), "''");
    }

    #[test]
    fn request_runs_the_script_in_a_subshell_without_the_channel_stdin() {
        let line = wrap_request("echo 'hi'", "M");
        assert_eq!(
            line,
            "( eval 'echo '\\''hi'\\''' ) </dev/null; printf '\\n%s %s\\n' 'M' \"$?\"\n"
        );
    }

    #[test]
    fn reply_splits_output_and_exit_code() {
        let reply = parse_reply(b"line one\nline two\n\nEND 3\n", b"\nEND ").unwrap();
        assert_eq!(reply, (b"line one\nline two\n".to_vec(), Some(3)));
    }

    #[test]
    fn reply_without_trailing_newline_keeps_output_exact() {
        let reply = parse_reply(b"no newline\nEND 0\n", b"\nEND ").unwrap();
        assert_eq!(reply, (b"no newline".to_vec(), Some(0)));
    }

    #[test]
    fn reply_waits_for_the_whole_marker_line() {
        assert!(parse_reply(b"out\nEND 0", b"\nEND ").is_none());
        assert!(parse_reply(b"out\nEN", b"\nEND ").is_none());
    }

    #[test]
    fn read_reply_reports_eof_before_the_marker() {
        let mut stream: &[u8] = b"partial output";
        let error = read_reply(&mut stream, "END").unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
    }

    #[test]
    fn failure_classification_separates_transport_from_unsupported_shells() {
        let failure = |timed_out, ssh_exit_code| RequestFailure {
            error: io::Error::other("x"),
            timed_out,
            ssh_exit_code,
        };
        assert_eq!(
            classify_failure(true, &failure(true, None)),
            FailureVerdict::Fail
        );
        assert_eq!(
            classify_failure(false, &failure(true, None)),
            FailureVerdict::Fail
        );
        assert_eq!(
            classify_failure(false, &failure(false, Some(255))),
            FailureVerdict::RetryFresh
        );
        assert_eq!(
            classify_failure(true, &failure(false, Some(255))),
            FailureVerdict::Fail
        );
        assert_eq!(
            classify_failure(true, &failure(false, Some(127))),
            FailureVerdict::FallBack
        );
    }

    #[test]
    fn nonce_is_128_bits_of_hex() {
        let nonce = random_nonce().unwrap();
        assert_eq!(nonce.len(), 32);
        assert!(nonce.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(nonce, random_nonce().unwrap());
    }

    /// A local POSIX shell standing in for `ssh host 'exec $SHELL -s'`.
    fn local_shell() -> Option<Command> {
        let candidates: &[&str] = if cfg!(windows) {
            &[
                r"C:\Program Files\Git\usr\bin\sh.exe",
                r"C:\Program Files\Git\bin\sh.exe",
            ]
        } else {
            &["/bin/sh"]
        };
        let path = candidates
            .iter()
            .find(|path| std::path::Path::new(path).exists())?;
        let mut command = Command::new(path);
        command.arg("-s");
        Some(command)
    }

    #[test]
    fn one_shell_serves_many_requests_in_order() {
        let Some(command) = local_shell() else {
            eprintln!("skipped: no local POSIX sh");
            return;
        };
        let shell = Shell::spawn(command).unwrap();
        let pid = shell.child.id();
        let (shell, first) = shell
            .request("echo first; echo err >&2", Duration::from_secs(20))
            .unwrap_or_else(|failure| panic!("first request failed: {}", failure.error));
        assert_eq!(first.stdout, b"first\n");
        assert!(first.success());
        let (shell, second) = shell
            .request("printf 'it'\\''s'; exit 7", Duration::from_secs(20))
            .unwrap_or_else(|failure| panic!("second request failed: {}", failure.error));
        assert_eq!(second.stdout, b"it's");
        assert_eq!(second.exit_code, Some(7));
        // `exit` ended only the subshell, and a syntax error does the same.
        let (shell, third) = shell
            .request("if then fi", Duration::from_secs(20))
            .unwrap_or_else(|failure| panic!("third request failed: {}", failure.error));
        assert!(!third.success());
        let (shell, fourth) = shell
            .request("cat; echo after-cat", Duration::from_secs(20))
            .unwrap_or_else(|failure| panic!("fourth request failed: {}", failure.error));
        assert_eq!(fourth.stdout, b"after-cat\n", "cat must read /dev/null");
        assert_eq!(shell.child.id(), pid, "every request used the same process");
        shell.close();
    }

    #[test]
    fn pool_reuses_the_idle_shell_for_a_host() {
        let Some(command) = local_shell() else {
            eprintln!("skipped: no local POSIX sh");
            return;
        };
        let program = command.get_program().to_owned();
        let spawn = || {
            let mut command = Command::new(&program);
            command.arg("-s");
            command
        };
        let pool = Pool {
            hosts: Mutex::new(HashMap::new()),
        };
        let deadline = Duration::from_secs(20);
        let PooledRun::Done(first) = pool.run("h", spawn, "echo $$", deadline) else {
            panic!("first pooled request failed");
        };
        let PooledRun::Done(second) = pool.run("h", spawn, "echo $$", deadline) else {
            panic!("second pooled request failed");
        };
        // `$$` in a subshell is still the shell's own pid.
        assert_eq!(first.stdout, second.stdout);
        assert_eq!(pool.lock()["h"].live, 1);
        pool.close_idle(Instant::now() + IDLE_TTL);
        assert!(!pool.lock().contains_key("h"));
    }

    /// Live check against a real host:
    /// `MUXDOCK_TEST_SSH_HOST=user@host cargo test -p muxdock-platform
    /// live_ssh_host -- --ignored`.
    #[test]
    #[ignore = "needs MUXDOCK_TEST_SSH_HOST and key-based ssh access"]
    fn live_ssh_host_serves_requests_on_one_connection() {
        let Ok(host) = std::env::var("MUXDOCK_TEST_SSH_HOST") else {
            eprintln!("skipped: MUXDOCK_TEST_SSH_HOST is not set");
            return;
        };
        let mut command = Command::new(crate::system_ssh_path());
        command.args(["-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "--"]);
        command.arg(&host).arg(PERSISTENT_SHELL_COMMAND);
        let shell = Shell::spawn(command).unwrap();
        let pid = shell.child.id();
        let deadline = Duration::from_secs(20);
        let script = "echo \"$$ $(hostname)\"; git --version >/dev/null 2>&1; echo ok";
        let (shell, first) = shell
            .request(script, deadline)
            .unwrap_or_else(|failure| panic!("first request failed: {}", failure.error));
        let (shell, second) = shell
            .request(script, deadline)
            .unwrap_or_else(|failure| panic!("second request failed: {}", failure.error));
        assert!(first.success() && second.success());
        assert_eq!(
            first.stdout, second.stdout,
            "the same remote shell answered"
        );
        assert!(String::from_utf8_lossy(&first.stdout).ends_with("ok\n"));
        assert_eq!(shell.child.id(), pid);
        shell.close();
    }

    #[test]
    fn a_shell_that_cannot_serve_requests_falls_back() {
        let Some(command) = local_shell() else {
            eprintln!("skipped: no local POSIX sh");
            return;
        };
        let program = command.get_program().to_owned();
        // `-c true` exits at once without reading stdin: like a remote forced
        // command or a shell that rejects `-s`.
        let spawn = || {
            let mut command = Command::new(&program);
            command.args(["-c", "true"]);
            command
        };
        let pool = Pool {
            hosts: Mutex::new(HashMap::new()),
        };
        let run = pool.run("h", spawn, "echo hi", Duration::from_secs(20));
        assert!(matches!(run, PooledRun::Fallback), "{run:?}");
        let run = pool.run("h", spawn, "echo hi", Duration::from_secs(20));
        assert!(
            matches!(run, PooledRun::Fallback),
            "cooldown keeps the one-shot path: {run:?}"
        );
        assert_eq!(pool.lock()["h"].live, 0);
    }
}
