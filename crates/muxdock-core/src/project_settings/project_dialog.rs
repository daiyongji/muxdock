//! Pure state for adding and editing one catalog project under a fixed target.

use crate::project_catalog::{
    CatalogError, ProjectCatalog, ProjectSpec, ProjectTargetSpec, generate_catalog_id,
};
use std::sync::atomic::{AtomicU64, Ordering};

static PROJECT_BROWSE_REQUEST_SEQUENCE: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone)]
pub enum ProjectDialogMode {
    Add,
    Edit,
}

#[derive(Debug, Clone, Default)]
pub enum ProjectBrowseState {
    #[default]
    Closed,
    Loading {
        request_id: u64,
    },
    Ready {
        request_id: u64,
        entries: Vec<String>,
    },
    Error {
        request_id: u64,
        message: String,
    },
}

#[derive(Debug, Clone)]
pub struct ProjectDialogState {
    pub project_id: String,
    pub mode: ProjectDialogMode,
    pub target: ProjectTargetSpec,
    pub target_label: String,
    pub name: String,
    pub path: String,
    pub name_dirty: bool,
    pub saving: bool,
    pub error: Option<String>,
    pub delete_confirmation: bool,
    pub browser: ProjectBrowseState,
}

impl ProjectDialogState {
    #[must_use]
    pub fn new(target: ProjectTargetSpec, target_label: impl Into<String>) -> Self {
        Self {
            project_id: generate_catalog_id("project"),
            mode: ProjectDialogMode::Add,
            target,
            target_label: target_label.into(),
            name: String::new(),
            path: String::new(),
            name_dirty: false,
            saving: false,
            error: None,
            delete_confirmation: false,
            browser: ProjectBrowseState::Closed,
        }
    }

    #[must_use]
    pub fn edit(project: &ProjectSpec, target_label: impl Into<String>) -> Self {
        Self {
            project_id: project.id.clone(),
            mode: ProjectDialogMode::Edit,
            target: project.target.clone(),
            target_label: target_label.into(),
            name: project.name.clone(),
            path: project.path.clone(),
            name_dirty: true,
            saving: false,
            error: None,
            delete_confirmation: false,
            browser: ProjectBrowseState::Closed,
        }
    }

    pub fn set_name(&mut self, name: String) {
        self.name = name;
        self.name_dirty = true;
        self.error = None;
    }

    pub fn set_path(&mut self, path: String) {
        if !self.name_dirty {
            self.name = path_name(&path);
        }
        self.path = path;
        self.error = None;
        self.browser = ProjectBrowseState::Closed;
    }

    #[must_use]
    pub fn can_save(&self) -> bool {
        !self.saving && !self.name.trim().is_empty() && !self.path.trim().is_empty()
    }

    #[must_use]
    pub fn is_editing(&self) -> bool {
        matches!(self.mode, ProjectDialogMode::Edit)
    }

    pub fn begin_browse(&mut self) -> u64 {
        if self.path.trim().is_empty() {
            self.path = match &self.target {
                ProjectTargetSpec::Local => String::new(),
                ProjectTargetSpec::Wsl { .. } => "/home".into(),
                ProjectTargetSpec::Ssh { .. } => "~".into(),
            };
        }
        let request_id = PROJECT_BROWSE_REQUEST_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        self.browser = ProjectBrowseState::Loading { request_id };
        request_id
    }

    #[must_use]
    pub fn accepts_browse_response(&self, request_id: u64) -> bool {
        match &self.browser {
            ProjectBrowseState::Loading {
                request_id: current,
            }
            | ProjectBrowseState::Ready {
                request_id: current,
                ..
            }
            | ProjectBrowseState::Error {
                request_id: current,
                ..
            } => *current == request_id,
            ProjectBrowseState::Closed => false,
        }
    }

    pub fn apply_browse_result(
        &mut self,
        request_id: u64,
        result: Result<(String, Vec<String>), String>,
    ) {
        if !self.accepts_browse_response(request_id) {
            return;
        }
        match result {
            Ok((path, entries)) => {
                self.set_path(path);
                self.browser = ProjectBrowseState::Ready {
                    request_id,
                    entries,
                };
            }
            Err(message) => {
                self.browser = ProjectBrowseState::Error {
                    request_id,
                    message,
                };
            }
        }
    }

