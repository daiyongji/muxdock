//! One Manager's authoritative data lives in its own directory. The application
//! registry contains location indexes only; legacy inline records remain readable.
use crate::manager_store::{ManagerStoreError, read_document};
use muxdock_core::manager_workspace::{CreationReceipt, ManagerId, ManagerWorkspace};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

pub const STATE_DIRECTORY: &str = ".muxdock";
pub const RECORD_NAME: &str = "manager.json";
pub const ANCHOR_NAME: &str = "manager-registration.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HomeLocation {
    pub version: u32,
    pub manager_id: ManagerId,
    pub registry_root: PathBuf,
    pub workspace: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HomeIndex {
    pub manager_directory: HomeLocation,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HomeAnchor {
    pub location: HomeLocation,
    pub creation: CreationReceipt,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RegistryEntry {
    Home(HomeIndex),
    Legacy(Box<ManagerWorkspace>),
}

pub struct ResolvedRecord {
    pub path: PathBuf,
    pub manager: ManagerWorkspace,
    pub home: Option<HomeAnchor>,
}

impl HomeLocation {
    pub fn state_directory(&self) -> PathBuf {
        self.workspace.join(STATE_DIRECTORY)
    }
    pub fn record_path(&self) -> PathBuf {
        self.state_directory().join(RECORD_NAME)
    }
    pub fn index_path(&self) -> PathBuf {
        self.registry_root
            .join(format!("{}.json", self.manager_id.as_str()))
    }
    pub fn validate(&self, registry: &Path, id: &ManagerId) -> Result<(), ManagerStoreError> {
        if self.version != 1
            || &self.manager_id != id
            || self.registry_root != registry
            || fs::canonicalize(registry)? != registry
            || !self.workspace.is_absolute()
            || fs::canonicalize(&self.workspace)? != self.workspace
        {
            return Err(invalid("Manager directory index scope changed"));
        }
        let state = self.state_directory();
        if !fs::symlink_metadata(&state)?.file_type().is_dir() || fs::canonicalize(&state)? != state
        {
            return Err(invalid(
                "Manager state directory is unavailable or redirected",
            ));
        }
        Ok(())
    }
}

pub fn resolve(registry: &Path, id: &ManagerId) -> Result<ResolvedRecord, ManagerStoreError> {
    let registry = fs::canonicalize(registry)?;
    let index_path = registry.join(format!("{}.json", id.as_str()));
    // Untagged typed decoding retains duplicate-key and legacy schema checks;
    // do not round-trip through Value, whose map would discard duplicate keys.
    let entry: RegistryEntry = read_document(&index_path)?;
    let location = match entry {
        RegistryEntry::Legacy(manager) => {
            if manager.id() != id {
                return Err(invalid("Manager file identity mismatch"));
            }
            return Ok(ResolvedRecord {
                path: index_path,
                manager: *manager,
                home: None,
            });
        }
        RegistryEntry::Home(index) => index.manager_directory,
    };
    location.validate(&registry, id)?;
    let anchor: HomeAnchor = read_document(&location.state_directory().join(ANCHOR_NAME))?;
    if anchor.location != location {
        return Err(invalid("Manager directory registration changed"));
    }
    let path = location.record_path();
    let manager: ManagerWorkspace = read_document(&path)?;
    check_manager(&anchor, &manager)?;
    Ok(ResolvedRecord {
        path,
        manager,
        home: Some(anchor),
    })
}

pub fn check_manager(
    anchor: &HomeAnchor,
    manager: &ManagerWorkspace,
) -> Result<(), ManagerStoreError> {
    if manager.id() != &anchor.location.manager_id
        || manager.settings().workspace != anchor.location.workspace
        || manager.creation_receipt() != Some(&anchor.creation)
    {
        return Err(invalid(
            "Manager data does not match its directory registration",
        ));
    }
    manager.validate()?;
    Ok(())
}

pub fn revalidate(anchor: &HomeAnchor) -> Result<(), ManagerStoreError> {
    let location = &anchor.location;
    location.validate(&location.registry_root, &location.manager_id)?;
    let index: HomeIndex = read_document(&location.index_path())?;
    let current: HomeAnchor = read_document(&location.state_directory().join(ANCHOR_NAME))?;
    if index.manager_directory != *location || current != *anchor {
        return Err(invalid("Manager directory index or registration changed"));
    }
    Ok(())
}

pub fn reject_existing_home(workspace: &Path) -> Result<(), ManagerStoreError> {
    for name in [ANCHOR_NAME, RECORD_NAME] {
        match fs::symlink_metadata(workspace.join(STATE_DIRECTORY).join(name)) {
            Ok(_) => return Err(invalid("directory already contains Manager home data")),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn invalid(reason: &str) -> ManagerStoreError {
    ManagerStoreError::Format(reason.into())
}
