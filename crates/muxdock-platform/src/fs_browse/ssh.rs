//! SSH/SFTP backend for `DirSource`.
//!
//! The SFTP session runs over the system OpenSSH client first
//! (`ssh -s <destination> sftp`, as `sftp` itself does), so folder browsing
//! logs in the way the terminal session does: `~/.ssh/config` with `Host *`,
//! `Match`, `IdentityFile` and `ProxyJump`, ssh-agent, and `known_hosts`
//! (ADR-0284). `BatchMode` keeps it from prompting.
//!
//! When OpenSSH cannot log in without a prompt, does not know the host key
//! yet, or is missing, the built-in russh client takes over:
//!
//! 1. Try `~/.ssh/id_ed25519`, `id_rsa`, `id_ecdsa` if they exist. An RSA
//!    key signs with the `rsa-sha2-*` hash the server lists, not SHA-1.
//! 2. If a password was supplied, try `userauth_password`.
//! 3. Otherwise return `AuthRequired` so the UI can prompt.
//!
//! A typed password goes straight to the built-in client: OpenSSH already
//! failed without one.
//!
//! A Tokio runtime drives the async work from the synchronous
//! `DirSource::list` call.

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use muxdock_core::ssh_config::HostAlias;
use russh::client::{self, AuthResult, Handle};
use russh::keys::{self, PrivateKeyWithHashAlg};
use russh_sftp::client::SftpSession;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, ChildStderr};
use tokio::runtime::Runtime;

use super::{BrowseError, DirEntry, DirSource};

/// How long OpenSSH gets to connect, log in and start SFTP.
const OPENSSH_DEADLINE: Duration = Duration::from_secs(30);
/// Reply timeout for the SFTP init request over OpenSSH. It is written before
/// the login finishes, so it must outlast `OPENSSH_DEADLINE`.
const OPENSSH_INIT_TIMEOUT_SECS: u64 = 40;
/// Reply timeout for later SFTP requests (russh-sftp's default).
const SFTP_REQUEST_TIMEOUT_SECS: u64 = 10;
/// The most OpenSSH stderr kept to explain a failure.
const STDERR_LIMIT: usize = 16 * 1024;

/// Where an SFTP browse session connects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshTarget {
    /// System OpenSSH's destination: a `~/.ssh/config` alias or a typed host.
    destination: String,
    /// `-l` for OpenSSH: only a user typed for a manual host.
    openssh_user: Option<String>,
    /// `-p` for OpenSSH: only a port given in MuxDock.
    openssh_port: Option<u16>,
    /// The built-in client's host, user (empty: the local username) and
    /// port, resolved by MuxDock's own `~/.ssh/config` reader.
    host: String,
    user: String,
    port: u16,
}

impl SshTarget {
    /// A `~/.ssh/config` alias. OpenSSH resolves the alias itself; `entry`,
    /// MuxDock's reading of its `Host` block, gives the built-in client its
    /// host, user and port. `port` overrides the config's port for both.
    #[must_use]
    pub fn from_alias(alias: &str, port: Option<u16>, entry: Option<&HostAlias>) -> Self {
        let port = port.filter(|port| *port != 0);
        Self {
            destination: alias.to_string(),
            openssh_user: None,
            openssh_port: port,
            host: entry
                .and_then(|entry| entry.host.clone())
                .unwrap_or_else(|| alias.to_string()),
            user: entry
                .and_then(|entry| entry.user.clone())
                .unwrap_or_default(),
            port: port
                .or_else(|| entry.and_then(|entry| entry.port))
                .unwrap_or(22),
        }
    }

    /// A typed host. A blank `user` or no `port` leaves them to OpenSSH's
    /// config and defaults; the built-in client then uses the local username
    /// and port 22.
    #[must_use]
    pub fn manual(host: &str, user: &str, port: Option<u16>) -> Self {
        let host = host.trim();
        let user = user.trim();
        let port = port.filter(|port| *port != 0);
        Self {
            destination: host.to_string(),
            openssh_user: (!user.is_empty()).then(|| user.to_string()),
            openssh_port: port,
            host: host.to_string(),
            user: user.to_string(),
            port: port.unwrap_or(22),
        }
    }
}

pub struct SshDirSource {
    target: SshTarget,
    password: Option<String>,
    state: Option<Connection>,
}

