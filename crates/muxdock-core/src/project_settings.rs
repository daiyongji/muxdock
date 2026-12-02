//! Pure, window-independent model for the Projects sidebar.

pub mod project_dialog;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::project_catalog::{
    ProjectCatalog, ProjectSpec, ProjectTargetSpec, SshConnectionSpec, SshHostSpec,
    generate_catalog_id,
};
use crate::ssh_config::HostAlias;

static HOST_TEST_REQUEST_SEQUENCE: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostConnectionMode {
    ConfigAlias,
    Manual,
}

#[derive(Debug, Clone)]
pub struct SshHostDialogState {
    pub host_id: Option<String>,
    pub name: String,
    pub name_dirty: bool,
    pub mode: HostConnectionMode,
    pub aliases: Vec<HostAlias>,
    pub selected_alias: Option<String>,
    pub hostname: String,
    pub user: String,
    pub port_draft: String,
    pub saving: bool,
    pub testing: bool,
    pub error: Option<String>,
    pub test_message: Option<String>,
    pub request_id: u64,
    pub delete_confirmation: Option<usize>,
}

impl SshHostDialogState {
    #[must_use]
    pub fn new(aliases: Vec<HostAlias>) -> Self {
        Self {
            host_id: None,
            name: String::new(),
            name_dirty: false,
            mode: HostConnectionMode::ConfigAlias,
            aliases,
            selected_alias: None,
            hostname: String::new(),
            user: String::new(),
            port_draft: String::new(),
            saving: false,
            testing: false,
            error: None,
            test_message: None,
            request_id: 0,
            delete_confirmation: None,
        }
    }

    #[must_use]
    pub fn edit(host: &SshHostSpec, aliases: Vec<HostAlias>) -> Self {
        let mut state = Self::new(aliases);
        state.host_id = Some(host.id.clone());
        state.name.clone_from(&host.name);
        state.name_dirty = true;
        match &host.connection {
            SshConnectionSpec::ConfigAlias { alias, port } => {
                state.mode = HostConnectionMode::ConfigAlias;
                state.selected_alias = Some(alias.clone());
                state.port_draft = port.map_or_else(String::new, |port| port.to_string());
            }
            SshConnectionSpec::Manual {
                hostname,
                user,
                port,
            } => {
                state.mode = HostConnectionMode::Manual;
                state.hostname.clone_from(hostname);
                state.user.clone_from(user);
                state.port_draft = port.map_or_else(String::new, |port| port.to_string());
            }
        }
        state
    }

    pub fn set_mode(&mut self, mode: HostConnectionMode) {
        self.invalidate_test();
        self.mode = mode;
        self.error = None;
        self.test_message = None;
        self.port_draft.clear();
        match mode {
            HostConnectionMode::ConfigAlias => {
                self.hostname.clear();
                self.user.clear();
            }
            HostConnectionMode::Manual => self.selected_alias = None,
        }
    }

    pub fn select_alias(&mut self, alias: String) {
        self.invalidate_test();
        self.selected_alias = Some(alias.clone());
        if !self.name_dirty {
            self.name = alias;
        }
        self.error = None;
        self.test_message = None;
    }

    pub fn set_name(&mut self, name: String) {
        self.invalidate_test();
        self.name = name;
        self.name_dirty = true;
        self.error = None;
    }

