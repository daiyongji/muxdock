//! SSH/SFTP backend for `DirSource`. Auth cascade:
//!
//! 1. Try `~/.ssh/id_ed25519`, `id_rsa`, `id_ecdsa` if they exist.
//! 2. If a password was supplied, try `userauth_password`.
//! 3. Otherwise return `AuthRequired` so the UI can prompt.
//!
//! Uses russh + russh-sftp (pure Rust, no OpenSSL/libssh2 required).
//! A single-threaded Tokio runtime drives the async work from the
//! synchronous `DirSource::list` call.

use std::sync::Arc;

use russh::client::{self, AuthResult, Handle};
use russh::keys::{self, PrivateKeyWithHashAlg};
use russh_sftp::client::SftpSession;
use tokio::runtime::Runtime;

use super::{BrowseError, DirEntry, DirSource};

/// Connection parameters for an SFTP browse session.
#[derive(Debug, Clone, Default)]
pub struct SshTarget {
    pub host: String,
    pub user: String,
    pub port: u16,
}

pub struct SshDirSource {
    target: SshTarget,
    password: Option<String>,
    state: Option<(Runtime, Handle<ClientHandler>, SftpSession)>,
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

    fn ensure_state(
        &mut self,
    ) -> Result<(&Runtime, &mut Handle<ClientHandler>, &mut SftpSession), BrowseError> {
        if self.state.is_none() {
            let rt = Runtime::new().map_err(|e| BrowseError::Io(e.to_string()))?;
            let (handle, sftp) = rt.block_on(connect_and_open_sftp(
                &self.target,
                self.password.as_deref(),
            ))?;
            if let Some(p) = self.password.take() {
                zeroize_string(p);
            }
            self.state = Some((rt, handle, sftp));
        }
        let (rt, handle, sftp) = self.state.as_mut().unwrap_or_else(|| unreachable!());
        Ok((rt, handle, sftp))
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

    // 1. Key files — russh uses pure-Rust crypto, Ed25519 works without OpenSSL.
    if let Some(home) = dirs::home_dir() {
        for key_name in ["id_ed25519", "id_rsa", "id_ecdsa"] {
            let path = home.join(".ssh").join(key_name);
            if !path.exists() {
                continue;
            }
            let Ok(key) = keys::load_secret_key(&path, None) else {
                continue;
            };
            let key_with_alg = PrivateKeyWithHashAlg::new(Arc::new(key), None);
            if matches!(
                handle.authenticate_publickey(&user, key_with_alg).await,
                Ok(AuthResult::Success)
            ) {
                return Ok(handle);
            }
        }
    }

    // 2. Password.
    if let Some(pw) = password {
        match handle.authenticate_password(&user, pw).await {
            Ok(AuthResult::Success) => return Ok(handle),
            Ok(_) => return Err(BrowseError::AuthFailed),
            Err(e) => return Err(BrowseError::Io(e.to_string())),
        }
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
        let (rt, _handle, sftp) = self.ensure_state()?;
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

    #[test]
    fn unreachable_host_returns_host_unreachable_or_io() {
        let mut src = SshDirSource::new(
            SshTarget {
                host: "127.0.0.1".into(),
                user: "muxdock-test".into(),
                port: 1,
            },
            None,
        );
        match src.list("/").unwrap_err() {
            BrowseError::HostUnreachable(_) | BrowseError::Io(_) | BrowseError::AuthRequired => {}
            other => panic!("unexpected: {other:?}"),
        }
    }
}