/// An open SFTP session and what carries it. Fields drop in order: the
/// session, its transport, then the runtime that drives both.
struct Connection {
    sftp: SftpSession,
    _transport: Transport,
    rt: Runtime,
}

/// Kept alive for as long as the session.
enum Transport {
    /// `ssh -s … sftp`, killed when dropped.
    OpenSsh {
        _child: Child,
    },
    Builtin {
        _handle: Handle<ClientHandler>,
    },
}

impl SshDirSource {
    #[must_use]
    pub fn new(target: SshTarget, password: Option<String>) -> Self {
        Self {
            target,
            password,
            state: None,
        }
    }

    fn ensure_state(&mut self) -> Result<(&Runtime, &SftpSession), BrowseError> {
        if self.state.is_none() {
            let rt = Runtime::new().map_err(|e| BrowseError::Io(e.to_string()))?;
            let password = self.password.take();
            let opened = rt.block_on(open_sftp(&self.target, password.as_deref()));
            if let Some(p) = password {
                zeroize_string(p);
            }
            let (sftp, transport) = opened?;
            self.state = Some(Connection {
                sftp,
                _transport: transport,
                rt,
            });
        }
        let connection = self.state.as_ref().unwrap_or_else(|| unreachable!());
        Ok((&connection.rt, &connection.sftp))
    }
}

/// System OpenSSH first, unless the user typed a password; the built-in
/// client when OpenSSH's failure is one it can get past.
async fn open_sftp(
    target: &SshTarget,
    password: Option<&str>,
) -> Result<(SftpSession, Transport), BrowseError> {
    if password.is_none() {
        match open_sftp_over(openssh_command(target), OPENSSH_DEADLINE).await {
            Ok((sftp, child)) => return Ok((sftp, Transport::OpenSsh { _child: child })),
            Err(failure) => {
                if let OpenSshVerdict::Report(error) = failure.verdict() {
                    return Err(error);
                }
            }
        }
    }
    let (handle, sftp) = connect_and_open_sftp(target, password).await?;
    Ok((sftp, Transport::Builtin { _handle: handle }))
}

/// Arguments for `ssh -s <destination> sftp`. `-T -x -a` and
/// `ClearAllForwardings` keep a config's TTY, X11, agent and port forwarding
/// off this extra connection, as `sftp` does; `BatchMode` makes OpenSSH fail
/// instead of prompting.
fn openssh_args(target: &SshTarget) -> Vec<String> {
    let mut args: Vec<String> = [
        "-T",
        "-x",
        "-a",
        "-o",
        "ClearAllForwardings=yes",
        "-o",
        "BatchMode=yes",
        "-o",
        "ConnectTimeout=10",
    ]
    .into_iter()
    .map(String::from)
    .collect();
    args.extend(crate::connection_sharing_args());
    if let Some(user) = &target.openssh_user {
        args.extend(["-l".to_string(), user.clone()]);
    }
    if let Some(port) = target.openssh_port {
        args.extend(["-p".to_string(), port.to_string()]);
    }
    // End option parsing before the config- or user-derived destination.
    args.extend([
        "-s".to_string(),
        "--".to_string(),
        target.destination.clone(),
        "sftp".to_string(),
    ]);
    args
}

fn openssh_command(target: &SshTarget) -> std::process::Command {
    let mut command = std::process::Command::new(crate::system_ssh_path());
    command.args(openssh_args(target));
    command
}