    /// Return a validated project draft, including catalog-wide location checks.
    ///
    /// # Errors
    /// Returns a field or duplicate-location message suitable for the dialog.
    pub fn validate_against(&self, catalog: &ProjectCatalog) -> Result<ProjectSpec, String> {
        if self.name.trim().is_empty() {
            return Err("Project name is required".into());
        }
        if self.path.trim().is_empty() {
            return Err("Project directory is required".into());
        }
        let project = ProjectSpec {
            id: self.project_id.clone(),
            name: self.name.trim().to_string(),
            path: self.path.trim().to_string(),
            target: self.target.clone(),
        };
        let mut candidate = catalog.clone();
        if let Some(existing) = candidate
            .projects
            .iter_mut()
            .find(|existing| existing.id == project.id)
        {
            *existing = project.clone();
        } else {
            candidate.projects.push(project.clone());
        }
        candidate.validate().map_err(|error| match error {
            CatalogError::DuplicateLocation { first, second } => {
                let other_id = if first == project.id { second } else { first };
                let other_name = catalog
                    .projects
                    .iter()
                    .find(|existing| existing.id == other_id)
                    .map_or(other_id.as_str(), |existing| existing.name.as_str());
                format!("This directory is already configured as '{other_name}'")
            }
            other => other.to_string(),
        })?;
        Ok(project)
    }
}

fn path_name(path: &str) -> String {
    path.trim()
        .trim_end_matches(['/', '\\'])
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .to_string()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::project_catalog::{CATALOG_VERSION, CatalogSource};

    fn catalog() -> ProjectCatalog {
        ProjectCatalog {
            version: CATALOG_VERSION,
            source: CatalogSource::V2,
            ssh_hosts: vec![],
            projects: vec![ProjectSpec {
                id: "one".into(),
                name: "existing".into(),
                path: "D:\\code\\one".into(),
                target: ProjectTargetSpec::Local,
            }],
        }
    }

    #[test]
    fn selected_path_defaults_name_until_name_is_dirty() {
        let mut state = ProjectDialogState::new(ProjectTargetSpec::Local, "Local");
        state.set_path("D:\\code\\alpha".into());
        assert_eq!(state.name, "alpha");
        state.set_name("Custom".into());
        state.set_path("D:\\code\\beta".into());
        assert_eq!(state.name, "Custom");
    }

    #[test]
    fn edit_mode_keeps_project_id_and_target() {
        let project = &catalog().projects[0];
        let state = ProjectDialogState::edit(project, "Local");
        let validated = state.validate_against(&catalog()).unwrap();
        assert_eq!(validated.id, "one");
        assert_eq!(validated.target, ProjectTargetSpec::Local);
    }

    #[test]
    fn fixed_ssh_target_cannot_be_changed_by_form_fields() {
        let target = ProjectTargetSpec::Ssh {
            host_id: "host-nova".into(),
        };
        let mut state = ProjectDialogState::new(target.clone(), "nova");
        state.set_path("/git/app".into());
        let validated = state
            .validate_against(&ProjectCatalog {
                version: CATALOG_VERSION,
                source: CatalogSource::V2,
                ssh_hosts: vec![crate::project_catalog::SshHostSpec {
                    id: "host-nova".into(),
                    name: "nova".into(),
                    connection: crate::project_catalog::SshConnectionSpec::ConfigAlias {
                        alias: "nova".into(),
                        port: None,
                    },
                }],
                projects: vec![],
            })
            .unwrap();
        assert_eq!(validated.target, target);
    }

    #[test]
    fn duplicate_location_names_existing_project() {
        let mut state = ProjectDialogState::new(ProjectTargetSpec::Local, "Local");
        state.set_path("d:/CODE/one/".into());
        let error = state.validate_against(&catalog()).unwrap_err();
        assert!(error.contains("existing"));
    }

    #[test]
    fn stale_browse_result_is_ignored() {
        let mut state = ProjectDialogState::new(
            ProjectTargetSpec::Ssh {
                host_id: "host".into(),
            },
            "host",
        );
        let obsolete_request = state.begin_browse();
        let current = state.begin_browse();
        state.apply_browse_result(obsolete_request, Ok(("/stale".into(), vec![])));
        assert_ne!(state.path, "/stale");
        state.apply_browse_result(current, Ok(("/current".into(), vec!["src".into()])));
        assert_eq!(state.path, "/current");
    }
}
