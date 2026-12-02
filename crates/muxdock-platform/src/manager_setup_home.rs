//! New single-directory creation. A complete local record precedes publication
//! of its application index. Legacy creation/recovery never relocates records.
use super::{
    CreateOutcome, PreparedCreateIntent, SetupError, VerifiedProjectCatalog, scan_registry,
    store_error,
};
use crate::manager_home::{
    ANCHOR_NAME, HomeAnchor, HomeIndex, HomeLocation, STATE_DIRECTORY, check_manager,
};
use crate::manager_local_directory::same_claimed_directory_name;
use crate::manager_store::read_document;
use crate::manager_store::{acquire_lock, write_document};
use crate::manager_workspace_store::FileManagerWorkspaces;
use muxdock_core::manager_workspace::{CreationReceipt, ManagerId, ManagerWorkspace};
use muxdock_core::project_catalog::generate_catalog_id;
use std::path::Path;
use std::{fs, io};

#[derive(Clone, Copy, PartialEq, Eq)]
enum SavePhase {
    Anchor,
    Record,
    Index,
}

pub(super) fn create(
    store: &FileManagerWorkspaces,
    intent: &PreparedCreateIntent,
) -> Result<CreateOutcome, SetupError> {
    create_with_phase(store, intent, |_| Ok(()))
}

fn create_with_phase(
    store: &FileManagerWorkspaces,
    intent: &PreparedCreateIntent,
    before_save: impl Fn(SavePhase) -> Result<(), SetupError>,
) -> Result<CreateOutcome, SetupError> {
    if !store.root().is_absolute() {
        return Err(SetupError::InvalidInput);
    }
    fs::create_dir_all(store.root()).map_err(|_| SetupError::Unavailable)?;
    let store = FileManagerWorkspaces::at(
        fs::canonicalize(store.root()).map_err(|_| SetupError::Unavailable)?,
    );
    let registry_lock = acquire_lock(&store.root().join("registry")).map_err(store_error)?;
    let (history, occupied) = scan_registry(&store, intent)?;
    if let Some(outcome) = history {
        return Ok(outcome);
    }
    let requested = &intent.request.settings.workspace;
    fs::create_dir_all(requested).map_err(|_| SetupError::Unavailable)?;
    let workspace = fs::canonicalize(requested).map_err(|_| SetupError::Unavailable)?;
    let state = workspace.join(STATE_DIRECTORY);
    if workspace == store.root() || store.root().starts_with(&state) {
        return Err(SetupError::DirectoryOverlapsStorage);
    }
    let text = workspace.to_str().ok_or(SetupError::InvalidInput)?;
    for other in occupied {
        if same_claimed_directory_name(other.to_str().ok_or(SetupError::InvalidInput)?, text)
            .map_err(|_| SetupError::Unavailable)?
        {
            return Err(SetupError::WorkspaceInUse);
        }
    }
    fs::create_dir_all(&state).map_err(|_| SetupError::Unavailable)?;
    if !fs::symlink_metadata(&state)
        .map_err(|_| SetupError::Unavailable)?
        .file_type()
        .is_dir()
        || fs::canonicalize(&state).map_err(|_| SetupError::Unavailable)? != state
    {
        return Err(SetupError::Unavailable);
    }
    let anchor_path = state.join(ANCHOR_NAME);
    // This deterministic directory lock also serializes creators from different
    // registries. It never grants an execution scope or removes an old claim.
    let directory_lock = acquire_lock(&anchor_path).map_err(store_error)?;
    let (anchor, fresh) = resolve_anchor(&store, intent, &workspace, &anchor_path, &before_save)?;
    anchor
        .location
        .validate(store.root(), &anchor.location.manager_id)
        .map_err(store_error)?;
    if anchor.location.workspace != workspace
        || anchor.creation.request_id != intent.request_id
        || anchor.creation.request != intent.request
        || anchor.creation.resolved_workspace != workspace
        || anchor.creation.catalog != intent.catalog.as_ref().map(|c| c.source.clone())
    {
        return Err(SetupError::RequestConflict);
    }
    let record_path = anchor.location.record_path();
    let record_lock = acquire_lock(&record_path).map_err(store_error)?;
    let manager = if fresh {
        let manager = ManagerWorkspace::new_with_creation(
            anchor.location.manager_id.clone(),
            anchor.creation.clone(),
            intent.catalog.as_ref().map(VerifiedProjectCatalog::catalog),
        )
        .map_err(|_| SetupError::InvalidInput)?;
        if let Some(catalog) = &intent.catalog {
            catalog.revalidate()?;
        }
        before_save(SavePhase::Record)?;
        write_document(&record_path, &manager, true).map_err(store_error)?;
        manager
    } else {
        // An anchor alone cannot prove a previously saved record never existed.
        // A missing/corrupt local record is not automatically rebuilt on retry.
        read_document::<ManagerWorkspace>(&record_path).map_err(store_error)?
    };
    check_manager(&anchor, &manager).map_err(store_error)?;
    let current: HomeAnchor = read_document(&anchor_path).map_err(store_error)?;
    if current != anchor {
        return Err(SetupError::RequestConflict);
    }
    before_save(SavePhase::Index)?;
    write_document(
        &anchor.location.index_path(),
        &HomeIndex {
            manager_directory: anchor.location.clone(),
        },
        true,
    )
    .map_err(store_error)?;
    drop(record_lock);
    drop(directory_lock);
    drop(registry_lock);
    Ok(CreateOutcome {
        manager_id: anchor.location.manager_id,
        receipt: anchor.creation,
        historical: !fresh,
    })
}

fn resolve_anchor(
    store: &FileManagerWorkspaces,
    intent: &PreparedCreateIntent,
    workspace: &Path,
    anchor_path: &Path,
    before_save: &impl Fn(SavePhase) -> Result<(), SetupError>,
) -> Result<(HomeAnchor, bool), SetupError> {
    let state = anchor_path.parent().ok_or(SetupError::InvalidInput)?;
    let (anchor, fresh) = match fs::symlink_metadata(anchor_path) {
        Ok(_) => (
            read_document::<HomeAnchor>(anchor_path).map_err(store_error)?,
            false,
        ),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if state.join(crate::manager_home::RECORD_NAME).exists() {
                return Err(SetupError::WorkspaceInUse);
            }
            if let Some(catalog) = &intent.catalog {
                catalog.revalidate()?;
            }
            let id = ManagerId::new(generate_catalog_id("manager"))
                .map_err(|_| SetupError::InvalidInput)?;
            let anchor = HomeAnchor {
                location: HomeLocation {
                    version: 1,
                    manager_id: id,
                    registry_root: store.root().into(),
                    workspace: workspace.to_path_buf(),
                },
                creation: CreationReceipt {
                    request_id: intent.request_id.clone(),
                    request: intent.request.clone(),
                    resolved_workspace: workspace.to_path_buf(),
                    catalog: intent.catalog.as_ref().map(|c| c.source.clone()),
                    initial_configuration_revision: 0,
                },
            };
            before_save(SavePhase::Anchor)?;
            write_document(anchor_path, &anchor, true).map_err(store_error)?;
            (anchor, true)
        }
        Err(_) => return Err(SetupError::Unavailable),
    };
    Ok((anchor, fresh))
}

#[cfg(test)]
#[path = "manager_home_tests.rs"]
mod tests;
