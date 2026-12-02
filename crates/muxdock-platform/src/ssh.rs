//! Locate the system OpenSSH binary.
//!
//! Per spec §4.2:
//! - Windows: `C:\Windows\System32\OpenSSH\ssh.exe`
//! - macOS: `/usr/bin/ssh`
//!
//! ADR-0007 (now Windows-only known issue caveat) covers the SSH-under-
//! ConPTY TTY-flag mismatch — a problem on Windows, fine on macOS via
//! `forkpty`. The binary path itself isn't affected; this module just
//! returns where to find it.
//!
//! If the canonical path doesn't exist, we fall back to `"ssh"` so a
//! third-party install (Git for Windows, MSYS2, MacPorts) on `PATH`
//! still works. The caller's `Command` machinery does the resolution.

use std::{
    collections::{BTreeMap, HashMap},
    path::PathBuf,
};

#[cfg(target_os = "macos")]
use std::os::unix::fs::PermissionsExt as _;

use muxdock_core::profile::SshTarget;

use crate::pty::SpawnConfig;

#[cfg(target_os = "macos")]
const CONTROL_PERSIST_SECS: u64 = 600;

/// Path to the system `ssh` binary. Always returns a `PathBuf` — falls
/// back to the bare command name when the canonical install isn't there.
#[must_use]
pub fn system_ssh_path() -> PathBuf {
    #[cfg(windows)]
    {
        let canonical = PathBuf::from(r"C:\Windows\System32\OpenSSH\ssh.exe");
        if canonical.exists() {
            canonical
        } else {
            PathBuf::from("ssh.exe")
        }
    }
    #[cfg(target_os = "macos")]
    {
        let canonical = PathBuf::from("/usr/bin/ssh");
        if canonical.exists() {
            canonical
        } else {
            PathBuf::from("ssh")
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        // Linux dev-only (per spec §2.3) — match the macOS conventions.
        let canonical = PathBuf::from("/usr/bin/ssh");
        if canonical.exists() {
            canonical
        } else {
            PathBuf::from("ssh")
        }
    }
}

/// OpenSSH arguments that let all MuxDock connections to the same endpoint
/// share one authenticated transport.
///
/// macOS otherwise asks Keychain to authorize the same private key once for
/// the terminal and again for each helper/status connection. Windows OpenSSH
/// does not support Unix-domain control sockets, so its argument list remains
/// unchanged.
#[must_use]
pub fn connection_sharing_args() -> Vec<String> {
    #[cfg(target_os = "macos")]
    {
        let Some(control_dir) = crate::paths::cache_dir().map(|path| path.join("ssh-control"))
        else {
            return Vec::new();
        };
        if std::fs::create_dir_all(&control_dir).is_err() {
            return Vec::new();
        }

        if std::fs::set_permissions(&control_dir, std::fs::Permissions::from_mode(0o700)).is_err() {
            return Vec::new();
        }

        let control_path = control_dir.join("%C").to_string_lossy().into_owned();
        vec![
            "-o".into(),
            "ControlMaster=auto".into(),
            "-o".into(),
            format!("ControlPersist={CONTROL_PERSIST_SECS}"),
            "-o".into(),
            format!("ControlPath={control_path}"),
        ]
    }
    #[cfg(not(target_os = "macos"))]
    {
        Vec::new()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RemoteInvocation {
    Program { program: String, args: Vec<String> },
    UserShell,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteCommand {
    pub cwd: String,
    pub preflight: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub invocation: RemoteInvocation,
}

impl RemoteCommand {
    #[must_use]
    pub fn to_shell_command(&self) -> String {
        render_shell_command(&self.cwd, &self.preflight, &self.env, &self.invocation)
    }

    #[must_use]
    pub fn into_shell_command(self) -> String {
        let Self {
            cwd,
            preflight,
            env,
            invocation,
        } = self;
        render_shell_command(&cwd, &preflight, &env, &invocation)
    }
}

fn render_shell_command(
    cwd: &str,
    preflight: &[String],
    env: &BTreeMap<String, String>,
    invocation: &RemoteInvocation,
) -> String {
    let mut parts = Vec::new();

    if !cwd.trim().is_empty() {
        parts.push(format!("cd {}", sh_quote_path(cwd)));
    }

    parts.extend(
        preflight
            .iter()
            .map(String::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned),
    );

    parts.push(exec_command(env, invocation));
    // Wrap in `bash -ilc` so the remote sees a login + interactive shell,
    // matching what `ssh user@host` (no command) does. `-l` sources
    // `.bash_profile`/`.profile`; `-i` lets `.bashrc` run past the standard
    // `case $- in *i*) ;; *) return;; esac` guard so env exported there
    // (e.g. ANTHROPIC_AUTH_TOKEN, nvm setup) reaches the agent.
    format!("bash -ilc {}", sh_quote(&parts.join(" && ")))
}

fn exec_command(env: &BTreeMap<String, String>, invocation: &RemoteInvocation) -> String {
    let mut out = String::from("exec ");

    if !env.is_empty() {
        out.push_str("env");
        for (key, value) in env {
            if key.is_empty() || key.contains('=') {
                continue;
            }
            out.push(' ');
            out.push_str(&sh_quote(&format!("{key}={value}")));
        }
        out.push(' ');
    }

    match invocation {
        RemoteInvocation::Program { program, args } => {
            out.push_str(&sh_quote(program));
            for arg in args {
                out.push(' ');
                out.push_str(&sh_quote(arg));
            }
        }
        RemoteInvocation::UserShell => out.push_str("\"${SHELL:-sh}\""),
    }

    out
}

#[must_use]
pub fn plan_ssh(target: &SshTarget, remote: RemoteCommand) -> SpawnConfig {
    let mut args = vec![
        "-tt".to_string(),
        "-o".to_string(),
        "ServerAliveInterval=30".to_string(),
        "-o".to_string(),
        "ServerAliveCountMax=3".to_string(),
    ];
    args.extend(connection_sharing_args());

    if let Some(port) = target.port {
        args.push("-p".to_string());
        args.push(port.to_string());
    }

    if target.forward_agent {
        args.push("-A".to_string());
    }

    if !target.jump.is_empty() {
        args.push("-J".to_string());
        args.push(target.jump.join(","));
    }

    for forward in &target.forward {
        if !forward.trim().is_empty() {
            args.push("-L".to_string());
            args.push(forward.clone());
        }
    }

    // End OpenSSH option parsing before the user/config-derived destination.
    // This is defense in depth for aliases and usernames beginning with `-`.
    args.push("--".to_string());
    args.push(target.host.clone());
    args.push(remote.into_shell_command());

    SpawnConfig {
        program: system_ssh_path().to_string_lossy().into_owned(),
        args,
        cwd: None,
        env: HashMap::new(),
    }
}

fn sh_quote(s: &str) -> String {
    if s.is_empty() {
        return "''".to_string();
    }
    if s.bytes().all(|b| {
        matches!(
            b,
            b'a'..=b'z'
                | b'A'..=b'Z'
                | b'0'..=b'9'
                | b'_'
                | b'-'
                | b'.'
                | b'/'
                | b':'
                | b'@'
                | b'%'
                | b'+'
                | b'='
                | b','
        )
    }) {
        return s.to_string();
    }

    let mut out = String::from("'");
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

fn sh_quote_path(s: &str) -> String {
    if s == "~" {
        return "~".to_string();
    }
    if let Some(rest) = s.strip_prefix("~/") {
        return format!("~/{}", sh_quote(rest));
    }
    sh_quote(s)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use std::collections::BTreeMap;

    use muxdock_core::profile::SshTarget;

    use super::*;

    #[test]
    fn system_ssh_path_yields_a_path() {
        let p = system_ssh_path();
        // Just sanity: not empty, ends with some recognisable form.
        let s = p.to_string_lossy();
        assert!(s.ends_with("ssh") || s.ends_with("ssh.exe"), "got {s}");
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_connections_share_an_app_private_control_socket() {
        let args = connection_sharing_args();
        assert!(args.iter().any(|arg| arg == "ControlMaster=auto"));
        assert!(args.iter().any(|arg| arg == "ControlPersist=600"));
        let path = args
            .iter()
            .find_map(|arg| arg.strip_prefix("ControlPath="))
            .unwrap_or_default();
        assert!(!path.is_empty());
        assert!(path.contains("muxdock"));
        assert!(path.ends_with("/%C"));
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn non_macos_connections_do_not_enable_control_sockets() {
        assert!(connection_sharing_args().is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn windows_path_is_under_system32_or_bare() {
        let p = system_ssh_path();
        let s = p.to_string_lossy().to_lowercase();
        assert!(
            s.contains("system32\\openssh") || s == "ssh.exe",
            "unexpected ssh path on windows: {s}"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_path_is_usr_bin_or_bare() {
        let p = system_ssh_path();
        let s = p.to_string_lossy();
        assert!(
            s == "/usr/bin/ssh" || s == "ssh",
            "unexpected ssh path on macOS: {s}"
        );
    }

    #[test]
    fn sh_quote_handles_safe_spaces_quotes_and_empty() {
        assert_eq!(sh_quote("abc/def-1_2"), "abc/def-1_2");
        assert_eq!(sh_quote("two words"), "'two words'");
        assert_eq!(sh_quote("don't"), "'don'\\''t'");
        assert_eq!(sh_quote(""), "''");
    }

    #[test]
    fn remote_command_composes_cd_preflight_env_and_exec() {
        let mut env = BTreeMap::new();
        env.insert("ANTHROPIC_API_KEY".to_string(), "sk test".to_string());
        let remote = RemoteCommand {
            cwd: "/srv/app".to_string(),
            preflight: vec!["test -x \"$(command -v claude)\"".to_string()],
            env,
            invocation: RemoteInvocation::Program {
                program: "claude".to_string(),
                args: vec!["--resume".to_string(), "abc 123".to_string()],
            },
        };

        assert_eq!(
            remote.to_shell_command(),
            "bash -ilc 'cd /srv/app && test -x \"$(command -v claude)\" && exec env '\\''ANTHROPIC_API_KEY=sk test'\\'' claude --resume '\\''abc 123'\\'''"
        );
    }

    #[test]
    fn remote_command_can_open_user_shell() {
        let remote = RemoteCommand {
            cwd: "~".to_string(),
            preflight: Vec::new(),
            env: BTreeMap::new(),
            invocation: RemoteInvocation::UserShell,
        };

        let expected = ["bash -ilc 'cd ~ && exec \"", "$", "{SHELL:-sh}", "\"'"].concat();
        assert_eq!(remote.to_shell_command(), expected);
    }

    #[test]
    fn plan_ssh_emits_p_flag_when_port_set() {
        let target = SshTarget {
            host: "example.com".to_string(),
            cwd: "/x".to_string(),
            forward_agent: false,
            jump: Vec::new(),
            forward: Vec::new(),
            port: Some(2222),
        };
        let remote = RemoteCommand {
            cwd: "/x".to_string(),
            preflight: Vec::new(),
            env: BTreeMap::new(),
            invocation: RemoteInvocation::UserShell,
        };
        let cmd = plan_ssh(&target, remote);
        assert!(cmd.args.windows(2).any(|w| w == ["-p", "2222"]));
    }

    #[test]
    fn plan_ssh_omits_p_flag_when_port_none() {
        let target = SshTarget {
            host: "example.com".to_string(),
            cwd: "/x".to_string(),
            forward_agent: false,
            jump: Vec::new(),
            forward: Vec::new(),
            port: None,
        };
        let remote = RemoteCommand {
            cwd: "/x".to_string(),
            preflight: Vec::new(),
            env: BTreeMap::new(),
            invocation: RemoteInvocation::UserShell,
        };
        let cmd = plan_ssh(&target, remote);
        assert!(!cmd.args.iter().any(|a| a == "-p"));
    }

    #[test]
    fn plan_ssh_adds_keepalive_forwarding_jump_and_remote_command() {
        let target = SshTarget {
            host: "prod".to_string(),
            cwd: "/srv/app".to_string(),
            forward_agent: true,
            jump: vec!["bastion".to_string(), "edge".to_string()],
            forward: vec!["3000:localhost:3000".to_string()],
            port: None,
        };
        let remote = RemoteCommand {
            cwd: "/srv/app".to_string(),
            preflight: Vec::new(),
            env: BTreeMap::new(),
            invocation: RemoteInvocation::Program {
                program: "claude".to_string(),
                args: vec!["--continue".to_string()],
            },
        };

        let cmd = plan_ssh(&target, remote);
        assert!(
            cmd.program.ends_with("ssh") || cmd.program.ends_with("ssh.exe"),
            "unexpected ssh program: {}",
            cmd.program
        );
        let mut expected = vec![
            "-tt",
            "-o",
            "ServerAliveInterval=30",
            "-o",
            "ServerAliveCountMax=3",
        ]
        .into_iter()
        .map(str::to_string)
        .collect::<Vec<_>>();
        expected.extend(connection_sharing_args());
        expected.extend(
            vec![
                "-A",
                "-J",
                "bastion,edge",
                "-L",
                "3000:localhost:3000",
                "--",
                "prod",
                "bash -ilc 'cd /srv/app && exec claude --continue'",
            ]
            .into_iter()
            .map(str::to_string),
        );
        assert_eq!(cmd.args, expected);
        assert!(cmd.cwd.is_none());
        assert!(cmd.env.is_empty());
    }

    #[test]
    fn plan_ssh_terminates_options_before_destination() {
        let target = SshTarget {
            host: "-oProxyCommand=not-a-real-command".to_string(),
            cwd: "/x".to_string(),
            forward_agent: false,
            jump: Vec::new(),
            forward: Vec::new(),
            port: None,
        };
        let remote = RemoteCommand {
            cwd: "/x".to_string(),
            preflight: Vec::new(),
            env: BTreeMap::new(),
            invocation: RemoteInvocation::UserShell,
        };

        let cmd = plan_ssh(&target, remote);
        let preceding_destination = cmd
            .args
            .iter()
            .position(|arg| arg == &target.host)
            .and_then(|position| position.checked_sub(1))
            .and_then(|position| cmd.args.get(position))
            .map(String::as_str);
        assert_eq!(preceding_destination, Some("--"));
    }
}