/// Why OpenSSH did not start an SFTP session.
#[derive(Debug, Default)]
struct OpenSshFailure {
    /// `ssh` could not be started.
    spawn_error: Option<String>,
    /// The SFTP handshake's own error, if it got that far.
    sftp_error: Option<String>,
    stderr: String,
    /// Still running at the deadline.
    timed_out: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum OpenSshVerdict {
    /// Let the built-in client try; it can ask for a password.
    Fallback,
    Report(BrowseError),
}

/// OpenSSH's messages for a host it cannot reach.
const UNREACHABLE_MARKERS: [&str; 7] = [
    "could not resolve hostname",
    "connection refused",
    "connection timed out",
    "operation timed out",
    "no route to host",
    "network is unreachable",
    "host is unreachable",
];

impl OpenSshFailure {
    fn verdict(&self) -> OpenSshVerdict {
        if self.spawn_error.is_some() {
            return OpenSshVerdict::Fallback;
        }
        let stderr = self.stderr.to_ascii_lowercase();
        // A changed key can mean someone is in the middle: never fall back to
        // the built-in client, which does not check host keys.
        if stderr.contains("identification has changed")
            || stderr.contains("has changed and you have requested strict checking")
        {
            return OpenSshVerdict::Report(BrowseError::Io(
                "The host key has changed, so ssh refused to connect. Check ~/.ssh/known_hosts."
                    .into(),
            ));
        }
        // A login that needs a password, or a host OpenSSH has no key for yet:
        // the built-in client asks for the password and, as before ADR-0284,
        // accepts the host key.
        if stderr.contains("permission denied")
            || stderr.contains("too many authentication failures")
            || stderr.contains("host key verification failed")
        {
            return OpenSshVerdict::Fallback;
        }
        let detail = self
            .stderr
            .lines()
            .map(str::trim)
            .rfind(|line| !line.is_empty())
            .map(str::to_string);
        if self.timed_out {
            return OpenSshVerdict::Report(BrowseError::HostUnreachable(detail.unwrap_or_else(
                || {
                    format!(
                        "ssh did not connect within {} s",
                        OPENSSH_DEADLINE.as_secs()
                    )
                },
            )));
        }
        if UNREACHABLE_MARKERS
            .iter()
            .any(|marker| stderr.contains(marker))
        {
            return OpenSshVerdict::Report(BrowseError::HostUnreachable(
                detail.unwrap_or_default(),
            ));
        }
        OpenSshVerdict::Report(BrowseError::Io(
            detail
                .or_else(|| self.sftp_error.clone())
                .unwrap_or_else(|| "ssh exited before the SFTP session started".into()),
        ))
    }
}

enum Started {
    Sftp(Result<SftpSession, russh_sftp::client::error::Error>),
    Exited,
    TimedOut,
}

/// Start `command` and run SFTP over its stdin and stdout. Fails as soon as
/// the process exits, so a refused login does not wait out `deadline`.
async fn open_sftp_over(
    command: std::process::Command,
    deadline: Duration,
) -> Result<(SftpSession, Child), OpenSshFailure> {
    let mut command = command;
    crate::configure_background_command(&mut command);
    let mut command = tokio::process::Command::from(command);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let spawn_failure = |error: String| OpenSshFailure {
        spawn_error: Some(error),
        ..OpenSshFailure::default()
    };
    let mut child = command.spawn().map_err(|e| spawn_failure(e.to_string()))?;
    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        return Err(spawn_failure("ssh pipes were not created".into()));
    };
    let stderr_text = Arc::new(Mutex::new(Vec::new()));
    let drain = tokio::spawn(drain_stderr(stderr, Arc::clone(&stderr_text)));

    let config = russh_sftp::client::Config {
        request_timeout_secs: OPENSSH_INIT_TIMEOUT_SECS,
        ..russh_sftp::client::Config::default()
    };
    let started = tokio::select! {
        biased;
        sftp = SftpSession::new_with_config(tokio::io::join(stdout, stdin), config) => {
            Started::Sftp(sftp)
        }
        _ = child.wait() => Started::Exited,
        () = tokio::time::sleep(deadline) => Started::TimedOut,
    };
    let timed_out = matches!(started, Started::TimedOut);
    let sftp_error = match started {
        Started::Sftp(Ok(sftp)) => {
            sftp.set_timeout(SFTP_REQUEST_TIMEOUT_SECS);
            return Ok((sftp, child));
        }
        Started::Sftp(Err(error)) => Some(error.to_string()),
        Started::Exited | Started::TimedOut => None,
    };
    let _ = child.start_kill();
    let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
    // A `ProxyCommand` child can keep stderr open after ssh is gone.
    let _ = tokio::time::timeout(Duration::from_millis(500), drain).await;
    let stderr =
        String::from_utf8_lossy(&stderr_text.lock().unwrap_or_else(PoisonError::into_inner))
            .into_owned();
    Err(OpenSshFailure {
        spawn_error: None,
        sftp_error,
        stderr,
        timed_out,
    })
}

/// Keep the first `STDERR_LIMIT` bytes of OpenSSH's stderr and read the rest
/// away, so ssh never blocks on a full pipe.
async fn drain_stderr(mut stderr: ChildStderr, sink: Arc<Mutex<Vec<u8>>>) {
    let mut chunk = [0_u8; 4096];
    while let Ok(read) = stderr.read(&mut chunk).await {
        if read == 0 {
            break;
        }
        let mut kept = sink.lock().unwrap_or_else(PoisonError::into_inner);
        let room = STDERR_LIMIT.saturating_sub(kept.len());
        kept.extend_from_slice(&chunk[..read.min(room)]);
    }
}

