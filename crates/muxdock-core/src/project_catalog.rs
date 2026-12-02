//! Durable project catalog: SSH host definitions plus projects that reference
//! those hosts by stable ID.
//!
//! The catalog is pure logic. Filesystem mutation and comment-preserving TOML
//! writes belong to `muxdock-platform`.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Deserialize;

use crate::project_view::{Project, ProjectConfig, ProjectTarget};

pub const CATALOG_VERSION: u32 = 2;

static ID_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Generate a process-unique, human-inspectable catalog entity ID.
///
/// The catalog store still validates uniqueness before committing, so a clock
/// collision cannot silently replace an existing entity.
#[must_use]
pub fn generate_catalog_id(prefix: &str) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    let sequence = ID_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}-{nanos:x}-{:x}-{sequence:x}", std::process::id())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CatalogSource {
    Empty,
    V1Projected,
    V2,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectCatalog {
    pub version: u32,
    pub ssh_hosts: Vec<SshHostSpec>,
    pub projects: Vec<ProjectSpec>,
    pub source: CatalogSource,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshHostSpec {
    pub id: String,
    pub name: String,
    pub connection: SshConnectionSpec,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SshConnectionSpec {
    ConfigAlias {
        alias: String,
        port: Option<u16>,
    },
    Manual {
        hostname: String,
        user: String,
        port: Option<u16>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectSpec {
    pub id: String,
    pub name: String,
    pub path: String,
    pub target: ProjectTargetSpec,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProjectTargetSpec {
    Local,
    Wsl { distro: String },
    Ssh { host_id: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedProject {
    pub id: String,
    pub project: Project,
}

#[derive(Debug)]
pub enum CatalogError {
    Toml(toml::de::Error),
    UnsupportedVersion(u32),
    EmptyId(&'static str),
    EmptyField(&'static str),
    DuplicateHostId(String),
    DuplicateProjectId(String),
    InvalidHostConnection(String),
    InvalidProjectTarget { project_id: String, target: String },
    DanglingHost { project_id: String, host_id: String },
    DuplicateLocation { first: String, second: String },
}

impl fmt::Display for CatalogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Toml(err) => write!(f, "invalid projects.toml: {err}"),
            Self::UnsupportedVersion(version) => {
                write!(f, "unsupported projects.toml version {version}")
            }
            Self::EmptyId(kind) => write!(f, "{kind} ID must not be empty"),
            Self::EmptyField(field) => write!(f, "{field} must not be empty"),
            Self::DuplicateHostId(id) => write!(f, "duplicate SSH host ID '{id}'"),
            Self::DuplicateProjectId(id) => write!(f, "duplicate project ID '{id}'"),
            Self::InvalidHostConnection(id) => {
                write!(f, "SSH host '{id}' has an invalid connection definition")
            }
            Self::InvalidProjectTarget { project_id, target } => {
                write!(f, "project '{project_id}' has invalid target '{target}'")
            }
            Self::DanglingHost {
                project_id,
                host_id,
            } => write!(
                f,
                "project '{project_id}' references missing SSH host '{host_id}'"
            ),
            Self::DuplicateLocation { first, second } => write!(
                f,
                "projects '{first}' and '{second}' resolve to the same location"
            ),
        }
    }
}

impl std::error::Error for CatalogError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Toml(err) => Some(err),
            _ => None,
        }
    }
}

impl From<toml::de::Error> for CatalogError {
    fn from(value: toml::de::Error) -> Self {
        Self::Toml(value)
    }
}

#[derive(Debug, Deserialize)]
struct VersionProbe {
    version: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct CatalogWire {
    version: u32,
    #[serde(default, rename = "ssh_host")]
    ssh_hosts: Vec<SshHostWire>,
    #[serde(default, rename = "project")]
    projects: Vec<ProjectWire>,
}

#[derive(Debug, Deserialize)]
struct SshHostWire {
    id: String,
    name: String,
    #[serde(default)]
    ssh_alias: Option<String>,
    #[serde(default)]
    hostname: Option<String>,
    #[serde(default)]
    user: Option<String>,
    #[serde(default)]
    port: Option<u16>,
}

#[derive(Debug, Deserialize)]
struct ProjectWire {
    id: String,
    name: String,
    path: String,
    target: String,
    #[serde(default)]
    distro: Option<String>,
    #[serde(default)]
    host_id: Option<String>,
}

/// Parse either the v2 catalog or the legacy flat `[[project]]` document.
/// This function performs no I/O and never rewrites its input.
///
/// # Errors
///
/// Returns [`CatalogError`] when the TOML is malformed, uses an unsupported
/// schema version, or violates catalog identity/reference constraints.
pub fn parse_catalog(text: &str) -> Result<ProjectCatalog, CatalogError> {
    if text.trim().is_empty() {
        return Ok(ProjectCatalog {
            version: CATALOG_VERSION,
            ssh_hosts: Vec::new(),
            projects: Vec::new(),
            source: CatalogSource::Empty,
        });
    }

    let probe: VersionProbe = toml::from_str(text)?;
    let catalog = match probe.version {
        Some(CATALOG_VERSION) => parse_v2(text)?,
        Some(other) => return Err(CatalogError::UnsupportedVersion(other)),
        None => project_v1(text)?,
    };
    catalog.validate()?;
    Ok(catalog)
}

fn parse_v2(text: &str) -> Result<ProjectCatalog, CatalogError> {
    let wire: CatalogWire = toml::from_str(text)?;
    if wire.version != CATALOG_VERSION {
        return Err(CatalogError::UnsupportedVersion(wire.version));
    }

    let mut ssh_hosts = Vec::with_capacity(wire.ssh_hosts.len());
    for host in wire.ssh_hosts {
        let alias = nonempty(host.ssh_alias);
        let hostname = nonempty(host.hostname);
        let user = nonempty(host.user);
        let connection = match (alias, hostname, user, host.port) {
            (Some(alias), None, None, port) if port != Some(0) => {
                SshConnectionSpec::ConfigAlias { alias, port }
            }
            (None, Some(hostname), Some(user), port) if port != Some(0) => {
                SshConnectionSpec::Manual {
                    hostname,
                    user,
                    port,
                }
            }
            _ => return Err(CatalogError::InvalidHostConnection(host.id)),
        };
        ssh_hosts.push(SshHostSpec {
            id: host.id,
            name: host.name,
            connection,
        });
    }

    let mut projects = Vec::with_capacity(wire.projects.len());
    for project in wire.projects {
        let target = match project.target.as_str() {
            "local" if project.distro.is_none() && project.host_id.is_none() => {
                ProjectTargetSpec::Local
            }
            "wsl" if project.host_id.is_none() => {
                let Some(distro) = nonempty(project.distro) else {
                    return Err(CatalogError::InvalidProjectTarget {
                        project_id: project.id,
                        target: project.target,
                    });
                };
                ProjectTargetSpec::Wsl { distro }
            }
            "ssh" if project.distro.is_none() => {
                let Some(host_id) = nonempty(project.host_id) else {
                    return Err(CatalogError::InvalidProjectTarget {
                        project_id: project.id,
                        target: project.target,
                    });
                };
                ProjectTargetSpec::Ssh { host_id }
            }
            _ => {
                return Err(CatalogError::InvalidProjectTarget {
                    project_id: project.id,
                    target: project.target,
                });
            }
        };
        projects.push(ProjectSpec {
            id: project.id,
            name: project.name,
            path: project.path,
            target,
        });
    }

    Ok(ProjectCatalog {
        version: CATALOG_VERSION,
        ssh_hosts,
        projects,
        source: CatalogSource::V2,
    })
}

fn project_v1(text: &str) -> Result<ProjectCatalog, CatalogError> {
    let config: ProjectConfig = toml::from_str(text)?;
    let mut ssh_hosts = Vec::new();
    let mut endpoint_ids: HashMap<(String, String, Option<u16>), String> = HashMap::new();
    let mut projects = Vec::with_capacity(config.projects.len());
    let mut projected_locations = HashSet::new();

    for (index, project) in config.projects.into_iter().enumerate() {
        let target = match project.target {
            ProjectTarget::Local => ProjectTargetSpec::Local,
            ProjectTarget::Wsl { distro } => ProjectTargetSpec::Wsl { distro },
            ProjectTarget::Ssh { host, user, port } => {
                let key = (host.clone(), user.clone(), port);
                let host_id = endpoint_ids.entry(key).or_insert_with(|| {
                    let id = format!("host-v1-{:04}", ssh_hosts.len() + 1);
                    let connection = if user.trim().is_empty() {
                        SshConnectionSpec::ConfigAlias {
                            alias: host.clone(),
                            port,
                        }
                    } else {
                        SshConnectionSpec::Manual {
                            hostname: host.clone(),
                            user: user.clone(),
                            port,
                        }
                    };
                    ssh_hosts.push(SshHostSpec {
                        id: id.clone(),
                        name: host,
                        connection,
                    });
                    id
                });
                ProjectTargetSpec::Ssh {
                    host_id: host_id.clone(),
                }
            }
        };
        let spec = ProjectSpec {
            id: format!("project-v1-{:04}", index + 1),
            name: project.name,
            path: project.path,
            target,
        };
        // Legacy v1 accepted duplicate configured locations. Keep the first
        // row during the read-only projection so an existing file remains
        // usable and its first v2 write can converge to the stricter schema.
        // The untouched v1 bytes are backed up by the store before migration.
        if projected_locations.insert(location_key(&spec)) {
            projects.push(spec);
        }
    }

    Ok(ProjectCatalog {
        version: CATALOG_VERSION,
        ssh_hosts,
        projects,
        source: CatalogSource::V1Projected,
    })
}

fn nonempty(value: Option<String>) -> Option<String> {
    value.filter(|value| !value.trim().is_empty())
}

impl ProjectCatalog {
    /// Check IDs, required fields, references, connection forms, and location
    /// uniqueness without performing I/O.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogError`] describing the first integrity violation.
    pub fn validate(&self) -> Result<(), CatalogError> {
        if self.version != CATALOG_VERSION {
            return Err(CatalogError::UnsupportedVersion(self.version));
        }

        let mut host_ids = HashSet::new();
        for host in &self.ssh_hosts {
            if host.id.trim().is_empty() {
                return Err(CatalogError::EmptyId("SSH host"));
            }
            if host.name.trim().is_empty() {
                return Err(CatalogError::EmptyField("SSH host name"));
            }
            if !host_ids.insert(host.id.as_str()) {
                return Err(CatalogError::DuplicateHostId(host.id.clone()));
            }
            match &host.connection {
                SshConnectionSpec::ConfigAlias { alias, port }
                    if alias.trim().is_empty() || *port == Some(0) =>
                {
                    return Err(CatalogError::InvalidHostConnection(host.id.clone()));
                }
                SshConnectionSpec::Manual {
                    hostname,
                    user,
                    port,
                } if hostname.trim().is_empty() || user.trim().is_empty() || *port == Some(0) => {
                    return Err(CatalogError::InvalidHostConnection(host.id.clone()));
                }
                _ => {}
            }
        }

        let mut project_ids = HashSet::new();
        let mut locations: HashMap<String, &str> = HashMap::new();
        for project in &self.projects {
            if project.id.trim().is_empty() {
                return Err(CatalogError::EmptyId("project"));
            }
            if project.name.trim().is_empty() {
                return Err(CatalogError::EmptyField("project name"));
            }
            if project.path.trim().is_empty() {
                return Err(CatalogError::EmptyField("project path"));
            }
            if !project_ids.insert(project.id.as_str()) {
                return Err(CatalogError::DuplicateProjectId(project.id.clone()));
            }
            if let ProjectTargetSpec::Ssh { host_id } = &project.target
                && !host_ids.contains(host_id.as_str())
            {
                return Err(CatalogError::DanglingHost {
                    project_id: project.id.clone(),
                    host_id: host_id.clone(),
                });
            }

            let key = location_key(project);
            if let Some(first) = locations.insert(key, project.id.as_str()) {
                return Err(CatalogError::DuplicateLocation {
                    first: first.to_string(),
                    second: project.id.clone(),
                });
            }
        }
        Ok(())
    }

    /// Resolve catalog host references into the flat runtime project shape.
    ///
    /// # Errors
    ///
    /// Returns [`CatalogError`] if validation fails or an SSH project refers
    /// to a host that cannot be resolved.
    pub fn resolve_projects(&self) -> Result<Vec<ResolvedProject>, CatalogError> {
        self.validate()?;
        let hosts: HashMap<&str, &SshHostSpec> = self
            .ssh_hosts
            .iter()
            .map(|host| (host.id.as_str(), host))
            .collect();
        self.projects
            .iter()
            .map(|spec| {
                let target = match &spec.target {
                    ProjectTargetSpec::Local => ProjectTarget::Local,
                    ProjectTargetSpec::Wsl { distro } => ProjectTarget::Wsl {
                        distro: distro.clone(),
                    },
                    ProjectTargetSpec::Ssh { host_id } => {
                        let host = hosts.get(host_id.as_str()).ok_or_else(|| {
                            CatalogError::DanglingHost {
                                project_id: spec.id.clone(),
                                host_id: host_id.clone(),
                            }
                        })?;
                        match &host.connection {
                            SshConnectionSpec::ConfigAlias { alias, port } => ProjectTarget::Ssh {
                                host: alias.clone(),
                                user: String::new(),
                                port: *port,
                            },
                            SshConnectionSpec::Manual {
                                hostname,
                                user,
                                port,
                            } => ProjectTarget::Ssh {
                                host: hostname.clone(),
                                user: user.clone(),
                                port: *port,
                            },
                        }
                    }
                };
                Ok(ResolvedProject {
                    id: spec.id.clone(),
                    project: Project {
                        name: spec.name.clone(),
                        path: spec.path.clone(),
                        target,
                    },
                })
            })
            .collect()
    }
}

fn location_key(project: &ProjectSpec) -> String {
    let path = match project.target {
        ProjectTargetSpec::Local => normalize_local_path(&project.path),
        ProjectTargetSpec::Wsl { .. } | ProjectTargetSpec::Ssh { .. } => {
            normalize_unix_path(&project.path)
        }
    };
    match &project.target {
        ProjectTargetSpec::Local => format!("local|{path}"),
        ProjectTargetSpec::Wsl { distro } => format!("wsl|{distro}|{path}"),
        ProjectTargetSpec::Ssh { host_id } => format!("ssh|{host_id}|{path}"),
    }
}

fn normalize_local_path(path: &str) -> String {
    let windows_like = path.contains('\\')
        || path.starts_with("//")
        || path.as_bytes().get(1).is_some_and(|byte| *byte == b':');
    if windows_like {
        let replaced = path.replace('/', "\\");
        let is_unc = replaced.starts_with("\\\\");
        let mut out = String::with_capacity(replaced.len());
        let mut previous_separator = false;
        for ch in replaced.trim_start_matches('\\').chars() {
            if ch == '\\' {
                if !previous_separator {
                    out.push(ch);
                }
                previous_separator = true;
            } else {
                out.push(ch);
                previous_separator = false;
            }
        }
        if is_unc {
            out.insert_str(0, "\\\\");
        } else if replaced.starts_with('\\') {
            out.insert(0, '\\');
        }
        while out.ends_with('\\') && out.len() > usize::from(is_unc) + 3 {
            out.pop();
        }
        out.to_lowercase()
    } else {
        normalize_unix_path(path)
    }
}

fn normalize_unix_path(path: &str) -> String {
    let absolute = path.starts_with('/');
    let joined = path
        .split('/')
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("/");
    if absolute {
        format!("/{joined}")
    } else {
        joined
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    const V2: &str = r#"
version = 2

[[ssh_host]]
id = "alias"
name = "Alias host"
ssh_alias = "nova"

[[ssh_host]]
id = "manual"
name = "Manual host"
hostname = "10.0.0.8"
user = "deploy"
port = 2222

[[project]]
id = "local"
name = "muxdock"
path = "D:\\git\\muxdock"
target = "local"

[[project]]
id = "wsl"
name = "api"
path = "/home/me/api"
target = "wsl"
distro = "Ubuntu"

[[project]]
id = "remote"
name = "mytrade"
path = "/git/mytrade"
target = "ssh"
host_id = "alias"
"#;

    #[test]
    fn v2_parses_alias_and_manual_hosts() {
        let catalog = parse_catalog(V2).unwrap();
        assert_eq!(catalog.source, CatalogSource::V2);
        assert_eq!(catalog.ssh_hosts.len(), 2);
        assert!(matches!(
            catalog.ssh_hosts[0].connection,
            SshConnectionSpec::ConfigAlias { ref alias, port: None } if alias == "nova"
        ));
        assert!(matches!(
            catalog.ssh_hosts[1].connection,
            SshConnectionSpec::Manual {
                port: Some(2222),
                ..
            }
        ));
    }

    #[test]
    fn v2_parses_local_wsl_and_ssh_projects() {
        let catalog = parse_catalog(V2).unwrap();
        assert_eq!(catalog.projects.len(), 3);
        assert!(matches!(
            catalog.projects[0].target,
            ProjectTargetSpec::Local
        ));
        assert!(matches!(
            catalog.projects[1].target,
            ProjectTargetSpec::Wsl { ref distro } if distro == "Ubuntu"
        ));
        assert!(matches!(
            catalog.projects[2].target,
            ProjectTargetSpec::Ssh { ref host_id } if host_id == "alias"
        ));
    }

    #[test]
    fn v2_rejects_duplicate_host_ids() {
        let text = V2.replace("id = \"manual\"", "id = \"alias\"");
        assert!(matches!(
            parse_catalog(&text),
            Err(CatalogError::DuplicateHostId(id)) if id == "alias"
        ));
    }

    #[test]
    fn v2_rejects_duplicate_project_ids() {
        let text = V2.replace("id = \"wsl\"", "id = \"local\"");
        assert!(matches!(
            parse_catalog(&text),
            Err(CatalogError::DuplicateProjectId(id)) if id == "local"
        ));
    }

    #[test]
    fn v2_rejects_dangling_host_id() {
        let text = V2.replace("host_id = \"alias\"", "host_id = \"missing\"");
        assert!(matches!(
            parse_catalog(&text),
            Err(CatalogError::DanglingHost { host_id, .. }) if host_id == "missing"
        ));
    }

    #[test]
    fn v2_rejects_host_with_alias_and_manual_fields() {
        let text = V2.replace(
            "ssh_alias = \"nova\"",
            "ssh_alias = \"nova\"\nhostname = \"x\"\nuser = \"u\"",
        );
        assert!(matches!(
            parse_catalog(&text),
            Err(CatalogError::InvalidHostConnection(id)) if id == "alias"
        ));
    }

    #[test]
    fn v2_rejects_host_with_neither_connection_form() {
        let text = V2.replace("ssh_alias = \"nova\"", "");
        assert!(matches!(
            parse_catalog(&text),
            Err(CatalogError::InvalidHostConnection(id)) if id == "alias"
        ));
    }

    #[test]
    fn windows_local_duplicate_is_case_and_separator_insensitive() {
        let text = format!(
            "{V2}\n[[project]]\nid = \"dup\"\nname = \"dup\"\npath = \"d:/GIT/muxdock/\"\ntarget = \"local\"\n"
        );
        assert!(matches!(
            parse_catalog(&text),
            Err(CatalogError::DuplicateLocation { .. })
        ));
    }

    #[test]
    fn windows_unc_duplicate_preserves_server_root_semantics() {
        let text = r#"
version = 2

[[project]]
id = "one"
name = "one"
path = "\\\\Server\\Share\\Repo"
target = "local"

[[project]]
id = "two"
name = "two"
path = "//server/share/repo/"
target = "local"
"#;
        assert!(matches!(
            parse_catalog(text),
            Err(CatalogError::DuplicateLocation { .. })
        ));
    }

    #[test]
    fn remote_paths_are_case_sensitive() {
        let text = format!(
            "{V2}\n[[project]]\nid = \"upper\"\nname = \"upper\"\npath = \"/git/MYTRADE\"\ntarget = \"ssh\"\nhost_id = \"alias\"\n"
        );
        assert!(parse_catalog(&text).is_ok());
    }

    #[test]
    fn remote_trailing_slash_is_normalized() {
        let text = format!(
            "{V2}\n[[project]]\nid = \"dup\"\nname = \"dup\"\npath = \"/git//mytrade/\"\ntarget = \"ssh\"\nhost_id = \"alias\"\n"
        );
        assert!(matches!(
            parse_catalog(&text),
            Err(CatalogError::DuplicateLocation { .. })
        ));
    }

    #[test]
    fn same_remote_path_on_different_hosts_is_valid() {
        let text = format!(
            "{V2}\n[[project]]\nid = \"other\"\nname = \"other\"\npath = \"/git/mytrade\"\ntarget = \"ssh\"\nhost_id = \"manual\"\n"
        );
        assert!(parse_catalog(&text).is_ok());
    }

    #[test]
    fn alias_resolves_to_empty_user_and_default_port() {
        let projects = parse_catalog(V2).unwrap().resolve_projects().unwrap();
        assert_eq!(
            projects[2].project.target,
            ProjectTarget::Ssh {
                host: "nova".into(),
                user: String::new(),
                port: None,
            }
        );
    }

    #[test]
    fn manual_host_resolves_user_hostname_and_port() {
        let text = V2.replace("host_id = \"alias\"", "host_id = \"manual\"");
        let projects = parse_catalog(&text).unwrap().resolve_projects().unwrap();
        assert_eq!(
            projects[2].project.target,
            ProjectTarget::Ssh {
                host: "10.0.0.8".into(),
                user: "deploy".into(),
                port: Some(2222),
            }
        );
    }

    #[test]
    fn host_edit_changes_all_child_resolved_targets() {
        let mut catalog = parse_catalog(V2).unwrap();
        catalog.ssh_hosts[0].connection = SshConnectionSpec::Manual {
            hostname: "new.example".into(),
            user: "me".into(),
            port: None,
        };
        let resolved = catalog.resolve_projects().unwrap();
        assert!(matches!(
            resolved[2].project.target,
            ProjectTarget::Ssh { ref host, ref user, .. }
                if host == "new.example" && user == "me"
        ));
    }

    const V1: &str = r#"
[[project]]
name = "local"
path = "D:\\git\\local"
target = "local"

[[project]]
name = "one"
path = "/git/one"
target = "ssh"
host = "nova"
user = "me"

[[project]]
name = "two"
path = "/git/two"
target = "ssh"
host = "nova"
user = "me"
"#;

    #[test]
    fn v1_projects_project_to_catalog_without_io() {
        let catalog = parse_catalog(V1).unwrap();
        assert_eq!(catalog.source, CatalogSource::V1Projected);
        assert_eq!(catalog.projects.len(), 3);
        assert_eq!(catalog.projects[0].id, "project-v1-0001");
    }

    #[test]
    fn v1_ssh_projects_with_same_endpoint_share_one_host() {
        let catalog = parse_catalog(V1).unwrap();
        assert_eq!(catalog.ssh_hosts.len(), 1);
        assert!(matches!(
            (&catalog.projects[1].target, &catalog.projects[2].target),
            (ProjectTargetSpec::Ssh { host_id: a }, ProjectTargetSpec::Ssh { host_id: b })
                if a == b
        ));
    }

    #[test]
    fn v1_ssh_projects_with_different_user_or_port_do_not_share_host() {
        let text = V1.replacen("user = \"me\"", "user = \"other\"\nport = 2222", 1);
        let catalog = parse_catalog(&text).unwrap();
        assert_eq!(catalog.ssh_hosts.len(), 2);
    }

    #[test]
    fn v1_projection_preserves_project_order() {
        let catalog = parse_catalog(V1).unwrap();
        let names: Vec<&str> = catalog
            .projects
            .iter()
            .map(|project| project.name.as_str())
            .collect();
        assert_eq!(names, ["local", "one", "two"]);
    }

    #[test]
    fn v1_projection_ids_are_deterministic_for_unchanged_text() {
        let first = parse_catalog(V1).unwrap();
        let second = parse_catalog(V1).unwrap();
        assert_eq!(first, second);
    }

    #[test]
    fn v1_duplicate_location_keeps_first_for_compatible_migration() {
        let text = format!(
            "{V1}\n[[project]]\nname = \"duplicate\"\npath = \"D:\\\\git\\\\local\"\ntarget = \"local\"\n"
        );
        let catalog = parse_catalog(&text).unwrap();
        assert_eq!(catalog.projects.len(), 3);
        assert_eq!(catalog.projects[0].name, "local");
        assert!(
            !catalog
                .projects
                .iter()
                .any(|project| project.name == "duplicate")
        );
    }

    #[test]
    fn empty_document_is_empty_catalog() {
        let catalog = parse_catalog("  \n").unwrap();
        assert_eq!(catalog.source, CatalogSource::Empty);
        assert!(catalog.projects.is_empty());
        assert!(catalog.ssh_hosts.is_empty());
    }

    #[test]
    fn generated_ids_have_requested_prefix() {
        assert!(generate_catalog_id("host").starts_with("host-"));
        assert!(generate_catalog_id("project").starts_with("project-"));
    }

    #[test]
    fn sequential_generated_ids_are_distinct() {
        assert_ne!(generate_catalog_id("host"), generate_catalog_id("host"));
    }
}