    /// Parse the optional port draft.
    ///
    /// # Errors
    /// Returns an error when the non-empty draft is not in `1..=65535`.
    pub fn port(&self) -> Result<Option<u16>, &'static str> {
        let draft = self.port_draft.trim();
        if draft.is_empty() {
            return Ok(None);
        }
        draft
            .parse::<u16>()
            .ok()
            .filter(|port| *port > 0)
            .map(Some)
            .ok_or("Port must be between 1 and 65535")
    }

    #[must_use]
    pub fn can_save(&self) -> bool {
        !self.saving && self.to_host_spec().is_ok()
    }

    /// Build the validated catalog host represented by this draft.
    ///
    /// # Errors
    /// Returns an error when required connection fields or the port are invalid.
    pub fn to_host_spec(&self) -> Result<SshHostSpec, &'static str> {
        if self.name.trim().is_empty() {
            return Err("Display name is required");
        }
        let port = self.port()?;
        let connection = match self.mode {
            HostConnectionMode::ConfigAlias => {
                let alias = self
                    .selected_alias
                    .as_deref()
                    .filter(|alias| !alias.trim().is_empty())
                    .ok_or("Select an SSH config alias")?;
                SshConnectionSpec::ConfigAlias {
                    alias: alias.to_string(),
                    port,
                }
            }
            HostConnectionMode::Manual => {
                if self.hostname.trim().is_empty() || self.user.trim().is_empty() {
                    return Err("Hostname and user are required");
                }
                SshConnectionSpec::Manual {
                    hostname: self.hostname.trim().to_string(),
                    user: self.user.trim().to_string(),
                    port,
                }
            }
        };
        Ok(SshHostSpec {
            id: self
                .host_id
                .clone()
                .unwrap_or_else(|| generate_catalog_id("host")),
            name: self.name.trim().to_string(),
            connection,
        })
    }

    pub fn invalidate_test(&mut self) {
        self.request_id = HOST_TEST_REQUEST_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        self.testing = false;
    }

    pub fn begin_test(&mut self) -> u64 {
        self.request_id = HOST_TEST_REQUEST_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        self.testing = true;
        self.request_id
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ProjectGroupKey {
    Wsl(String),
    Ssh(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HostConnectionStatus {
    #[default]
    Unknown,
    Testing,
    Connected,
    Unreachable,
    AuthRequired,
}

#[derive(Debug, Clone, Default)]
pub struct ProjectSettingsState {
    expanded: HashSet<ProjectGroupKey>,
    host_status: HashMap<String, HostConnectionStatus>,
}

impl ProjectSettingsState {
    pub fn toggle(&mut self, key: ProjectGroupKey) {
        if !self.expanded.remove(&key) {
            self.expanded.insert(key);
        }
    }

    #[must_use]
    pub fn is_expanded(&self, key: &ProjectGroupKey) -> bool {
        self.expanded.contains(key)
    }

    pub fn set_host_status(&mut self, host_id: impl Into<String>, status: HostConnectionStatus) {
        self.host_status.insert(host_id.into(), status);
    }

    #[must_use]
    pub fn host_status(&self, host_id: &str) -> HostConnectionStatus {
        self.host_status.get(host_id).copied().unwrap_or_default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectTreeModel {
    pub local: Vec<ProjectTreeProject>,
    pub wsl: Vec<WslProjectGroup>,
    pub ssh: Vec<SshProjectGroup>,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectTreeProject {
    pub id: String,
    pub name: String,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WslProjectGroup {
    pub distro: String,
    pub expanded: bool,
    pub projects: Vec<ProjectTreeProject>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshProjectGroup {
    pub host_id: String,
    pub name: String,
    pub connection_label: String,
    pub status: HostConnectionStatus,
    pub expanded: bool,
    pub projects: Vec<ProjectTreeProject>,
}

#[must_use]
pub fn build_project_tree(
    catalog: &ProjectCatalog,
    state: &ProjectSettingsState,
    query: &str,
) -> ProjectTreeModel {
    let query = query.trim().to_lowercase();
    let filtering = !query.is_empty();
    let mut model = ProjectTreeModel {
        local: Vec::new(),
        wsl: Vec::new(),
        ssh: Vec::new(),
        errors: Vec::new(),
    };

    for project in &catalog.projects {
        if matches!(project.target, ProjectTargetSpec::Local) && project_matches(project, &query) {
            model.local.push(project_row(project));
        }
    }

    let mut distros = Vec::<String>::new();
    for project in &catalog.projects {
        if let ProjectTargetSpec::Wsl { distro } = &project.target
            && !distros.contains(distro)
        {
            distros.push(distro.clone());
        }
    }
    for distro in distros {
        let group_matches = text_matches(&distro, &query);
        let projects: Vec<_> = catalog
            .projects
            .iter()
            .filter(|project| {
                matches!(&project.target, ProjectTargetSpec::Wsl { distro: candidate } if candidate == &distro)
                    && (group_matches || project_matches(project, &query))
            })
            .map(project_row)
            .collect();
        if !filtering || group_matches || !projects.is_empty() {
            let key = ProjectGroupKey::Wsl(distro.clone());
            model.wsl.push(WslProjectGroup {
                distro,
                expanded: filtering || state.is_expanded(&key),
                projects,
            });
        }
    }

    let hosts: HashMap<&str, &SshHostSpec> = catalog
        .ssh_hosts
        .iter()
        .map(|host| (host.id.as_str(), host))
        .collect();
    for host in &catalog.ssh_hosts {
        let connection_label = connection_label(&host.connection);
        let group_matches = text_matches(&host.name, &query)
            || text_matches(&connection_label, &query)
            || text_matches(&host.id, &query);
        let projects: Vec<_> = catalog
            .projects
            .iter()
            .filter(|project| {
                matches!(&project.target, ProjectTargetSpec::Ssh { host_id } if host_id == &host.id)
                    && (group_matches || project_matches(project, &query))
            })
            .map(project_row)
            .collect();
        if !filtering || group_matches || !projects.is_empty() {
            let key = ProjectGroupKey::Ssh(host.id.clone());
            model.ssh.push(SshProjectGroup {
                host_id: host.id.clone(),
                name: host.name.clone(),
                connection_label,
                status: state.host_status(&host.id),
                expanded: filtering || state.is_expanded(&key),
                projects,
            });
        }
    }

    for project in &catalog.projects {
        if let ProjectTargetSpec::Ssh { host_id } = &project.target
            && !hosts.contains_key(host_id.as_str())
        {
            model.errors.push(format!(
                "Project '{}' references missing SSH host '{}'",
                project.name, host_id
            ));
        }
    }
    model
}

fn project_row(project: &ProjectSpec) -> ProjectTreeProject {
    ProjectTreeProject {
        id: project.id.clone(),
        name: project.name.clone(),
        path: project.path.clone(),
    }
}

fn project_matches(project: &ProjectSpec, query: &str) -> bool {
    text_matches(&project.name, query)
        || text_matches(&project.path, query)
        || text_matches(&project.id, query)
}

fn text_matches(value: &str, query: &str) -> bool {
    query.is_empty() || value.to_lowercase().contains(query)
}

fn connection_label(connection: &SshConnectionSpec) -> String {
    match connection {
        SshConnectionSpec::ConfigAlias { alias, port } => {
            port.map_or_else(|| alias.clone(), |port| format!("{alias}:{port}"))
        }
        SshConnectionSpec::Manual {
            hostname,
            user,
            port,
        } => port.map_or_else(
            || format!("{user}@{hostname}"),
            |port| format!("{user}@{hostname}:{port}"),
        ),
    }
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
            ssh_hosts: vec![SshHostSpec {
                id: "host-nova".into(),
                name: "Build Server".into(),
                connection: SshConnectionSpec::ConfigAlias {
                    alias: "nova".into(),
                    port: None,
                },
            }],
            projects: vec![
                ProjectSpec {
                    id: "local-a".into(),
                    name: "MuxDock".into(),
                    path: "D:\\git\\muxdock".into(),
                    target: ProjectTargetSpec::Local,
                },
                ProjectSpec {
                    id: "wsl-a".into(),
                    name: "API".into(),
                    path: "/home/me/api".into(),
                    target: ProjectTargetSpec::Wsl {
                        distro: "Ubuntu".into(),
                    },
                },
                ProjectSpec {
                    id: "ssh-a".into(),
                    name: "Trade".into(),
                    path: "/git/mytrade".into(),
                    target: ProjectTargetSpec::Ssh {
                        host_id: "host-nova".into(),
                    },
                },
            ],
        }
    }

    #[test]
    fn groups_local_wsl_and_ssh_in_catalog_order() {
        let model = build_project_tree(&catalog(), &ProjectSettingsState::default(), "");
        assert_eq!(model.local[0].id, "local-a");
        assert_eq!(model.wsl[0].distro, "Ubuntu");
        assert_eq!(model.ssh[0].host_id, "host-nova");
    }

    #[test]
    fn toggle_changes_only_ui_state() {
        let catalog = catalog();
        let unchanged = catalog.clone();
        let mut state = ProjectSettingsState::default();
        state.toggle(ProjectGroupKey::Ssh("host-nova".into()));
        assert!(build_project_tree(&catalog, &state, "").ssh[0].expanded);
        assert_eq!(catalog, unchanged);
    }

    #[test]
    fn search_matches_host_alias_name_project_and_path() {
        for query in ["nova", "build", "trade", "/git/mytrade"] {
            let model = build_project_tree(&catalog(), &ProjectSettingsState::default(), query);
            assert_eq!(model.ssh.len(), 1, "query={query}");
            assert!(model.ssh[0].expanded);
        }
    }

    #[test]
    fn search_reveals_ancestors_without_mutating_expansion() {
        let state = ProjectSettingsState::default();
        assert!(build_project_tree(&catalog(), &state, "trade").ssh[0].expanded);
        assert!(!build_project_tree(&catalog(), &state, "").ssh[0].expanded);
    }

    #[test]
    fn dangling_project_is_rendered_as_error() {
        let mut catalog = catalog();
        catalog.projects[2].target = ProjectTargetSpec::Ssh {
            host_id: "missing".into(),
        };
        let model = build_project_tree(&catalog, &ProjectSettingsState::default(), "");
        assert_eq!(model.errors.len(), 1);
    }

    fn aliases() -> Vec<HostAlias> {
        vec![HostAlias {
            alias: "nova".into(),
            host: Some("10.0.0.9".into()),
            user: Some("dev".into()),
            port: None,
        }]
    }

    #[test]
    fn host_mode_switch_clears_incompatible_fields() {
        let mut state = SshHostDialogState::new(aliases());
        state.select_alias("nova".into());
        state.port_draft = "22".into();
        state.set_mode(HostConnectionMode::Manual);
        assert!(state.selected_alias.is_none());
        assert!(state.port_draft.is_empty());
        state.hostname = "box".into();
        state.user = "me".into();
        state.set_mode(HostConnectionMode::ConfigAlias);
        assert!(state.hostname.is_empty());
        assert!(state.user.is_empty());
    }

    #[test]
    fn alias_defaults_name_only_until_name_is_dirty() {
        let mut state = SshHostDialogState::new(aliases());
        state.select_alias("nova".into());
        assert_eq!(state.name, "nova");
        state.set_name("Build server".into());
        state.select_alias("other".into());
        assert_eq!(state.name, "Build server");
    }

    #[test]
    fn port_draft_accepts_partial_but_only_valid_u16_commits() {
        let mut state = SshHostDialogState::new(aliases());
        state.port_draft = "6".into();
        assert_eq!(state.port(), Ok(Some(6)));
        state.port_draft = "65536".into();
        assert!(state.port().is_err());
        state.port_draft = "-".into();
        assert!(state.port().is_err());
    }

    #[test]
    fn save_does_not_depend_on_test_success() {
        let mut state = SshHostDialogState::new(aliases());
        state.select_alias("nova".into());
        state.test_message = Some("Unreachable".into());
        assert!(state.can_save());
    }

    #[test]
    fn editing_keeps_stable_host_id() {
        let host = &catalog().ssh_hosts[0];
        let mut state = SshHostDialogState::edit(host, aliases());
        state.set_name("Renamed".into());
        assert_eq!(state.to_host_spec().unwrap().id, host.id);
    }
}