async fn connect_and_open_sftp(
    target: &SshTarget,
    password: Option<&str>,
) -> Result<(Handle<ClientHandler>, SftpSession), BrowseError> {
    let handle = connect_and_auth(target, password).await?;

    let channel = handle
        .channel_open_session()
        .await
        .map_err(|e| BrowseError::Io(e.to_string()))?;
    channel
        .request_subsystem(true, "sftp")
        .await
        .map_err(|e| BrowseError::Io(e.to_string()))?;
    let sftp = SftpSession::new(channel.into_stream())
        .await
        .map_err(|e| BrowseError::Io(e.to_string()))?;

    Ok((handle, sftp))
}

async fn connect_and_auth(
    target: &SshTarget,
    password: Option<&str>,
) -> Result<Handle<ClientHandler>, BrowseError> {
    let port = if target.port == 0 { 22 } else { target.port };
    let addr = format!("{}:{}", target.host, port);

    let config = Arc::new(client::Config {
        inactivity_timeout: Some(std::time::Duration::from_secs(30)),
        ..<_>::default()
    });

    let mut handle = client::connect(config, addr.as_str(), ClientHandler)
        .await
        .map_err(|e| BrowseError::HostUnreachable(e.to_string()))?;

    let user = if target.user.trim().is_empty() {
        current_username().unwrap_or_default()
    } else {
        target.user.clone()
    };

    authenticate(&mut handle, &user, &default_key_paths(), password).await?;
    Ok(handle)
}

/// The keys OpenSSH tries when the config names none, in the order tried.
fn default_key_paths() -> Vec<PathBuf> {
    dirs::home_dir().map_or_else(Vec::new, |home| {
        ["id_ed25519", "id_rsa", "id_ecdsa"]
            .into_iter()
            .map(|name| home.join(".ssh").join(name))
            .collect()
    })
}

/// Try each key file that exists and loads without a passphrase, then the
/// password if one was supplied.
async fn authenticate(
    handle: &mut Handle<ClientHandler>,
    user: &str,
    key_paths: &[PathBuf],
    password: Option<&str>,
) -> Result<(), BrowseError> {
    // 1. Key files — russh uses pure-Rust crypto, Ed25519 works without OpenSSL.
    for path in key_paths {
        if !path.exists() {
            continue;
        }
        let Ok(key) = keys::load_secret_key(path, None) else {
            continue;
        };
        // `PrivateKeyWithHashAlg` reads a `None` hash on an RSA key as legacy
        // `ssh-rsa` (SHA-1), which OpenSSH 8.8+ refuses by default: a key that
        // `ssh` used without a prompt failed here and the browser asked for a
        // password. Sign with the strongest `rsa-sha2-*` the server lists in
        // `server-sig-algs` (RFC 8332). Keep `ssh-rsa` only for a server that
        // lists no `rsa-sha2-*` or sends no list, as OpenSSH does.
        let hash_alg = if key.algorithm().is_rsa() {
            handle
                .best_supported_rsa_hash()
                .await
                .ok()
                .flatten()
                .flatten()
        } else {
            None
        };
        let key_with_alg = PrivateKeyWithHashAlg::new(Arc::new(key), hash_alg);
        if matches!(
            handle.authenticate_publickey(user, key_with_alg).await,
            Ok(AuthResult::Success)
        ) {
            return Ok(());
        }
    }

    // 2. Password.
    if let Some(pw) = password {
        return match handle.authenticate_password(user, pw).await {
            Ok(AuthResult::Success) => Ok(()),
            Ok(_) => Err(BrowseError::AuthFailed),
            Err(e) => Err(BrowseError::Io(e.to_string())),
        };
    }

    Err(BrowseError::AuthRequired)
}

