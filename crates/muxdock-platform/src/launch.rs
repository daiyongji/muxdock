use std::collections::{BTreeMap, HashMap};

use muxdock_core::agent::REMOTE_PID_MARKER;
use muxdock_core::profile::{AgentKind, Profile, SshTarget, Target, WslTarget};
use muxdock_core::project_view::{AgentTool, Project, ProjectTarget, SessionEntry};

use crate::pty::SpawnConfig;
use crate::ssh::{RemoteCommand, RemoteInvocation, plan_ssh};

/// Extra argv + env applied to a fresh launch from a pre-launch preset (N19).
/// `argv` are agent flags (model/permission/effort/sandbox); `env` are provider
/// vars (Local/WSL only — the caller drops them for SSH).
#[derive(Debug, Clone, Default)]
pub struct ResolvedLaunch {
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// Light/dark appearance advertised to adaptive terminal applications at
/// process launch. This is intentionally independent of `muxdock-theme` so the
/// platform crate does not depend on UI theme tokens.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TerminalAppearance {
    Light,
    Dark,
}

impl TerminalAppearance {
    const fn colorfgbg(self) -> &'static str {
        match self {
            Self::Light => "0;15",
            Self::Dark => "15;0",
        }
    }
}

const COLORFGBG_ENV: &str = "COLORFGBG";

#[must_use]
pub fn command_for_profile(profile: &Profile, claude_classic_renderer: bool) -> SpawnConfig {
    command_for_profile_impl(profile, claude_classic_renderer, None)
}

#[must_use]
pub fn command_for_profile_with_terminal_appearance(
    profile: &Profile,
    claude_classic_renderer: bool,
    terminal_appearance: TerminalAppearance,
) -> SpawnConfig {
    command_for_profile_impl(profile, claude_classic_renderer, Some(terminal_appearance))
}

fn command_for_profile_impl(
    profile: &Profile,
    claude_classic_renderer: bool,
    terminal_appearance: Option<TerminalAppearance>,
) -> SpawnConfig {
    // Claude's fullscreen alternate-screen renderer hides its transcript from
    // terminal scrollback (can't scroll/select/copy it). Default to the classic
    // renderer via the env var so the transcript lands in normal scrollback.
    // See ADR-0015. Claude only — Codex/OpenCode/Shell are untouched.
    let inject = claude_classic_renderer && profile.agent.kind == AgentKind::ClaudeCode;
    let local_env = profile.agent.env.clone();

    match &profile.target {
        Target::Local(target) => {
            let (program, args) = inner_program(profile, ProgramScope::Local);
            SpawnConfig {
                program,
                args,
                cwd: expand_tilde(&target.cwd).map(std::path::PathBuf::from),
                env: with_terminal_color_hint(
                    with_classic_renderer_env(local_env, inject),
                    terminal_appearance,
                ),
            }
        }
        Target::Wsl(target) => {
            let (program, args) = inner_program(profile, ProgramScope::RemoteUnix);
            let colorfgbg = local_env
                .get(COLORFGBG_ENV)
                .map(String::as_str)
                .or_else(|| terminal_appearance.map(TerminalAppearance::colorfgbg));
            let (program, args) = with_remote_environment_prefix(program, args, inject, colorfgbg);
            wrap_wsl(target, program, args, local_env)
        }
        Target::Ssh(target) => {
            let mut preflight = profile.startup.preflight.clone();
            if profile.agent.kind == AgentKind::ClaudeCode {
                preflight.push(remote_pid_marker_preflight());
            }
            let mut env: BTreeMap<String, String> = profile
                .agent
                .env
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            if inject {
                env.insert(
                    CLAUDE_CLASSIC_RENDERER_ENV.0.to_string(),
                    CLAUDE_CLASSIC_RENDERER_ENV.1.to_string(),
                );
            }
            let env = with_remote_terminal_color_hint(env, terminal_appearance);
            let remote = RemoteCommand {
                cwd: target.cwd.clone(),
                preflight,
                env,
                invocation: remote_invocation(profile),
            };
            plan_ssh(target, remote)
        }
        Target::Container(_) => {
            let (program, args) = inner_program(profile, ProgramScope::Local);
            SpawnConfig {
                program,
                args,
                cwd: None,
                env: with_terminal_color_hint(
                    with_classic_renderer_env(local_env, inject),
                    terminal_appearance,
                ),
            }
        }
    }
}

#[must_use]
pub fn command_for_project_session(
    entry: &SessionEntry,
    project: Option<&Project>,
    claude_classic_renderer: bool,
    codex_inline_renderer: bool,
) -> SpawnConfig {
    command_for_project_session_impl(
        entry,
        project,
        claude_classic_renderer,
        codex_inline_renderer,
        None,
    )
}

#[must_use]
pub fn command_for_project_session_with_terminal_appearance(
    entry: &SessionEntry,
    project: Option<&Project>,
    claude_classic_renderer: bool,
    codex_inline_renderer: bool,
    terminal_appearance: TerminalAppearance,
) -> SpawnConfig {
    command_for_project_session_impl(
        entry,
        project,
        claude_classic_renderer,
        codex_inline_renderer,
        Some(terminal_appearance),
    )
}

fn command_for_project_session_impl(
    entry: &SessionEntry,
    project: Option<&Project>,
    claude_classic_renderer: bool,
    codex_inline_renderer: bool,
    terminal_appearance: Option<TerminalAppearance>,
) -> SpawnConfig {
    wrap_project_command(
        &entry.tool,
        project,
        session_args(entry),
        claude_classic_renderer,
        codex_inline_renderer,
        None,
        terminal_appearance,
    )
}

