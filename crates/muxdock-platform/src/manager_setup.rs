//! Explicit host setup for Manager workspaces. These ports save configuration
//! only; no MCP handler, Agent lifecycle, native input or project-memory writer.
//!
//! Catalogs are bounded snapshots of an explicitly named existing v2 file.
//! FileProjectCatalog's editing API treats missing files as empty and has no
//! shared read lock, so it cannot supply this stricter source witness. The last
//! fingerprint check is not a lease against an external catalog replacement.
use std::collections::BTreeSet;
use std::fmt::{self, Write as _};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use muxdock_core::manager_workspace::{
    CreationCatalogSource, CreationProject, CreationReceipt, CreationRequestSummary,
    CreationSettings, ManagerId, ManagerSettings, ManagerWorkspace, WorkspaceChange,
    WorkspaceError,
};
use muxdock_core::project_catalog::{
    CatalogSource, ProjectCatalog, generate_catalog_id, parse_catalog,
};
use sha2::{Digest, Sha256};

use crate::manager_local_directory::same_claimed_directory_name;
use crate::manager_store::{ManagerStoreError, acquire_lock, write_document};
use crate::manager_workspace_store::FileManagerWorkspaces;

pub const MAX_SETUP_CATALOG_BYTES: usize = 4 * 1024 * 1024;
const MAX_SETUP_MANAGERS: usize = 4096;
const MAX_SETUP_ENTRIES: usize = 16_384;
const MAX_SETUP_PROJECTS: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupError {
    InvalidInput,
    DirectoryOverlapsStorage,
    CatalogUnavailable,
    CatalogNotV2,
    CatalogChanged,
    MissingProject,
    WorkspaceInUse,
    RequestConflict,
    StaleConfiguration,
    Busy,
    TooLarge,
    Unavailable,
}
impl SetupError {
    #[must_use]
    pub fn code(self) -> &'static str {
        match self {
            Self::InvalidInput => "invalid_input",
            Self::DirectoryOverlapsStorage => "directory_overlaps_storage",
            Self::CatalogUnavailable => "catalog_unavailable",
            Self::CatalogNotV2 => "catalog_not_v2",
            Self::CatalogChanged => "catalog_changed",
            Self::MissingProject => "missing_project",
            Self::WorkspaceInUse => "workspace_in_use",
            Self::RequestConflict => "request_conflict",
            Self::StaleConfiguration => "stale_configuration",
            Self::Busy => "busy",
            Self::TooLarge => "too_large",
            Self::Unavailable => "unavailable",
        }
    }
}
impl fmt::Display for SetupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidInput => "Invalid Manager setup request.",
            Self::DirectoryOverlapsStorage => "The Manager directory overlaps application storage. Choose a different Manager folder.",
            Self::CatalogUnavailable => "The selected project catalog is unavailable.",
            Self::CatalogNotV2 => "Manager setup requires an existing version-two project catalog.",
            Self::CatalogChanged => {
                "The selected project catalog changed; reload before submitting."
            }
            Self::MissingProject => "A selected project is absent from the catalog.",
            Self::WorkspaceInUse => "The management directory already belongs to a Manager.",
            Self::RequestConflict => "The creation request conflicts with its saved receipt.",
            Self::StaleConfiguration => {
                "Manager configuration changed; reload before adding projects."
            }
            Self::Busy => "Manager setup is busy; retry the same frozen request.",
            Self::TooLarge => "Manager setup exceeds the size limit.",
            Self::Unavailable => "Manager setup could not be saved or read.",
        })
    }
}
impl std::error::Error for SetupError {}