impl SshDirSource {
    /// List `path`, expanding a leading `~` / `~/…` to the remote `$HOME`
    /// (SFTP does NOT tilde-expand), and return the `~`-expanded path actually
    /// listed alongside the entries. The caller reflects that absolute path
    /// back into the path bar so `~/install` becomes `/home/<user>/install`,
    /// matching VS Code's remote file dialog.
    ///
    /// # Errors
    /// Returns a `BrowseError` if the connection, auth, or listing fails.
    pub fn list_expanded(&mut self, path: &str) -> Result<(String, Vec<DirEntry>), BrowseError> {
        let raw = path.to_string();
        let (rt, sftp) = self.ensure_state()?;
        rt.block_on(async {
            // SFTP opens at $HOME, so `canonicalize(".")` is the remote home.
            let home = sftp
                .canonicalize(".")
                .await
                .unwrap_or_else(|_| ".".to_string());
            let expanded = expand_remote_tilde(&raw, &home);

            let target_path = sftp
                .canonicalize(&expanded)
                .await
                .unwrap_or_else(|_| expanded.clone());

            let read_dir = sftp
                .read_dir(&target_path)
                .await
                .map_err(|e| map_sftp_err(e.to_string()))?;

            let mut out = Vec::new();
            for entry in read_dir {
                let is_dir = if entry.metadata().permissions.is_some() {
                    entry.file_type().is_dir()
                } else {
                    // permissions not returned by server; fall back to stat
                    sftp.metadata(entry.path())
                        .await
                        .is_ok_and(|m| m.file_type().is_dir())
                };
                if is_dir {
                    out.push(DirEntry {
                        name: entry.file_name(),
                    });
                }
            }
            out.sort_by_key(|e| e.name.to_lowercase());
            Ok((expanded, out))
        })
    }
}

impl DirSource for SshDirSource {
    fn list(&mut self, path: &str) -> Result<Vec<DirEntry>, BrowseError> {
        self.list_expanded(path).map(|(_, entries)| entries)
    }
}

/// Expand a leading `~` / `~/…` in a remote path to `home`. An empty path or a
/// bare `~` resolves to `home`; `~/rest` becomes `home/rest`. Absolute paths
/// and `~user` (another user's home, which we can't resolve) pass through
/// unchanged. Trailing slashes on `home` are normalised away.
fn expand_remote_tilde(path: &str, home: &str) -> String {
    let home = home.trim_end_matches('/');
    let base = if home.is_empty() { "" } else { home };
    if path.is_empty() || path == "~" {
        if base.is_empty() {
            "/".to_string()
        } else {
            base.to_string()
        }
    } else if let Some(rest) = path.strip_prefix("~/") {
        format!("{base}/{rest}")
    } else {
        path.to_string()
    }
}

fn map_sftp_err(msg: String) -> BrowseError {
    if msg.contains("No such file") {
        BrowseError::NotFound
    } else if msg.contains("Permission denied") {
        BrowseError::PermissionDenied
    } else {
        BrowseError::Io(msg)
    }
}

fn zeroize_string(mut s: String) {
    use zeroize::Zeroize;
    s.zeroize();
}

fn current_username() -> Option<String> {
    if let Ok(u) = std::env::var("USER")
        && !u.is_empty()
    {
        return Some(u);
    }
    if let Ok(u) = std::env::var("USERNAME")
        && !u.is_empty()
    {
        return Some(u);
    }
    None
}

/// Minimal russh client handler — accepts all server keys.
/// TODO(N8): verify against known_hosts.
struct ClientHandler;

impl client::Handler for ClientHandler {
    type Error = russh::Error;