/// Like `command_for_project_session` but starts a **fresh** session — no
/// resume id / subcommand. Same Local / WSL / SSH target wrapping.
#[must_use]
pub fn command_for_new_project_session(
    tool: &AgentTool,
    project: Option<&Project>,
    claude_classic_renderer: bool,
    codex_inline_renderer: bool,
    additions: Option<&ResolvedLaunch>,
) -> SpawnConfig {
    command_for_new_project_session_impl(
        tool,
        project,
        claude_classic_renderer,
        codex_inline_renderer,
        additions,
        None,
    )
}

#[must_use]
pub fn command_for_new_project_session_with_terminal_appearance(
    tool: &AgentTool,
    project: Option<&Project>,
    claude_classic_renderer: bool,
    codex_inline_renderer: bool,
    additions: Option<&ResolvedLaunch>,
    terminal_appearance: TerminalAppearance,
) -> SpawnConfig {
    command_for_new_project_session_impl(
        tool,
        project,
        claude_classic_renderer,
        codex_inline_renderer,
        additions,
        Some(terminal_appearance),
    )
}

fn command_for_new_project_session_impl(
    tool: &AgentTool,
    project: Option<&Project>,
    claude_classic_renderer: bool,
    codex_inline_renderer: bool,
    additions: Option<&ResolvedLaunch>,
    terminal_appearance: Option<TerminalAppearance>,
) -> SpawnConfig {
    let argv = additions.map_or_default(|a| a.argv.clone());
    wrap_project_command(
        tool,
        project,
        argv,
        claude_classic_renderer,
        codex_inline_renderer,
        additions,
        terminal_appearance,
    )
}

/// Shared target-wrapping for project sessions. `args` are the agent's
/// per-launch args (resume args, or empty for a fresh launch). `additions.env`
/// is merged into the env map of each branch, **including SSH** — a preset's
/// user-typed custom env reaches the remote (the keyring *provider* env never
/// does: the caller drops it for SSH in `resolve_provider_id`, N19). Existing
/// env entries win over preset ones (`or_insert_with` precedence).
fn wrap_project_command(
    tool: &AgentTool,
    project: Option<&Project>,
    args: Vec<String>,
    claude_classic_renderer: bool,
    codex_inline_renderer: bool,
    additions: Option<&ResolvedLaunch>,
    terminal_appearance: Option<TerminalAppearance>,
) -> SpawnConfig {
    // See ADR-0015: default Claude to the classic renderer so its transcript is
    // copyable from terminal scrollback. Claude only.
    let inject = claude_classic_renderer && matches!(tool, AgentTool::ClaudeCode);
    // Codex's native alternate-screen renderer repaints full frames. ADR-0014
    // deliberately retains alt-screen scroll-out, which turns those discarded
    // frames into duplicated welcome/header rows when the user scrolls back.
    // Codex provides an inline renderer specifically for terminal scrollback;
    // make it the default for every project launch, with ADR-0022's explicit
    // fullscreen opt-in. See ADR-0019.
    let args = with_codex_inline_arg(tool, args, codex_inline_renderer);
    let program = agent_program_for_tool(tool, ProgramScope::Local);

    let Some(project) = project else {
        let mut env = with_classic_renderer_env(HashMap::new(), inject);
        merge_launch_env(&mut env, additions);
        let env = with_terminal_color_hint(env, terminal_appearance);
        return SpawnConfig {
            program,
            args,
            cwd: None,
            env,
        };
    };

    match &project.target {
        ProjectTarget::Local => {
            let mut env = with_classic_renderer_env(HashMap::new(), inject);
            merge_launch_env(&mut env, additions);
            let env = with_terminal_color_hint(env, terminal_appearance);
            SpawnConfig {
                program,
                args,
                cwd: expand_tilde(&project.path).map(std::path::PathBuf::from),
                env,
            }
        }
        ProjectTarget::Wsl { distro } => {
            let mut local_env: HashMap<String, String> = HashMap::new();
            merge_launch_env(&mut local_env, additions);
            let colorfgbg = local_env
                .get(COLORFGBG_ENV)
                .map(String::as_str)
                .or_else(|| terminal_appearance.map(TerminalAppearance::colorfgbg));
            let (program, args) = with_remote_environment_prefix(
                agent_program_for_tool(tool, ProgramScope::RemoteUnix),
                args,
                inject,
                colorfgbg,
            );
            wrap_wsl(
                &WslTarget {
                    distro: distro.clone(),
                    cwd: project.path.clone(),
                },
                program,
                args,
                local_env,
            )
        }
        ProjectTarget::Ssh { host, user, port } => {
            let host_arg = if user.trim().is_empty() {
                host.clone()
            } else {
                format!("{user}@{host}")
            };
            let target = SshTarget {
                host: host_arg,
                cwd: project.path.clone(),
                forward_agent: false,
                jump: Vec::new(),
                forward: Vec::new(),
                port: *port,
            };
            let mut env = BTreeMap::new();
            if inject {
                env.insert(
                    CLAUDE_CLASSIC_RENDERER_ENV.0.to_string(),
                    CLAUDE_CLASSIC_RENDERER_ENV.1.to_string(),
                );
            }
            // A preset's user-typed custom env DOES reach the remote here (the
            // SSH way to configure a provider). The keyring provider key never
            // does — the caller's `resolve_provider_id` drops it for SSH, so
            // `add.env` carries only what the user typed.
            merge_remote_launch_env(&mut env, additions);
            let env = with_remote_terminal_color_hint(env, terminal_appearance);
            let remote = RemoteCommand {
                cwd: project.path.clone(),
                preflight: if matches!(tool, AgentTool::ClaudeCode) {
                    vec![remote_pid_marker_preflight()]
                } else {
                    Vec::new()
                },
                env,
                invocation: RemoteInvocation::Program {
                    program: agent_program_for_tool(tool, ProgramScope::RemoteUnix),
                    args,
                },
            };
            plan_ssh(&target, remote)
        }
    }
}