/// Only a bounded read of an existing, regular v2 file creates this source.
#[derive(Debug, Clone)]
pub struct VerifiedProjectCatalog {
    source: CreationCatalogSource,
    catalog: ProjectCatalog,
}
impl VerifiedProjectCatalog {
    pub fn load(path: &Path) -> Result<Self, SetupError> {
        if !path.is_absolute() {
            return Err(SetupError::InvalidInput);
        }
        let parent = path.parent().ok_or(SetupError::InvalidInput)?;
        let name = path.file_name().ok_or(SetupError::InvalidInput)?;
        let path = fs::canonicalize(parent)
            .map_err(|_| SetupError::CatalogUnavailable)?
            .join(name);
        if !fs::symlink_metadata(&path)
            .map_err(|_| SetupError::CatalogUnavailable)?
            .file_type()
            .is_file()
        {
            return Err(SetupError::CatalogUnavailable);
        }
        let file = File::open(&path).map_err(|_| SetupError::CatalogUnavailable)?;
        let metadata = file
            .metadata()
            .map_err(|_| SetupError::CatalogUnavailable)?;
        if !metadata.is_file() {
            return Err(SetupError::CatalogUnavailable);
        }
        if metadata.len() > MAX_SETUP_CATALOG_BYTES as u64 {
            return Err(SetupError::TooLarge);
        }
        let mut bytes = Vec::new();
        file.take((MAX_SETUP_CATALOG_BYTES + 1) as u64)
            .read_to_end(&mut bytes)
            .map_err(|_| SetupError::CatalogUnavailable)?;
        if bytes.len() > MAX_SETUP_CATALOG_BYTES {
            return Err(SetupError::TooLarge);
        }
        let text = std::str::from_utf8(&bytes).map_err(|_| SetupError::CatalogNotV2)?;
        let catalog = parse_catalog(text).map_err(|_| SetupError::CatalogNotV2)?;
        if catalog.source != CatalogSource::V2 {
            return Err(SetupError::CatalogNotV2);
        }
        let mut fingerprint = String::with_capacity(64);
        let digest = Sha256::digest(&bytes);
        for byte in &digest {
            let _ = write!(fingerprint, "{byte:02x}");
        }
        Ok(Self {
            source: CreationCatalogSource { path, fingerprint },
            catalog,
        })
    }
    #[must_use]
    pub fn catalog(&self) -> &ProjectCatalog {
        &self.catalog
    }
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.source.path
    }

    pub(crate) fn revalidate(&self) -> Result<(), SetupError> {
        let current = Self::load(&self.source.path)?;
        if current.source != self.source {
            return Err(SetupError::CatalogChanged);
        }
        Ok(())
    }
}

