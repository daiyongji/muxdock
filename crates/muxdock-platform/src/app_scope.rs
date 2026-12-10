//! Immutable process-wide application data paths. This selects MuxDock's own
//! config/data/cache directories; it is not an OS sandbox and does not redirect
//! HOME, native Agent storage, SSH keys or arbitrary filesystem access.

use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};

static SCOPE: ScopeState = ScopeState::new();

/// Install before any path or scope query. The requested final directory must
/// not exist; its ancestors must be existing directories without links/reparse
/// points. Failures return an error and never publish a partial scope. A failed
/// attempt can leave its newly created directories; callers must abort startup.
/// This does not protect against uncooperative concurrent ancestor replacement.
pub fn install_isolated(root: &Path) -> io::Result<PathBuf> {
    SCOPE.install(root)
}

/// A query before installation freezes normal user paths. This prevents stores
/// that already captured user paths from later mixing with an isolated scope.
#[must_use]
pub fn is_isolated() -> bool {
    directories().root.is_some()
}

pub(crate) fn directories() -> &'static Directories {
    SCOPE.directories()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Directories {
    pub config: Option<PathBuf>,
    pub data: Option<PathBuf>,
    pub cache: Option<PathBuf>,
    pub legacy_config: Option<PathBuf>,
    pub legacy_data: Option<PathBuf>,
    pub legacy_cache: Option<PathBuf>,
    root: Option<PathBuf>,
}

impl Directories {
    fn user() -> Self {
        let config = dirs::config_dir();
        let data = dirs::data_dir();
        let cache = dirs::cache_dir();
        Self {
            config: config.as_ref().map(|path| path.join("muxdock")),
            data: data.as_ref().map(|path| path.join("muxdock")),
            cache: cache.as_ref().map(|path| path.join("muxdock")),
            legacy_config: config.map(|path| path.join("doyen")),
            legacy_data: data.map(|path| path.join("doyen")),
            legacy_cache: cache.map(|path| path.join("doyen")),
            root: None,
        }
    }

    fn isolated(root: PathBuf) -> Self {
        Self {
            config: Some(root.join("config")),
            data: Some(root.join("data")),
            cache: Some(root.join("cache")),
            legacy_config: None,
            legacy_data: None,
            legacy_cache: None,
            root: Some(root),
        }
    }
}

struct ScopeState {
    initialized: OnceLock<Directories>,
    initialize: Mutex<()>,
}

impl ScopeState {
    const fn new() -> Self {
        Self {
            initialized: OnceLock::new(),
            initialize: Mutex::new(()),
        }
    }

    fn directories(&self) -> &Directories {
        if let Some(paths) = self.initialized.get() {
            return paths;
        }
        // No caller code executes while this gate is held. Recovering a poison
        // cannot replace an already published, immutable OnceLock selection.
        let _guard = self
            .initialize
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.initialized.get_or_init(Directories::user)
    }

    fn install(&self, requested: &Path) -> io::Result<PathBuf> {
        let _guard = self
            .initialize
            .lock()
            .map_err(|_| io::Error::other("application scope initialization failed"))?;
        if self.initialized.get().is_some() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "application paths were already selected",
            ));
        }
        let root = create_root(requested)?;
        let paths = Directories::isolated(root.clone());
        // Every writer to initialized uses this same gate; normal queries wait
        // until the complete isolated directory set has been created.
        self.initialized
            .set(paths)
            .map_err(|_| io::Error::other("application scope changed during installation"))?;
        Ok(root)
    }
}

fn create_root(requested: &Path) -> io::Result<PathBuf> {
    if !requested.is_absolute()
        || requested
            .components()
            .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
        || forbidden_segments(requested)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "isolated root must be absolute without dot components",
        ));
    }
    let name = requested.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "isolated root needs a new directory name",
        )
    })?;
    let parent = requested.parent().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "isolated root needs an existing parent",
        )
    })?;
    validate_ancestors(parent)?;
    let root = fs::canonicalize(parent)?.join(name);
    // Exclusive creation rejects even an existing empty directory or a link.
    // A packaged run would otherwise keep a root placed directly in AppData in
    // the package's private copy (ADR-0286).
    crate::package_appdata::create_dir_exclusive(&root)?;
    let canonical = fs::canonicalize(&root)?;
    if canonical != root {
        return Err(io::Error::other("isolated root changed during creation"));
    }
    validate_ancestors(&canonical)?;
    for child in ["config", "data", "cache"] {
        fs::create_dir(canonical.join(child))?;
    }
    Ok(canonical)
}

fn forbidden_segments(path: &Path) -> bool {
    // Path::components normalizes interior `.` away, so inspect separators in
    // the original native string as well. ASCII separators survive WTF-8.
    path.as_os_str()
        .as_encoded_bytes()
        .split(|byte| *byte == b'/' || (cfg!(windows) && *byte == b'\\'))
        .any(|segment| segment == b"." || segment == b".." || segment.contains(&0))
}

fn validate_ancestors(path: &Path) -> io::Result<()> {
    for ancestor in path.ancestors() {
        let metadata = fs::symlink_metadata(ancestor)?;
        if !metadata.is_dir() || is_link(&metadata) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "isolated root ancestors must be ordinary directories",
            ));
        }
    }
    Ok(())
}

fn is_link(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        metadata.file_type().is_symlink()
            || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0
    }
    #[cfg(not(windows))]
    {
        metadata.file_type().is_symlink()
    }
}

#[cfg(test)]
#[path = "app_scope_tests.rs"]
mod tests;