const CODEX_INLINE_ARG: &str = "--no-alt-screen";

fn with_codex_inline_arg(
    tool: &AgentTool,
    mut args: Vec<String>,
    codex_inline_renderer: bool,
) -> Vec<String> {
    if matches!(tool, AgentTool::Codex) {
        if codex_inline_renderer {
            if !args.iter().any(|arg| arg == CODEX_INLINE_ARG) {
                // Global Codex options precede the `resume` subcommand.
                args.insert(0, CODEX_INLINE_ARG.to_string());
            }
        } else {
            // The Settings toggle is authoritative over a stale preset that
            // explicitly carried muxdock's former unconditional default.
            args.retain(|arg| arg != CODEX_INLINE_ARG);
        }
    }
    args
}

#[must_use]
pub fn fallback_command() -> SpawnConfig {
    fallback_command_impl(None)
}

#[must_use]
pub fn fallback_command_with_terminal_appearance(
    terminal_appearance: TerminalAppearance,
) -> SpawnConfig {
    fallback_command_impl(Some(terminal_appearance))
}

fn fallback_command_impl(terminal_appearance: Option<TerminalAppearance>) -> SpawnConfig {
    SpawnConfig {
        program: fallback_shell_program(),
        args: fallback_shell_args(),
        env: with_terminal_color_hint(HashMap::new(), terminal_appearance),
        ..SpawnConfig::default()
    }
}

/// Env var that forces Claude Code's classic (non-alternate-screen) renderer,
/// so its transcript stays in terminal scrollback and is scrollable/copyable.
/// Added in Claude Code v2.1.132; older clients ignore it. See ADR-0015.
const CLAUDE_CLASSIC_RENDERER_ENV: (&str, &str) = ("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN", "1");

/// Emit an invisible, private OSC frame containing the remote shell PID.
/// `exec claude` replaces this shell without changing its PID, so the frame
/// identifies the Claude process that belongs to this exact SSH pane.
fn remote_pid_marker_preflight() -> String {
    format!("printf '\\033]777;{REMOTE_PID_MARKER}%s\\033\\\\' \"$$\"")
}

/// Add the classic-renderer env var to a **local** env map when `inject`.
/// Used for Local/Container targets (and the no-project fallback), where the
/// var reaches the child process directly via the PTY builder.
fn with_classic_renderer_env(
    mut env: HashMap<String, String>,
    inject: bool,
) -> HashMap<String, String> {
    if inject {
        env.insert(
            CLAUDE_CLASSIC_RENDERER_ENV.0.to_string(),
            CLAUDE_CLASSIC_RENDERER_ENV.1.to_string(),
        );
    }
    env
}

fn merge_launch_env(env: &mut HashMap<String, String>, additions: Option<&ResolvedLaunch>) {
    if let Some(additions) = additions {
        for (key, value) in &additions.env {
            env.entry(key.clone()).or_insert_with(|| value.clone());
        }
    }
}

fn merge_remote_launch_env(env: &mut BTreeMap<String, String>, additions: Option<&ResolvedLaunch>) {
    if let Some(additions) = additions {
        for (key, value) in &additions.env {
            env.entry(key.clone()).or_insert_with(|| value.clone());
        }
    }
}

fn with_terminal_color_hint(
    mut env: HashMap<String, String>,
    terminal_appearance: Option<TerminalAppearance>,
) -> HashMap<String, String> {
    if let Some(appearance) = terminal_appearance {
        env.entry(COLORFGBG_ENV.to_string())
            .or_insert_with(|| appearance.colorfgbg().to_string());
    }
    env
}

fn with_remote_terminal_color_hint(
    mut env: BTreeMap<String, String>,
    terminal_appearance: Option<TerminalAppearance>,
) -> BTreeMap<String, String> {
    if let Some(appearance) = terminal_appearance {
        env.entry(COLORFGBG_ENV.to_string())
            .or_insert_with(|| appearance.colorfgbg().to_string());
    }
    env
}