/// Clone the same value for an uncertain-response retry. No caller-supplied ID,
/// receipt, resolved path, catalog fingerprint or existing session is accepted.
#[derive(Debug, Clone)]
pub struct PreparedCreateIntent {
    request_id: String,
    request: CreationRequestSummary,
    catalog: Option<VerifiedProjectCatalog>,
}
impl PreparedCreateIntent {
    #[must_use]
    pub fn request_id(&self) -> &str {
        &self.request_id
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CreateOutcome {
    pub manager_id: ManagerId,
    pub receipt: CreationReceipt,
    pub historical: bool,
}

/// No filesystem mutation. Only the first explicit submit freezes this intent;
/// a changed draft requires a new intent, never replacement of a retry payload.
pub fn prepare_create(
    settings: ManagerSettings,
    initial_projects: Vec<CreationProject>,
    catalog: Option<&VerifiedProjectCatalog>,
) -> Result<PreparedCreateIntent, SetupError> {
    settings.validate().map_err(|_| SetupError::InvalidInput)?;
    if settings.workspace.to_str().is_none() {
        return Err(SetupError::InvalidInput);
    }
    validate_projects(&initial_projects, catalog)?;
    Ok(PreparedCreateIntent {
        request_id: generate_catalog_id("manager-create"),
        request: CreationRequestSummary {
            settings: CreationSettings {
                name: settings.name,
                workspace: settings.workspace,
                agent: settings.agent,
            },
            initial_projects,
        },
        catalog: catalog.cloned(),
    })
}

fn validate_projects(
    projects: &[CreationProject],
    catalog: Option<&VerifiedProjectCatalog>,
) -> Result<(), SetupError> {
    if projects.len() > MAX_SETUP_PROJECTS {
        return Err(SetupError::TooLarge);
    }
    let mut ids = BTreeSet::new();
    for project in projects {
        if project.project_id.trim().is_empty() || !ids.insert(&project.project_id) {
            return Err(SetupError::InvalidInput);
        }
        if catalog.is_none_or(|source| {
            !source
                .catalog
                .projects
                .iter()
                .any(|p| p.id == project.project_id)
        }) {
            return Err(SetupError::MissingProject);
        }
    }
    Ok(())
}

/// The registry lock covers unique registration and the complete no-clobber
/// snapshot. Existing Manager edits take only their own record lock.
pub fn create_manager(
    store: &FileManagerWorkspaces,
    intent: &PreparedCreateIntent,
) -> Result<CreateOutcome, SetupError> {
    create_with(store, intent, |path, manager| {
        write_document(path, manager, true)
    })
}

/// Create new Manager data within its chosen directory and publish only a
/// location index in the application registry. Never migrate an existing record.
pub fn create_manager_in_directory(
    store: &FileManagerWorkspaces,
    intent: &PreparedCreateIntent,
) -> Result<CreateOutcome, SetupError> {
    home::create(store, intent)
}

#[path = "manager_setup_home.rs"]
mod home;

fn create_with(
    store: &FileManagerWorkspaces,
    intent: &PreparedCreateIntent,
    save: impl FnOnce(&Path, &ManagerWorkspace) -> Result<(), ManagerStoreError>,
) -> Result<CreateOutcome, SetupError> {
    if !store.root().is_absolute() {
        return Err(SetupError::InvalidInput);
    }
    match fs::metadata(store.root()) {
        Ok(metadata) if metadata.is_dir() => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(store.root()).map_err(|_| SetupError::Unavailable)?;
        }
        _ => return Err(SetupError::Unavailable),
    }
    let store = FileManagerWorkspaces::at(
        fs::canonicalize(store.root()).map_err(|_| SetupError::Unavailable)?,
    );
    let _registry = acquire_lock(&store.root().join("registry")).map_err(store_error)?;
    let (history, occupied) = scan_registry(&store, intent)?;
    if let Some(outcome) = history {
        return Ok(outcome);
    }
    if let Some(catalog) = &intent.catalog {
        catalog.revalidate()?;
    }
    let requested = &intent.request.settings.workspace;
    fs::create_dir_all(requested).map_err(|_| SetupError::Unavailable)?;
    let workspace = fs::canonicalize(requested).map_err(|_| SetupError::Unavailable)?;
    crate::manager_home::reject_existing_home(&workspace)
        .map_err(|_| SetupError::WorkspaceInUse)?;
    let workspace_text = workspace.to_str().ok_or(SetupError::InvalidInput)?;
    for occupied in occupied {
        let same_name = occupied.to_str().is_some_and(|path| path == workspace_text)
            || occupied
                .to_str()
                .map(|path| same_claimed_directory_name(path, workspace_text))
                .transpose()
                .map_err(|_| SetupError::Unavailable)?
                .unwrap_or(false);
        if same_name {
            return Err(SetupError::WorkspaceInUse);
        }
    }
    let receipt = CreationReceipt {
        request_id: intent.request_id.clone(),
        request: intent.request.clone(),
        resolved_workspace: workspace,
        catalog: intent
            .catalog
            .as_ref()
            .map(|catalog| catalog.source.clone()),
        initial_configuration_revision: 0,
    };
    let id =
        ManagerId::new(generate_catalog_id("manager")).map_err(|_| SetupError::InvalidInput)?;
    let manager = ManagerWorkspace::new_with_creation(
        id.clone(),
        receipt.clone(),
        intent.catalog.as_ref().map(VerifiedProjectCatalog::catalog),
    )
    .map_err(|_| SetupError::InvalidInput)?;
    let path = store.root().join(format!("{}.json", id.as_str()));
    // Recheck the exact source immediately before saving. External editors are
    // not participants in the Manager lock and can still race after this check.
    if let Some(catalog) = &intent.catalog {
        catalog.revalidate()?;
    }
    save(&path, &manager).map_err(store_error)?;
    Ok(CreateOutcome {
        manager_id: id,
        receipt,
        historical: false,
    })
}

fn scan_registry(
    store: &FileManagerWorkspaces,
    intent: &PreparedCreateIntent,
) -> Result<(Option<CreateOutcome>, Vec<PathBuf>), SetupError> {
    scan_registry_limited(store, intent, MAX_SETUP_ENTRIES)
}

fn scan_registry_limited(
    store: &FileManagerWorkspaces,
    intent: &PreparedCreateIntent,
    max_entries: usize,
) -> Result<(Option<CreateOutcome>, Vec<PathBuf>), SetupError> {
    let mut found = None;
    let mut occupied = Vec::new();
    for (index, entry) in fs::read_dir(store.root())
        .map_err(|_| SetupError::Unavailable)?
        .enumerate()
    {
        if index == max_entries {
            return Err(SetupError::TooLarge);
        }
        let path = entry.map_err(|_| SetupError::Unavailable)?.path();
        if path.extension().is_none_or(|ext| ext != "json") {
            continue;
        }
        if occupied.len() == MAX_SETUP_MANAGERS {
            return Err(SetupError::TooLarge);
        }
        let name = path
            .file_stem()
            .and_then(|name| name.to_str())
            .ok_or(SetupError::Unavailable)?;
        let id = ManagerId::new(name.to_owned()).map_err(|_| SetupError::Unavailable)?;
        let manager = store.load(&id).map_err(store_error)?;
        occupied.push(manager.settings().workspace.clone());
        let Some(receipt) = manager
            .creation_receipt()
            .filter(|receipt| receipt.request_id == intent.request_id)
        else {
            continue;
        };
        if receipt.request != intent.request
            || receipt.catalog != intent.catalog.as_ref().map(|source| source.source.clone())
            || found.is_some()
        {
            return Err(SetupError::RequestConflict);
        }
        found = Some(CreateOutcome {
            manager_id: id,
            receipt: receipt.clone(),
            historical: true,
        });
    }
    Ok((found, occupied))
}

/// A fresh host CAS operation, not a receipt-replay operation. On a lost
/// response, reload the Manager; a stale revision never rewrites later choices.
pub fn add_projects(
    store: &FileManagerWorkspaces,
    manager_id: &ManagerId,
    expected_configuration_revision: u64,
    project_ids: &[String],
    catalog: &VerifiedProjectCatalog,
) -> Result<ManagerWorkspace, SetupError> {
    if project_ids.is_empty() {
        return Err(SetupError::InvalidInput);
    }
    if project_ids.len() > MAX_SETUP_PROJECTS {
        return Err(SetupError::TooLarge);
    }
    let mut unique = BTreeSet::new();
    if project_ids
        .iter()
        .any(|id| id.trim().is_empty() || !unique.insert(id))
    {
        return Err(SetupError::InvalidInput);
    }
    let mut saved = store.locked(manager_id).map_err(store_error)?;
    if saved.snapshot().revision() != expected_configuration_revision {
        return Err(SetupError::StaleConfiguration);
    }
    catalog.revalidate()?;
    let changes = project_ids
        .iter()
        .filter(|id| !saved.snapshot().projects().contains_key(*id))
        .map(|id| {
            if !catalog
                .catalog
                .projects
                .iter()
                .any(|project| &project.id == id)
            {
                return Err(SetupError::MissingProject);
            }
            Ok(WorkspaceChange::LinkProject {
                project_id: id.clone(),
                agent: None,
            })
        })
        .collect::<Result<Vec<_>, SetupError>>()?;
    saved
        .revise(expected_configuration_revision, &changes, &catalog.catalog)
        .map_err(store_error)?;
    Ok(saved.snapshot().clone())
}

fn store_error(error: ManagerStoreError) -> SetupError {
    match error {
        ManagerStoreError::Busy => SetupError::Busy,
        ManagerStoreError::TooLarge => SetupError::TooLarge,
        ManagerStoreError::InvalidPath => SetupError::InvalidInput,
        ManagerStoreError::Workspace(WorkspaceError::StaleRevision { .. }) => {
            SetupError::StaleConfiguration
        }
        ManagerStoreError::Io(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            SetupError::RequestConflict
        }
        _ => SetupError::Unavailable,
    }
}

#[cfg(test)]
#[path = "manager_setup_tests.rs"]
mod tests;
