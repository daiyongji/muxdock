//! Bounded, user-triggered OpenSSH connectivity probe for catalog hosts.

use std::process::Command;
use std::time::{Duration, Instant};

use muxdock_core::project_catalog::{SshConnectionSpec, SshHostSpec};
use muxdock_core::project_settings::HostConnectionStatus;

use crate::ssh::connection_sharing_args;
use crate::{output_with_deadline, system_ssh_path};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshProbePlan {
    pub program: String,
    pub args: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshProbeResult {
    pub status: HostConnectionStatus,
    pub message: String,
}

#[must_use]
pub fn plan_ssh_probe(host: &SshHostSpec) -> SshProbePlan {
    let (destination, port) = match &host.connection {
        SshConnectionSpec::ConfigAlias { alias, port } => (alias.clone(), *port),
        SshConnectionSpec::Manual {
            hostname,
            user,
            port,
        } => (format!("{user}@{hostname}"), *port),
    };
    let mut args = vec![
        "-o".into(),
        "BatchMode=yes".into(),
        "-o".into(),
        "ConnectTimeout=8".into(),
    ];
    args.extend(connection_sharing_args());
    if let Some(port) = port {
        args.extend(["-p".into(), port.to_string()]);
    }
    args.extend([destination, "true".into()]);
    SshProbePlan {
        program: system_ssh_path().to_string_lossy().into_owned(),
        args,
    }
}

#[must_use]
pub fn probe_ssh_host(host: &SshHostSpec, deadline: Duration) -> SshProbeResult {
    let plan = plan_ssh_probe(host);
    let mut command = Command::new(plan.program);
    command.args(plan.args);
    let started = Instant::now();
    match output_with_deadline(command, deadline) {
        Ok(output) if output.status.success() => SshProbeResult {
            status: HostConnectionStatus::Connected,
            message: "Connected".into(),
        },
        Ok(output) => {
            let stderr = String::from_utf8_lossy(&output.stderr);
            if stderr.to_ascii_lowercase().contains("permission denied") {
                SshProbeResult {
                    status: HostConnectionStatus::AuthRequired,
                    message: "Authentication required".into(),
                }
            } else if started.elapsed() >= deadline {
                SshProbeResult {
                    status: HostConnectionStatus::Unreachable,
                    message: "Connection timed out".into(),
                }
            } else {
                let detail = stderr.lines().next().unwrap_or("Connection failed").trim();
                SshProbeResult {
                    status: HostConnectionStatus::Unreachable,
                    message: if detail.is_empty() {
                        "Connection failed".into()
                    } else {
                        detail.to_string()
                    },
                }
            }
        }
        Err(error) => SshProbeResult {
            status: HostConnectionStatus::Unreachable,
            message: format!("Could not start SSH: {error}"),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alias_probe_preserves_alias_without_flattening() {
        let plan = plan_ssh_probe(&SshHostSpec {
            id: "h".into(),
            name: "Host".into(),
            connection: SshConnectionSpec::ConfigAlias {
                alias: "prod".into(),
                port: None,
            },
        });
        assert!(plan.args.contains(&"prod".to_string()));
        assert!(!plan.args.iter().any(|arg| arg.contains('@')));
    }

    #[test]
    fn manual_probe_plans_user_host_and_port() {
        let plan = plan_ssh_probe(&SshHostSpec {
            id: "h".into(),
            name: "Host".into(),
            connection: SshConnectionSpec::Manual {
                hostname: "box".into(),
                user: "dev".into(),
                port: Some(2222),
            },
        });
        assert!(plan.args.contains(&"dev@box".to_string()));
        assert!(plan.args.windows(2).any(|pair| pair == ["-p", "2222"]));
    }
}