/// Prefix a **remote-unix** invocation with an `env KEY=VAL` wrapper when it
/// needs launch hints. WSL does not reliably forward Windows env into the
/// distro, so these values must ride inline on the command.
fn with_remote_environment_prefix(
    program: String,
    args: Vec<String>,
    inject: bool,
    colorfgbg: Option<&str>,
) -> (String, Vec<String>) {
    if !inject && colorfgbg.is_none() {
        return (program, args);
    }
    let mut wrapped = Vec::with_capacity(args.len() + 3);
    if inject {
        wrapped.push(format!(
            "{}={}",
            CLAUDE_CLASSIC_RENDERER_ENV.0, CLAUDE_CLASSIC_RENDERER_ENV.1
        ));
    }
    if let Some(colorfgbg) = colorfgbg {
        wrapped.push(format!("{COLORFGBG_ENV}={colorfgbg}"));
    }
    wrapped.push(program);
    wrapped.extend(args);
    ("env".to_string(), wrapped)
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum ProgramScope {
    Local,
    RemoteUnix,
}

fn inner_program(profile: &Profile, scope: ProgramScope) -> (String, Vec<String>) {
    match profile.agent.kind {
        AgentKind::ClaudeCode => (agent_program("claude", scope), profile.agent.args.clone()),
        AgentKind::OpenCode => (agent_program("opencode", scope), profile.agent.args.clone()),
        AgentKind::Aider => (agent_program("aider", scope), profile.agent.args.clone()),
        AgentKind::Custom => (
            profile
                .agent
                .command
                .clone()
                .unwrap_or_else(|| shell_program(None, scope)),
            profile.agent.args.clone(),
        ),
        AgentKind::Shell => {
            let shell = profile.shell.clone().unwrap_or_default();
            let mut args = shell.args;
            let program = shell_program(Some(&shell.program), scope);
            if scope == ProgramScope::Local
                && args.is_empty()
                && program.eq_ignore_ascii_case("powershell.exe")
            {
                args.push("-NoLogo".to_string());
            }
            (program, args)
        }
    }
}

fn remote_invocation(profile: &Profile) -> RemoteInvocation {
    if profile.agent.kind == AgentKind::Shell && profile.shell.is_none() {
        return RemoteInvocation::UserShell;
    }
    let (program, args) = inner_program(profile, ProgramScope::RemoteUnix);
    RemoteInvocation::Program { program, args }
}

fn session_args(entry: &SessionEntry) -> Vec<String> {
    match &entry.tool {
        AgentTool::ClaudeCode => vec!["--resume".to_string(), entry.id.clone()],
        AgentTool::OpenCode => vec!["--session".to_string(), entry.id.clone()],
        AgentTool::Codex => vec!["resume".to_string(), entry.id.clone()],
    }
}

fn agent_program_for_tool(tool: &AgentTool, scope: ProgramScope) -> String {
    let name = match tool {
        AgentTool::ClaudeCode => "claude",
        AgentTool::Codex => "codex",
        AgentTool::OpenCode => "opencode",
    };
    agent_program(name, scope)
}

fn wrap_wsl(
    target: &WslTarget,
    inner_program: String,
    inner_args: Vec<String>,
    env: HashMap<String, String>,
) -> SpawnConfig {
    let mut args = Vec::with_capacity(8 + inner_args.len());
    if !target.distro.is_empty() {
        args.push("-d".to_string());
        args.push(target.distro.clone());
    }
    if !target.cwd.is_empty() {
        args.push("--cd".to_string());
        args.push(target.cwd.clone());
    }
    args.push("--".to_string());
    args.push(inner_program);
    args.extend(inner_args);
    SpawnConfig {
        program: "wsl.exe".to_string(),
        args,
        cwd: None,
        env,
    }
}

fn agent_program(name: &str, scope: ProgramScope) -> String {
    match scope {
        ProgramScope::RemoteUnix => name.to_string(),
        ProgramScope::Local => resolve_local_program(name),
    }
}

fn shell_program(profile_program: Option<&str>, scope: ProgramScope) -> String {
    match scope {
        ProgramScope::RemoteUnix => profile_program
            .filter(|s| !s.is_empty())
            .unwrap_or("sh")
            .to_string(),
        ProgramScope::Local => pick_local_shell(profile_program.unwrap_or_default()),
    }
}

#[cfg(windows)]
fn resolve_local_program(name: &str) -> String {
    let candidates = [
        format!("{name}.exe"),
        format!("{name}.cmd"),
        format!("{name}.bat"),
        name.to_string(),
    ];
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in path_var.split(';') {
            for cand in &candidates {
                let full = std::path::Path::new(dir).join(cand);
                if full.is_file() {
                    return full.to_string_lossy().into_owned();
                }
            }
        }
    }
    if let Ok(localapp) = std::env::var("LOCALAPPDATA") {
        for cand in &candidates {
            let full = std::path::Path::new(&localapp).join("Programs").join(cand);
            if full.is_file() {
                return full.to_string_lossy().into_owned();
            }
        }
    }
    if let Ok(home) = std::env::var("USERPROFILE") {
        for cand in &candidates {
            let full = std::path::Path::new(&home)
                .join(".local")
                .join("bin")
                .join(cand);
            if full.is_file() {
                return full.to_string_lossy().into_owned();
            }
        }
    }
    format!("{name}.exe")
}

#[cfg(not(windows))]
fn resolve_local_program(name: &str) -> String {
    name.to_string()
}

#[cfg(windows)]
fn pick_local_shell(profile_program: &str) -> String {
    if profile_program.eq_ignore_ascii_case("pwsh") || profile_program.is_empty() {
        return "powershell.exe".to_string();
    }
    profile_program.to_string()
}

#[cfg(not(windows))]
fn pick_local_shell(profile_program: &str) -> String {
    if profile_program.is_empty() {
        return "/bin/bash".to_string();
    }
    profile_program.to_string()
}

#[cfg(windows)]
fn fallback_shell_program() -> String {
    "powershell.exe".to_string()
}

#[cfg(not(windows))]
fn fallback_shell_program() -> String {
    "/bin/bash".to_string()
}

#[cfg(windows)]
fn fallback_shell_args() -> Vec<String> {
    vec!["-NoLogo".to_string()]
}

#[cfg(not(windows))]
fn fallback_shell_args() -> Vec<String> {
    vec!["-i".to_string()]
}

fn expand_tilde(s: &str) -> Option<String> {
    if s.is_empty() {
        return None;
    }
    let home = std::env::var("USERPROFILE")
        .ok()
        .or_else(|| std::env::var("HOME").ok());
    let raw = if s == "~" {
        home.clone()?
    } else if let Some(rest) = s.strip_prefix("~/").or_else(|| s.strip_prefix("~\\")) {
        let h = home.clone()?;
        format!("{h}/{rest}")
    } else {
        s.to_string()
    };
    let normalised = normalise_path(&raw);
    let path = std::path::Path::new(&normalised);
    if path.is_dir() {
        return Some(normalised);
    }
    home.map(|h| normalise_path(&h))
}

#[cfg(windows)]
fn normalise_path(s: &str) -> String {
    s.replace('/', "\\")
}