    fn check_server_key(
        &mut self,
        _key: &russh::keys::PublicKeyOrCertificate,
    ) -> impl Future<Output = Result<bool, Self::Error>> + Send {
        std::future::ready(Ok(true))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn expand_tilde_bare_and_empty_resolve_to_home() {
        assert_eq!(expand_remote_tilde("~", "/home/carol"), "/home/carol");
        assert_eq!(expand_remote_tilde("", "/home/carol"), "/home/carol");
    }

    #[test]
    fn expand_tilde_child_joins_home() {
        assert_eq!(
            expand_remote_tilde("~/install", "/home/carol"),
            "/home/carol/install"
        );
        assert_eq!(
            expand_remote_tilde("~/a/b", "/home/carol"),
            "/home/carol/a/b"
        );
    }

    #[test]
    fn expand_tilde_normalises_trailing_slash_on_home() {
        assert_eq!(
            expand_remote_tilde("~/install", "/home/carol/"),
            "/home/carol/install"
        );
        assert_eq!(expand_remote_tilde("~", "/"), "/");
        assert_eq!(expand_remote_tilde("~/install", "/"), "/install");
    }

    #[test]
    fn expand_tilde_leaves_absolute_and_other_user_unchanged() {
        assert_eq!(expand_remote_tilde("/srv/app", "/home/carol"), "/srv/app");
        assert_eq!(
            expand_remote_tilde("relative/x", "/home/carol"),
            "relative/x"
        );
        // `~user` is another user's home; SFTP can't resolve it, so pass through.
        assert_eq!(expand_remote_tilde("~root/x", "/home/carol"), "~root/x");
    }

    /// Which RSA signatures the test server takes.
    #[derive(Clone, Copy)]
    enum RsaPolicy {
        /// OpenSSH 8.8+: lists only `rsa-sha2-*` and refuses `ssh-rsa`.
        RefuseSha1,
        /// A server older than RFC 8332 that knows only `ssh-rsa`.
        OnlySha1,
    }

    struct TestServer(RsaPolicy);

    impl russh::server::Handler for TestServer {
        type Error = russh::Error;

        fn auth_publickey_offered(
            &mut self,
            _user: &str,
            offer: russh::server::PublicKeyOffer<'_>,
        ) -> impl Future<Output = Result<russh::server::Auth, Self::Error>> + Send {
            let sha1 = *offer.algorithm == (keys::Algorithm::Rsa { hash: None });
            let accept = match self.0 {
                RsaPolicy::RefuseSha1 => !sha1,
                RsaPolicy::OnlySha1 => sha1,
            };
            std::future::ready(Ok(if accept {
                russh::server::Auth::Accept
            } else {
                russh::server::Auth::reject()
            }))
        }

        fn auth_publickey(
            &mut self,
            _user: &str,
            _key: russh::server::VerifiedPublicKey<'_>,
        ) -> impl Future<Output = Result<russh::server::Auth, Self::Error>> + Send {
            std::future::ready(Ok(russh::server::Auth::Accept))
        }
    }

    /// Authenticate with a fresh RSA key file against an in-process server
    /// that applies `policy` and lists `sig_algs` in `server-sig-algs`.
    fn authenticate_rsa_key_against(
        policy: RsaPolicy,
        sig_algs: &'static [keys::Algorithm],
    ) -> Result<(), BrowseError> {
        use keys::ssh_key::LineEnding;
        use keys::ssh_key::private::{Ed25519Keypair, RsaKeypair};

        let dir = tempfile::tempdir().unwrap();
        let key_path = dir.path().join("id_rsa");
        let rsa = keys::PrivateKey::from(RsaKeypair::random(&mut rand::rng(), 2048).unwrap());
        std::fs::write(
            &key_path,
            rsa.to_openssh(LineEnding::LF).unwrap().as_bytes(),
        )
        .unwrap();

        let config = Arc::new(russh::server::Config {
            keys: vec![keys::PrivateKey::from(Ed25519Keypair::from_seed(&[7; 32]))],
            auth_rejection_time: std::time::Duration::from_millis(1),
            preferred: russh::Preferred {
                key: std::borrow::Cow::Borrowed(sig_algs),
                ..russh::Preferred::default()
            },
            ..russh::server::Config::default()
        });
        Runtime::new().unwrap().block_on(async move {
            let (client_io, server_io) = tokio::io::duplex(64 * 1024);
            let server = tokio::spawn(russh::server::run_stream(
                config,
                server_io,
                TestServer(policy),
            ));
            let mut handle = client::connect_stream(
                Arc::new(client::Config::default()),
                client_io,
                ClientHandler,
            )
            .await
            .unwrap();
            let result = authenticate(&mut handle, "carol", &[key_path], None).await;
            server.abort();
            result
        })
    }

    #[test]
    fn rsa_key_signs_with_rsa_sha2_when_the_server_refuses_ssh_rsa() {
        let modern = &[
            keys::Algorithm::Ed25519,
            keys::Algorithm::Rsa {
                hash: Some(keys::HashAlg::Sha512),
            },
            keys::Algorithm::Rsa {
                hash: Some(keys::HashAlg::Sha256),
            },
        ];
        assert_eq!(
            authenticate_rsa_key_against(RsaPolicy::RefuseSha1, modern),
            Ok(())
        );
    }

    #[test]
    fn rsa_key_still_signs_with_ssh_rsa_for_a_server_without_rsa_sha2() {
        let legacy = &[
            keys::Algorithm::Ed25519,
            keys::Algorithm::Rsa { hash: None },
        ];
        assert_eq!(
            authenticate_rsa_key_against(RsaPolicy::OnlySha1, legacy),
            Ok(())
        );
    }

    fn host_alias(alias: &str, host: &str, user: &str, port: Option<u16>) -> HostAlias {
        HostAlias {
            alias: alias.into(),
            host: Some(host.into()),
            user: Some(user.into()),
            port,
        }
    }

    #[test]
    fn openssh_connects_to_the_alias_and_leaves_its_settings_to_the_config() {
        let entry = host_alias("nova", "10.0.0.5", "carol", Some(2222));
        let target = SshTarget::from_alias("nova", None, Some(&entry));
        let args = openssh_args(&target);
        assert_eq!(args[args.len() - 4..], ["-s", "--", "nova", "sftp"]);
        assert!(args.windows(2).any(|pair| pair == ["-o", "BatchMode=yes"]));
        assert!(!args.iter().any(|arg| arg == "-l" || arg == "-p"));
        assert!(!args.iter().any(|arg| arg == "carol" || arg == "10.0.0.5"));
        // The built-in fallback still gets MuxDock's reading of the block.
        assert_eq!(
            (target.host.as_str(), target.user.as_str(), target.port),
            ("10.0.0.5", "carol", 2222)
        );
    }

    #[test]
    fn a_port_given_for_an_alias_overrides_the_config_for_both_clients() {
        let entry = host_alias("nova", "10.0.0.5", "carol", Some(2222));
        let target = SshTarget::from_alias("nova", Some(2200), Some(&entry));
        assert!(
            openssh_args(&target)
                .windows(2)
                .any(|pair| pair == ["-p", "2200"])
        );
        assert_eq!(target.port, 2200);
    }

    #[test]
    fn openssh_gets_a_typed_user_and_port_before_the_destination() {
        let target = SshTarget::manual(" -oProxyCommand=x ", "bob", Some(2222));
        let args = openssh_args(&target);
        let end = args.iter().position(|arg| arg == "--").unwrap();
        assert!(args[..end].windows(2).any(|pair| pair == ["-l", "bob"]));
        assert!(args[..end].windows(2).any(|pair| pair == ["-p", "2222"]));
        assert_eq!(args[end + 1..], ["-oProxyCommand=x", "sftp"]);

        let bare = openssh_args(&SshTarget::manual("vega", "", None));
        assert!(!bare.iter().any(|arg| arg == "-l" || arg == "-p"));
        let fallback = SshTarget::manual("vega", "", None);
        assert_eq!((fallback.user.as_str(), fallback.port), ("", 22));
    }

    fn failure(stderr: &str) -> OpenSshFailure {
        OpenSshFailure {
            stderr: stderr.into(),
            ..OpenSshFailure::default()
        }
    }

    #[test]
    fn logins_the_built_in_client_can_get_past_fall_back_to_it() {
        for stderr in [
            "carol@vega: Permission denied (publickey,password).\r\n",
            "Received disconnect from 10.0.0.5 port 22:2: Too many authentication failures",
            "No ED25519 host key is known for vega and you have requested strict checking.\nHost key verification failed.",
        ] {
            assert_eq!(
                failure(stderr).verdict(),
                OpenSshVerdict::Fallback,
                "{stderr}"
            );
        }
        let missing_ssh = OpenSshFailure {
            spawn_error: Some("program not found".into()),
            ..OpenSshFailure::default()
        };
        assert_eq!(missing_ssh.verdict(), OpenSshVerdict::Fallback);
    }

    #[test]
    fn a_changed_host_key_is_reported_and_never_falls_back() {
        let stderr = "@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@\n\
            @    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @\n\
            Host key for vega has changed and you have requested strict checking.\n\
            Host key verification failed.";
        let OpenSshVerdict::Report(BrowseError::Io(message)) = failure(stderr).verdict() else {
            panic!("a changed host key must be reported");
        };
        assert!(message.contains("host key has changed"), "{message}");
    }

    #[test]
    fn unreachable_hosts_and_other_failures_are_reported_with_the_last_line() {
        assert_eq!(
            failure("ssh: Could not resolve hostname kestrel: No such host is known.\r\n")
                .verdict(),
            OpenSshVerdict::Report(BrowseError::HostUnreachable(
                "ssh: Could not resolve hostname kestrel: No such host is known.".into()
            ))
        );
        assert_eq!(
            failure("ssh: connect to host 10.0.0.9 port 22: Connection timed out").verdict(),
            OpenSshVerdict::Report(BrowseError::HostUnreachable(
                "ssh: connect to host 10.0.0.9 port 22: Connection timed out".into()
            ))
        );
        let timed_out = OpenSshFailure {
            timed_out: true,
            ..OpenSshFailure::default()
        };
        assert!(matches!(
            timed_out.verdict(),
            OpenSshVerdict::Report(BrowseError::HostUnreachable(_))
        ));
        assert_eq!(
            failure(
                "**WARNING: connection is not using a post-quantum key exchange algorithm.**\n\
                C:\\Users\\carol/.ssh/config line 3: Bad configuration option: usekeychain\n"
            )
            .verdict(),
            OpenSshVerdict::Report(BrowseError::Io(
                "C:\\Users\\carol/.ssh/config line 3: Bad configuration option: usekeychain".into()
            ))
        );
    }

    /// A local stand-in for `ssh` that runs `script` in the platform shell.
    fn fake_ssh(script_windows: &str, script_unix: &str) -> std::process::Command {
        if cfg!(windows) {
            let mut command = std::process::Command::new("cmd.exe");
            command.args(["/C", script_windows]);
            command
        } else {
            let mut command = std::process::Command::new("sh");
            command.args(["-c", script_unix]);
            command
        }
    }

    #[test]
    fn a_refused_login_fails_at_once_with_its_stderr() {
        let command = fake_ssh(
            "echo carol@vega: Permission denied (publickey).>&2& exit /b 255",
            "echo 'carol@vega: Permission denied (publickey).' >&2; exit 255",
        );
        let started = std::time::Instant::now();
        let Err(failure) = Runtime::new()
            .unwrap()
            .block_on(open_sftp_over(command, Duration::from_secs(20)))
        else {
            panic!("a fake ssh cannot start SFTP");
        };
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "waited for the deadline"
        );
        assert!(!failure.timed_out);
        assert!(failure.stderr.contains("Permission denied"), "{failure:?}");
        assert_eq!(failure.verdict(), OpenSshVerdict::Fallback);
    }

