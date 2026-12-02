//! Parsing for `projects.toml` — the user's project list config.
//!
//! # File format
//!
//! ```toml
//! [[project]]
//! name = "my-app"
//! path = "~/code/my-app"
//! target = "local"
//!
//! [[project]]
//! name = "remote-box"
//! path = "/home/user/code"
//! target = "ssh"
//! host = "192.168.1.10"
//! user = "user"
//!
//! [[project]]
//! name = "wsl-project"
//! path = "/home/user/code"
//! target = "wsl"
//! distro = "Ubuntu"
//! ```

use serde::{Deserialize, Serialize};

/// Top-level structure of `projects.toml`.
///
/// Deserializes from a TOML file that contains one or more `[[project]]` entries.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ProjectConfig {
    /// All projects listed in the config file.
    #[serde(default, rename = "project")]
    pub projects: Vec<Project>,
}

/// A single project entry from `[[project]]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Project {
    /// Display name shown in the Project View sidebar.
    pub name: String,
    /// Local or remote path to open in the terminal.
    pub path: String,
    /// Where the project runs (local shell, WSL distro, or SSH host).
    #[serde(flatten)]
    pub target: ProjectTarget,
}

/// Discriminates where a project's shell session runs.
///
/// Serialised via a `target` string field plus optional companion fields:
///
/// | `target`  | extra fields            |
/// |-----------|-------------------------|
/// | `"local"` | —                       |
/// | `"wsl"`   | `distro: String`        |
/// | `"ssh"`   | `host: String`, `user: String` |
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "target", rename_all = "lowercase")]
pub enum ProjectTarget {
    /// Run in the local Windows shell.
    Local,
    /// Run inside a WSL distribution.
    Wsl {
        /// Name of the WSL distro (e.g. `"Ubuntu"`).
        distro: String,
    },
    /// Run on a remote host via SSH.
    Ssh {
        /// Hostname or IP address.
        host: String,
        /// SSH username.
        user: String,
        /// SSH port. `None` means default (22). Emitted to TOML only when `Some`.
        #[serde(default)]
        port: Option<u16>,
    },
}

/// # Errors
///
/// Returns a catalog error if the text is invalid TOML, does not match either
/// supported schema, or violates catalog integrity constraints.
pub fn parse_projects(
    toml_text: &str,
) -> Result<ProjectConfig, crate::project_catalog::CatalogError> {
    let projects = crate::project_catalog::parse_catalog(toml_text)?
        .resolve_projects()?
        .into_iter()
        .map(|resolved| resolved.project)
        .collect();
    Ok(ProjectConfig { projects })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn parse_local_project() {
        let toml = r#"
[[project]]
name = "my-app"
path = "~/code/my-app"
target = "local"
"#;
        let cfg = parse_projects(toml).unwrap();
        assert_eq!(cfg.projects.len(), 1);
        let p = &cfg.projects[0];
        assert_eq!(p.name, "my-app");
        assert_eq!(p.path, "~/code/my-app");
        assert_eq!(p.target, ProjectTarget::Local);
    }

    #[test]
    fn parse_wsl_project() {
        let toml = r#"
[[project]]
name = "wsl-project"
path = "/home/user/code"
target = "wsl"
distro = "Ubuntu"
"#;
        let cfg = parse_projects(toml).unwrap();
        assert_eq!(cfg.projects.len(), 1);
        let p = &cfg.projects[0];
        assert_eq!(p.name, "wsl-project");
        assert_eq!(p.path, "/home/user/code");
        assert_eq!(
            p.target,
            ProjectTarget::Wsl {
                distro: "Ubuntu".to_owned()
            }
        );
    }

    #[test]
    fn parse_ssh_project() {
        let toml = r#"
[[project]]
name = "remote-box"
path = "/home/user/code"
target = "ssh"
host = "192.168.1.10"
user = "user"
"#;
        let cfg = parse_projects(toml).unwrap();
        assert_eq!(cfg.projects.len(), 1);
        let p = &cfg.projects[0];
        assert_eq!(p.name, "remote-box");
        assert_eq!(p.path, "/home/user/code");
        assert_eq!(
            p.target,
            ProjectTarget::Ssh {
                host: "192.168.1.10".to_owned(),
                user: "user".to_owned(),
                port: None,
            }
        );
    }

    #[test]
    fn parse_multiple_projects() {
        let toml = r#"
[[project]]
name = "local-app"
path = "~/code/local-app"
target = "local"

[[project]]
name = "wsl-dev"
path = "/home/dev/project"
target = "wsl"
distro = "Debian"

[[project]]
name = "prod-server"
path = "/srv/app"
target = "ssh"
host = "10.0.0.1"
user = "deploy"
"#;
        let cfg = parse_projects(toml).unwrap();
        assert_eq!(cfg.projects.len(), 3);

        assert_eq!(cfg.projects[0].name, "local-app");
        assert_eq!(cfg.projects[0].target, ProjectTarget::Local);

        assert_eq!(cfg.projects[1].name, "wsl-dev");
        assert_eq!(
            cfg.projects[1].target,
            ProjectTarget::Wsl {
                distro: "Debian".to_owned()
            }
        );

        assert_eq!(cfg.projects[2].name, "prod-server");
        assert_eq!(
            cfg.projects[2].target,
            ProjectTarget::Ssh {
                host: "10.0.0.1".to_owned(),
                user: "deploy".to_owned(),
                port: None,
            }
        );
    }

    #[test]
    fn parse_empty_file() {
        let cfg = parse_projects("").unwrap();
        assert!(cfg.projects.is_empty());
    }

    #[test]
    fn parse_ssh_project_with_port() {
        let toml = r#"
[[project]]
name = "remote-box"
path = "/home/user/code"
target = "ssh"
host = "192.168.1.10"
user = "user"
port = 2222
"#;
        let cfg = parse_projects(toml).unwrap();
        assert_eq!(
            cfg.projects[0].target,
            ProjectTarget::Ssh {
                host: "192.168.1.10".to_owned(),
                user: "user".to_owned(),
                port: Some(2222),
            }
        );
    }

    #[test]
    fn parse_ssh_project_without_port_defaults_none() {
        let toml = r#"
[[project]]
name = "remote-box"
path = "/x"
target = "ssh"
host = "h"
user = "u"
"#;
        let cfg = parse_projects(toml).unwrap();
        assert_eq!(
            cfg.projects[0].target,
            ProjectTarget::Ssh {
                host: "h".to_owned(),
                user: "u".to_owned(),
                port: None,
            }
        );
    }

    #[test]
    fn project_target_serialize_round_trip() {
        for t in [
            ProjectTarget::Local,
            ProjectTarget::Wsl {
                distro: "Ubuntu".to_owned(),
            },
            ProjectTarget::Ssh {
                host: "h".to_owned(),
                user: "u".to_owned(),
                port: Some(2222),
            },
            ProjectTarget::Ssh {
                host: "h".to_owned(),
                user: String::new(),
                port: None,
            },
        ] {
            let json = serde_json::to_string(&t).unwrap();
            let back: ProjectTarget = serde_json::from_str(&json).unwrap();
            assert_eq!(t, back);
        }
    }
}
