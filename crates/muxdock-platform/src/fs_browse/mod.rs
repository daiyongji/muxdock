//! Directory-listing abstraction shared by the Add Project dialog. Three
//! backends today (local / WSL / SSH) and they all return the same shape.
//!
//! The trait is synchronous; the UI is expected to invoke it via
//! `tokio::task::spawn_blocking` inside an iced Task.

pub mod local;
pub mod ssh;
#[cfg(windows)]
pub mod wsl;

/// One directory entry. Files are filtered out by the implementations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    pub name: String,
}

/// Uniform error vocabulary for all directory-listing backends.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BrowseError {
    NotFound,
    PermissionDenied,
    /// OpenSSH and the built-in client's key auth both failed; caller
    /// should prompt the user for a password and retry.
    AuthRequired,
    /// Password was supplied but rejected.
    AuthFailed,
    HostUnreachable(String),
    WslNotInstalled,
    WslDistroMissing(String),
    Io(String),
}

impl std::fmt::Display for BrowseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotFound => write!(f, "Path not found"),
            Self::PermissionDenied => write!(f, "Permission denied"),
            Self::AuthRequired => write!(f, "Authentication required"),
            Self::AuthFailed => write!(f, "Incorrect password"),
            Self::HostUnreachable(s) => write!(f, "Cannot reach host: {s}"),
            Self::WslNotInstalled => write!(f, "WSL is not installed"),
            Self::WslDistroMissing(s) => write!(f, "WSL distro '{s}' is not available"),
            Self::Io(s) => write!(f, "{s}"),
        }
    }
}

impl std::error::Error for BrowseError {}

/// Synchronous directory listing. Implementations should filter out
/// files and return only directories; the `..` entry is added by the
/// caller (UI) so that backends remain stateless.
pub trait DirSource {
    /// # Errors
    /// Returns a `BrowseError` if the path cannot be listed.
    fn list(&mut self, path: &str) -> Result<Vec<DirEntry>, BrowseError>;
}