    #[test]
    fn an_ssh_that_never_answers_stops_at_the_deadline() {
        let command = fake_ssh("ping -n 4 127.0.0.1 >NUL", "sleep 3");
        let started = std::time::Instant::now();
        let Err(failure) = Runtime::new()
            .unwrap()
            .block_on(open_sftp_over(command, Duration::from_millis(500)))
        else {
            panic!("a silent process cannot start SFTP");
        };
        assert!(failure.timed_out, "{failure:?}");
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(matches!(
            failure.verdict(),
            OpenSshVerdict::Report(BrowseError::HostUnreachable(_))
        ));
    }

    /// Live check through the system OpenSSH client:
    /// `MUXDOCK_TEST_SSH_HOST=<alias> cargo test -p muxdock-platform
    /// live_openssh_sftp -- --ignored`.
    #[test]
    #[ignore = "needs MUXDOCK_TEST_SSH_HOST and key-based ssh access"]
    #[allow(clippy::used_underscore_binding)] // reads which transport carried the session
    fn live_openssh_sftp_lists_the_remote_home() {
        let Ok(host) = std::env::var("MUXDOCK_TEST_SSH_HOST") else {
            eprintln!("skipped: MUXDOCK_TEST_SSH_HOST is not set");
            return;
        };
        let mut src = SshDirSource::new(SshTarget::from_alias(&host, None, None), None);
        let (home, _) = src
            .list_expanded("~")
            .unwrap_or_else(|error| panic!("listing failed: {error:?}"));
        assert!(home.starts_with('/'), "{home}");
        assert!(
            matches!(
                src.state.as_ref().map(|connection| &connection._transport),
                Some(Transport::OpenSsh { .. })
            ),
            "listed through the built-in client, not OpenSSH"
        );
    }

    #[test]
    fn unreachable_host_returns_host_unreachable_or_io() {
        let mut src = SshDirSource::new(
            SshTarget::manual("127.0.0.1", "muxdock-test", Some(1)),
            None,
        );
        match src.list("/").unwrap_err() {
            BrowseError::HostUnreachable(_) | BrowseError::Io(_) | BrowseError::AuthRequired => {}
            other => panic!("unexpected: {other:?}"),
        }
    }
}