#[cfg(not(windows))]
fn normalise_path(s: &str) -> String {
    s.to_string()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use std::collections::HashMap;
    use std::time::SystemTime;

    use super::*;
    use muxdock_core::profile::{Agent, AgentKind, LocalTarget, Profile, SshTarget, Target};
    use muxdock_core::project_view::{AgentTool, Project, ProjectTarget, SessionEntry};

    fn profile(kind: AgentKind, target: Target) -> Profile {
        Profile {
            id: "p".to_string(),
            name: "Profile".to_string(),
            target,
            agent: Agent {
                kind,
                args: vec!["--continue".to_string()],
                env: HashMap::from([("ANTHROPIC_API_KEY".to_string(), "sk test".to_string())]),
                ..Agent::default()
            },
            ..Profile::default()
        }
    }

    #[test]
    fn local_profile_keeps_local_cwd_and_env() {
        let mut p = profile(
            AgentKind::ClaudeCode,
            Target::Local(LocalTarget { cwd: String::new() }),
        );
        p.agent.env.insert("X".to_string(), "Y".to_string());

        let cmd = command_for_profile(&p, false);

        assert!(cmd.program.contains("claude"));
        assert_eq!(cmd.args, vec!["--continue"]);
        assert_eq!(cmd.env.get("X").map(String::as_str), Some("Y"));
    }

    #[test]
    fn themed_local_profile_advertises_light_terminal_background() {
        let p = profile(
            AgentKind::ClaudeCode,
            Target::Local(LocalTarget { cwd: String::new() }),
        );

        let cmd =
            command_for_profile_with_terminal_appearance(&p, false, TerminalAppearance::Light);

        assert_eq!(cmd.env.get(COLORFGBG_ENV).map(String::as_str), Some("0;15"));
    }

    #[test]
    fn ssh_claude_profile_uses_remote_agent_name_and_remote_env() {
        let p = profile(
            AgentKind::ClaudeCode,
            Target::Ssh(SshTarget {
                host: "prod".to_string(),
                cwd: "/srv/app".to_string(),
                forward_agent: true,
                jump: Vec::new(),
                forward: Vec::new(),
                port: None,
            }),
        );

        let cmd = command_for_profile(&p, false);

        assert!(cmd.program.ends_with("ssh") || cmd.program.ends_with("ssh.exe"));
        assert_eq!(cmd.args[0], "-tt");
        assert!(cmd.args.contains(&"prod".to_string()));
        assert_eq!(
            cmd.args.last().map(String::as_str),
            Some(
                r#"bash -ilc 'cd /srv/app && printf '\''\033]777;MUXDOCK_REMOTE_PID=%s\033\\'\'' "$$" && exec env '\''ANTHROPIC_API_KEY=sk test'\'' claude --continue'"#
            )
        );
        assert!(cmd.env.is_empty());
    }

    #[test]
    fn themed_ssh_profile_advertises_light_terminal_background_remotely() {
        let p = profile(
            AgentKind::ClaudeCode,
            Target::Ssh(SshTarget {
                host: "prod".to_string(),
                cwd: "/srv/app".to_string(),
                forward_agent: true,
                jump: Vec::new(),
                forward: Vec::new(),
                port: None,
            }),
        );

        let cmd =
            command_for_profile_with_terminal_appearance(&p, false, TerminalAppearance::Light);
        let remote = cmd.args.last().expect("remote command arg");

        assert!(
            remote.contains("COLORFGBG=0;15"),
            "remote profile should advertise a light terminal: {remote}"
        );
    }

    #[test]
    fn ssh_shell_profile_without_shell_block_opens_remote_user_shell() {
        let mut p = profile(
            AgentKind::Shell,
            Target::Ssh(SshTarget {
                host: "devbox".to_string(),
                cwd: "~".to_string(),
                forward_agent: false,
                jump: Vec::new(),
                forward: Vec::new(),
                port: None,
            }),
        );
        p.shell = None;
        p.agent.args.clear();
        p.agent.env.clear();

        let cmd = command_for_profile(&p, false);

        let expected = ["bash -ilc 'cd ~ && exec \"", "$", "{SHELL:-sh}", "\"'"].concat();
        assert_eq!(cmd.args.last().map(String::as_str), Some(expected.as_str()));
    }

    #[test]
    fn ssh_project_session_uses_project_host_user_path_and_resume_flag() {
        let project = Project {
            name: "remote".to_string(),
            path: "/home/bob/muxdock".to_string(),
            target: ProjectTarget::Ssh {
                host: "192.0.2.10".to_string(),
                user: "bob".to_string(),
                port: None,
            },
        };
        let entry = SessionEntry {
            id: "session-123".to_string(),
            tool: AgentTool::ClaudeCode,
            title: "work".to_string(),
            started_at: SystemTime::UNIX_EPOCH,
            updated_at: SystemTime::UNIX_EPOCH,
            size_bytes: 0,
        };

        let cmd = command_for_project_session(&entry, Some(&project), false, true);

        assert!(cmd.program.ends_with("ssh") || cmd.program.ends_with("ssh.exe"));
        assert!(cmd.args.contains(&"bob@192.0.2.10".to_string()));
        assert_eq!(
            cmd.args.last().map(String::as_str),
            Some(
                r#"bash -ilc 'cd /home/bob/muxdock && printf '\''\033]777;MUXDOCK_REMOTE_PID=%s\033\\'\'' "$$" && exec claude --resume session-123'"#
            )
        );
    }

    #[test]
    fn remote_pid_marker_has_private_osc_shape_and_live_shell_pid() {
        assert_eq!(
            remote_pid_marker_preflight(),
            r#"printf '\033]777;MUXDOCK_REMOTE_PID=%s\033\\' "$$""#
        );
    }

    #[test]
    fn ssh_claude_profile_appends_pid_marker_after_user_preflight_before_exec() {
        let mut p = profile(
            AgentKind::ClaudeCode,
            Target::Ssh(SshTarget {
                host: "prod".to_string(),
                cwd: "/srv/app".to_string(),
                forward_agent: false,
                jump: Vec::new(),
                forward: Vec::new(),
                port: None,
            }),
        );
        p.startup.preflight = vec![
            "nvm use 20".to_string(),
            "test -x ~/.local/bin/claude".to_string(),
        ];

        let cmd = command_for_profile(&p, false);
        let remote = cmd.args.last().expect("remote command arg");
        let first_user = remote.find("nvm use 20").expect("first user preflight");
        let second_user = remote
            .find("test -x ~/.local/bin/claude")
            .expect("second user preflight");
        let marker = remote.find(REMOTE_PID_MARKER).expect("remote PID marker");
        let exec = remote.rfind("exec env").expect("agent exec");

        assert!(first_user < second_user);
        assert!(
            second_user < marker,
            "marker must follow user preflight: {remote}"
        );
        assert!(marker < exec, "marker must precede agent exec: {remote}");
        assert!(
            remote.contains(r#""$$""#),
            "PID must remain shell-expanded: {remote}"
        );
    }

    #[test]
    fn ssh_non_claude_profiles_do_not_emit_remote_pid_marker() {
        for kind in [AgentKind::OpenCode, AgentKind::Shell] {
            let mut p = profile(
                kind,
                Target::Ssh(SshTarget {
                    host: "prod".to_string(),
                    cwd: "/srv/app".to_string(),
                    forward_agent: false,
                    jump: Vec::new(),
                    forward: Vec::new(),
                    port: None,
                }),
            );
            if kind == AgentKind::Shell {
                p.shell = None;
                p.agent.args.clear();
            }

            let cmd = command_for_profile(&p, false);
            let remote = cmd.args.last().expect("remote command arg");
            assert!(
                !remote.contains(REMOTE_PID_MARKER),
                "{kind:?} unexpectedly emitted Claude's PID marker: {remote}"
            );
        }
    }

    #[test]
    fn ssh_codex_and_opencode_projects_do_not_emit_remote_pid_marker() {
        let project = Project {
            name: "remote".to_string(),
            path: "/srv/app".to_string(),
            target: ProjectTarget::Ssh {
                host: "prod".to_string(),
                user: "me".to_string(),
                port: None,
            },
        };

        for tool in [AgentTool::Codex, AgentTool::OpenCode] {
            let cmd = command_for_new_project_session(&tool, Some(&project), false, true, None);
            let remote = cmd.args.last().expect("remote command arg");
            assert!(
                !remote.contains(REMOTE_PID_MARKER),
                "{tool:?} unexpectedly emitted Claude's PID marker: {remote}"
            );
        }
    }

    #[test]
    fn missing_project_session_falls_back_to_local_agent_command() {
        let entry = SessionEntry {
            id: "abc".to_string(),
            tool: AgentTool::OpenCode,
            title: String::new(),
            started_at: SystemTime::UNIX_EPOCH,
            updated_at: SystemTime::UNIX_EPOCH,
            size_bytes: 0,
        };

        let cmd = command_for_project_session(&entry, None, false, true);

        assert!(cmd.program.contains("opencode"));
        assert_eq!(cmd.args, vec!["--session", "abc"]);
        assert!(cmd.cwd.is_none());
    }

    #[test]
    fn codex_session_uses_resume_subcommand() {
        let entry = SessionEntry {
            id: "1f2c3d4e-5a6b-7c8d-9e0f-112233445566".to_string(),
            tool: AgentTool::Codex,
            title: String::new(),
            started_at: SystemTime::UNIX_EPOCH,
            updated_at: SystemTime::UNIX_EPOCH,
            size_bytes: 0,
        };

        let cmd = command_for_project_session(&entry, None, false, true);

        assert!(cmd.program.contains("codex"));
        assert_eq!(
            cmd.args,
            vec![
                "--no-alt-screen",
                "resume",
                "1f2c3d4e-5a6b-7c8d-9e0f-112233445566"
            ]
        );
    }

    #[test]
    fn new_local_session_has_cwd_and_no_resume_args() {
        let project = Project {
            name: "muxdock".to_string(),
            path: "/home/me/muxdock".to_string(),
            target: ProjectTarget::Local,
        };
        let cfg = command_for_new_project_session(
            &AgentTool::ClaudeCode,
            Some(&project),
            false,
            true,
            None,
        );
        // No --resume / id.
        assert!(!cfg.args.iter().any(|a| a == "--resume"));
        assert!(
            cfg.args.is_empty(),
            "fresh claude takes no args, got {:?}",
            cfg.args
        );
        // cwd is set (exact value is platform-dependent due to expand_tilde fallback).
        assert!(cfg.cwd.is_some(), "expected a cwd for a local project");
    }

    #[test]
    fn new_codex_session_uses_inline_renderer_and_omits_resume_subcommand() {
        let project = Project {
            name: "p".to_string(),
            path: "/tmp/p".to_string(),
            target: ProjectTarget::Local,
        };
        let cfg =
            command_for_new_project_session(&AgentTool::Codex, Some(&project), false, true, None);
        assert_eq!(cfg.args, vec!["--no-alt-screen"]);
    }

    #[test]
    fn codex_fullscreen_omits_inline_renderer_option() {
        let project = Project {
            name: "p".to_string(),
            path: "/tmp/p".to_string(),
            target: ProjectTarget::Local,
        };
        let cfg =
            command_for_new_project_session(&AgentTool::Codex, Some(&project), false, false, None);
        assert!(cfg.args.is_empty());
    }

    #[test]
    fn codex_fullscreen_removes_inline_renderer_option_from_preset() {
        let add = ResolvedLaunch {
            argv: vec![
                "--no-alt-screen".to_string(),
                "--model".to_string(),
                "gpt-5".to_string(),
            ],
            env: Vec::new(),
        };
        let cfg =
            command_for_new_project_session(&AgentTool::Codex, None, false, false, Some(&add));
        assert_eq!(cfg.args, vec!["--model", "gpt-5"]);
    }

    #[test]
    fn codex_inline_renderer_is_not_duplicated_by_a_preset() {
        let add = ResolvedLaunch {
            argv: vec![
                "--no-alt-screen".to_string(),
                "--model".to_string(),
                "gpt-5".to_string(),
            ],
            env: Vec::new(),
        };
        let cfg = command_for_new_project_session(&AgentTool::Codex, None, false, true, Some(&add));
        assert_eq!(
            cfg.args
                .iter()
                .filter(|arg| arg.as_str() == "--no-alt-screen")
                .count(),
            1
        );
        assert_eq!(
            cfg.args.first().map(String::as_str),
            Some("--no-alt-screen")
        );
    }

    #[test]
    fn ssh_codex_launch_keeps_inline_option_before_resume_subcommand() {
        let project = Project {
            name: "remote".to_string(),
            path: "/srv/app".to_string(),
            target: ProjectTarget::Ssh {
                host: "prod".to_string(),
                user: "me".to_string(),
                port: None,
            },
        };
        let entry = SessionEntry {
            id: "session-id".to_string(),
            tool: AgentTool::Codex,
            title: String::new(),
            started_at: SystemTime::UNIX_EPOCH,
            updated_at: SystemTime::UNIX_EPOCH,
            size_bytes: 0,
        };
        let cfg = command_for_project_session(&entry, Some(&project), false, true);
        let remote = cfg.args.last().expect("remote command arg");
        assert!(
            remote.contains("codex --no-alt-screen resume session-id"),
            "remote cmd should use Codex inline mode: {remote}"
        );
    }

    #[test]
    fn ssh_codex_fullscreen_omits_inline_option_on_resume() {
        let project = Project {
            name: "remote".to_string(),
            path: "/srv/app".to_string(),
            target: ProjectTarget::Ssh {
                host: "host".to_string(),
                user: "me".to_string(),
                port: None,
            },
        };
        let entry = SessionEntry {
            id: "session-id".to_string(),
            tool: AgentTool::Codex,
            title: String::new(),
            started_at: SystemTime::UNIX_EPOCH,
            updated_at: SystemTime::UNIX_EPOCH,
            size_bytes: 0,
        };
        let cfg = command_for_project_session(&entry, Some(&project), false, false);
        let remote = cfg.args.last().expect("remote command arg");
        assert!(
            remote.contains("codex resume session-id"),
            "remote cmd should keep the resume subcommand: {remote}"
        );
        assert!(
            !remote.contains("--no-alt-screen"),
            "fullscreen remote cmd must omit the inline option: {remote}"
        );
    }

    #[test]
    fn wsl_codex_fullscreen_omits_inline_option() {
        let project = Project {
            name: "wsl".to_string(),
            path: "/home/me/app".to_string(),
            target: ProjectTarget::Wsl {
                distro: "Ubuntu".to_string(),
            },
        };
        let cfg =
            command_for_new_project_session(&AgentTool::Codex, Some(&project), false, false, None);

        assert!(
            cfg.args.iter().any(|arg| arg == "codex"),
            "WSL command should launch Codex: {:?}",
            cfg.args
        );
        assert!(
            !cfg.args.iter().any(|arg| arg == "--no-alt-screen"),
            "fullscreen WSL command must omit the inline option: {:?}",
            cfg.args
        );
    }

    #[test]
    fn new_ssh_session_plans_remote_with_empty_invocation_args() {
        let project = Project {
            name: "plan".to_string(),
            path: "/srv/plan".to_string(),
            target: ProjectTarget::Ssh {
                host: "host".to_string(),
                user: "me".to_string(),
                port: None,
            },
        };
        let cfg = command_for_new_project_session(
            &AgentTool::ClaudeCode,
            Some(&project),
            false,
            true,
            None,
        );
        // The ssh plan embeds the remote command; it must not carry --resume.
        assert!(!cfg.args.iter().any(|a| a == "--resume"));
        // It's an ssh invocation — ssh binary with args.
        assert!(cfg.program.to_lowercase().contains("ssh") || !cfg.args.is_empty());
    }

    const ALT_SCREEN_ENV: &str = "CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN";

    fn local_claude_project() -> Project {
        Project {
            name: "p".to_string(),
            path: "/home/me/p".to_string(),
            target: ProjectTarget::Local,
        }
    }

    #[test]
    fn local_claude_classic_renderer_sets_disable_alt_screen_env() {
        let cfg = command_for_new_project_session(
            &AgentTool::ClaudeCode,
            Some(&local_claude_project()),
            true,
            true,
            None,
        );
        assert_eq!(cfg.env.get(ALT_SCREEN_ENV).map(String::as_str), Some("1"));
    }

    #[test]
    fn local_claude_fullscreen_omits_disable_alt_screen_env() {
        let cfg = command_for_new_project_session(
            &AgentTool::ClaudeCode,
            Some(&local_claude_project()),
            false,
            true,
            None,
        );
        assert!(!cfg.env.contains_key(ALT_SCREEN_ENV));
    }

    #[test]
    fn codex_never_gets_disable_alt_screen_env_even_with_classic_renderer() {
        let project = local_claude_project();
        let cfg =
            command_for_new_project_session(&AgentTool::Codex, Some(&project), true, true, None);
        assert!(!cfg.env.contains_key(ALT_SCREEN_ENV));
    }

    #[test]
    fn ssh_claude_classic_renderer_composes_disable_alt_screen_in_remote_command() {
        let project = Project {
            name: "plan".to_string(),
            path: "/srv/plan".to_string(),
            target: ProjectTarget::Ssh {
                host: "host".to_string(),
                user: "me".to_string(),
                port: None,
            },
        };
        let cfg = command_for_new_project_session(
            &AgentTool::ClaudeCode,
            Some(&project),
            true,
            true,
            None,
        );
        // env rides inside the composed remote command, not SpawnConfig.env.
        // (plan_ssh only shell-quotes values that need it; "1" doesn't.)
        let remote = cfg.args.last().expect("remote command arg");
        assert!(
            remote.contains("env CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN=1 claude"),
            "remote cmd should set the var before claude: {remote}"
        );
    }

    #[test]
    fn wsl_claude_classic_renderer_prefixes_env_wrapper() {
        let project = Project {
            name: "p".to_string(),
            path: "/home/me/p".to_string(),
            target: ProjectTarget::Wsl {
                distro: "Ubuntu".to_string(),
            },
        };
        let cfg = command_for_new_project_session(
            &AgentTool::ClaudeCode,
            Some(&project),
            true,
            true,
            None,
        );
        // wsl.exe … -- env CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN=1 claude
        let env_pos = cfg
            .args
            .iter()
            .position(|a| a == "env")
            .expect("env wrapper");
        assert_eq!(
            cfg.args.get(env_pos + 1).map(String::as_str),
            Some("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN=1")
        );
        assert_eq!(
            cfg.args.get(env_pos + 2).map(String::as_str),
            Some("claude")
        );
    }

    #[test]
    fn ssh_claude_profile_classic_renderer_sets_disable_alt_screen_env() {
        let p = profile(
            AgentKind::ClaudeCode,
            Target::Ssh(SshTarget {
                host: "prod".to_string(),
                cwd: "/srv/app".to_string(),
                forward_agent: false,
                jump: Vec::new(),
                forward: Vec::new(),
                port: None,
            }),
        );
        let cmd = command_for_profile(&p, true);
        let remote = cmd.args.last().expect("remote command arg");
        assert!(
            remote.contains("CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN=1"),
            "remote cmd should set the var: {remote}"
        );
    }

    #[test]
    fn themed_local_resume_advertises_light_terminal_background() {
        let project = local_claude_project();
        let entry = SessionEntry {
            id: "session-id".to_string(),
            tool: AgentTool::Codex,
            title: String::new(),
            started_at: SystemTime::UNIX_EPOCH,
            updated_at: SystemTime::UNIX_EPOCH,
            size_bytes: 0,
        };
        let cfg = command_for_project_session_with_terminal_appearance(
            &entry,
            Some(&project),
            false,
            true,
            TerminalAppearance::Light,
        );

        assert_eq!(cfg.env.get(COLORFGBG_ENV).map(String::as_str), Some("0;15"));
    }

    #[test]
    fn themed_fallback_shell_advertises_light_terminal_background() {
        let cfg = fallback_command_with_terminal_appearance(TerminalAppearance::Light);

        assert_eq!(cfg.env.get(COLORFGBG_ENV).map(String::as_str), Some("0;15"));
    }

    #[test]
    fn themed_ssh_launch_advertises_light_terminal_background_remotely() {
        let project = Project {
            name: "plan".to_string(),
            path: "/srv/plan".to_string(),
            target: ProjectTarget::Ssh {
                host: "host".to_string(),
                user: "me".to_string(),
                port: None,
            },
        };
        let cfg = command_for_new_project_session_with_terminal_appearance(
            &AgentTool::ClaudeCode,
            Some(&project),
            true,
            true,
            None,
            TerminalAppearance::Light,
        );
        let remote = cfg.args.last().expect("remote command arg");

        assert!(
            remote.contains("COLORFGBG=0;15"),
            "remote cmd should advertise a light terminal: {remote}"
        );
    }

    #[test]
    fn themed_wsl_launch_advertises_light_terminal_background_inline() {
        let project = Project {
            name: "p".to_string(),
            path: "/home/me/p".to_string(),
            target: ProjectTarget::Wsl {
                distro: "Ubuntu".to_string(),
            },
        };
        let cfg = command_for_new_project_session_with_terminal_appearance(
            &AgentTool::ClaudeCode,
            Some(&project),
            true,
            true,
            None,
            TerminalAppearance::Light,
        );

        assert!(
            cfg.args.iter().any(|arg| arg == "COLORFGBG=0;15"),
            "WSL args should advertise a light terminal: {:?}",
            cfg.args
        );
    }

    #[test]
    fn explicit_colorfgbg_overrides_the_theme_hint() {
        let additions = ResolvedLaunch {
            argv: Vec::new(),
            env: vec![(COLORFGBG_ENV.to_string(), "2;7".to_string())],
        };
        let cfg = command_for_new_project_session_with_terminal_appearance(
            &AgentTool::Codex,
            Some(&local_claude_project()),
            false,
            true,
            Some(&additions),
            TerminalAppearance::Light,
        );

        assert_eq!(cfg.env.get(COLORFGBG_ENV).map(String::as_str), Some("2;7"));
    }
}

#[cfg(test)]
mod additions_tests {
    use super::*;
    use muxdock_core::project_view::AgentTool;

    #[test]
    fn local_fresh_launch_appends_argv_and_env() {
        let add = ResolvedLaunch {
            argv: vec![
                "--model".into(),
                "opus".into(),
                "--permission-mode".into(),
                "plan".into(),
            ],
            env: vec![("ANTHROPIC_BASE_URL".into(), "https://x".into())],
        };
        let cmd =
            command_for_new_project_session(&AgentTool::ClaudeCode, None, false, true, Some(&add));
        // The agent flags reach argv (order: after any program-inner args).
        assert!(
            cmd.args.windows(2).any(|w| w == ["--model", "opus"]),
            "args: {:?}",
            cmd.args
        );
        assert!(
            cmd.args
                .windows(2)
                .any(|w| w == ["--permission-mode", "plan"])
        );
        assert_eq!(
            cmd.env.get("ANTHROPIC_BASE_URL").map(String::as_str),
            Some("https://x")
        );
    }

    #[test]
    fn no_additions_matches_old_behaviour() {
        let cmd = command_for_new_project_session(&AgentTool::ClaudeCode, None, false, true, None);
        assert!(!cmd.args.iter().any(|a| a == "--model"));
    }
}
