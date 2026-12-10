use std::process::Command;
use std::sync::{LazyLock, Mutex};
use std::time::Instant;

use muxdock_core::profile::{Profile, ProfilePool, Target};
use muxdock_core::project_catalog::{ProjectCatalog, ResolvedProject};
use muxdock_core::project_view::{
    AgentTool, ClaudeCodeReader, CodexReader, OpenCodeReader, Project, ProjectTarget, SessionReader,
};
use muxdock_core::provider::ProviderPool;
use muxdock_helper_proto::{AgentToolWire, PROTOCOL_VERSION, SessionMeta};
use muxdock_platform::paths::config_dir;
use muxdock_platform::remote::bootstrap::{
    BootstrapError, Inspection, RemoteArch, UploadOutcome, decompressed_sha256, exec_command,
    inspect_command, install_command, parse_inspect_output, pick_fallback_tag, sha256_hex,
    upload_helper,
};
use muxdock_platform::remote::client::{RemoteClient, RemoteError};
use muxdock_platform::system_ssh_path;
use muxdock_render::FontConfig;
use muxdock_theme::{
    ThemeTokens, dark_plus, dracula, gruvbox_dark, light_plus, monokai, nord, one_dark,
    solarized_dark, solarized_light,
};
use muxdock_ui::ToolGroupState;

use crate::embedded_helper::{HELPER_VERSION, helper_bytes_for, helper_install_tag, is_packaged};
use crate::remote_tail::{self, HeldBlock, ProbeCache};

const DEFAULT_SCROLLBACK_ROWS: usize = muxdock_core::settings::model::DEFAULT_SCROLLBACK_ROWS;
const MAX_SCROLLBACK_ROWS: usize = muxdock_core::settings::model::SCROLLBACK_MAX;

pub fn load_theme() -> ThemeTokens {
    let Some(cfg_dir) = config_dir() else {
        return dark_plus();
    };
    let config_path = cfg_dir.join("config.toml");
    let Ok(content) = std::fs::read_to_string(&config_path) else {
        return dark_plus();
    };
    let Some(name) = content
        .lines()
        .find_map(|l| l.strip_prefix("theme = "))
        .map(|s| s.trim().trim_matches('"'))
    else {
        return dark_plus();
    };
    theme_in_config_directory(name, Some(&cfg_dir))
}

fn builtin_theme(name: &str) -> ThemeTokens {
    match name {
        "slate" => muxdock_theme::presets::slate(),
        "paper" => muxdock_theme::presets::paper(),
        "light_plus" | "light-plus" => light_plus(),
        "one_dark" | "one-dark" => one_dark(),
        "dracula" => dracula(),
        "nord" => nord(),
        "solarized_dark" | "solarized-dark" => solarized_dark(),
        "solarized_light" | "solarized-light" => solarized_light(),
        "gruvbox_dark" | "gruvbox-dark" => gruvbox_dark(),
        "monokai" => monokai(),
        _ => dark_plus(),
    }
}

/// Resolve a theme name to its full token set: one of the built-in palettes
/// merged with `themes/<name>.toml` overrides when present.
/// Used by the settings theme-preview cards.
#[must_use]
pub fn theme_by_name(name: &str) -> ThemeTokens {
    theme_in_config_directory(name, config_dir().as_deref())
}

fn theme_in_config_directory(name: &str, directory: Option<&std::path::Path>) -> ThemeTokens {
    let base = builtin_theme(name);
    let Some(directory) = directory else {
        return base;
    };
    muxdock_theme::loader::load_user_theme_from_dir(base, name, &directory.join("themes"))
}

pub fn load_font_config() -> FontConfig {
    let defaults = platform_font_defaults();
    let Some(cfg_dir) = config_dir() else {
        return defaults;
    };
    let config_path = cfg_dir.join("config.toml");
    let Ok(content) = std::fs::read_to_string(&config_path) else {
        return defaults;
    };
    FontConfig::load_from_str_with_defaults(&content, defaults)
}

fn platform_font_defaults() -> FontConfig {
    FontConfig {
        family: muxdock_platform::platform_ui_hints()
            .default_terminal_font_family
            .to_owned(),
        ..FontConfig::default()
    }
}

pub fn load_provider_pool() -> ProviderPool {
    let mut pool = ProviderPool::new();
    let candidates = provider_toml_candidates();
    for path in candidates {
        if let Ok(text) = std::fs::read_to_string(&path) {
            pool.load_from_toml(&text);
            if !pool.providers.is_empty() {
                eprintln!(
                    "[muxdock] loaded {} provider(s) from {}",
                    pool.providers.len(),
                    path.display()
                );
                return pool;
            }
        }
    }
    eprintln!("[muxdock] no providers.toml found; provider settings will be empty");
    pool
}

fn provider_toml_candidates() -> Vec<std::path::PathBuf> {
    toml_candidates("providers.toml")
}

fn toml_candidates(file_name: &str) -> Vec<std::path::PathBuf> {
    let isolated = muxdock_platform::app_scope::is_isolated();
    let config = config_dir();
    let cwd = if isolated {
        None
    } else {
        std::env::current_dir().ok()
    };
    configuration_candidates(file_name, config.as_deref(), cwd.as_deref(), isolated)
}

fn configuration_candidates(
    file_name: &str,
    config: Option<&std::path::Path>,
    cwd: Option<&std::path::Path>,
    isolated: bool,
) -> Vec<std::path::PathBuf> {
    let mut candidates = Vec::new();
    if let Some(config) = config {
        candidates.push(config.join(file_name));
    }
    if !isolated && let Some(cwd) = cwd {
        candidates.push(cwd.join("examples").join(file_name));
    }
    candidates
}

pub fn load_profile_pool() -> ProfilePool {
    let mut pool = ProfilePool::new();
    let candidates = profile_toml_candidates();
    for path in candidates {
        if let Ok(text) = std::fs::read_to_string(&path) {
            pool.load_from_toml(&text);
            if !pool.profiles.is_empty() {
                eprintln!(
                    "[muxdock] loaded {} profile(s) from {}",
                    pool.profiles.len(),
                    path.display()
                );
                if !pool.errors.is_empty() {
                    eprintln!(
                        "[muxdock] {} parse warning(s) in {}",
                        pool.errors.len(),
                        path.display()
                    );
                }
                return pool;
            }
        }
    }
    eprintln!("[muxdock] no profiles.toml found; sidebar will fall back to bare shell");
    pool
}

fn profile_toml_candidates() -> Vec<std::path::PathBuf> {
    toml_candidates("profiles.toml")
}

pub struct LoadedProjectCatalog {
    pub catalog: ProjectCatalog,
    pub resolved: Vec<ResolvedProject>,
    /// The actual loaded candidate, including an explicit example fallback.
    pub source_path: Option<std::path::PathBuf>,
}

pub fn load_project_catalog() -> LoadedProjectCatalog {
    let candidates = toml_candidates("projects.toml");
    for path in candidates {
        if path.exists() {
            let store =
                muxdock_platform::project_catalog_store::FileProjectCatalog::new(path.clone());
            match store.load().and_then(|snapshot| {
                let resolved = snapshot.catalog.resolve_projects()?;
                Ok((snapshot.catalog, resolved))
            }) {
                Ok((catalog, resolved)) => {
                    eprintln!(
                        "[muxdock] loaded {} project(s) from {}",
                        resolved.len(),
                        path.display()
                    );
                    return LoadedProjectCatalog {
                        catalog,
                        resolved,
                        source_path: Some(path),
                    };
                }
                Err(e) => {
                    eprintln!("[muxdock] failed to parse {}: {e}", path.display());
                }
            }
        }
    }
    eprintln!("[muxdock] no projects.toml found; project view will be empty");
    let catalog = muxdock_core::project_catalog::parse_catalog("")
        .expect("the empty project catalog is valid");
    LoadedProjectCatalog {
        catalog,
        resolved: Vec::new(),
        source_path: None,
    }
}

pub fn load_project_sessions(project: &Project) -> Vec<ToolGroupState> {
    session_history_for_scope(
        !crate::app_isolation_policy::current().live_sessions(),
        || match &project.target {
            ProjectTarget::Local | ProjectTarget::Wsl { .. } => load_local_or_wsl_sessions(project),
            ProjectTarget::Ssh { host, user, port } => {
                load_remote_sessions(host, user, *port, &project.path).unwrap_or_else(|e| {
                    eprintln!("[muxdock] remote sessions for {}: {e}", project.name);
                    Vec::new()
                })
            }
        },
    )
}

fn session_history_for_scope(
    isolated: bool,
    load: impl FnOnce() -> Vec<ToolGroupState>,
) -> Vec<ToolGroupState> {
    if isolated { Vec::new() } else { load() }
}

fn load_local_or_wsl_sessions(project: &Project) -> Vec<ToolGroupState> {
    let readers: Vec<Box<dyn SessionReader>> = vec![
        Box::new(ClaudeCodeReader::new()),
        Box::new(CodexReader::new()),
        Box::new(OpenCodeReader::new()),
    ];

    let mut groups = Vec::new();
    for reader in &readers {
        if !reader.is_available() {
            continue;
        }
        match reader.list_sessions(&project.path) {
            Ok(sessions) if !sessions.is_empty() => {
                groups.push(ToolGroupState {
                    tool: reader.tool(),
                    expanded: true,
                    sessions,
                    show_all: false,
                });
            }
            Ok(_) => {}
            Err(e) => {
                eprintln!(
                    "[muxdock] {} reader error for {}: {e}",
                    reader.tool().display_name(),
                    project.name
                );
            }
        }
    }
    groups
}

fn load_remote_sessions(
    host: &str,
    user: &str,
    port: Option<u16>,
    project_path: &str,
) -> Result<Vec<ToolGroupState>, String> {
    let host_arg = if user.trim().is_empty() {
        host.to_string()
    } else {
        format!("{user}@{host}")
    };

    let helper = bootstrap_remote(&host_arg, port)
        .ok_or_else(|| format!("remote helper bootstrap failed for {host_arg}"))?;
    let mut client = spawn_helper(&host_arg, port, &helper.tag).map_err(|e| e.to_string())?;
    let _helper_version = client
        .handshake(HELPER_VERSION)
        .map_err(|e| e.to_string())?;

    let mut groups: Vec<ToolGroupState> = Vec::new();
    push_group(
        &mut groups,
        AgentTool::ClaudeCode,
        client.list_claude_sessions(project_path),
    );
    push_group(
        &mut groups,
        AgentTool::Codex,
        client.list_codex_sessions(project_path),
    );
    push_group(
        &mut groups,
        AgentTool::OpenCode,
        client.list_opencode_sessions(),
    );
    let _ = client.shutdown();
    Ok(groups)
}

/// An SSH host's identity: `(host_arg, port)`.
type HostKey = (String, Option<u16>);

/// The helper a host's remote calls run, resolved once per session.
#[derive(Debug, Clone, PartialEq, Eq)]
struct HelperChoice {
    arch: RemoteArch,
    /// Install tag [`spawn_helper`] execs.
    tag: String,
    /// `tag` is an older same-protocol helper standing in while this build's
    /// own helper uploads in the background (ADR-0240).
    stand_in: bool,
}

/// What to run on a host that [`inspect_remote`] has just looked at.
#[derive(Debug, Clone, PartialEq, Eq)]
enum HelperPlan {
    /// This build's helper is installed.
    Own,
    /// Run this installed same-protocol helper; upload ours in the background.
    StandIn(String),
    /// Nothing usable is installed; upload before the first call.
    InstallFirst,
}

fn plan_helper(inspection: &Inspection, own_sha: &str, own_version: &str) -> HelperPlan {
    if inspection
        .installed_sha
        .as_deref()
        .is_some_and(|sha| sha.eq_ignore_ascii_case(own_sha))
    {
        return HelperPlan::Own;
    }
    pick_fallback_tag(&inspection.helper_tags, own_version, PROTOCOL_VERSION)
        .map_or(HelperPlan::InstallFirst, HelperPlan::StandIn)
}

/// Cached per-host helper choice, so repeat remote calls skip the inspect
/// SSH round-trip (each ~hundreds of ms; Windows OpenSSH can't multiplex, so
/// every `ssh` is a fresh TCP+auth handshake). The SSH connection string is
/// the host's identity, and this in-memory cache dies with the process, so a
/// host repointed across sessions is naturally re-probed on next launch.
///
/// No TTL: a host's arch never changes mid-session, and an installed helper
/// stays installed. A muxdock upgrade is a new process with an empty cache
/// (and the version-stamped install tag forces a fresh push on first
/// contact), and a helper deleted/broken mid-session is caught by
/// [`invalidate_bootstrap`] when the next query fails. A stand-in entry is
/// replaced when the background upload finishes. This matches how VS Code
/// Remote-SSH bootstraps a host server once per connection rather than
/// re-verifying on a timer.
static BOOTSTRAP_CACHE: LazyLock<Mutex<std::collections::HashMap<HostKey, HelperChoice>>> =
    LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));

/// Helper upload state per host: at most one upload at a time, and a failed
/// one is retried no sooner than [`INSTALL_RETRY_AFTER`]. Uploads resume, so
/// each retry continues where the last stopped (ADR-0240).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InstallSlot {
    Running,
    FailedAt(Instant),
}

static HELPER_INSTALLS: LazyLock<Mutex<std::collections::HashMap<HostKey, InstallSlot>>> =
    LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));

const INSTALL_RETRY_AFTER: std::time::Duration = std::time::Duration::from_secs(30);
/// Upper bound on one upload attempt. What arrived stays on the host, so a
/// slow link finishes over several attempts.
const INSTALL_DEADLINE: std::time::Duration = std::time::Duration::from_secs(300);

fn try_claim_install(
    slots: &mut std::collections::HashMap<HostKey, InstallSlot>,
    key: &HostKey,
    now: Instant,
) -> bool {
    match slots.get(key) {
        Some(InstallSlot::Running) => false,
        Some(InstallSlot::FailedAt(at)) if now.duration_since(*at) < INSTALL_RETRY_AFTER => false,
        _ => {
            slots.insert(key.clone(), InstallSlot::Running);
            true
        }
    }
}

fn release_install(
    slots: &mut std::collections::HashMap<HostKey, InstallSlot>,
    key: &HostKey,
    installed: bool,
    now: Instant,
) {
    if installed {
        slots.remove(key);
    } else {
        slots.insert(key.clone(), InstallSlot::FailedAt(now));
    }
}

fn claim_install(key: &HostKey) -> bool {
    HELPER_INSTALLS
        .lock()
        .is_ok_and(|mut slots| try_claim_install(&mut slots, key, Instant::now()))
}

fn cache_choice(key: &HostKey, choice: HelperChoice) {
    if let Ok(mut cache) = BOOTSTRAP_CACHE.lock() {
        cache.insert(key.clone(), choice);
    }
}

/// Upload this build's helper to the host behind a claimed install slot,
/// then switch the host to it. Returns whether it is installed.
fn run_install(key: &HostKey, arch: RemoteArch) -> bool {
    let t0 = Instant::now();
    let result = install_helper(&key.0, key.1, arch);
    match &result {
        Ok(outcome) => remote_log!(
            "[muxdock] {} helper install on {}: {outcome:?} in {} ms",
            log_ts(),
            key.0,
            t0.elapsed().as_millis()
        ),
        Err(error) => remote_log!(
            "[muxdock] {} helper install on {} failed after {} ms: {error}",
            log_ts(),
            key.0,
            t0.elapsed().as_millis()
        ),
    }
    let installed = result.is_ok();
    if installed {
        cache_choice(
            key,
            HelperChoice {
                arch,
                tag: helper_install_tag(),
                stand_in: false,
            },
        );
    }
    if let Ok(mut slots) = HELPER_INSTALLS.lock() {
        release_install(&mut slots, key, installed, Instant::now());
    }
    installed
}

/// Upload this build's helper on a background thread unless an upload for
/// the host is running or failed less than [`INSTALL_RETRY_AFTER`] ago.
fn start_background_install(key: &HostKey, arch: RemoteArch) {
    if !claim_install(key) {
        return;
    }
    let thread_key = key.clone();
    let spawned = std::thread::Builder::new()
        .name("muxdock-helper-install".into())
        .spawn(move || {
            run_install(&thread_key, arch);
        });
    if spawned.is_err()
        && let Ok(mut slots) = HELPER_INSTALLS.lock()
    {
        release_install(&mut slots, key, false, Instant::now());
    }
}

/// Resolve which helper to run on the host, caching the choice per host so
/// the inspect connection is paid **once per session** instead of on every
/// call. On a cache hit this makes zero SSH connections; the caller proceeds
/// straight to spawn+query. A failed query later calls
/// [`invalidate_bootstrap`] to force a re-inspect.
///
/// When this build's helper is missing but an older same-protocol helper is
/// installed, that one runs while ours uploads in the background (ADR-0240),
/// so a new release on a slow link does not blank the dock until the upload
/// lands.
fn bootstrap_remote(host_arg: &str, port: Option<u16>) -> Option<HelperChoice> {
    remote_io_for_scope(!crate::app_isolation_policy::current().live_sessions(), || {
        let key: HostKey = (host_arg.to_string(), port);
        let cached = BOOTSTRAP_CACHE
            .lock()
            .ok()
            .and_then(|cache| cache.get(&key).cloned());
        if let Some(choice) = cached {
            if choice.stand_in {
                start_background_install(&key, choice.arch);
            }
            return Some(choice);
        }
        let t0 = Instant::now();
        let inspection = inspect_remote(host_arg, port).ok()?;
        let arch = inspection.arch;
        let gz = helper_bytes_for(arch);
        if !is_packaged(gz) {
            return None;
        }
        let own_sha = decompressed_sha256(gz).ok()?;
        let plan = plan_helper(&inspection, &own_sha, HELPER_VERSION);
        let choice = match &plan {
            HelperPlan::Own => HelperChoice {
                arch,
                tag: helper_install_tag(),
                stand_in: false,
            },
            HelperPlan::StandIn(tag) => HelperChoice {
                arch,
                tag: tag.clone(),
                stand_in: true,
            },
            HelperPlan::InstallFirst => {
                if !(claim_install(&key) && run_install(&key, arch)) {
                    return None;
                }
                HelperChoice {
                    arch,
                    tag: helper_install_tag(),
                    stand_in: false,
                }
            }
        };
        // Cache before starting the upload, whose success replaces this entry.
        cache_choice(&key, choice.clone());
        if choice.stand_in {
            start_background_install(&key, arch);
        }
        remote_log!(
            "[muxdock] {} bootstrap_remote: {host_arg} -> {plan:?} in {} ms (cached for session)",
            log_ts(),
            t0.elapsed().as_millis()
        );
        Some(choice)
    })
    .ok()
    .flatten()
}

/// The helper tag a host's calls run: the cached choice, else this build's.
fn helper_tag_for(host_arg: &str, port: Option<u16>) -> String {
    BOOTSTRAP_CACHE
        .lock()
        .ok()
        .and_then(|cache| {
            cache
                .get(&(host_arg.to_string(), port))
                .map(|choice| choice.tag.clone())
        })
        .unwrap_or_else(helper_install_tag)
}

/// Invalidate a host's cached bootstrap so the next call re-probes + re-verifies.
/// Called when a query fails after a cache hit (the helper may have gone away).
fn invalidate_bootstrap(host_arg: &str, port: Option<u16>) {
    remote_log!(
        "[muxdock] {} invalidate_bootstrap: dropping cached bootstrap for {host_arg} (query failed)",
        log_ts()
    );
    if let Ok(mut cache) = BOOTSTRAP_CACHE.lock() {
        cache.remove(&(host_arg.to_string(), port));
    }
}

/// Fetch Agent Dock stats for one SSH session from the remote helper.
///
/// `host_arg` is the ssh-config alias (already encodes the user); `port`
/// is the optional SSH port. Performs the full connect → install check →
/// handshake → query → shutdown cycle. Returns `None` on any failure so
/// the caller degrades silently (card keeps prior/empty stats).
pub fn remote_dock_stats(
    host_arg: &str,
    port: Option<u16>,
    project_path: &str,
    session_id: &str,
    model: &str,
    params: std::collections::BTreeMap<String, String>,
) -> Option<crate::DockStats> {
    let codex_binding_launched_at = params
        .get(muxdock_helper_proto::DOCK_PARAM_CODEX_NOT_BEFORE_MS)
        .and_then(|millis| millis.parse::<u64>().ok())
        .and_then(|millis| {
            std::time::SystemTime::UNIX_EPOCH.checked_add(std::time::Duration::from_millis(millis))
        });
    // One query attempt against an already-bootstrapped host: spawn helper,
    // handshake, query, shutdown. Returns None on any RPC failure. Takes
    // `params` by ref so the retry path can call it again without a move.
    let query = |tag: &str,
                 params: std::collections::BTreeMap<String, String>|
     -> Option<muxdock_helper_proto::DockStatsWire> {
        let mut client = spawn_helper(host_arg, port, tag).ok()?;
        client.handshake(HELPER_VERSION).ok()?;
        let wire = client
            .dock_stats(project_path, session_id, model, params)
            .ok();
        let _ = client.shutdown();
        wire
    };

    remote_log!(
        "[muxdock] {} remote_dock_stats: host={host_arg} proj={project_path:?} sid={session_id:?} model={model:?}",
        log_ts()
    );
    let helper = bootstrap_remote(host_arg, port)?;
    let wire = query(&helper.tag, params.clone()).or_else(|| {
        // The cached bootstrap may be stale (helper upgraded / removed).
        // Invalidate, re-bootstrap once, and retry before giving up.
        invalidate_bootstrap(host_arg, port);
        let helper = bootstrap_remote(host_arg, port)?;
        query(&helper.tag, params)
    });
    let wire = wire?;
    remote_log!(
        "[muxdock] {} remote_dock_stats: wire used={:?} limit={:?} git={} sub5h={:?}",
        log_ts(),
        wire.used_tokens,
        wire.limit_tokens,
        wire.git.is_some(),
        wire.five_hour_pct
    );
    Some(crate::DockStats {
        git: wire.git.map(|g| muxdock_core::agent_dock::GitInfo {
            branch: g.branch,
            dirty: g.dirty,
            changed: g.changed,
            staged: g.staged,
            insertions: g.insertions,
            deletions: g.deletions,
            ahead: g.ahead,
            behind: g.behind,
            worktree: g.worktree.map(|w| muxdock_core::agent_dock::WorktreeInfo {
                name: w.name,
                repo: w.repo,
            }),
        }),
        usage: match (wire.used_tokens, wire.limit_tokens) {
            (Some(used_tokens), Some(limit_tokens)) => {
                Some(muxdock_core::agent_dock::SessionUsage {
                    used_tokens,
                    limit_tokens,
                })
            }
            _ => None,
        },
        subscription: if wire.five_hour_pct.is_some() || wire.week_pct.is_some() {
            Some(muxdock_core::agent_dock::SubscriptionUsage {
                five_hour_pct: wire.five_hour_pct,
                week_pct: wire.week_pct,
                five_hour_resets_at: wire
                    .extra
                    .get(muxdock_helper_proto::DOCK_EXTRA_RESET_5H)
                    .and_then(|s| s.parse::<i64>().ok()),
                week_resets_at: wire
                    .extra
                    .get(muxdock_helper_proto::DOCK_EXTRA_RESET_WEEK)
                    .and_then(|s| s.parse::<i64>().ok()),
            })
        } else {
            None
        },
        // OpenCode's SQLite update time is an append-only activity signal. Other
        // remote transcript status still comes through each tool's fast path.
        transcript: wire
            .extra
            .get(muxdock_helper_proto::DOCK_EXTRA_OPENCODE_UPDATED_AT_MS)
            .and_then(|value| value.parse::<u64>().ok())
            .map(|last_event_ms| muxdock_core::agent_dock::TranscriptStatus {
                last_event_ms,
                error: None,
            }),
        // Codex thread name/task/action and OpenCode task/action ride the
        // helper's additive `extra` bag.
        // Claude SSH activity comes through its raw fast-status path instead.
        activity: {
            let summary = wire
                .extra
                .get(muxdock_helper_proto::DOCK_EXTRA_CODEX_THREAD_NAME)
                .or_else(|| {
                    wire.extra
                        .get(muxdock_helper_proto::DOCK_EXTRA_OPENCODE_SUMMARY)
                })
                .cloned();
            let task = wire
                .extra
                .get(muxdock_helper_proto::DOCK_EXTRA_CODEX_TASK)
                .or_else(|| {
                    wire.extra
                        .get(muxdock_helper_proto::DOCK_EXTRA_OPENCODE_TASK)
                })
                .cloned();
            let action = wire
                .extra
                .get(muxdock_helper_proto::DOCK_EXTRA_CODEX_ACTION)
                .or_else(|| {
                    wire.extra
                        .get(muxdock_helper_proto::DOCK_EXTRA_OPENCODE_ACTION)
                })
                .cloned();
            if summary.is_some() || task.is_some() || action.is_some() {
                Some(muxdock_core::agent_dock::AgentActivity {
                    summary,
                    task,
                    action,
                    subagent: None,
                    child_agents: Vec::new(),
                    working: None,
                    working_color: None,
                })
            } else {
                None
            }
        },
        codex_candidate: wire
            .extra
            .get(muxdock_helper_proto::DOCK_EXTRA_CODEX_SESSION_ID)
            .zip(
                wire.extra
                    .get(muxdock_helper_proto::DOCK_EXTRA_CODEX_ROLLOUT_SIZE),
            )
            .and_then(|(session_id, size)| {
                Some(crate::CodexCandidateMeta {
                    session_id: session_id.clone(),
                    size_bytes: size.parse().ok()?,
                    binding_launched_at: codex_binding_launched_at,
                    resumed_since: None,
                })
            }),
        opencode_candidate: wire
            .extra
            .get(muxdock_helper_proto::DOCK_EXTRA_OPENCODE_SESSION_ID)
            .zip(
                wire.extra
                    .get(muxdock_helper_proto::DOCK_EXTRA_OPENCODE_UPDATED_AT_MS),
            )
            .and_then(|(session_id, updated)| {
                Some(crate::OpenCodeCandidateMeta {
                    session_id: session_id.clone(),
                    updated_at_ms: updated.parse().ok()?,
                })
            }),
        model: wire
            .extra
            .get(muxdock_helper_proto::DOCK_EXTRA_CODEX_MODEL)
            .or_else(|| {
                wire.extra
                    .get(muxdock_helper_proto::DOCK_EXTRA_OPENCODE_MODEL)
            })
            .cloned(),
        effort: wire
            .extra
            .get(muxdock_helper_proto::DOCK_EXTRA_CODEX_EFFORT)
            .or_else(|| {
                wire.extra
                    .get(muxdock_helper_proto::DOCK_EXTRA_OPENCODE_EFFORT)
            })
            .cloned(),
        // SSH Claude's `/resume` title rides the fast status path
        // (`RemoteStatus::ai_title`), not the helper.
        session_title: None,
    })
}

/// Outcome of a remote status read: the mapped busy/idle hint (if the status
/// was mappable) and the **resolved** remote `sessionId` of the matched
/// manifest (if any). The id is the valuable byproduct: a fresh SSH launch has
/// no locally-scraped id, but the manifest carries the real one, which the
/// context/usage lookup also needs. Caching it unifies status + context onto
/// one reliable key instead of the fragile banner scrape.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RemoteStatus {
    pub hint: Option<muxdock_core::agent_dock::StatusHint>,
    pub session_id: Option<String>,
    /// Epoch-ms of the owning session's last durable event (OpenCode SQLite).
    pub last_event_ms: Option<u64>,
    /// API-error verdict from the matched session's transcript tail, if any.
    /// SSH's analog of the local `TranscriptStatus.error` — the remote manifest
    /// reverts to `idle` on an error, so the error is only visible in the
    /// transcript. `None` when the session is healthy, recovered, or its tail
    /// wasn't among those shipped this tick.
    pub error: Option<(muxdock_core::agent_dock::ErrorClass, Option<u16>)>,
    /// Claude Code's auto-generated session name from the matched manifest
    /// (the bottom-right summary label). `None` when absent.
    pub summary: Option<String>,
    /// The session subject (latest human prompt) from the matched transcript
    /// tail — SSH's analog of the local, transcript-derived `AgentActivity.task`.
    /// `None` when the tail wasn't shipped this tick or has no human message.
    pub task: Option<String>,
    /// The most recent tool call from the matched transcript tail, as
    /// `"<Tool> · <input>"` — SSH's analog of `AgentActivity.action`. `None`
    /// when the tail wasn't shipped or has no `tool_use`.
    pub action: Option<String>,
    /// The session title Claude's `/resume` shows (the `/rename` title, else
    /// `ai-title`) from the matched session's transcript tail — SSH's analog of
    /// the local `read_session_title`. `None` when the tail wasn't shipped this
    /// tick or has neither record.
    pub ai_title: Option<String>,
    /// Git status for the project, computed on this same fast SSH round-trip so
    /// the dock git line tracks remote commits/pushes within `remote_status_secs`
    /// (~4s) instead of waiting on the heavy 180s `DockStats` helper tick. `None`
    /// when `cwd` isn't a repo or the read failed (caller keeps the last value).
    pub git: Option<muxdock_core::agent_dock::GitInfo>,
    /// Live model id parsed from the matched session's transcript tail (SSH
    /// analog of the local resolved model). `None` when the tail wasn't shipped.
    pub model: Option<String>,
    /// Context usage parsed from the matched transcript tail on the fast SSH
    /// status tick. `None` when the tail wasn't shipped or no usage line landed
    /// in the tail window; caller keeps the last-good value.
    pub usage: Option<muxdock_core::agent_dock::SessionUsage>,
    /// Remote Claude global `effortLevel` from `~/.claude/settings.json`,
    /// `cat`-ed on this same round-trip. `None` when absent/unreadable.
    pub effort: Option<String>,
    /// A Task-tool subagent in flight from the matched transcript tail — SSH's
    /// analog of `AgentActivity.subagent`. `Some` only when the latest tool_use
    /// in the tail is a `Task`; `None` when it is a non-Task tool **or** the tail
    /// wasn't shipped this tick. The caller (`RefreshRemoteLiveStatusResult`)
    /// distinguishes those two `None`s via `action`'s presence — see the merge
    /// and `remote_subagent_merge` in `main.rs`.
    pub subagent: Option<muxdock_core::agent_dock::SubagentActivity>,
    /// Detailed provider-neutral children. `None` means the remote child section
    /// was unavailable this tick (keep last good); `Some(empty)` is an
    /// authoritative clear.
    pub child_agents: Option<Vec<muxdock_core::agent_dock::ChildAgentInfo>>,
    /// SSH Codex only: the thread an armed `/resume` switched to, found by
    /// this tick's probe. The rest of the status still describes the thread
    /// the probe was given; the card moves on the next tick.
    pub resumed_session_id: Option<String>,
}

/// An armed Codex `/resume` for [`remote_codex_status`]: the gesture time and
/// the threads the switch target cannot be.
#[derive(Clone, Copy)]
pub struct CodexResumeProbe<'a> {
    pub since_ms: u64,
    pub excluded_ids: &'a std::collections::BTreeSet<String>,
}

#[derive(Clone, Copy)]
struct RemoteClaudeIdentity<'a> {
    remote_pid: Option<u32>,
    session_id: &'a str,
    banner_id: &'a str,
}

/// Read a Claude session's live busy/idle status from a remote host over SSH.
///
/// Claude Code writes a per-PID manifest `~/.claude/sessions/<pid>.json` with a
/// `"status":"busy"/"idle"` field, plus `sessionId` and `cwd`. When the PTY's
/// private launch marker supplied a remote pid, the probe reads only that
/// manifest and the known transcript id. Legacy sessions without a pid retain
/// the bounded project-wide discovery path. Matching is:
///
/// 1. by `remote_pid`, when the launch marker captured it. This is authoritative:
///    if its manifest has not appeared yet, wait instead of borrowing another
///    session by id/cwd during the launch race, else
/// 2. by `banner_id` (Claude's own printed session id for the live PTY process)
///    when it names a live manifest — this follows a rotated launch/resumed id,
///    else
/// 3. by the pinned/cached `session_id` (covers `/clear`, whose old id keeps a
///    transcript but no live manifest), else
/// 4. by `project_path` == manifest `cwd`, preferring the most recently updated
///    (fresh launches have no scraped id yet, but we always know the remote cwd
///    from `DockTarget::Ssh`).
///
/// Returns the mapped hint plus the matched manifest's resolved `sessionId`.
/// Deliberately bypasses the heavy `DockStats` helper (git + an Anthropic HTTP
/// quota fetch per call): this runs on a fast tick, so it stays a single
/// lightweight `cat`. No helper install, no bump.
///
/// `exclude_ids` are remote session ids that sibling SSH sessions have already
/// claimed; they are withheld from the cwd fallback so two sessions in the same
/// remote folder don't both resolve to the newest (busy) manifest (see
/// [`resolve_remote_status_excluding_with_pid`]).
fn remote_claude_probe_command(
    remote_pid: Option<u32>,
    session_id: &str,
    banner_id: &str,
    project_path: &str,
    held: &ProbeHeld,
) -> String {
    let enc = muxdock_core::project_view::encode_project_path(project_path);
    let dir = sh_double_quote_escape(&enc);
    let manifest_command = remote_pid.map_or_else(
        || "for f in ~/.claude/sessions/*.json; do cat \"$f\" 2>/dev/null; echo; done;".to_owned(),
        |pid| format!("cat \"$HOME/.claude/sessions/{pid}.json\" 2>/dev/null; echo;"),
    );

    // Each transcript goes through `mxt <file> <held size or -1> <basename>`,
    // which sends a same-size, delta or window frame (ADR-0256).
    let tail_command = if remote_pid.is_some() {
        let mut candidates = Vec::new();
        for id in [banner_id, session_id] {
            if is_safe_session_id(id) && !candidates.contains(&id) {
                candidates.push(id);
            }
        }
        if candidates.is_empty() {
            String::new()
        } else {
            let candidate_words = candidates
                .into_iter()
                .map(|id| format!("\"{}\"", sh_double_quote_escape(id)))
                .collect::<Vec<_>>()
                .join(" ");
            format!(
                "for id in {candidate_words}; do \
                   f=\"$HOME/.claude/projects/{dir}/$id.jsonl\"; \
                   [ -f \"$f\" ] || continue; \
                   mxt \"$f\" \"$(mxk \"$id.jsonl\")\" \"$id.jsonl\"; break; \
                 done;"
            )
        }
    } else {
        format!(
            "for f in $(ls -1t \"$HOME/.claude/projects/{dir}\"/*.jsonl 2>/dev/null | head -n {TAIL_FILES}); do \
               n=$(basename \"$f\"); mxt \"$f\" \"$(mxk \"$n\")\" \"$n\"; \
             done;"
        )
    };
    let tail_functions = if tail_command.is_empty() {
        String::new()
    } else {
        format!(
            "{} {}",
            held_size_function(&held.tails),
            transcript_frame_function()
        )
    };
    let listing_token = held_token(held.listing.as_ref());
    let settings_token = held_token(held.settings.as_ref());
    let git_command = git_subcommand(project_path, held.git.as_ref());
    format!(
        "{tail_functions} {block_function} \
         {manifest_command} \
         echo '{TRANSCRIPT_SENTINEL}'; \
         mx_l=$(ls -1 \"$HOME/.claude/projects/{dir}\" 2>/dev/null); \
         mx_c=$(printf '%s\\n' \"$mx_l\" | cksum); \
         if [ \"$mx_c\" = \"{listing_token}\" ]; then echo '{same}'; \
         else echo \"{cksum}$mx_c\"; printf '%s\\n' \"$mx_l\"; fi; \
         echo '{TAILS_SENTINEL}'; \
         {tail_command} \
         {git_command} \
         echo '{SETTINGS_SENTINEL}'; mxb \"$HOME/.claude/settings.json\" \"{settings_token}\"",
        block_function = block_function(),
        same = remote_tail::SAME_MARK,
        cksum = remote_tail::CKSUM_PREFIX,
    )
}

/// What the client already holds for one Claude status probe (ADR-0256):
/// transcript sizes under the project directory, and the transcript listing,
/// `settings.json` and the project's git block (ADR-0261) with their `cksum`
/// lines.
#[derive(Debug, Default)]
struct ProbeHeld {
    tails: Vec<(String, u64)>,
    listing: Option<HeldBlock>,
    settings: Option<HeldBlock>,
    git: Option<HeldBlock>,
}

/// The client's copies of every host's probe answers (ADR-0256).
static PROBE_CACHE: LazyLock<Mutex<ProbeCache>> =
    LazyLock::new(|| Mutex::new(ProbeCache::new(REMOTE_STATUS_TAIL_BYTES)));

/// Cache label of `settings.json`; one per host.
const SETTINGS_BLOCK: &str = "settings";

/// Cache label of one project's transcript listing.
fn listing_label(dir: &str) -> String {
    format!("ls:{dir}")
}

/// Cache label of one project's git block (ADR-0261). The Claude and Codex
/// ticks of every pane in that project on the host share it, so one pane's
/// answer saves the others from sending the same text again.
fn git_label(project_path: &str) -> String {
    format!("git:{project_path}")
}

/// The probe cache's key for a host: `<host>#<port or 0>`.
fn probe_host_key(host_arg: &str, port: Option<u16>) -> String {
    format!("{host_arg}#{}", port.map_or(0, u32::from))
}

/// A held `cksum` line, or an empty string (which no `cksum` line equals)
/// when no usable copy is held.
fn held_token(held: Option<&HeldBlock>) -> &str {
    held.map(|h| h.token.as_str())
        .filter(|t| remote_tail::is_cksum_token(t))
        .unwrap_or("")
}

/// `mxk <basename>` prints the size the client holds of that transcript, or
/// `-1`. Only safe session-id names are listed; others get a fresh window.
fn held_size_function(tails: &[(String, u64)]) -> String {
    use std::fmt::Write as _;
    let mut script = String::from("mxk() { case \"$1\" in ");
    for (name, size) in tails
        .iter()
        .filter(|(name, _)| name.strip_suffix(".jsonl").is_some_and(is_safe_session_id))
    {
        let _ = write!(script, "\"{name}\") echo {size};; ");
    }
    script.push_str("*) echo -1;; esac; };");
    script
}

/// `mxt <file> <held size> <basename>` sends one transcript frame: `S` when
/// the size is unchanged, `D` with only the appended bytes when they fit in a
/// window, else `W` with the last window. `head -c` stops at the size `wc`
/// read, so a file that grows meanwhile cannot make the payload longer than
/// its header says (ADR-0256).
fn transcript_frame_function() -> String {
    const SCRIPT: &str = "mxt() { mx_s=$(wc -c 2>/dev/null < \"$1\") || return 0; mx_s=$((mx_s+0)); \
if [ \"$2\" -ge 0 ] && [ \"$mx_s\" -eq \"$2\" ]; then echo \"@P@$3===S $mx_s $mx_s\"; return 0; fi; \
if [ \"$2\" -ge 0 ] && [ \"$mx_s\" -gt \"$2\" ] && [ $((mx_s-$2)) -le @W@ ]; then mx_o=$2; mx_t=D; \
elif [ \"$mx_s\" -gt @W@ ]; then mx_o=$((mx_s-@W@)); mx_t=W; else mx_o=0; mx_t=W; fi; \
echo \"@P@$3===$mx_t $mx_o $mx_s\"; tail -c +$((mx_o+1)) \"$1\" 2>/dev/null | head -c $((mx_s-mx_o)); echo; };";
    SCRIPT
        .replace("@P@", remote_tail::FRAME_PREFIX)
        .replace("@W@", &REMOTE_STATUS_TAIL_BYTES.to_string())
}

/// `mxb <file> <held cksum>` prints the same-marker when the file's `cksum`
/// matches, else the `cksum` line and the file.
fn block_function() -> String {
    const SCRIPT: &str = "mxb() { mx_c=$(cksum 2>/dev/null < \"$1\"); \
if [ -n \"$mx_c\" ] && [ \"$mx_c\" = \"$2\" ]; then echo '@SAME@'; \
else echo \"@CK@$mx_c\"; cat \"$1\" 2>/dev/null; fi; };";
    SCRIPT
        .replace("@SAME@", remote_tail::SAME_MARK)
        .replace("@CK@", remote_tail::CKSUM_PREFIX)
}

/// A probe reply with the parts the remote left out filled in from the
/// client's copies.
#[derive(Debug, Default)]
struct ClaudeProbeReply {
    manifests: String,
    listing: String,
    /// `(<id>.jsonl, transcript window)`, in the order the remote sent them.
    tails: Vec<(String, String)>,
    git: String,
    settings: String,
}

/// Split a Claude status probe reply and fold its transcript frames, listing
/// and settings into `cache` (ADR-0256). Transcript frames are read as bytes
/// by their announced lengths; the rest keeps the text shape the sentinel
/// splits below have always parsed.
fn read_claude_probe_reply(
    cache: &mut ProbeCache,
    host: &str,
    project_path: &str,
    held: &ProbeHeld,
    raw: &[u8],
    now: Instant,
) -> ClaudeProbeReply {
    let dir = &muxdock_core::project_view::encode_project_path(project_path);
    let tails_line = format!("\n{TAILS_SENTINEL}\n");
    let (text, frames) = raw
        .windows(tails_line.len())
        .position(|w| w == tails_line.as_bytes())
        .map_or_else(
            || (String::from_utf8_lossy(raw).into_owned(), Vec::new()),
            |at| {
                let after = &raw[at + tails_line.len()..];
                let (frames, used) = remote_tail::parse_frames(after);
                // The extra `\n` starts the next sentinel's line, so the
                // `\n{sentinel}\n` splits below keep the tails line whole.
                let text = format!(
                    "{}{tails_line}\n{}",
                    String::from_utf8_lossy(&raw[..at]),
                    String::from_utf8_lossy(&after[used..])
                );
                (text, frames)
            },
        );
    let (pre_settings, settings_block) = split_at_sentinel(&text, SETTINGS_SENTINEL);
    let (status_text, git_block) = split_at_sentinel(pre_settings, GIT_SENTINEL);
    let (manifests_text, rest) = status_text
        .split_once(&format!("\n{TRANSCRIPT_SENTINEL}\n"))
        .or_else(|| status_text.split_once(TRANSCRIPT_SENTINEL))
        .unwrap_or((status_text, ""));
    let (listing_block, _) = rest
        .split_once(&tails_line)
        .or_else(|| rest.split_once(TAILS_SENTINEL))
        .unwrap_or((rest, ""));
    let tails = frames
        .iter()
        .filter_map(|frame| {
            let window = cache.apply(host, dir, frame, now)?;
            Some((
                frame.name.to_owned(),
                String::from_utf8_lossy(&window).into_owned(),
            ))
        })
        .collect();
    let listing = cache.resolve_block(
        host,
        &listing_label(dir),
        held.listing.as_ref(),
        listing_block,
    );
    let settings =
        cache.resolve_block(host, SETTINGS_BLOCK, held.settings.as_ref(), settings_block);
    let git = cache.resolve_block(host, &git_label(project_path), held.git.as_ref(), git_block);
    ClaudeProbeReply {
        manifests: manifests_text.to_owned(),
        listing,
        tails,
        git,
        settings,
    }
}

#[must_use]
pub fn remote_session_status(
    host_arg: &str,
    port: Option<u16>,
    remote_pid: Option<u32>,
    session_id: &str,
    banner_id: &str,
    project_path: &str,
    exclude_ids: &[String],
) -> RemoteStatus {
    if remote_pid.is_none()
        && session_id.is_empty()
        && banner_id.is_empty()
        && project_path.is_empty()
    {
        return RemoteStatus::default();
    }
    // One SSH round-trip does three jobs:
    //  1. read the authoritative per-PID manifest when available; only legacy
    //     launches scan every manifest for id/cwd matching.
    //  2. `ls` this project's transcript dir → the set of `<id>.jsonl` that
    //     actually exist, so we only report a *resumable* id (see
    //     `resolve_remote_status`: Claude writes the manifest id at boot but the
    //     transcript lazily on the first committed turn).
    //  3. the last 256K of the known `<id>.jsonl` in the normal per-PID path, or
    //     of the newest few only in the legacy discovery path. Only what changed
    //     since the client's copy crosses the wire (ADR-0256); the window is
    //     rebuilt client-side. Each yields the API-error verdict plus
    //     model / task / action / ai-title. The remote manifest reverts to
    //     `idle` on an error, so the error is only visible in the transcript.
    //     256K matches the local context parser's outer window so a model/usage/task line buried
    //     behind a large tool result in a busy session still lands in the tail;
    //     the client also keeps the last-good value so an occasional miss doesn't
    //     blank the card. The legacy newest-few path can resolve to a worktree
    //     descendant or one of several sessions in a project.
    // Git rides this same round-trip (4th job) so the dock git line refreshes on
    // the fast ~4s tick like a local session, not on the 180s helper tick. Cheap
    // raw `git` calls, parsed client-side by `parse_remote_git` with the shared
    // `muxdock-core` parsers (no helper, no protocol bump). Skipped when we have no
    // project path to run them in.
    let host = probe_host_key(host_arg, port);
    let dir = muxdock_core::project_view::encode_project_path(project_path);
    let held = {
        let cache = PROBE_CACHE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        ProbeHeld {
            tails: cache.held_sizes(&host, &dir, Instant::now()),
            listing: cache.held_block(&host, &listing_label(&dir)),
            settings: cache.held_block(&host, SETTINGS_BLOCK),
            git: cache.held_block(&host, &git_label(project_path)),
        }
    };
    let remote =
        remote_claude_probe_command(remote_pid, session_id, banner_id, project_path, &held);
    let Ok(out) = ssh_script_output(host_arg, port, &remote) else {
        return RemoteStatus::default();
    };
    if !out.success() {
        // A non-zero exit means the remote shell rejected the combined command
        // (e.g. a malformed script) — log the code + stderr so a silent failure
        // here (status/model/task/git all blank while the helper keeps working)
        // is diagnosable with `MUXDOCK_LOG=remote` instead of guesswork.
        remote_log!(
            "[muxdock] {} remote_session_status host={host_arg} exit={:?} stderr={:?}",
            log_ts(),
            out.exit_code,
            String::from_utf8_lossy(&out.stderr)
                .chars()
                .take(200)
                .collect::<String>()
        );
        return RemoteStatus::default();
    }
    let reply = read_claude_probe_reply(
        &mut PROBE_CACHE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner),
        &host,
        project_path,
        &held,
        &out.stdout,
        Instant::now(),
    );
    let git = parse_remote_git(&reply.git, project_path);
    let transcripts: std::collections::HashSet<&str> = reply
        .listing
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let tails: std::collections::HashMap<&str, &str> = reply
        .tails
        .iter()
        .map(|(name, tail)| (name.as_str(), tail.as_str()))
        .collect();
    let claimed: std::collections::HashSet<&str> = exclude_ids.iter().map(String::as_str).collect();
    let configured_model =
        muxdock_core::project_view::claude_code::parse_settings_model(&reply.settings);
    let mut status = resolve_remote_status_excluding_with_pid(
        &reply.manifests,
        &transcripts,
        &tails,
        RemoteClaudeIdentity {
            remote_pid,
            session_id,
            banner_id,
        },
        project_path,
        &claimed,
        configured_model.as_deref(),
    );
    status.git = git;
    status.effort = muxdock_core::project_view::claude_code::parse_effort_level(&reply.settings);
    status
}

/// Parse the `===MUXDOCK-TAILS===` block of [`remote_session_status`]'s combined
/// output into a map of `<id>.jsonl` basename → transcript tail. Each tail is
/// introduced by a `===MUXDOCK-TXFILE:<basename>===` header line (emitted whole by
/// `echo`, so it can never collide with a JSONL content line, which always
/// starts with `{`). A leading partial line from `tail -c` lands before the
/// first header and is dropped. The Claude status tick now sends length-framed
/// deltas instead (ADR-0256); this map form stays for the tests that build the
/// older combined shape.
#[cfg(test)]
fn parse_tails_block(block: &str) -> std::collections::HashMap<&str, &str> {
    parse_tails_block_ordered(block).into_iter().collect()
}

/// Like [`parse_tails_block`] but preserves the order frames appear in `block`
/// (the remote `ls -1t` emission order). Used where recency ordering matters.
fn parse_tails_block_ordered(block: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    // `split` keeps the pre-first-header text as element 0 (ignored — no name).
    let mut iter = block.split(TXFILE_SENTINEL_PREFIX);
    let _ = iter.next();
    for chunk in iter {
        // `chunk` == "<basename>===\n<tail...>". The header line's remainder
        // after the basename is the literal "===".
        let Some((header, body)) = chunk.split_once('\n') else {
            continue;
        };
        let Some(name) = header.strip_suffix("===") else {
            continue;
        };
        out.push((name, body));
    }
    out
}

/// List the `<id>.jsonl` transcript basenames that exist under a remote
/// project's `~/.claude/projects/<enc>/` dir, in one SSH round-trip.
///
/// Used by the Recent prune to drop SSH Claude entries whose transcript no
/// longer exists (un-resumable). Returns `None` on any SSH/transport failure —
/// the caller keeps unverifiable entries rather than wrongly pruning them; an
/// empty set means "reached the host, nothing there".
#[must_use]
pub fn remote_transcript_ids(
    host_arg: &str,
    port: Option<u16>,
    project_path: &str,
) -> Option<std::collections::HashSet<String>> {
    if project_path.is_empty() {
        return None;
    }
    let enc = muxdock_core::project_view::encode_project_path(project_path);
    let remote = format!(
        "ls -1 \"$HOME/.claude/projects/{}\" 2>/dev/null",
        sh_double_quote_escape(&enc),
    );
    let out = ssh_script_output(host_arg, port, &remote).ok()?;
    if !out.success() {
        return None;
    }
    Some(
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect(),
    )
}

/// Sentinel line separating the manifest dump from the transcript-dir listing
/// in [`remote_session_status`]'s combined SSH command. Chosen so it cannot
/// occur inside a manifest JSON object or a `<uuid>.jsonl` filename.
const TRANSCRIPT_SENTINEL: &str = "===MUXDOCK-TX===";

/// Sentinel separating the transcript-dir listing from the transcript-tails
/// block in [`remote_session_status`]'s combined SSH command.
const TAILS_SENTINEL: &str = "===MUXDOCK-TAILS===";

/// Header-line prefix introducing each transcript tail; followed by the
/// `<id>.jsonl` basename and a trailing `===`. Emitted whole by `echo`, so it
/// can never collide with a JSONL content line (which always starts with `{`).
const TXFILE_SENTINEL_PREFIX: &str = "===MUXDOCK-TXFILE:";

/// How many newest transcripts to tail per status tick. Bounds wire volume at
/// `TAIL_FILES` times [`REMOTE_STATUS_TAIL_BYTES`]; enough to cover the
/// actively-written/erroring session
/// even when the manifest match resolves to a worktree-descendant or one of
/// several sessions in a project.
const TAIL_FILES: usize = 5;

/// Bytes of each Claude transcript tail shipped by the fast SSH status tick.
/// Kept in sync with `read_session_usage`'s largest window so context parsing
/// does not fall behind the slower helper path on large tool-result turns.
const REMOTE_STATUS_TAIL_BYTES: u64 = 262_144;

/// Sentinel marking the start of the git block that [`remote_session_status`]
/// appends after the transcript tails. Peeled off the combined output *before*
/// the tails are parsed, so the git text can't leak into a transcript tail.
const GIT_SENTINEL: &str = "===MUXDOCK-GIT===";

/// Sentinel marking the `~/.claude/settings.json` block appended last in
/// [`remote_session_status`]'s combined SSH command. Peeled off before the git
/// and tails splits so its content can't collide with those blocks.
const SETTINGS_SENTINEL: &str = "===MUXDOCK-SETTINGS===";

/// Separates the rollout `head` from the `tail` in [`remote_codex_status`]'s
/// combined output (the task may live in the head of a long single-turn
/// rollout, the action in the tail). Cannot collide with JSONL (lines start `{`).
const CODEX_TAIL_SENTINEL: &str = "===MUXDOCK-CXTAIL===";
const CODEX_CHILDREN_SENTINEL: &str = "===MUXDOCK-CXCHILDREN===";
const CODEX_CHILD_SENTINEL: &str = "===MUXDOCK-CXCHILD===";
/// Separates the current thread-name index entry from rollout/child records.
const CODEX_NAME_SENTINEL: &str = "===MUXDOCK-CXNAME===";
/// Opens the newest-first prompt records found by scanning back past the tail.
const CODEX_PROMPT_SENTINEL: &str = "===MUXDOCK-CXPROMPT===";
/// Opens the `/resume` probe, appended last and peeled off first. Each
/// candidate is a marker line with its mtime, then its rollout's first line.
const CODEX_RESUME_SENTINEL: &str = "===MUXDOCK-CXRESUME===";
const CODEX_RESUME_LOCK_MARK: &str = "===MUXDOCK-CXRESUME-LOCK===";
const CODEX_RESUME_WRITTEN_MARK: &str = "===MUXDOCK-CXRESUME-WRITTEN===";

/// Inner sentinels splitting the git block into porcelain-status / worktree-diff
/// shortstat / staged-diff shortstat / rev-parse worktree sections.
const GIT_WSTAT_SENTINEL: &str = "===MUXDOCK-GIT-WSTAT===";
const GIT_SSTAT_SENTINEL: &str = "===MUXDOCK-GIT-SSTAT===";
const GIT_WT_SENTINEL: &str = "===MUXDOCK-GIT-WT===";

/// Split `s` at the first occurrence of `sentinel` (preferring the newline-framed
/// form), returning `(before, after)`. Falls back to `(s, "")` when absent so a
/// short/old remote that emitted no git block degrades to "no git".
fn split_at_sentinel<'a>(s: &'a str, sentinel: &str) -> (&'a str, &'a str) {
    s.split_once(&format!("\n{sentinel}\n"))
        .or_else(|| s.split_once(sentinel))
        .unwrap_or((s, ""))
}

/// Resolve a possibly-relative git path against the remote (POSIX) cwd. Mirrors
/// the helper's `abs`, but never touches `std::path` — the client may be Windows
/// while the path is remote POSIX, so a backslash join would corrupt it.
fn posix_abs(cwd: &str, p: &str) -> String {
    if p.starts_with('/') {
        p.to_string()
    } else {
        format!("{}/{}", cwd.trim_end_matches('/'), p)
    }
}

/// Pure parser for the git block of [`remote_session_status`]'s combined SSH
/// output. Reuses the same `muxdock-core` parsers the local and helper paths use
/// (`parse_porcelain_v2` / `parse_shortstat` / `parse_worktree`), so the SSH
/// fast-tick git matches the 180s helper git field-for-field.
///
/// Returns `None` when the porcelain section is empty — `git` failed or `cwd`
/// isn't a repo (its stderr was sent to `/dev/null`). The caller treats `None`
/// as "keep the last-good git" rather than blanking the card on a transient
/// `ssh`/`git` hiccup.
fn parse_remote_git(block: &str, project_path: &str) -> Option<muxdock_core::agent_dock::GitInfo> {
    use muxdock_core::git::{parse_porcelain_v2, parse_shortstat, parse_worktree};

    let (status, rest) = split_at_sentinel(block, GIT_WSTAT_SENTINEL);
    let (wstat, rest) = split_at_sentinel(rest, GIT_SSTAT_SENTINEL);
    let (sstat, wt) = split_at_sentinel(rest, GIT_WT_SENTINEL);
    if status.trim().is_empty() {
        return None;
    }
    let mut info = parse_porcelain_v2(status);
    let (wi, wd) = parse_shortstat(wstat);
    let (si, sd) = parse_shortstat(sstat);
    info.insertions = wi + si;
    info.deletions = wd + sd;
    info.worktree = {
        let mut lines = wt.lines().map(str::trim).filter(|l| !l.is_empty());
        match (lines.next(), lines.next(), lines.next()) {
            (Some(toplevel), Some(git_dir), Some(common)) => parse_worktree(
                toplevel,
                &posix_abs(project_path, git_dir),
                &posix_abs(project_path, common),
            ),
            _ => None,
        }
    };
    Some(info)
}

/// Build the appended `git` sub-command shared by the Claude and Codex fast
/// SSH ticks: porcelain-v2 status + branch, worktree/staged diffstat, and the
/// `rev-parse` worktree triple, each framed by a sentinel. Empty when there is
/// no project path to run in.
///
/// The block is collected first and sent like `settings.json` (ADR-0261): the
/// same-marker when its `cksum` equals the one `held` was sent with, else the
/// `cksum` line and the text. A repo with many untracked files made this the
/// largest part of a quiet tick (11.8 KB per pane on nova's `/git/plan`). The client
/// resolves it with [`ProbeCache::resolve_block`] and parses the text with
/// [`parse_remote_git`].
fn git_subcommand(project_path: &str, held: Option<&HeldBlock>) -> String {
    if project_path.is_empty() {
        return String::new();
    }
    let proj = sh_double_quote_escape(project_path);
    format!(
        "echo '{GIT_SENTINEL}'; \
         mx_g=$(git -C \"{proj}\" status --porcelain=v2 --branch 2>/dev/null; \
         echo '{GIT_WSTAT_SENTINEL}'; git -C \"{proj}\" diff --shortstat 2>/dev/null; \
         echo '{GIT_SSTAT_SENTINEL}'; git -C \"{proj}\" diff --cached --shortstat 2>/dev/null; \
         echo '{GIT_WT_SENTINEL}'; \
         git -C \"{proj}\" rev-parse --show-toplevel --git-dir --git-common-dir 2>/dev/null); \
         mx_gc=$(printf '%s\\n' \"$mx_g\" | cksum); \
         if [ \"$mx_gc\" = \"{token}\" ]; then echo '{same}'; \
         else echo \"{ck}$mx_gc\"; printf '%s\\n' \"$mx_g\"; fi; ",
        token = held_token(held),
        same = remote_tail::SAME_MARK,
        ck = remote_tail::CKSUM_PREFIX,
    )
}

/// Build the remote `find` command: prune the heavy-dir blocklist, match
/// basenames ending with the glob-escaped `captured`, cap the output. The
/// client filters the superset through `name_matches` (the leading `*`
/// over-matches glued prefixes the boundary rule then drops).
fn remote_search_command(project: &str, captured: &str) -> String {
    let proj = sh_double_quote_escape(project);
    let pat = sh_double_quote_escape(&muxdock_core::pathfind::glob_escape(captured));
    let prune = crate::file_search::BLOCKLIST
        .iter()
        .map(|d| format!("-name {d}"))
        .collect::<Vec<_>>()
        .join(" -o ");
    format!(
        "cd \"{proj}\" && find . \\( {prune} \\) -prune -o -type f -name \"*{pat}\" -print 2>/dev/null | head -n 200"
    )
}

/// Run a remote basename search over one raw `ssh` round-trip; return
/// project-relative matches (already filtered by `name_matches`). Empty on any
/// failure (the caller flashes "not found").
#[must_use]
pub fn remote_file_search(
    host_arg: &str,
    port: Option<u16>,
    project: &str,
    captured: &str,
) -> Vec<String> {
    // Reject control chars / path separators in the basename (defense in depth;
    // glob/shell escaping already neutralizes metachars).
    if captured.is_empty() || captured.contains('/') || captured.chars().any(char::is_control) {
        return Vec::new();
    }
    let remote = remote_search_command(project, captured);
    let Ok(out) = ssh_script_output(host_arg, port, &remote) else {
        return Vec::new();
    };
    if !out.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(muxdock_core::pathfind::normalize_find_line)
        .filter(|line| {
            line.rsplit('/')
                .next()
                .is_some_and(|name| muxdock_core::pathfind::name_matches(captured, name))
        })
        .map(str::to_string)
        .take(100)
        .collect()
}

/// True when `id` is a safe shell token (Codex session ids are uuids). Gates the
/// id before it is interpolated into the rollout glob of [`remote_codex_status`]
/// — an id failing this is treated as "unknown" rather than risk shell injection.
fn is_safe_session_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Build the cwd-fallback half of [`remote_codex_status`]'s rollout resolver.
///
/// Exact id resolution may intentionally target a subagent rollout. The cwd
/// fallback is for finding the main PTY session before the id is known, so it
/// skips Codex child-agent rollouts whose first-line metadata says
/// `"thread_source":"subagent"`.
fn codex_cwd_fallback_resolve(project_path: &str, not_before_ms: Option<u64>) -> String {
    if project_path.is_empty() {
        return String::new();
    }
    let proj = sh_double_quote_escape(project_path);
    let min_mtime_secs = not_before_ms
        .map(|ms| (ms / 1000).saturating_sub(2))
        .filter(|secs| *secs > 0)
        .unwrap_or(0);
    format!(
        "if [ -z \"$f\" ]; then \
           for c in $(ls -1t \"$CDIR\"/sessions/*/*/*/*.jsonl 2>/dev/null | head -40); do \
             if [ {min_mtime_secs} -gt 0 ]; then \
               mt=$(stat -c %Y \"$c\" 2>/dev/null || echo 0); \
               [ \"$mt\" -lt {min_mtime_secs} ] && continue; \
             fi; \
             h=$(head -c 4096 \"$c\" 2>/dev/null); \
             case \"$h\" in \
               *\"\\\"cwd\\\":\\\"{proj}\\\"\"*) \
                 case \"$h\" in \
                   *\"\\\"thread_source\\\":\\\"subagent\\\"\"*|*\"\\\"source\\\":{{\\\"subagent\\\":\"*) continue;; \
                   *) f=\"$c\"; break;; \
                 esac;; \
             esac; \
           done; \
         fi; "
    )
}

/// Read an SSH **Codex** session's live footer (task + last tool call) and git
/// status over one fast SSH round-trip — the Codex analog of
/// [`remote_session_status`], so SSH Codex task/action refresh within
/// `remote_status_secs` (~4s) instead of the 180s `DockStats` helper tick.
///
/// Codex has no per-pid manifest; its live state is the OSC title (status, read
/// locally) and its rollout JSONL (task/action). The rollout is located by the
/// resolved `session_id` **when known**, else by the newest non-subagent rollout
/// whose recorded `cwd` matches `project_path` — so the footer appears on the
/// first fast tick (~4s) instead of waiting for the slow helper tick to lock the
/// id (which is gated behind its HTTP quota call). Git only needs `project_path`,
/// so it rides this tick unconditionally — fixing the previously-180s SSH Codex
/// git line too. Returns [`RemoteStatus`] with only `task`/`action`/`git` set
/// (`hint` stays `None`: Codex status is the OSC title, not a manifest).
/// `None`-everything on any SSH/transport failure.
#[must_use]
pub fn remote_codex_status(
    host_arg: &str,
    port: Option<u16>,
    session_id: &str,
    project_path: &str,
    not_before_ms: Option<u64>,
    resume: Option<CodexResumeProbe<'_>>,
) -> RemoteStatus {
    if !is_safe_session_id(session_id) && project_path.is_empty() {
        return RemoteStatus::default();
    }
    let host = probe_host_key(host_arg, port);
    let label = git_label(project_path);
    let held_git = PROBE_CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .held_block(&host, &label);
    let remote = remote_codex_status_script(
        session_id,
        project_path,
        not_before_ms,
        resume.map(|resume| resume.since_ms),
        held_git.as_ref(),
    );
    let Ok(out) = ssh_script_output(host_arg, port, &remote) else {
        return RemoteStatus::default();
    };
    if !out.success() {
        remote_log!(
            "[muxdock] {} remote_codex_status host={host_arg} exit={:?} stderr={:?}",
            log_ts(),
            out.exit_code,
            String::from_utf8_lossy(&out.stderr)
                .chars()
                .take(200)
                .collect::<String>()
        );
        return RemoteStatus::default();
    }
    parse_codex_status_reply(
        &String::from_utf8_lossy(&out.stdout),
        project_path,
        resume,
        |block| {
            PROBE_CACHE
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .resolve_block(&host, &label, held_git.as_ref(), block)
        },
    )
}

/// Parse [`remote_codex_status_script`]'s whole reply: peel off the `/resume`
/// probe (appended last), resolve the git block against the held copy with
/// `resolve_git` (ADR-0261), then parse the rollout and git sections.
fn parse_codex_status_reply(
    stdout: &str,
    project_path: &str,
    resume: Option<CodexResumeProbe<'_>>,
    resolve_git: impl FnOnce(&str) -> String,
) -> RemoteStatus {
    let (combined, resume_block) = split_at_sentinel(stdout, CODEX_RESUME_SENTINEL);
    let (rollout, git_block) = split_at_sentinel(combined, GIT_SENTINEL);
    let mut status = parse_codex_status_parts(rollout, &resolve_git(git_block), project_path);
    status.resumed_session_id =
        resume.and_then(|resume| pick_remote_resumed_thread(resume_block, project_path, resume));
    status
}

/// Pick the thread an armed `/resume` switched to from the probe block that
/// [`codex_resume_probe`] printed.
fn pick_remote_resumed_thread(
    block: &str,
    project_path: &str,
    resume: CodexResumeProbe<'_>,
) -> Option<String> {
    let mut locks: Vec<(u64, &str)> = Vec::new();
    let mut written: Vec<(u64, &str)> = Vec::new();
    // (is_lock, mtime) of the marker waiting for its rollout line.
    let mut pending: Option<(bool, u64)> = None;
    for line in block.lines() {
        if let Some(mtime) = line.strip_prefix(CODEX_RESUME_LOCK_MARK) {
            pending = mtime.trim().parse().ok().map(|mtime| (true, mtime));
        } else if let Some(mtime) = line.strip_prefix(CODEX_RESUME_WRITTEN_MARK) {
            pending = mtime.trim().parse().ok().map(|mtime| (false, mtime));
        } else if !line.trim().is_empty()
            && let Some((is_lock, mtime)) = pending.take()
        {
            if is_lock { &mut locks } else { &mut written }.push((mtime, line));
        }
    }
    locks.sort_by_key(|(mtime, _)| std::cmp::Reverse(*mtime));
    written.sort_by_key(|(mtime, _)| std::cmp::Reverse(*mtime));
    muxdock_core::project_view::codex::pick_resumed_thread_from_heads(
        locks.into_iter().map(|(_, head)| head),
        written.into_iter().map(|(_, head)| head),
        project_path,
        std::time::UNIX_EPOCH + std::time::Duration::from_millis(resume.since_ms),
        resume.excluded_ids,
    )
}

/// The remote half of `/resume` detection (ADR-0233), run only while a tab's
/// gesture is armed. It lists the rollouts of threads whose Codex writer lock
/// appeared since the gesture, then the newest rollouts written since it, each
/// as a marker line with its mtime and the rollout's first line cut at 4 KiB.
/// `stat -c` is GNU: elsewhere every mtime reads 0 and nothing is listed.
fn codex_resume_probe(since_ms: u64) -> String {
    let since_secs = since_ms / 1000;
    format!(
        "echo '{CODEX_RESUME_SENTINEL}'; \
         for l in \"$CDIR\"/thread-writer-locks/*.lock; do \
           [ -f \"$l\" ] || continue; \
           mt=$(stat -c %Y \"$l\" 2>/dev/null || echo 0); \
           [ \"$mt\" -lt {since_secs} ] && continue; \
           id=${{l##*/}}; id=${{id%.lock}}; \
           case \"$id\" in ''|.*) continue;; esac; \
           r=$(ls -1 \"$CDIR\"/sessions/*/*/*/*-\"$id\".jsonl 2>/dev/null | head -1); \
           [ -n \"$r\" ] || continue; \
           echo \"{CODEX_RESUME_LOCK_MARK} $mt\"; head -c 4096 \"$r\" 2>/dev/null | head -n 1; echo; \
         done; \
         for c in $(ls -1t \"$CDIR\"/sessions/*/*/*/*.jsonl 2>/dev/null | head -40); do \
           mt=$(stat -c %Y \"$c\" 2>/dev/null || echo 0); \
           [ \"$mt\" -lt {since_secs} ] && break; \
           echo \"{CODEX_RESUME_WRITTEN_MARK} $mt\"; head -c 4096 \"$c\" 2>/dev/null | head -n 1; echo; \
         done; "
    )
}

/// Build the one-round-trip script behind [`remote_codex_status`].
///
/// Locate the rollout `f`, honouring a remote `$CODEX_HOME` override exactly as
/// the helper's `resolved_codex_dir` does:
///   1. by the resolved id (cheap exact glob) when we have one;
///   2. else (or if that misses) by the newest rollout whose first line's
///      `"cwd":"<project>"` matches — so a fresh session shows task/action from
///      the first fast tick without waiting on the helper to lock the id.
///
/// An actively-running session is the most-recently-written rollout, so
/// `ls -1t` (mtime order) + first cwd match resolves it. Then emit BOTH the head
/// and the tail (each 64 KB, sentinel-framed): the *action* (last tool call) is
/// near the end, but the *task* (the user's prompt) can be at the very start of
/// a long single-turn rollout — the head covers it.
///
/// A long turn writes megabytes of tool output after its prompt, so the latest
/// prompt is usually in neither window. A final section lists the newest prompt
/// records (both rollout shapes) via `tac | grep`, which reads back from the end
/// only as far as the latest prompt (bounded by `LAST_TASK_SCAN_CAP`). Remotes
/// without GNU `tac` emit nothing there and fall back to the head/tail windows.
///
/// Every probe here is best-effort, and `ssh` reports the last command's status.
/// The trailing `true` keeps a failed probe from reading as a failed round-trip:
/// `git rev-parse` exits 128 in a non-repo cwd, which would otherwise discard the
/// rollout output already collected. A shell syntax error or ssh transport
/// failure still exits non-zero.
fn remote_codex_status_script(
    session_id: &str,
    project_path: &str,
    not_before_ms: Option<u64>,
    resume_since_ms: Option<u64>,
    held_git: Option<&HeldBlock>,
) -> String {
    let id_resolve = if is_safe_session_id(session_id) {
        format!("f=$(ls -1t \"$CDIR\"/sessions/*/*/*/*-{session_id}.jsonl 2>/dev/null | head -1); ")
    } else {
        "f=\"\"; ".to_string()
    };
    // Fall back to a cwd scan whenever `f` is still empty and we have a project.
    // The id is sanitised; `project_path` is shell-escaped for the `case` glob.
    let cwd_resolve = codex_cwd_fallback_resolve(project_path, not_before_ms);
    format!(
        "CDIR=\"${{CODEX_HOME:-$HOME/.codex}}\"; {id_resolve}{cwd_resolve}\
         if [ -n \"$f\" ]; then head -c 65536 \"$f\" 2>/dev/null; echo; \
           echo '{CODEX_TAIL_SENTINEL}'; tail -c 65536 \"$f\" 2>/dev/null; echo; \
           echo '{CODEX_CHILDREN_SENTINEL}'; \
           pid=$(head -n 1 \"$f\" 2>/dev/null | sed -n 's/.*\"id\":\"\\([^\"]*\\)\".*/\\1/p'); \
           n=0; for c in $(ls -1t \"$CDIR\"/sessions/*/*/*/*.jsonl 2>/dev/null | head -80); do \
             [ \"$c\" = \"$f\" ] && continue; h=$(head -c 4096 \"$c\" 2>/dev/null); \
             case \"$h\" in *\"\\\"parent_thread_id\\\":\\\"$pid\\\"\"*) \
               echo '{CODEX_CHILD_SENTINEL}'; head -n 1 \"$c\" 2>/dev/null; \
               tail -c 65536 \"$c\" 2>/dev/null; echo; n=$((n+1)); \
               [ \"$n\" -ge 8 ] && break;; esac; done; \
           echo '{CODEX_NAME_SENTINEL}'; \
           [ -n \"$pid\" ] && grep \"\\\"id\\\":\\\"$pid\\\"\" \"$CDIR/session_index.jsonl\" 2>/dev/null | tail -n 1; \
           echo '{CODEX_PROMPT_SENTINEL}'; \
           tac \"$f\" 2>/dev/null | head -c {scan_cap} \
             | grep -m 8 -F -e '\"type\":\"user_message\"' -e '\"type\":\"UserMessage\"'; fi; \
         {}{}true",
        git_subcommand(project_path, held_git),
        resume_since_ms.map_or_else(String::new, codex_resume_probe),
        scan_cap = muxdock_core::project_view::codex::LAST_TASK_SCAN_CAP,
    )
}

/// The transcript a Session Connect SSH read targets (ADR-0267, spec 5.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TranscriptSpec {
    /// `$HOME/.claude/projects/<encoded project_path>/<session_id>.jsonl`.
    Claude {
        project_path: String,
        session_id: String,
    },
    /// The newest `$CODEX_HOME/sessions/*/*/*/*-<session_id>.jsonl` rollout,
    /// resolved like [`remote_codex_status`]'s exact-id lookup.
    Codex { session_id: String },
}

/// Bytes read from a remote transcript by [`remote_transcript_delta`], the SSH
/// counterpart of `muxdock_core::session_connect::Delta`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteDelta {
    /// The raw bytes from the requested offset, at most `cap` of them. They may
    /// end mid-line; the reader advances by `session_connect::complete_prefix`.
    pub bytes: Vec<u8>,
    /// The file's length when the read started. Below the requested offset it
    /// means the file was truncated or replaced.
    pub file_len: u64,
}

/// Opens the requested byte range in [`remote_transcript_delta_script`]'s
/// reply, after the file-size line.
const TRANSCRIPT_DELTA_SENTINEL: &str = "===MUXDOCK-TXDELTA===";
/// The error [`remote_transcript_delta`] gives when the transcript does not
/// exist, so a caller can tell a fresh session from a failed read.
pub const TRANSCRIPT_MISSING_ERROR: &str = "the transcript does not exist on the remote host";

/// The whole reply of [`remote_transcript_delta_script`] when the transcript
/// does not exist.
const TRANSCRIPT_DELTA_MISSING: &str = "===MUXDOCK-TXNONE===";

/// Build the one-command script behind [`remote_transcript_delta`]; `None`
/// when the session id fails [`is_safe_session_id`].
///
/// The reply is the file size (`wc -c`), the sentinel line, then at most `cap`
/// bytes from `offset` (`tail -c +N | head -c cap`), or only the missing
/// marker when there is no such transcript. An offset at or past the end gives
/// no bytes and the real size, like `session_connect::read_local_delta`.
fn remote_transcript_delta_script(
    spec: &TranscriptSpec,
    offset: u64,
    cap: usize,
) -> Option<String> {
    let resolve = match spec {
        TranscriptSpec::Claude {
            project_path,
            session_id,
        } => {
            if !is_safe_session_id(session_id) {
                return None;
            }
            let dir = sh_double_quote_escape(&muxdock_core::project_view::encode_project_path(
                project_path,
            ));
            format!("f=\"$HOME/.claude/projects/{dir}/{session_id}.jsonl\"; ")
        }
        TranscriptSpec::Codex { session_id } => {
            if !is_safe_session_id(session_id) {
                return None;
            }
            format!(
                "CDIR=\"${{CODEX_HOME:-$HOME/.codex}}\"; \
                 f=$(ls -1t \"$CDIR\"/sessions/*/*/*/*-{session_id}.jsonl 2>/dev/null | head -n 1); "
            )
        }
    };
    let start = offset.saturating_add(1);
    Some(format!(
        "{resolve}if [ -n \"$f\" ] && [ -f \"$f\" ]; then \
           wc -c < \"$f\"; echo '{TRANSCRIPT_DELTA_SENTINEL}'; \
           tail -c +{start} \"$f\" 2>/dev/null | head -c {cap}; \
         else echo '{TRANSCRIPT_DELTA_MISSING}'; fi"
    ))
}

/// Parse [`remote_transcript_delta_script`]'s reply. The bytes after the
/// sentinel line are kept raw (a transcript may hold any UTF-8, and `cap` can
/// split a character). Shell start-up noise before the size line is ignored.
fn parse_remote_transcript_delta(stdout: &[u8]) -> Result<RemoteDelta, String> {
    let sentinel = format!("{TRANSCRIPT_DELTA_SENTINEL}\n");
    let Some(at) = line_start_of(stdout, sentinel.as_bytes()) else {
        if line_start_of(stdout, format!("{TRANSCRIPT_DELTA_MISSING}\n").as_bytes()).is_some() {
            return Err(TRANSCRIPT_MISSING_ERROR.to_owned());
        }
        return Err(format!(
            "unexpected transcript reply: {:?}",
            String::from_utf8_lossy(&stdout[..stdout.len().min(120)])
        ));
    };
    let head = String::from_utf8_lossy(&stdout[..at]);
    let size_line = head
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .ok_or_else(|| "the transcript size is missing (unreadable file?)".to_owned())?;
    let file_len = size_line
        .parse::<u64>()
        .map_err(|_| format!("the transcript size is not a number: {size_line:?}"))?;
    Ok(RemoteDelta {
        bytes: stdout[at + sentinel.len()..].to_vec(),
        file_len,
    })
}

/// Offset of the first line of `haystack` that starts with `line`.
fn line_start_of(haystack: &[u8], line: &[u8]) -> Option<usize> {
    std::iter::once(0)
        .chain(
            haystack
                .iter()
                .enumerate()
                .filter(|&(_, &byte)| byte == b'\n')
                .map(|(index, _)| index + 1),
        )
        .find(|&start| haystack[start..].starts_with(line))
}

/// Read at most `cap` bytes of an SSH session's transcript from `offset`
/// (Session Connect, spec 5.2): one script through the pooled remote shell
/// ([`ssh_script_output`], ADR-0218), so a read starts no new process.
///
/// # Errors
///
/// The session id is unsafe, ssh or the script failed, the transcript does not
/// exist, or the reply is malformed.
pub fn remote_transcript_delta(
    host_arg: &str,
    port: Option<u16>,
    spec: &TranscriptSpec,
    offset: u64,
    cap: usize,
) -> Result<RemoteDelta, String> {
    let script = remote_transcript_delta_script(spec, offset, cap)
        .ok_or_else(|| "the session id is not a safe shell token".to_owned())?;
    let out = ssh_script_output(host_arg, port, &script)
        .map_err(|error| format!("ssh {host_arg}: {error}"))?;
    if !out.success() {
        return Err(format!(
            "transcript read on {host_arg} exited {:?}: {}",
            out.exit_code,
            String::from_utf8_lossy(&out.stderr)
                .chars()
                .take(200)
                .collect::<String>()
        ));
    }
    parse_remote_transcript_delta(&out.stdout)
}

/// Read one SSH OpenCode session's Agent Dock telemetry through the remote
/// helper. SQLite is intentionally queried on the owning host; no database or
/// prompt content crosses machines beyond the compact card fields.
#[must_use]
pub fn remote_opencode_status(
    host_arg: &str,
    port: Option<u16>,
    session_id: &str,
    project_path: &str,
    terminal_title: &str,
    not_before_ms: u64,
) -> RemoteStatus {
    let mut params = std::collections::BTreeMap::new();
    params.insert(
        muxdock_helper_proto::DOCK_PARAM_TOOL.to_string(),
        muxdock_helper_proto::AgentToolWire::OpenCode
            .as_param()
            .to_string(),
    );
    params.insert(
        muxdock_helper_proto::DOCK_PARAM_SKIP_SUBSCRIPTION.to_string(),
        "1".to_string(),
    );
    params.insert(
        muxdock_helper_proto::DOCK_PARAM_OPENCODE_NOT_BEFORE_MS.to_string(),
        not_before_ms.to_string(),
    );
    if !terminal_title.is_empty() {
        params.insert(
            muxdock_helper_proto::DOCK_PARAM_OPENCODE_TERMINAL_TITLE.to_string(),
            terminal_title.to_string(),
        );
    }
    let Some(stats) = remote_dock_stats(host_arg, port, project_path, session_id, "", params)
    else {
        return RemoteStatus::default();
    };
    let crate::DockStats {
        git,
        usage,
        activity,
        opencode_candidate,
        model,
        effort,
        ..
    } = stats;
    let (summary, task, action) = activity.map_or((None, None, None), |activity| {
        (activity.summary, activity.task, activity.action)
    });
    RemoteStatus {
        hint: None,
        session_id: opencode_candidate
            .as_ref()
            .map(|candidate| candidate.session_id.clone()),
        last_event_ms: opencode_candidate.map(|candidate| candidate.updated_at_ms),
        error: None,
        summary,
        task,
        action,
        ai_title: None,
        git,
        model,
        usage,
        effort,
        subagent: None,
        child_agents: None,
        resumed_session_id: None,
    }
}

/// Split a Codex reply at the git sentinel and parse both parts with
/// [`parse_codex_status_parts`]; the tests' entry point. The live tick goes
/// through [`parse_codex_status_reply`], which resolves the git block first.
#[cfg(test)]
#[must_use]
fn parse_codex_status_output(combined: &str, project_path: &str) -> RemoteStatus {
    let (rollout, git_block) = split_at_sentinel(combined, GIT_SENTINEL);
    parse_codex_status_parts(rollout, git_block, project_path)
}

/// Pure core of [`remote_codex_status`]: parse task/action from the rollout
/// `head`/`tail` and git from the git block's text.
///
/// The combined output contains rollout head/tail, child records, the latest
/// matching `session_index.jsonl` entry, the newest-first prompt records, and
/// finally the git block. The rollout section is absent before the id resolves —
/// git still parses. The **action** is the last tool call (always in the tail);
/// the **task** is the latest user prompt from the prompt block, falling back to
/// the tail and then the first prompt in the head. The name block contains the
/// current thread name.
fn parse_codex_status_parts(rollout: &str, git_block: &str, project_path: &str) -> RemoteStatus {
    use muxdock_core::project_view::codex::{
        parse_codex_first_task, parse_codex_last_action, parse_codex_last_task,
        parse_codex_usage_from_tail,
    };
    let git = parse_remote_git(git_block, project_path);
    let (rollout, name_block) = split_at_sentinel(rollout, CODEX_NAME_SENTINEL);
    let (name_block, prompt_block) = split_at_sentinel(name_block, CODEX_PROMPT_SENTINEL);
    let child_section_present = rollout.contains(CODEX_CHILDREN_SENTINEL);
    let (parent_rollout, child_block) = split_at_sentinel(rollout, CODEX_CHILDREN_SENTINEL);
    let (head, tail) = split_at_sentinel(parent_rollout, CODEX_TAIL_SENTINEL);
    let session_id = parse_codex_status_session_id(head);
    let summary = session_id.as_deref().and_then(|session_id| {
        muxdock_core::project_view::codex::parse_codex_thread_name_index(name_block, session_id)
    });
    let (task, action) = if rollout.trim().is_empty() {
        (None, None)
    } else {
        // The prompt block lists records newest-first, so its first real prompt
        // is the latest one. It is empty when the remote lacks `tac` (macOS).
        let task = parse_codex_first_task(prompt_block)
            .or_else(|| parse_codex_last_task(tail))
            .or_else(|| parse_codex_first_task(head));
        (task, parse_codex_last_action(tail))
    };
    let usage = parse_codex_usage_from_tail(tail);
    let child_agents = child_section_present.then(|| parse_remote_codex_children(child_block));
    let config = muxdock_core::project_view::codex::parse_codex_session_config_from_tail(tail)
        .or_else(|| muxdock_core::project_view::codex::parse_codex_session_config_from_tail(head));
    RemoteStatus {
        hint: None,
        session_id,
        last_event_ms: None,
        error: None,
        summary,
        task,
        action,
        ai_title: None,
        git,
        model: config.as_ref().and_then(|config| config.model.clone()),
        usage,
        effort: config.and_then(|config| config.effort),
        subagent: None,
        child_agents,
        resumed_session_id: None,
    }
}

fn parse_remote_codex_children(block: &str) -> Vec<muxdock_core::agent_dock::ChildAgentInfo> {
    let mut children: Vec<_> = block
        .split(CODEX_CHILD_SENTINEL)
        .filter_map(muxdock_core::project_view::codex::parse_codex_child_record)
        .collect();
    if !children.iter().any(|child| child.status.is_running()) {
        return Vec::new();
    }
    children.sort_by(|left, right| {
        right
            .status
            .is_running()
            .cmp(&left.status.is_running())
            .then_with(|| right.updated_at_ms.cmp(&left.updated_at_ms))
    });
    children.truncate(8);
    children
}

fn parse_codex_status_session_id(head: &str) -> Option<String> {
    head.lines()
        .find(|line| line.contains("\"session_meta\""))
        .and_then(|line| {
            muxdock_core::project_view::claude_code::extract_json_string(line, "id").or_else(|| {
                muxdock_core::project_view::claude_code::extract_json_string(line, "session_id")
            })
        })
}

/// True when `cwd` is a strict descendant of `base` on a POSIX path (the remote
/// is always POSIX). The boundary is a `/` separator, not a bare string prefix,
/// so `/git/kestrelgen/sub` is under `/git/kestrelgen` but `/git/kestrelgen` is *not*
/// under the sibling `/git/kestrel`. A trailing slash on `base` is tolerated.
fn is_path_descendant(cwd: &str, base: &str) -> bool {
    let base = base.trim_end_matches('/');
    if base.is_empty() {
        return false;
    }
    cwd.strip_prefix(base)
        .is_some_and(|rest| rest.starts_with('/') && rest.len() > 1)
}

/// Escape a string for embedding inside a double-quoted POSIX shell word.
/// `encode_project_path` yields only ASCII letters, digits and `-`, so for
/// project directories this is defense in depth against `$`, `` ` ``, `"`
/// or `\`.
fn sh_double_quote_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if matches!(ch, '\\' | '"' | '$' | '`') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// Pure resolver behind [`remote_session_status`]: pick the matching manifest
/// (by `session_id`, else newest by remote `cwd`), map its status to a hint,
/// and report its id **only when `<id>.jsonl` is present in `transcripts`**.
///
/// Withholding the id for a transcript-less manifest is the SSH analog of the
/// local fix in `reconcile_pending_recent`: Claude writes the manifest
/// `sessionId` at *boot* but creates the transcript lazily on the first
/// committed turn, so a manifest-resolved id can point at a not-yet-existing
/// transcript → `claude --resume <id>` → "No conversation found with id".
/// Reporting it would poison Recent. The hint is always returned — live status
/// is known from the manifest alone, before any turn commits — and the dock gets
/// an empty context meter so fresh sessions do not hide the context row.
#[cfg(test)]
fn resolve_remote_status(
    manifests_text: &str,
    transcripts: &std::collections::HashSet<&str>,
    tails: &std::collections::HashMap<&str, &str>,
    session_id: &str,
    project_path: &str,
) -> RemoteStatus {
    resolve_remote_status_excluding(
        manifests_text,
        transcripts,
        tails,
        session_id,
        "",
        project_path,
        &std::collections::HashSet::new(),
    )
}

/// Test-facing compatibility wrapper for the pre-PID fallback behavior.
#[cfg(test)]
fn resolve_remote_status_excluding(
    manifests_text: &str,
    transcripts: &std::collections::HashSet<&str>,
    tails: &std::collections::HashMap<&str, &str>,
    session_id: &str,
    banner_id: &str,
    project_path: &str,
    claimed_by_siblings: &std::collections::HashSet<&str>,
) -> RemoteStatus {
    resolve_remote_status_excluding_with_pid(
        manifests_text,
        transcripts,
        tails,
        RemoteClaudeIdentity {
            remote_pid: None,
            session_id,
            banner_id,
        },
        project_path,
        claimed_by_siblings,
        None,
    )
}

/// Production resolver with optional PID binding and sibling disambiguation:
/// `claimed_by_siblings`
/// holds the remote session ids that *other* local SSH sessions have already
/// resolved, and they are removed from the cwd/descendant fallback pool.
///
/// Two muxdock sessions launched in the **same remote folder** both match the
/// manifest by `cwd` (a fresh SSH launch has no id of its own), so the bare
/// "newest manifest at this cwd" rule hands them both the *same* manifest —
/// typically the busy one — and an idle card falsely reads Running. Excluding a
/// sibling's claimed id forces this session onto a different manifest (its own,
/// or none). The exact session-id match is **not** filtered: a session always
/// matches its own id, even if a sibling happens to list it.
///
/// `banner_id` is Claude's own printed session id for the live PTY process (the
/// banner scrape), distinct from the pinned/cached `session_id`. It is tried
/// **first** and wins whenever it names a live manifest — it reflects the
/// session actually running now, even after the launch/resumed id rotated. Only
/// when it names no manifest (the `/clear` case: the old id keeps a transcript
/// but the process rewrote its manifest to a new id) does the cached
/// `session_id` take over. Without this, a stale pinned id whose tiny *stub*
/// transcript still exists on disk would keep the exact match locked onto a
/// dead idle manifest forever (the nova kestrelgen bug).
///
/// `configured_model` is the `model` the remote `~/.claude/settings.json`
/// names. It stands in for the model, and sets the context window, only while
/// the matched session has no transcript, i.e. before its first prompt
/// (ADR-0285).
fn resolve_remote_status_excluding_with_pid(
    manifests_text: &str,
    transcripts: &std::collections::HashSet<&str>,
    tails: &std::collections::HashMap<&str, &str>,
    identity: RemoteClaudeIdentity<'_>,
    project_path: &str,
    claimed_by_siblings: &std::collections::HashSet<&str>,
    configured_model: Option<&str>,
) -> RemoteStatus {
    let manifests: Vec<_> = manifests_text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .filter_map(muxdock_core::project_view::claude_code::parse_session_manifest)
        .collect();

    // 1. Exact remote-PID match when we captured one, else 2. exact session-id
    //    match when we have an id, else 3. newest manifest at the project cwd,
    //    else 4. newest manifest in a *descendant* of the project cwd. The
    //    descendant case covers a session running in a git
    //    worktree under the project (`<project>/.claude/worktrees/<name>`): its
    //    manifest cwd is a subdir and its sessionId has typically rotated away
    //    from our launch id. Without the descendant fallback the card decays to
    //    Idle while the worktree session is busy.
    //
    // The cwd/descendant fallback (but not the exact-id match) skips manifests
    // a sibling session has already claimed by id, so two sessions in one folder
    // resolve to distinct manifests instead of both grabbing the newest.
    let newest_where = |pred: &dyn Fn(&str) -> bool| {
        manifests
            .iter()
            .filter(|m| !claimed_by_siblings.contains(m.session_id.as_str()))
            .filter(|m| pred(&m.cwd))
            .max_by_key(|m| m.updated_at_ms)
    };
    // Exact match on a candidate session id, choosing the most-recently-updated
    // manifest when duplicates exist (resuming a session whose original process
    // is still alive leaves two same-id manifests — stale original + live
    // resume — and the live one is the newer). Never filtered by
    // `claimed_by_siblings`: a session always owns its own id (see fn docs).
    let exact = |id: &str| {
        (!id.is_empty())
            .then(|| {
                manifests
                    .iter()
                    .filter(|m| m.session_id == id)
                    .max_by_key(|m| m.updated_at_ms)
            })
            .flatten()
    };
    // A known PID identifies this exact remote process. If its manifest has not
    // appeared yet, return no status and wait for the next tick: falling through
    // to banner/id/cwd here can bind the card to a sibling during startup.
    let matched = identity.remote_pid.map_or_else(
        || {
            // Banner id first (the live process's own id — follows a rotated
            // launch id), then the pinned/cached id (covers `/clear`, whose old
            // id has a transcript but no live manifest), then cwd / descendant.
            exact(identity.banner_id)
                .or_else(|| exact(identity.session_id))
                .or_else(|| {
                    (!project_path.is_empty())
                        .then(|| newest_where(&|cwd| cwd == project_path))
                        .flatten()
                })
                .or_else(|| {
                    (!project_path.is_empty())
                        .then(|| newest_where(&|cwd| is_path_descendant(cwd, project_path)))
                        .flatten()
                })
        },
        |pid| {
            (pid != 0)
                .then(|| {
                    manifests
                        .iter()
                        .filter(|m| m.pid == pid)
                        .max_by_key(|m| m.updated_at_ms)
                })
                .flatten()
        },
    );

    let Some(m) = matched else {
        return RemoteStatus::default();
    };
    let resumable = transcripts.contains(format!("{}.jsonl", m.session_id).as_str());
    // Error comes from the matched session's transcript tail (the manifest
    // reverts to `idle` on an error). Looked up regardless of `resumable`:
    // `resumable` only gates the *reported* id; a transcript-less manifest just
    // has no tail here → no error. The tail may be absent if this session isn't
    // among the newest `TAIL_FILES` shipped — then error stays `None` (no false
    // positive; worst case Error shows a tick late).
    // task/action are derived from the same matched tail (SSH's analog of the
    // local transcript-derived `AgentActivity`); `None` if the tail wasn't
    // shipped this tick.
    let tail = tails
        .get(format!("{}.jsonl", m.session_id).as_str())
        .copied();
    let error = tail
        .and_then(|t| muxdock_core::project_view::claude_code::parse_transcript_status(t).error);
    let task = tail.and_then(muxdock_core::project_view::claude_code::parse_last_human_message);
    let action = tail.and_then(muxdock_core::project_view::claude_code::parse_last_action);
    let ai_title = tail.and_then(muxdock_core::project_view::claude_code::parse_session_title);
    let model = tail
        .and_then(muxdock_core::project_view::claude_code::parse_model_from_tail)
        .or_else(|| {
            (!resumable)
                .then(|| configured_model.map(str::to_owned))
                .flatten()
        });
    let usage = model
        .as_deref()
        .and_then(|m| {
            tail.and_then(|t| muxdock_core::project_view::claude_code::parse_usage_from_tail(t, m))
        })
        .or_else(|| {
            (!resumable).then_some(muxdock_core::agent_dock::SessionUsage {
                used_tokens: 0,
                limit_tokens: muxdock_core::project_view::claude_code::model_context_limit(
                    model.as_deref().unwrap_or(""),
                ),
            })
        });
    let subagent = tail.and_then(muxdock_core::project_view::claude_code::parse_last_subagent);
    let child_agents = tail.map(muxdock_core::project_view::claude_code::parse_claude_child_agents);
    RemoteStatus {
        hint: m.status_hint(),
        session_id: resumable.then(|| m.session_id.clone()),
        last_event_ms: None,
        error,
        summary: (!m.name.is_empty()).then(|| m.name.clone()),
        task,
        action,
        ai_title,
        // Git and effort are attached by `remote_session_status` after this
        // resolver returns (it owns those blocks); the resolver only sees
        // manifests/tails.
        git: None,
        model,
        usage,
        effort: None,
        subagent,
        child_agents,
        resumed_session_id: None,
    }
}

fn push_group(
    groups: &mut Vec<ToolGroupState>,
    tool: AgentTool,
    res: Result<Vec<SessionMeta>, RemoteError>,
) {
    match res {
        Ok(metas) if !metas.is_empty() => {
            let sessions = metas
                .into_iter()
                .map(|m| muxdock_core::project_view::SessionEntry {
                    id: m.id,
                    tool: agent_tool_from_wire(m.tool),
                    title: m.title,
                    started_at: ms_to_system_time(m.started_at_ms),
                    updated_at: ms_to_system_time(m.updated_at_ms),
                    size_bytes: m.size_bytes,
                })
                .collect();
            groups.push(ToolGroupState {
                tool,
                expanded: true,
                sessions,
                show_all: false,
            });
        }
        Ok(_) => {}
        Err(e) => eprintln!("[muxdock] remote {tool:?}: {e}"),
    }
}

fn agent_tool_from_wire(w: AgentToolWire) -> AgentTool {
    match w {
        AgentToolWire::ClaudeCode => AgentTool::ClaudeCode,
        AgentToolWire::Codex => AgentTool::Codex,
        AgentToolWire::OpenCode => AgentTool::OpenCode,
    }
}

fn ms_to_system_time(ms: u64) -> std::time::SystemTime {
    std::time::UNIX_EPOCH + std::time::Duration::from_millis(ms)
}

/// One SSH round trip: the host's arch, the sha of this build's helper there,
/// and the same-protocol helpers it has (ADR-0240).
fn inspect_remote(host_arg: &str, port: Option<u16>) -> Result<Inspection, BootstrapError> {
    let output = muxdock_platform::output_with_deadline(
        ssh_command(
            host_arg,
            port,
            &inspect_command(&helper_install_tag(), PROTOCOL_VERSION),
        ),
        probe_timeout(),
    )
    .map_err(|e| BootstrapError::ProbeFailed(e.to_string()))?;
    if !output.status.success() {
        return Err(BootstrapError::ProbeFailed(format!(
            "ssh exit {:?}: {}",
            output.status.code(),
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    parse_inspect_output(&String::from_utf8_lossy(&output.stdout))
}

/// Upload this build's helper for `arch`, resuming any partial upload a
/// dropped connection left on the host (ADR-0240).
fn install_helper(
    host_arg: &str,
    port: Option<u16>,
    arch: RemoteArch,
) -> std::io::Result<UploadOutcome> {
    let gz = helper_bytes_for(arch);
    let script = install_command(
        &helper_install_tag(),
        gz.len(),
        &sha256_hex(gz),
        &decompressed_sha256(gz)?,
    );
    upload_helper(ssh_command(host_arg, port, &script), gz, INSTALL_DEADLINE)
}

fn spawn_helper(host_arg: &str, port: Option<u16>, tag: &str) -> Result<RemoteClient, RemoteError> {
    remote_io_for_scope(
        !crate::app_isolation_policy::current().live_sessions(),
        || {
            let cmd = ssh_command(host_arg, port, &exec_command(tag));
            let mut client = RemoteClient::from_command(cmd)?;
            client.set_call_timeout(probe_timeout());
            Ok(client)
        },
    )
    .map_err(RemoteError::Io)?
}

/// Public wrapper so the ingest executor can open a one-off helper channel
/// for file uploads, without duplicating the SSH command construction.
///
/// # Errors
/// Returns `RemoteError::Spawn` if the helper child fails to start.
pub fn spawn_helper_pub(host_arg: &str, port: Option<u16>) -> Result<RemoteClient, RemoteError> {
    spawn_helper(host_arg, port, &helper_tag_for(host_arg, port))
}

/// The muxdock version string sent in the helper handshake.
#[must_use]
pub fn helper_version() -> &'static str {
    HELPER_VERSION
}

fn ssh_command(host_arg: &str, port: Option<u16>, remote_command: &str) -> Command {
    let mut cmd = Command::new(system_ssh_path());
    cmd.arg("-o")
        .arg("BatchMode=yes")
        .arg("-o")
        .arg("ConnectTimeout=10")
        .arg("-o")
        .arg("ServerAliveInterval=30")
        .arg("-o")
        .arg("ServerAliveCountMax=3");
    cmd.args(muxdock_platform::ssh::connection_sharing_args());
    if let Some(p) = port {
        cmd.arg("-p").arg(p.to_string());
    }
    // End OpenSSH option parsing before the user/config-derived destination.
    cmd.arg("--").arg(host_arg).arg(remote_command);
    cmd
}

/// Run a shell `script` on the remote over ssh and capture its output. Shared
/// by the raw-ssh dock queries (the status/model/task/git fast tick, the Codex
/// tick, file search, prompt history).
///
/// The script runs in a pooled persistent shell for the host (ADR-0218), so a
/// fast tick no longer starts an `ssh.exe` and a `conhost.exe` and pays a full
/// SSH handshake every few seconds per pane. The one-shot `ssh host script`
/// remains for hosts whose shell cannot be kept open and for overflow when the
/// host's pooled shells are all busy.
fn ssh_script_output(
    host_arg: &str,
    port: Option<u16>,
    script: &str,
) -> std::io::Result<muxdock_platform::remote_shell::ShellOutput> {
    use muxdock_platform::remote_shell::{PERSISTENT_SHELL_COMMAND, PooledRun, run_pooled};

    remote_io_for_scope(
        !crate::app_isolation_policy::current().live_sessions(),
        || {
            let key = format!("{host_arg}#{}", port.map_or(0, u32::from));
            let spawn = || ssh_command(host_arg, port, PERSISTENT_SHELL_COMMAND);
            match run_pooled(&key, spawn, script, probe_timeout()) {
                PooledRun::Done(output) => Ok(output),
                PooledRun::Failed(error) => {
                    remote_log!(
                        "[muxdock] {} persistent shell host={host_arg} failed: {error}",
                        log_ts()
                    );
                    Err(error)
                }
                PooledRun::Fallback => ssh_script_output_once(host_arg, port, script),
            }
        },
    )?
}

/// One `ssh host script` round-trip, the pre-ADR-0218 path.
fn ssh_script_output_once(
    host_arg: &str,
    port: Option<u16>,
    script: &str,
) -> std::io::Result<muxdock_platform::remote_shell::ShellOutput> {
    let out = muxdock_platform::output_with_deadline(
        ssh_command(host_arg, port, script),
        probe_timeout(),
    )?;
    Ok(muxdock_platform::remote_shell::ShellOutput {
        exit_code: out.status.code(),
        stdout: out.stdout,
        stderr: out.stderr,
    })
}

/// Keep command lookup, cache/bootstrap work, spawning and native-history I/O
/// behind one lazy scope boundary. The caller supplies its normal error shape.
fn remote_io_for_scope<T>(isolated: bool, operation: impl FnOnce() -> T) -> std::io::Result<T> {
    if isolated {
        Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "remote I/O is unavailable in isolated GUI mode",
        ))
    } else {
        Ok(operation())
    }
}

/// Wall-clock `HH:MM:SS.mmm` for diagnostic log prefixes.
#[must_use]
pub fn log_ts() -> String {
    chrono::Local::now().format("%H:%M:%S%.3f").to_string()
}

/// Whether verbose remote (SSH dock-stats / status) diagnostics are enabled.
/// Off by default; set `MUXDOCK_LOG=remote` (or `MUXDOCK_LOG=1`/`all`) to turn
/// the `[muxdock] … remote_dock_stats / bootstrap_remote / …` traces back on
/// without a rebuild. The pre-rename `DOYEN_LOG` is also accepted. Checked once
/// and cached.
#[must_use]
pub fn remote_log_enabled() -> bool {
    static ENABLED: LazyLock<bool> = LazyLock::new(|| {
        env_var_compat("MUXDOCK_LOG", "DOYEN_LOG").is_some_and(|v| {
            v.split([',', ' '])
                .any(|t| matches!(t.trim(), "remote" | "all" | "1"))
        })
    });
    *ENABLED
}

fn env_var_compat(name: &str, legacy_name: &str) -> Option<String> {
    std::env::var(name)
        .ok()
        .or_else(|| std::env::var(legacy_name).ok())
}

/// `eprintln!`-style logging gated on [`remote_log_enabled`]. Silent unless
/// `MUXDOCK_LOG` opts in. Use for the per-call remote diagnostics.
macro_rules! remote_log {
    ($($arg:tt)*) => {
        if $crate::config::remote_log_enabled() {
            eprintln!($($arg)*);
        }
    };
}
pub(crate) use remote_log;

pub fn epoch_ms() -> i64 {
    use std::time::SystemTime;
    let dur = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    i64::try_from(dur.as_millis()).unwrap_or(i64::MAX)
}

pub fn disconnect_hint_for_profile(profile: &Profile) -> Option<String> {
    match &profile.target {
        Target::Ssh(target) => Some(format!(
            "[muxdock] SSH connection to {} closed. Reopen this profile to reconnect.",
            target.host
        )),
        Target::Local(_) | Target::Wsl(_) | Target::Container(_) => None,
    }
}

pub fn disconnect_hint_for_project(project: &Project) -> Option<String> {
    match &project.target {
        ProjectTarget::Ssh {
            host,
            user,
            port: _,
        } => {
            let host = if user.trim().is_empty() {
                host.clone()
            } else {
                format!("{user}@{host}")
            };
            Some(format!(
                "[muxdock] SSH connection to {host} closed. Reopen this session to reconnect."
            ))
        }
        ProjectTarget::Local | ProjectTarget::Wsl { .. } => None,
    }
}

pub fn load_shutdown_timeout_ms() -> u64 {
    let Some(cfg_dir) = config_dir() else {
        return 2000;
    };
    let config_path = cfg_dir.join("config.toml");
    let Ok(content) = std::fs::read_to_string(&config_path) else {
        return 2000;
    };
    let Ok(table) = content.parse::<toml::Table>() else {
        return 2000;
    };
    table
        .get("shutdown")
        .and_then(|v| v.as_table())
        .and_then(|t| t.get("timeout_ms"))
        .and_then(toml::Value::as_integer)
        .and_then(|ms| u64::try_from(ms).ok())
        .unwrap_or(2000)
}

/// Parse `[remote] probe_timeout_secs` from a config.toml string. Default 20,
/// clamped to 5..=120 (a too-short timeout kills healthy slow calls; a too-long
/// one defeats the purpose). Pure — unit-tested. Returns whole seconds.
#[must_use]
pub fn parse_probe_timeout_secs(content: &str) -> u64 {
    content
        .parse::<toml::Table>()
        .ok()
        .as_ref()
        .and_then(|t| t.get("remote"))
        .and_then(toml::Value::as_table)
        .and_then(|t| t.get("probe_timeout_secs"))
        .and_then(toml::Value::as_integer)
        .and_then(|n| u64::try_from(n).ok())
        .unwrap_or(20)
        .clamp(5, 120)
}

/// Per-probe SSH deadline. A wedged remote (transport alive, command/helper
/// producing no output) cannot strand a probe read longer than this — the
/// watchdog kills the ssh child, EOF-ing the read.
#[must_use]
pub fn load_remote_probe_timeout() -> std::time::Duration {
    let secs = config_dir()
        .and_then(|d| std::fs::read_to_string(d.join("config.toml")).ok())
        .map_or(20, |c| parse_probe_timeout_secs(&c));
    std::time::Duration::from_secs(secs)
}

/// Cached probe timeout (config is static for the process lifetime). Mirrors
/// `remote_log_enabled`'s `LazyLock`.
#[must_use]
pub fn probe_timeout() -> std::time::Duration {
    static T: LazyLock<std::time::Duration> = LazyLock::new(load_remote_probe_timeout);
    *T
}

pub fn load_terminal_scrollback_rows() -> usize {
    let Some(cfg_dir) = config_dir() else {
        return DEFAULT_SCROLLBACK_ROWS;
    };
    let config_path = cfg_dir.join("config.toml");
    let Ok(content) = std::fs::read_to_string(&config_path) else {
        return DEFAULT_SCROLLBACK_ROWS;
    };
    parse_terminal_scrollback_rows(&content)
}

fn parse_terminal_scrollback_rows(content: &str) -> usize {
    let Ok(table) = content.parse::<toml::Table>() else {
        return DEFAULT_SCROLLBACK_ROWS;
    };
    table
        .get("terminal")
        .and_then(|v| v.as_table())
        .and_then(|t| t.get("scrollback_rows"))
        .and_then(toml::Value::as_integer)
        .and_then(|rows| usize::try_from(rows).ok())
        .map_or(DEFAULT_SCROLLBACK_ROWS, |rows| {
            rows.min(MAX_SCROLLBACK_ROWS)
        })
}

/// Whether Claude Code sessions should use its native fullscreen
/// (alternate-screen) renderer. Default `false`: muxdock launches Claude with
/// the classic renderer (`CLAUDE_CODE_DISABLE_ALTERNATE_SCREEN=1`) so its
/// transcript stays in terminal scrollback and is scrollable/copyable. Set
/// `[claude] fullscreen = true` to keep Claude's fullscreen rendering (at the
/// cost of that copyable scrollback). See ADR-0015.
pub fn load_claude_fullscreen() -> bool {
    let Some(cfg_dir) = config_dir() else {
        return false;
    };
    let config_path = cfg_dir.join("config.toml");
    let Ok(content) = std::fs::read_to_string(&config_path) else {
        return false;
    };
    parse_claude_fullscreen(&content)
}

fn parse_claude_fullscreen(content: &str) -> bool {
    let Ok(table) = content.parse::<toml::Table>() else {
        return false;
    };
    table
        .get("claude")
        .and_then(|v| v.as_table())
        .and_then(|t| t.get("fullscreen"))
        .and_then(toml::Value::as_bool)
        .unwrap_or(false)
}

/// Whether project-based Codex sessions should use its native fullscreen
/// (alternate-screen) renderer. Default `false`: muxdock adds
/// `--no-alt-screen` so the transcript remains in copyable terminal
/// scrollback. Set `[codex] fullscreen = true` for faster, flicker-free tab
/// switching at the cost of persistent terminal scrollback. See ADR-0022.
pub fn load_codex_fullscreen() -> bool {
    let Some(cfg_dir) = config_dir() else {
        return false;
    };
    let config_path = cfg_dir.join("config.toml");
    let Ok(content) = std::fs::read_to_string(&config_path) else {
        return false;
    };
    parse_codex_fullscreen(&content)
}

fn parse_codex_fullscreen(content: &str) -> bool {
    let Ok(table) = content.parse::<toml::Table>() else {
        return false;
    };
    table
        .get("codex")
        .and_then(|v| v.as_table())
        .and_then(|t| t.get("fullscreen"))
        .and_then(toml::Value::as_bool)
        .unwrap_or(false)
}

/// Whether an agent (Claude/Codex/OpenCode) pane stays open when its child
/// exits — crash, SSH disconnect, or a failed Codex self-upgrade — instead of
/// the tab being auto-closed. Default `true`: the pane is held with a footer
/// and Enter relaunches it in place. Set `[ui] keep_agent_pane_on_exit = false`
/// to restore the old auto-close behavior. Plain shells always close on exit.
pub fn load_keep_agent_pane_on_exit() -> bool {
    let Some(cfg_dir) = config_dir() else {
        return true;
    };
    let config_path = cfg_dir.join("config.toml");
    let Ok(content) = std::fs::read_to_string(&config_path) else {
        return true;
    };
    parse_keep_agent_pane_on_exit(&content)
}

fn parse_keep_agent_pane_on_exit(content: &str) -> bool {
    let Ok(table) = content.parse::<toml::Table>() else {
        return true;
    };
    table
        .get("ui")
        .and_then(|v| v.as_table())
        .and_then(|t| t.get("keep_agent_pane_on_exit"))
        .and_then(toml::Value::as_bool)
        .unwrap_or(true)
}

/// wgpu surface present mode from `[ui] present_mode`, or `None` when unset
/// (the caller picks the stable `vsync` default). The string is passed
/// through to `ICED_PRESENT_MODE` (iced_wgpu maps `vsync` | `no_vsync` |
/// `immediate` | `fifo` | `fifo_relaxed` | `mailbox`; unknown → its own
/// AutoVsync default). NOTE `mailbox` is unsupported on the GL backend and
/// will panic at surface configure, so don't set it on AMD/Windows.
pub fn load_present_mode() -> Option<String> {
    let content = config_dir()
        .map(|d| d.join("config.toml"))
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default();
    parse_present_mode(&content)
}

fn parse_present_mode(content: &str) -> Option<String> {
    content
        .parse::<toml::Table>()
        .ok()?
        .get("ui")
        .and_then(toml::Value::as_table)
        .and_then(|u| u.get("present_mode"))
        .and_then(toml::Value::as_str)
        .map(str::to_owned)
}

/// All Claude user prompts for a remote project, oldest→newest, via one raw
/// `ssh "cat <enc dir>/*.jsonl tails"` round-trip. No helper, no protocol bump.
///
/// Called from `crate::prompt_history::collect_prompt_history`.
#[must_use]
pub fn remote_claude_prompts(
    host_arg: &str,
    port: Option<u16>,
    project_path: &str,
) -> Vec<muxdock_core::command_palette::PromptEntry> {
    remote_claude_prompts_with_policy(
        host_arg,
        port,
        project_path,
        muxdock_core::command_palette::SlashCommandPolicy::Exclude,
    )
}

#[must_use]
pub fn remote_claude_prompts_with_policy(
    host_arg: &str,
    port: Option<u16>,
    project_path: &str,
    slash_policy: muxdock_core::command_palette::SlashCommandPolicy,
) -> Vec<muxdock_core::command_palette::PromptEntry> {
    // The complete per-project history lives in `~/.claude/history.jsonl`, one
    // `{"display":…,"project":…}` object per line. `grep -F` the project's lines
    // (full-file coverage, tiny transfer, and no oauth tokens cross the wire —
    // unlike `cat`-ing `~/.claude.json`). The file is oldest→newest and grep
    // preserves that order, so no reverse is needed.
    //
    // SECURITY: project_path goes into a remote grep pattern — shell-escape it
    // (double-quote escape, matching the other remote readers).
    let pat = sh_double_quote_escape(&format!("\"project\":\"{project_path}\""));
    let script = format!(r#"grep -F -- "{pat}" "$HOME/.claude/history.jsonl" 2>/dev/null"#);
    let Ok(out) = ssh_script_output(host_arg, port, &script) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&out.stdout);
    muxdock_core::project_view::claude_code::parse_history_prompts_with_policy(
        &text,
        project_path,
        slash_policy,
    )
}

/// All Codex user prompts for a remote project, oldest→newest, via one raw
/// `ssh` round-trip. Scans the newest 40 rollouts whose first-line `"cwd"`
/// matches `project_path`, emitting each as a sentinel-framed tail. Mirrors
/// `remote_codex_status`'s cwd-scan but collects ALL matching rollouts instead
/// of stopping at the first. No helper, no protocol bump.
///
/// Called from `crate::prompt_history::collect_prompt_history`.
#[must_use]
pub fn remote_codex_prompts(
    host_arg: &str,
    port: Option<u16>,
    project_path: &str,
) -> Vec<muxdock_core::command_palette::PromptEntry> {
    remote_codex_prompts_with_policy(
        host_arg,
        port,
        project_path,
        muxdock_core::command_palette::SlashCommandPolicy::Exclude,
    )
}

#[must_use]
pub fn remote_codex_prompts_with_policy(
    host_arg: &str,
    port: Option<u16>,
    project_path: &str,
    slash_policy: muxdock_core::command_palette::SlashCommandPolicy,
) -> Vec<muxdock_core::command_palette::PromptEntry> {
    // SECURITY: project_path goes into a remote shell `case` pattern — must be
    // shell-escaped. Use the same double-quote escape that remote_codex_status uses.
    let proj = sh_double_quote_escape(project_path);
    let sent = TXFILE_SENTINEL_PREFIX;
    // Scan up to 40 newest rollouts (same bound as remote_codex_status's cwd scan),
    // emit a sentinel-framed tail for EVERY rollout whose cwd matches.
    // For each cwd-matching rollout, emit ONLY its prompt lines, in both the
    // legacy `user_message` and current `UserMessage` shapes (whole
    // file, via grep) — full coverage with a tiny transfer, instead of a 64 KB
    // tail that drops earlier prompts.
    let script = format!(
        r#"CDIR="${{CODEX_HOME:-$HOME/.codex}}"; \
for c in $(ls -1t "$CDIR"/sessions/*/*/*/*.jsonl 2>/dev/null | head -40); do \
  case "$(head -c 4096 "$c" 2>/dev/null)" in \
    *"\"cwd\":\"{proj}\""*) \
      printf '{sent}%s===\n' "$(basename "$c")"; grep -h -F -e '"type":"user_message"' -e '"type":"UserMessage"' "$c" 2>/dev/null; printf '\n';; \
  esac; \
done"#,
    );
    let Ok(out) = ssh_script_output(host_arg, port, &script) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&out.stdout);
    parse_remote_codex_prompt_frames(&text, slash_policy)
}

fn parse_remote_codex_prompt_frames(
    text: &str,
    slash_policy: muxdock_core::command_palette::SlashCommandPolicy,
) -> Vec<muxdock_core::command_palette::PromptEntry> {
    // The script emits files newest→oldest via `ls -1t`; reverse to get
    // oldest→newest so `dedup_and_cap` can keep the newest `PROMPT_CAP` entries.
    let mut prompts = Vec::new();
    for (name, tail) in parse_tails_block_ordered(text).into_iter().rev() {
        // The sentinel header is the rollout basename; its uuid tail is the
        // session id, so tag each prompt with the session it belongs to.
        let sid = muxdock_core::project_view::codex::codex_rollout_id(name);
        let mut these =
            muxdock_core::project_view::codex::parse_user_prompts_with_policy(tail, slash_policy);
        for p in &mut these {
            p.session_id.clone_from(&sid);
        }
        prompts.extend(these);
    }
    prompts
}

#[cfg(test)]
#[path = "config_isolation_tests.rs"]
mod isolation_tests;

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use muxdock_theme::ThemeAppearance;
    use std::collections::HashSet;

    /// Live parity check for ADR-0218: the Claude status probe answers the same
    /// through the pooled shell as through a one-shot `ssh`.
    /// `MUXDOCK_TEST_SSH_HOST=user@host MUXDOCK_TEST_SSH_PROJECT=/remote/repo
    /// cargo test -p muxdock pooled_probe_matches -- --ignored`.
    #[test]
    #[ignore = "needs MUXDOCK_TEST_SSH_HOST/MUXDOCK_TEST_SSH_PROJECT and ssh access"]
    fn pooled_probe_matches_one_shot_ssh() {
        let (Ok(host), Ok(project)) = (
            std::env::var("MUXDOCK_TEST_SSH_HOST"),
            std::env::var("MUXDOCK_TEST_SSH_PROJECT"),
        ) else {
            eprintln!("skipped: MUXDOCK_TEST_SSH_HOST/PROJECT are not set");
            return;
        };
        // Only the git block: manifests and transcript tails of a live
        // session may change between the two reads.
        let git_block = |stdout: &[u8]| {
            let text = String::from_utf8_lossy(stdout).into_owned();
            let (pre_settings, _) = split_at_sentinel(&text, SETTINGS_SENTINEL);
            let (_, git) = split_at_sentinel(pre_settings, GIT_SENTINEL);
            git.to_owned()
        };
        let script = remote_claude_probe_command(None, "", "", &project, &ProbeHeld::default());
        let pooled = ssh_script_output(&host, None, &script).unwrap();
        let pooled_again = ssh_script_output(&host, None, &script).unwrap();
        let once = ssh_script_output_once(&host, None, &script).unwrap();
        assert!(pooled.success() && pooled_again.success() && once.success());
        assert!(!git_block(&once.stdout).trim().is_empty());
        assert_eq!(git_block(&pooled.stdout), git_block(&once.stdout));
        assert_eq!(git_block(&pooled_again.stdout), git_block(&once.stdout));
        let codex = remote_codex_status_script("", &project, None, None, None);
        let pooled = ssh_script_output(&host, None, &codex).unwrap();
        let once = ssh_script_output_once(&host, None, &codex).unwrap();
        assert_eq!(pooled.exit_code, once.exit_code);
    }

    #[test]
    fn font_defaults_follow_the_current_platform() {
        let defaults = platform_font_defaults();
        assert_eq!(
            defaults.family,
            muxdock_platform::platform_ui_hints().default_terminal_font_family
        );
        assert!((defaults.size_pt - 14.0).abs() < f32::EPSILON);
    }

    #[test]
    fn light_plus_builtin_resolves_to_a_light_palette() {
        let light = builtin_theme("light_plus");
        assert_eq!(light.appearance, ThemeAppearance::Light);
        assert!(light.bg_base.r > light.text_primary.r);
        assert_eq!(builtin_theme("dark_plus").appearance, ThemeAppearance::Dark);
    }

    #[test]
    fn expanded_builtin_catalog_resolves_every_public_id() {
        for id in [
            "slate",
            "paper",
            "dark_plus",
            "light_plus",
            "one_dark",
            "dracula",
            "nord",
            "solarized_dark",
            "solarized_light",
            "gruvbox_dark",
            "monokai",
        ] {
            let theme = builtin_theme(id);
            let contrast = (theme.text_primary.r - theme.bg_base.r).abs()
                + (theme.text_primary.g - theme.bg_base.g).abs()
                + (theme.text_primary.b - theme.bg_base.b).abs();
            assert!(contrast > 0.2, "{id} needs legible foreground contrast");
        }
        assert_eq!(
            builtin_theme("solarized_light").appearance,
            ThemeAppearance::Light
        );
    }

    #[test]
    fn ssh_command_terminates_options_before_destination() {
        let cmd = ssh_command("-oProxyCommand=not-a-real-command", Some(2222), "true");
        let args: Vec<_> = cmd
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let destination = args
            .iter()
            .position(|arg| arg == "-oProxyCommand=not-a-real-command")
            .unwrap();
        assert_eq!(
            args.get(destination.saturating_sub(1)).map(String::as_str),
            Some("--")
        );
    }

    #[test]
    fn present_mode_absent_is_none() {
        assert_eq!(parse_present_mode(""), None);
        assert_eq!(parse_present_mode("[ui]\nzoom_level = 2\n"), None);
        assert_eq!(parse_present_mode("[claude]\nfullscreen = true\n"), None);
    }

    #[test]
    fn present_mode_parsed_from_ui_table() {
        assert_eq!(
            parse_present_mode("[ui]\npresent_mode = \"immediate\"\n").as_deref(),
            Some("immediate")
        );
        assert_eq!(
            parse_present_mode("[ui]\npresent_mode = \"vsync\"\n").as_deref(),
            Some("vsync")
        );
    }

    #[test]
    fn present_mode_malformed_toml_is_none() {
        assert_eq!(parse_present_mode("[ui\npresent_mode = "), None);
    }

    fn manifest(id: &str, cwd: &str, status: &str, updated: u64) -> String {
        format!(
            "{{\"sessionId\":\"{id}\",\"cwd\":\"{cwd}\",\"status\":\"{status}\",\"updatedAt\":{updated}}}"
        )
    }

    fn manifest_with_pid(pid: u32, id: &str, cwd: &str, status: &str, updated: u64) -> String {
        format!(
            "{{\"pid\":{pid},\"sessionId\":\"{id}\",\"cwd\":\"{cwd}\",\"status\":\"{status}\",\"updatedAt\":{updated}}}"
        )
    }

    /// Empty tails map — for the status/id tests that don't exercise errors.
    fn no_tails() -> std::collections::HashMap<&'static str, &'static str> {
        std::collections::HashMap::new()
    }

    /// Build a tails map (basename → transcript tail) for the error tests.
    fn tails<'a>(entries: &[(&'a str, &'a str)]) -> std::collections::HashMap<&'a str, &'a str> {
        entries.iter().copied().collect()
    }

    #[test]
    fn remote_status_withholds_id_until_transcript_exists() {
        use muxdock_core::agent_dock::StatusHint;
        let text = manifest("sess-1", "/home/d/plan", "busy", 100);
        // No transcript on disk yet (boot-only manifest): hint still flows, but
        // the id is withheld so it can't poison Recent / `claude --resume`.
        let none: HashSet<&str> = HashSet::new();
        let r = resolve_remote_status(&text, &none, &no_tails(), "", "/home/d/plan");
        assert_eq!(r.hint, Some(StatusHint::Running));
        assert_eq!(r.session_id, None, "id must be withheld with no transcript");

        // Once `<id>.jsonl` exists, the id is reported (resumable).
        let present: HashSet<&str> = std::iter::once("sess-1.jsonl").collect();
        let r = resolve_remote_status(&text, &present, &no_tails(), "", "/home/d/plan");
        assert_eq!(r.hint, Some(StatusHint::Running));
        assert_eq!(r.session_id.as_deref(), Some("sess-1"));
    }

    #[test]
    fn remote_status_id_match_also_gated_on_transcript() {
        // Even an exact session-id match is gated: a recorded id whose remote
        // transcript was deleted stops being reported.
        let text = manifest("sess-9", "/home/d/plan", "idle", 5);
        let none: HashSet<&str> = HashSet::new();
        let r = resolve_remote_status(&text, &none, &no_tails(), "sess-9", "/home/d/plan");
        assert_eq!(r.session_id, None);
        let present: HashSet<&str> = std::iter::once("sess-9.jsonl").collect();
        let r = resolve_remote_status(&text, &present, &no_tails(), "sess-9", "/home/d/plan");
        assert_eq!(r.session_id.as_deref(), Some("sess-9"));
    }

    #[test]
    fn remote_status_transcriptless_manifest_reports_empty_context_without_resumable_id() {
        let text = manifest("fresh", "/home/d/plan", "idle", 5);
        let none: HashSet<&str> = HashSet::new();

        let r = resolve_remote_status(&text, &none, &no_tails(), "fresh", "/home/d/plan");

        assert_eq!(
            r.session_id, None,
            "fresh manifest without transcript must not be advertised as resumable"
        );
        assert_eq!(
            r.usage,
            Some(muxdock_core::agent_dock::SessionUsage {
                used_tokens: 0,
                limit_tokens: 200_000,
            }),
            "the dock should still render an empty context meter before the first turn"
        );
    }

    #[test]
    fn remote_status_uses_the_configured_model_only_before_the_first_prompt() {
        let identity = RemoteClaudeIdentity {
            remote_pid: None,
            session_id: "fresh",
            banner_id: "",
        };
        let text = manifest("fresh", "/home/d/plan", "idle", 5);

        // No transcript yet: the settings model names the card and its window.
        let r = resolve_remote_status_excluding_with_pid(
            &text,
            &HashSet::new(),
            &no_tails(),
            identity,
            "/home/d/plan",
            &HashSet::new(),
            Some("opus"),
        );
        assert_eq!(r.model.as_deref(), Some("opus"));
        assert_eq!(
            r.usage,
            Some(muxdock_core::agent_dock::SessionUsage {
                used_tokens: 0,
                limit_tokens: 1_000_000,
            })
        );

        // Once the transcript exists its model wins, and a tick that ships no
        // tail reports none (the caller keeps the last one).
        let present: HashSet<&str> = std::iter::once("fresh.jsonl").collect();
        let tail = r#"{"type":"assistant","message":{"model":"claude-sonnet-4-6","usage":{"input_tokens":10,"output_tokens":5}}}"#;
        let tails: std::collections::HashMap<&str, &str> =
            std::iter::once(("fresh.jsonl", tail)).collect();
        let with_tail = resolve_remote_status_excluding_with_pid(
            &text,
            &present,
            &tails,
            identity,
            "/home/d/plan",
            &HashSet::new(),
            Some("opus"),
        );
        assert_eq!(with_tail.model.as_deref(), Some("claude-sonnet-4-6"));
        let without_tail = resolve_remote_status_excluding_with_pid(
            &text,
            &present,
            &no_tails(),
            identity,
            "/home/d/plan",
            &HashSet::new(),
            Some("opus"),
        );
        assert_eq!(without_tail.model, None);
    }

    #[test]
    fn remote_status_id_match_picks_newest_when_duplicate_ids() {
        use muxdock_core::agent_dock::StatusHint;
        // Resuming a session (`claude --resume <id>`) while its original process
        // is still alive leaves TWO manifests with the SAME sessionId: the stale
        // original (idle) and the live resumed one (busy). The exact-id match
        // must read the most-recently-updated of them, not the first in glob
        // order — else the card decays to Idle while the resumed session is busy.
        // (Real case: homebox /git/mytrade — pids 1456688 idle + 2204519 busy, both
        // sessionId 6c7f2da6; the glob-first stale manifest masked the live one.)
        let text = format!(
            "{}\n{}",
            manifest("dup", "/git/mytrade", "idle", 10),
            manifest("dup", "/git/mytrade", "busy", 99),
        );
        let present: HashSet<&str> = std::iter::once("dup.jsonl").collect();
        let r = resolve_remote_status(&text, &present, &no_tails(), "dup", "/git/mytrade");
        assert_eq!(r.hint, Some(StatusHint::Running));
        assert_eq!(r.session_id.as_deref(), Some("dup"));
    }

    #[test]
    fn remote_status_pid_beats_wrong_cached_and_newer_cwd() {
        use muxdock_core::agent_dock::StatusHint;

        // A stale cached id points at the newest manifest in this cwd, but the
        // launch marker identified this pane's actual remote process as PID 42.
        // PID ownership must win over both the stale exact-id match and recency.
        let text = format!(
            "{}\n{}",
            manifest_with_pid(42, "own", "/git/foo", "busy", 10),
            manifest_with_pid(7, "cached-wrong", "/git/foo", "idle", 99),
        );
        let present: HashSet<&str> = ["own.jsonl", "cached-wrong.jsonl"].into_iter().collect();

        let r = resolve_remote_status_excluding_with_pid(
            &text,
            &present,
            &no_tails(),
            RemoteClaudeIdentity {
                remote_pid: Some(42),
                session_id: "cached-wrong",
                banner_id: "",
            },
            "/git/foo",
            &HashSet::new(),
            None,
        );

        assert_eq!(r.hint, Some(StatusHint::Running));
        assert_eq!(r.session_id.as_deref(), Some("own"));
    }

    #[test]
    fn remote_status_known_pid_waits_instead_of_cwd_fallback() {
        // PID 42's own manifest has not appeared yet. Even though another
        // manifest matches banner id, cached id, and cwd, borrowing it would
        // attach this card to the sibling session during the launch race.
        let text = manifest_with_pid(7, "other", "/git/foo", "busy", 99);
        let present: HashSet<&str> = std::iter::once("other.jsonl").collect();

        let r = resolve_remote_status_excluding_with_pid(
            &text,
            &present,
            &no_tails(),
            RemoteClaudeIdentity {
                remote_pid: Some(42),
                session_id: "other",
                banner_id: "other",
            },
            "/git/foo",
            &HashSet::new(),
            None,
        );

        assert_eq!(r.hint, None);
        assert_eq!(r.session_id, None);
        assert_eq!(r.summary, None);
        assert_eq!(r.usage, None);
    }

    #[test]
    fn remote_status_picks_newest_cwd_manifest() {
        let text = format!(
            "{}\n{}",
            manifest("old", "/home/d/plan", "idle", 10),
            manifest("new", "/home/d/plan", "busy", 99),
        );
        let present: HashSet<&str> = ["old.jsonl", "new.jsonl"].into_iter().collect();
        let r = resolve_remote_status(&text, &present, &no_tails(), "", "/home/d/plan");
        assert_eq!(r.session_id.as_deref(), Some("new"));
    }

    #[test]
    fn remote_status_no_match_is_default() {
        let text = manifest("sess-1", "/other/dir", "busy", 1);
        let present: HashSet<&str> = std::iter::once("sess-1.jsonl").collect();
        let r = resolve_remote_status(&text, &present, &no_tails(), "", "/home/d/plan");
        assert_eq!(r.hint, None);
        assert_eq!(r.session_id, None);
    }

    #[test]
    fn remote_status_matches_worktree_descendant_cwd() {
        use muxdock_core::agent_dock::StatusHint;
        // The live session runs in a git worktree *under* the project dir, so its
        // manifest `cwd` is a descendant of `project_path` and its `sessionId`
        // has rotated away from the launch id. Neither the id nor the exact-cwd
        // match fires — but the card must still read Running, not decay to Idle.
        // (Real case: nova /git/kestrelgen, busy session in
        // /git/kestrelgen/.claude/worktrees/auth-s8.2b-apply.)
        let text = format!(
            "{}\n{}",
            manifest("other", "/git/mytrade", "waiting", 50),
            manifest(
                "wt-id",
                "/git/kestrelgen/.claude/worktrees/auth-s8.2b-apply",
                "busy",
                99,
            ),
        );
        let present: HashSet<&str> = std::iter::once("wt-id.jsonl").collect();
        let r = resolve_remote_status(
            &text,
            &present,
            &no_tails(),
            "stale-launch-id",
            "/git/kestrelgen",
        );
        assert_eq!(r.hint, Some(StatusHint::Running));
        assert_eq!(r.session_id.as_deref(), Some("wt-id"));
    }

    #[test]
    fn remote_status_exact_cwd_preferred_over_descendant() {
        // A session at the project root and one in a worktree both qualify; the
        // exact-cwd match wins regardless of recency.
        let text = format!(
            "{}\n{}",
            manifest("root", "/git/kestrelgen", "idle", 10),
            manifest("wt", "/git/kestrelgen/.claude/worktrees/x", "busy", 99),
        );
        let present: HashSet<&str> = ["root.jsonl", "wt.jsonl"].into_iter().collect();
        let r = resolve_remote_status(&text, &present, &no_tails(), "", "/git/kestrelgen");
        assert_eq!(r.session_id.as_deref(), Some("root"));
    }

    #[test]
    fn remote_status_excludes_sibling_claimed_manifest() {
        use muxdock_core::agent_dock::StatusHint;
        // Two muxdock sessions launched in the SAME remote folder: a busy one
        // (id "run", newest) and an idle one (id "idle"). The idle session has
        // no resolved id of its own, so it matches by cwd — and the bare
        // newest-wins rule hands it the *busy* manifest, falsely reading
        // Running (the two-SSH-cards same-folder bug).
        let text = format!(
            "{}\n{}",
            manifest("idle", "/git/foo", "idle", 10),
            manifest("run", "/git/foo", "busy", 99),
        );
        let present: HashSet<&str> = ["idle.jsonl", "run.jsonl"].into_iter().collect();

        // Bare resolver (no sibling info): grabs the newest → busy. The bug.
        let bug = resolve_remote_status(&text, &present, &no_tails(), "", "/git/foo");
        assert_eq!(
            bug.hint,
            Some(StatusHint::Running),
            "cwd fallback alone picks the newest (busy) manifest"
        );

        // With the busy sibling's id excluded, the idle session falls onto its
        // own idle manifest instead of stealing the sibling's.
        let claimed: HashSet<&str> = std::iter::once("run").collect();
        let fixed = resolve_remote_status_excluding(
            &text,
            &present,
            &no_tails(),
            "",
            "",
            "/git/foo",
            &claimed,
        );
        assert_eq!(fixed.hint, Some(StatusHint::Idle));
        assert_eq!(fixed.session_id.as_deref(), Some("idle"));
    }

    #[test]
    fn remote_status_own_id_match_ignores_sibling_exclusion() {
        use muxdock_core::agent_dock::StatusHint;
        // The busy session's own resolve lists the *idle* sibling's id as
        // claimed; the exact session-id match must still bind it to its own
        // (busy) manifest — exclusion only gates the cwd/descendant fallback.
        let text = format!(
            "{}\n{}",
            manifest("idle", "/git/foo", "idle", 10),
            manifest("run", "/git/foo", "busy", 99),
        );
        let present: HashSet<&str> = ["idle.jsonl", "run.jsonl"].into_iter().collect();
        let claimed: HashSet<&str> = std::iter::once("idle").collect();
        let r = resolve_remote_status_excluding(
            &text,
            &present,
            &no_tails(),
            "run",
            "",
            "/git/foo",
            &claimed,
        );
        assert_eq!(r.session_id.as_deref(), Some("run"));
        assert_eq!(r.hint, Some(StatusHint::Running));
    }

    #[test]
    fn remote_status_excluding_all_manifests_is_default() {
        // Defensive: if every candidate manifest is claimed by siblings, the
        // session resolves to nothing (no hint) rather than a stale borrow.
        let text = manifest("run", "/git/foo", "busy", 99);
        let present: HashSet<&str> = std::iter::once("run.jsonl").collect();
        let claimed: HashSet<&str> = std::iter::once("run").collect();
        let r = resolve_remote_status_excluding(
            &text,
            &present,
            &no_tails(),
            "",
            "",
            "/git/foo",
            &claimed,
        );
        assert_eq!(r.hint, None);
        assert_eq!(r.session_id, None);
    }

    #[test]
    fn remote_status_sibling_prefix_is_not_a_descendant() {
        // `/git/kestrel` must NOT match `/git/kestrelgen/...` — the boundary is a
        // path separator, not a bare string prefix.
        let text = manifest("x", "/git/kestrelgen/sub", "busy", 1);
        let present: HashSet<&str> = std::iter::once("x.jsonl").collect();
        let r = resolve_remote_status(&text, &present, &no_tails(), "", "/git/kestrel");
        assert_eq!(r.hint, None);
        assert_eq!(r.session_id, None);
    }

    #[test]
    fn remote_status_banner_id_overrides_stale_pinned_id() {
        use muxdock_core::agent_dock::StatusHint;
        // The nova kestrelgen bug: muxdock pinned a stale id (`stale-idle`, from a
        // prior resumed/leaked session) whose tiny *stub* transcript still
        // exists on disk — so the exact-id match kept locking onto its idle
        // manifest, while the session actually running in the pane is a newer,
        // busy one with a different id (`live-busy`, Claude's banner id). The
        // banner id must win when it names a live manifest, so the card follows
        // the live session and re-pins to it.
        let text = format!(
            "{}\n{}",
            manifest("stale-idle", "/git/kestrelgen", "idle", 100),
            manifest("live-busy", "/git/kestrelgen", "busy", 999),
        );
        // Both transcripts exist (the dead session left a stub), so the stale id
        // is still "resumable" — proving the fix isn't just the transcript gate.
        let present: HashSet<&str> = ["stale-idle.jsonl", "live-busy.jsonl"]
            .into_iter()
            .collect();
        let r = resolve_remote_status_excluding(
            &text,
            &present,
            &no_tails(),
            "stale-idle", // cached/pinned id (wrong — a dead stub)
            "live-busy",  // banner id (this session's real, live id)
            "/git/kestrelgen",
            &HashSet::new(),
        );
        assert_eq!(
            r.hint,
            Some(StatusHint::Running),
            "must follow the live busy session, not the stale idle pin"
        );
        assert_eq!(
            r.session_id.as_deref(),
            Some("live-busy"),
            "must re-pin to the banner id so the stale pin is discarded"
        );
    }

    #[test]
    fn remote_status_banner_id_falls_back_to_pin_when_no_manifest() {
        use muxdock_core::agent_dock::StatusHint;
        // The /clear case: the banner id captured at launch (`old-id`) rotated —
        // its manifest was rewritten to the new id, so `old-id` names NO live
        // manifest (only a lingering transcript). The pinned/cached id (`new-id`,
        // learned from the cwd match after the rotation) must still win. Banner
        // preference only applies when the banner names a live manifest.
        let text = manifest("new-id", "/git/plan", "busy", 50);
        let present: HashSet<&str> = ["old-id.jsonl", "new-id.jsonl"].into_iter().collect();
        let r = resolve_remote_status_excluding(
            &text,
            &present,
            &no_tails(),
            "new-id", // cached/pinned id (correct — learned post-rotation)
            "old-id", // banner id (stale — no live manifest)
            "/git/plan",
            &HashSet::new(),
        );
        assert_eq!(r.hint, Some(StatusHint::Running));
        assert_eq!(r.session_id.as_deref(), Some("new-id"));
    }

    /// A conversational JSONL line carrying an API error, for the tail tests.
    fn err_line(code: u16, msg: &str) -> String {
        format!(
            r#"{{"type":"assistant","timestamp":"2026-06-09T10:00:05.000Z","isApiErrorMessage":true,"message":{{"content":[{{"type":"text","text":"API Error: {code} {msg}"}}]}}}}"#
        )
    }

    #[test]
    fn remote_status_reports_error_for_matched_session() {
        use muxdock_core::agent_dock::{ErrorClass, StatusHint};
        // Manifest reverted to `idle` (Claude does this on an error), but the
        // transcript tail's last conversational entry is an API error → the
        // card must read Error, not Idle. The hint still flows alongside.
        let text = manifest("sess-1", "/home/d/plan", "idle", 100);
        let present: HashSet<&str> = std::iter::once("sess-1.jsonl").collect();
        let tail = err_line(529, "overloaded");
        let r = resolve_remote_status(
            &text,
            &present,
            &tails(&[("sess-1.jsonl", &tail)]),
            "",
            "/home/d/plan",
        );
        assert_eq!(r.hint, Some(StatusHint::Idle));
        assert_eq!(r.error, Some((ErrorClass::Overloaded, Some(529))));
    }

    #[test]
    fn remote_status_reports_task_and_action_from_tail() {
        // SSH analog of the local transcript-derived footer: task (latest human
        // prompt) + action (latest tool call) come from the matched tail.
        let text = manifest("sess-1", "/home/d/plan", "busy", 100);
        let present: HashSet<&str> = std::iter::once("sess-1.jsonl").collect();
        let tail = concat!(
            r#"{"type":"user","message":{"role":"user","content":"wire ssh footer"}}"#,
            "\n",
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Edit","input":{"file_path":"src/config.rs"}}]}}"#,
        );
        let r = resolve_remote_status(
            &text,
            &present,
            &tails(&[("sess-1.jsonl", tail)]),
            "",
            "/home/d/plan",
        );
        assert_eq!(r.task.as_deref(), Some("wire ssh footer"));
        assert_eq!(r.action.as_deref(), Some("Edit · config.rs"));
    }

    #[test]
    fn remote_status_reports_subagent_in_flight() {
        // Latest tool_use is a Task → SSH card shows the subagent.
        let text = manifest("sess-1", "/home/d/plan", "busy", 100);
        let present: HashSet<&str> = std::iter::once("sess-1.jsonl").collect();
        let tail = concat!(
            r#"{"type":"user","message":{"role":"user","content":"go"}}"#,
            "\n",
            r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Task","input":{"subagent_type":"Explore","description":"map UI"}}]}}"#,
        );
        let r = resolve_remote_status(
            &text,
            &present,
            &tails(&[("sess-1.jsonl", tail)]),
            "",
            "/home/d/plan",
        );
        let sa = r.subagent.expect("Task tool_use → subagent Some");
        assert_eq!(sa.kinds, vec!["Explore".to_string()]);
        assert_eq!(sa.description.as_deref(), Some("map UI"));
    }

    #[test]
    fn remote_status_no_subagent_when_latest_is_non_task() {
        let text = manifest("sess-1", "/home/d/plan", "busy", 100);
        let present: HashSet<&str> = std::iter::once("sess-1.jsonl").collect();
        let tail = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","name":"Edit","input":{"file_path":"a.rs"}}]}}"#;
        let r = resolve_remote_status(
            &text,
            &present,
            &tails(&[("sess-1.jsonl", tail)]),
            "",
            "/home/d/plan",
        );
        assert_eq!(r.subagent, None);
        // …but the action is still present (so the merge in Task 6 knows the tail shipped).
        assert_eq!(r.action.as_deref(), Some("Edit · a.rs"));
    }

    #[test]
    fn remote_status_no_task_action_when_tail_absent() {
        // Matched session not among the shipped tails → no footer (no false data).
        let text = manifest("sess-1", "/home/d/plan", "busy", 100);
        let present: HashSet<&str> = std::iter::once("sess-1.jsonl").collect();
        let r = resolve_remote_status(&text, &present, &no_tails(), "", "/home/d/plan");
        assert_eq!(r.task, None);
        assert_eq!(r.action, None);
    }

    #[test]
    fn remote_status_no_error_when_tail_recovered() {
        // Error mid-tail followed by a normal turn → recovered, no error.
        let text = manifest("sess-1", "/home/d/plan", "busy", 100);
        let present: HashSet<&str> = std::iter::once("sess-1.jsonl").collect();
        let tail = format!(
            "{}\n{}",
            err_line(529, "overloaded"),
            r#"{"type":"assistant","timestamp":"2026-06-09T10:00:30.000Z","message":{"content":[{"type":"text","text":"done"}]}}"#,
        );
        let r = resolve_remote_status(
            &text,
            &present,
            &tails(&[("sess-1.jsonl", &tail)]),
            "",
            "/home/d/plan",
        );
        assert_eq!(r.error, None);
    }

    #[test]
    fn remote_status_no_error_when_no_tail_for_matched_id() {
        // The matched session isn't among the newest tails shipped this tick →
        // no tail to read → no error (no false positive).
        let text = manifest("sess-1", "/home/d/plan", "idle", 100);
        let present: HashSet<&str> = std::iter::once("sess-1.jsonl").collect();
        let other = err_line(529, "overloaded");
        let r = resolve_remote_status(
            &text,
            &present,
            &tails(&[("other.jsonl", &other)]),
            "",
            "/home/d/plan",
        );
        assert_eq!(r.error, None);
    }

    #[test]
    fn remote_status_error_attributed_to_correct_session() {
        // Two sessions in the project; only the *non-matched* one errored. The
        // matched (newest-cwd) session must NOT inherit the other's error.
        let text = format!(
            "{}\n{}",
            manifest("old", "/home/d/plan", "idle", 10),
            manifest("new", "/home/d/plan", "busy", 99),
        );
        let present: HashSet<&str> = ["old.jsonl", "new.jsonl"].into_iter().collect();
        let old_err = err_line(529, "overloaded");
        let new_ok = r#"{"type":"assistant","timestamp":"2026-06-09T10:00:30.000Z","message":{"content":[{"type":"text","text":"hi"}]}}"#;
        let r = resolve_remote_status(
            &text,
            &present,
            &tails(&[("old.jsonl", &old_err), ("new.jsonl", new_ok)]),
            "",
            "/home/d/plan",
        );
        assert_eq!(r.session_id.as_deref(), Some("new"));
        assert_eq!(
            r.error, None,
            "matched session must not inherit other's error"
        );
    }

    #[test]
    fn remote_status_reports_summary_from_matched_manifest() {
        // Manifest carries Claude's generated name; resolve surfaces it.
        let text = r#"{"sessionId":"sess-1","cwd":"/home/d/plan","status":"busy","name":"fix-ssh-error-status","updatedAt":100}"#;
        let present: HashSet<&str> = std::iter::once("sess-1.jsonl").collect();
        let r = resolve_remote_status(text, &present, &no_tails(), "", "/home/d/plan");
        assert_eq!(r.summary.as_deref(), Some("fix-ssh-error-status"));
    }

    #[test]
    fn remote_status_summary_none_when_name_absent() {
        let text = manifest("sess-1", "/home/d/plan", "busy", 100);
        let present: HashSet<&str> = std::iter::once("sess-1.jsonl").collect();
        let r = resolve_remote_status(&text, &present, &no_tails(), "", "/home/d/plan");
        assert_eq!(r.summary, None);
    }

    #[test]
    fn parse_tails_block_frames_by_basename() {
        // Mirrors the SSH command output: a leading partial line (from `tail -c`)
        // before the first header, then two framed tails. The pre-header text is
        // dropped; content lines (starting with `{`) never collide with headers.
        let block = concat!(
            "rphan partial line that was cut mid-object\n",
            "===MUXDOCK-TXFILE:a.jsonl===\n",
            "{\"type\":\"user\",\"message\":{\"content\":\"hi\"}}\n",
            "\n",
            "===MUXDOCK-TXFILE:b.jsonl===\n",
            "{\"type\":\"assistant\",\"message\":{\"content\":\"yo\"}}\n",
            "\n",
        );
        let m = parse_tails_block(block);
        assert_eq!(m.len(), 2);
        assert_eq!(
            m.get("a.jsonl").map(|t| t.contains("\"content\":\"hi\"")),
            Some(true)
        );
        assert_eq!(
            m.get("b.jsonl").map(|t| t.contains("\"content\":\"yo\"")),
            Some(true)
        );
        assert!(!m.contains_key("orphan"));
    }

    #[test]
    fn parse_tails_block_ordered_preserves_order() {
        // Block emitted by the remote script newest→oldest (ls -1t order):
        // frame "newest.jsonl" first, then "oldest.jsonl" second.
        let block = concat!(
            "===MUXDOCK-TXFILE:newest.jsonl===\n",
            "content-new\n",
            "===MUXDOCK-TXFILE:oldest.jsonl===\n",
            "content-old\n",
        );
        let v = parse_tails_block_ordered(block);
        assert_eq!(v.len(), 2, "both frames must be returned");
        // First frame in the block is "newest.jsonl" (ls -1t emits newest first)
        assert_eq!(v[0].0, "newest.jsonl");
        assert!(v[0].1.contains("content-new"));
        // Second frame is "oldest.jsonl"
        assert_eq!(v[1].0, "oldest.jsonl");
        assert!(v[1].1.contains("content-old"));
        // Reversing yields oldest→newest, matching the local reader contract
        let reversed: Vec<_> = v.into_iter().rev().collect();
        assert_eq!(reversed[0].0, "oldest.jsonl");
        assert_eq!(reversed[1].0, "newest.jsonl");
    }

    /// Assemble a git block in the exact frame [`remote_session_status`] emits
    /// (after the leading `===MUXDOCK-GIT===`): porcelain v2, then the three inner
    /// sentinels separating worktree-diff / staged-diff / rev-parse sections.
    fn git_block(porcelain: &str, wstat: &str, sstat: &str, wt: &str) -> String {
        format!(
            "{porcelain}\n\
             {GIT_WSTAT_SENTINEL}\n{wstat}\n\
             {GIT_SSTAT_SENTINEL}\n{sstat}\n\
             {GIT_WT_SENTINEL}\n{wt}"
        )
    }

    #[test]
    fn parse_remote_git_clean_repo_on_main() {
        let block = git_block(
            "# branch.oid abc\n# branch.head master\n# branch.upstream origin/master\n# branch.ab +13 -0\n",
            "",
            "",
            "",
        );
        let g = parse_remote_git(&block, "/git/plan").expect("a repo");
        assert_eq!(g.branch, "master");
        assert_eq!(g.ahead, 13);
        assert_eq!(g.behind, 0);
        assert_eq!(g.insertions, 0);
        assert_eq!(g.deletions, 0);
        assert!(!g.dirty);
        assert!(g.worktree.is_none());
    }

    #[test]
    fn parse_remote_git_sums_worktree_and_staged_diffstat() {
        // The card's "+2 −22" come from insertions/deletions: worktree diff plus
        // staged (`--cached`) diff, summed (matches the helper's `read_git`).
        let block = git_block(
            "# branch.head master\n# branch.ab +13 -0\n1 .M N... 100644 100644 100644 a a file.rs\n",
            " 1 file changed, 1 insertion(+), 20 deletions(-)",
            " 1 file changed, 1 insertion(+), 2 deletions(-)",
            "",
        );
        let g = parse_remote_git(&block, "/git/plan").expect("a repo");
        assert_eq!(g.insertions, 2);
        assert_eq!(g.deletions, 22);
        assert!(g.dirty, "a modified worktree file is dirty");
    }

    #[test]
    fn parse_remote_git_detects_linked_worktree() {
        // rev-parse output for a linked worktree: git-dir under the main repo's
        // .git/worktrees, common-dir the main .git. cwd makes the relative
        // git-dir absolute (POSIX join — the remote is always POSIX).
        let block = git_block(
            "# branch.head feature\n",
            "",
            "",
            "/git/kestrelgen/.claude/worktrees/wt-x\n\
             /git/kestrelgen/.git/worktrees/wt-x\n\
             /git/kestrelgen/.git",
        );
        let g = parse_remote_git(&block, "/git/kestrelgen/.claude/worktrees/wt-x").expect("a repo");
        let w = g.worktree.expect("linked worktree");
        assert_eq!(w.name, "wt-x");
        assert_eq!(w.repo, "kestrelgen");
    }

    #[test]
    fn parse_remote_git_relative_gitdir_is_resolved_against_cwd() {
        // git can print a relative --git-dir; posix_abs must root it at cwd so
        // parse_worktree sees an absolute path.
        let block = git_block("# branch.head main\n", "", "", "/git/proj\n.git\n.git");
        // git_dir == common (both ".git") → main working tree, not a worktree.
        let g = parse_remote_git(&block, "/git/proj").expect("a repo");
        assert!(g.worktree.is_none(), "main working tree is not a worktree");
    }

    #[test]
    fn parse_remote_git_non_repo_is_none() {
        // git emitted nothing (2>/dev/null on a non-repo) → empty porcelain →
        // None, so the caller keeps the last-good git rather than blanking it.
        let block = git_block("", "", "", "");
        assert!(parse_remote_git(&block, "/tmp/notarepo").is_none());
    }

    /// Build a fake combined SSH output (the shape remote_session_status produces)
    /// with the settings block appended last. Used to exercise the sentinel-peel
    /// + resolve logic without a live SSH host.
    fn combined_with_settings(
        manifest_json: &str,
        session_id_jsonl: &str,
        tail: &str,
        settings_json: &str,
    ) -> String {
        let tail_header = format!("{TXFILE_SENTINEL_PREFIX}{session_id_jsonl}===");
        // Build the combined output: manifests → TRANSCRIPT → ls → TAILS →
        // tails block → GIT (empty) → SETTINGS → settings content.
        format!(
            "{manifest_json}\n\
             \n{TRANSCRIPT_SENTINEL}\n\
             {session_id_jsonl}\n\
             \n{TAILS_SENTINEL}\n\
             {tail_header}\n\
             {tail}\n\
             \n{GIT_SENTINEL}\n\
             \n{SETTINGS_SENTINEL}\n\
             {settings_json}"
        )
    }

    #[test]
    fn remote_status_model_parsed_from_transcript_tail() {
        // Build a manifest and a tail that contains a model field. The resolver
        // must propagate RemoteStatus.model from the matched tail.
        let id = "sess-model-1";
        let session_id_jsonl = format!("{id}.jsonl");
        let m = manifest(id, "/git/plan", "busy", 200);
        let tail = r#"{"type":"assistant","model":"claude-opus-4-8","message":{}}"#;
        let settings = "{}"; // no effortLevel — effort must be None
        let combined = combined_with_settings(&m, &session_id_jsonl, tail, settings);
        // Peel settings and git exactly as remote_session_status does.
        let (pre_settings, settings_block) = split_at_sentinel(&combined, SETTINGS_SENTINEL);
        let (status_text, git_block) = split_at_sentinel(pre_settings, GIT_SENTINEL);
        let _ = git_block; // git is empty in this fake; not under test here
        let (manifests_text, rest) = status_text
            .split_once(&format!("\n{TRANSCRIPT_SENTINEL}\n"))
            .or_else(|| status_text.split_once(TRANSCRIPT_SENTINEL))
            .unwrap_or((status_text, ""));
        let (transcripts_text, tails_block) = rest
            .split_once(&format!("\n{TAILS_SENTINEL}\n"))
            .or_else(|| rest.split_once(TAILS_SENTINEL))
            .unwrap_or((rest, ""));
        let transcripts: std::collections::HashSet<&str> = transcripts_text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        let tails = parse_tails_block(tails_block);
        let status = resolve_remote_status(manifests_text, &transcripts, &tails, "", "/git/plan");
        assert_eq!(
            status.model.as_deref(),
            Some("claude-opus-4-8"),
            "model must be parsed from the matched tail"
        );
        // effort comes from the settings block — parse it via the same path the
        // caller (remote_session_status) uses.
        let effort = muxdock_core::project_view::claude_code::parse_effort_level(settings_block);
        assert_eq!(effort, None, "empty settings → no effort");
    }

    #[test]
    fn remote_status_usage_parsed_from_matched_transcript_tail() {
        let id = "sess-usage-1";
        let session_id_jsonl = format!("{id}.jsonl");
        let m = manifest(id, "/git/plan", "busy", 200);
        let tail = r#"{"type":"assistant","model":"claude-opus-4-8","message":{"usage":{"input_tokens":40000,"cache_read_input_tokens":5000,"cache_creation_input_tokens":200,"output_tokens":300}}}"#;
        let combined = combined_with_settings(&m, &session_id_jsonl, tail, "{}");
        let (pre_settings, _settings_block) = split_at_sentinel(&combined, SETTINGS_SENTINEL);
        let (status_text, _git_block) = split_at_sentinel(pre_settings, GIT_SENTINEL);
        let (manifests_text, rest) = status_text
            .split_once(&format!("\n{TRANSCRIPT_SENTINEL}\n"))
            .or_else(|| status_text.split_once(TRANSCRIPT_SENTINEL))
            .unwrap_or((status_text, ""));
        let (transcripts_text, tails_block) = rest
            .split_once(&format!("\n{TAILS_SENTINEL}\n"))
            .or_else(|| rest.split_once(TAILS_SENTINEL))
            .unwrap_or((rest, ""));
        let transcripts: std::collections::HashSet<&str> = transcripts_text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        let tails = parse_tails_block(tails_block);
        let status = resolve_remote_status(manifests_text, &transcripts, &tails, "", "/git/plan");
        let usage = status
            .usage
            .expect("remote status should carry context usage from matched tail");
        assert_eq!(usage.used_tokens, 40000 + 5000 + 200);
        assert_eq!(usage.limit_tokens, 1_000_000);
    }

    #[test]
    fn remote_status_effort_from_settings_block() {
        let id = "sess-effort-1";
        let session_id_jsonl = format!("{id}.jsonl");
        let m = manifest(id, "/git/plan", "idle", 100);
        let tail = r#"{"type":"assistant","model":"claude-sonnet-4-6","message":{}}"#;
        let settings = r#"{"effortLevel":"xhigh","theme":"dark"}"#;
        let combined = combined_with_settings(&m, &session_id_jsonl, tail, settings);
        let (pre_settings, settings_block) = split_at_sentinel(&combined, SETTINGS_SENTINEL);
        let (status_text, _git_block) = split_at_sentinel(pre_settings, GIT_SENTINEL);
        let (manifests_text, rest) = status_text
            .split_once(&format!("\n{TRANSCRIPT_SENTINEL}\n"))
            .or_else(|| status_text.split_once(TRANSCRIPT_SENTINEL))
            .unwrap_or((status_text, ""));
        let (transcripts_text, tails_block) = rest
            .split_once(&format!("\n{TAILS_SENTINEL}\n"))
            .or_else(|| rest.split_once(TAILS_SENTINEL))
            .unwrap_or((rest, ""));
        let transcripts: std::collections::HashSet<&str> = transcripts_text
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        let tails = parse_tails_block(tails_block);
        let status = resolve_remote_status(manifests_text, &transcripts, &tails, "", "/git/plan");
        assert_eq!(status.model.as_deref(), Some("claude-sonnet-4-6"));
        let effort = muxdock_core::project_view::claude_code::parse_effort_level(settings_block);
        assert_eq!(
            effort.as_deref(),
            Some("xhigh"),
            "effort must come from settings block"
        );
    }

    #[test]
    fn sh_double_quote_escape_guards_specials() {
        assert_eq!(sh_double_quote_escape("-home-d-plan"), "-home-d-plan");
        assert_eq!(sh_double_quote_escape("a$b`c\"d\\e"), "a\\$b\\`c\\\"d\\\\e");
    }

    #[test]
    fn remote_claude_probe_targets_bound_pid_and_known_transcripts() {
        let command = remote_claude_probe_command(
            Some(123_456),
            "session-a",
            "banner-b",
            "/git/mytrade",
            &ProbeHeld::default(),
        );

        assert!(
            command.contains("$HOME/.claude/sessions/123456.json"),
            "command: {command}"
        );
        assert!(!command.contains("sessions/*.json"), "command: {command}");
        assert!(
            command.contains("for id in \"banner-b\" \"session-a\""),
            "command: {command}"
        );
        assert!(!command.contains("ls -1t"), "command: {command}");
        assert!(!command.contains("head -n 5"), "command: {command}");
    }

    #[test]
    fn remote_claude_probe_waits_for_learned_id_without_broad_tail() {
        let command =
            remote_claude_probe_command(Some(42), "", "", "/git/mytrade", &ProbeHeld::default());

        assert!(command.contains("sessions/42.json"), "command: {command}");
        assert!(
            command.contains("ls -1 \"$HOME/.claude/projects/-git-mytrade\""),
            "command: {command}"
        );
        assert!(!command.contains("tail -c"), "command: {command}");
    }

    #[test]
    fn remote_claude_probe_keeps_bounded_legacy_discovery() {
        let command =
            remote_claude_probe_command(None, "", "", "/git/mytrade", &ProbeHeld::default());

        assert!(command.contains("sessions/*.json"), "command: {command}");
        assert!(command.contains("ls -1t"), "command: {command}");
        assert!(command.contains("head -n 5"), "command: {command}");
        // A window is still bounded at REMOTE_STATUS_TAIL_BYTES (ADR-0256).
        assert!(
            command.contains(&format!("-le {REMOTE_STATUS_TAIL_BYTES} ]")),
            "command: {command}"
        );
        assert!(command.contains("| head -c "), "command: {command}");
    }

    #[test]
    fn remote_claude_probe_offers_only_safe_held_sizes_and_cksum_tokens() {
        let held = ProbeHeld {
            tails: vec![
                ("abc-1.jsonl".to_owned(), 123),
                ("../x.jsonl".to_owned(), 9),
                ("a b.jsonl".to_owned(), 9),
            ],
            listing: Some(HeldBlock {
                token: "11 22".to_owned(),
                text: String::new(),
            }),
            settings: Some(HeldBlock {
                token: "1 2\"; rm -rf ~".to_owned(),
                text: String::new(),
            }),
            git: Some(HeldBlock {
                token: "55 66".to_owned(),
                text: String::new(),
            }),
        };
        let command = remote_claude_probe_command(Some(7), "abc-1", "", "/git/plan", &held);

        assert!(
            command.contains("\"abc-1.jsonl\") echo 123;;"),
            "command: {command}"
        );
        assert!(!command.contains("../x.jsonl"), "command: {command}");
        assert!(!command.contains("a b.jsonl"), "command: {command}");
        assert!(command.contains("= \"11 22\" ]"), "command: {command}");
        // A token that is not a cksum line is never put into the script.
        assert!(!command.contains("rm -rf"), "command: {command}");
        assert!(
            command.contains("mxb \"$HOME/.claude/settings.json\" \"\""),
            "command: {command}"
        );
        assert!(
            command.contains("[ \"$mx_gc\" = \"55 66\" ]"),
            "command: {command}"
        );
    }

    #[test]
    fn git_block_is_offered_with_its_held_cksum_only() {
        let held = HeldBlock {
            token: "55 66".to_owned(),
            text: String::new(),
        };
        let script = git_subcommand("/git/plan", Some(&held));
        assert!(script.contains("[ \"$mx_gc\" = \"55 66\" ]"), "{script}");
        assert!(script.contains(remote_tail::SAME_MARK), "{script}");
        assert!(script.contains(remote_tail::CKSUM_PREFIX), "{script}");
        // Nothing held, or a token that is not a cksum line: the text is sent.
        assert!(git_subcommand("/git/plan", None).contains("[ \"$mx_gc\" = \"\" ]"));
        let bad = HeldBlock {
            token: "1 2\"; rm -rf ~".to_owned(),
            text: String::new(),
        };
        let script = git_subcommand("/git/plan", Some(&bad));
        assert!(!script.contains("rm -rf"), "{script}");
        assert!(git_subcommand("", Some(&held)).is_empty());
        // The Codex tick carries the same block.
        let codex = remote_codex_status_script("abc-123", "/git/plan", None, None, Some(&held));
        assert!(codex.contains("[ \"$mx_gc\" = \"55 66\" ]"), "{codex}");
    }

    /// A probe reply as the script writes it (ADR-0256): manifests, listing
    /// block, transcript frames, git, then the settings block.
    fn probe_reply(manifest_json: &str, listing: &str, frames: &[u8], settings: &str) -> Vec<u8> {
        let git = format!(
            "# branch.head main\n{GIT_WSTAT_SENTINEL}\n{GIT_SSTAT_SENTINEL}\n{GIT_WT_SENTINEL}"
        );
        probe_reply_with_git(manifest_json, listing, frames, &git, settings)
    }

    fn probe_reply_with_git(
        manifest_json: &str,
        listing: &str,
        frames: &[u8],
        git: &str,
        settings: &str,
    ) -> Vec<u8> {
        let mut out =
            format!("{manifest_json}\n{TRANSCRIPT_SENTINEL}\n{listing}\n{TAILS_SENTINEL}\n")
                .into_bytes();
        out.extend_from_slice(frames);
        out.extend_from_slice(
            format!("{GIT_SENTINEL}\n{git}\n{SETTINGS_SENTINEL}\n{settings}").as_bytes(),
        );
        out
    }

    fn tx_frame(name: &str, kind: char, from: usize, payload: &str) -> Vec<u8> {
        let to = from + payload.len();
        let mut out =
            format!("{}{name}==={kind} {from} {to}\n", remote_tail::FRAME_PREFIX).into_bytes();
        out.extend_from_slice(payload.as_bytes());
        out.push(b'\n');
        out
    }

    #[test]
    fn probe_reply_rebuilds_the_window_from_a_delta_and_reuses_unchanged_blocks() {
        let mut cache = ProbeCache::new(REMOTE_STATUS_TAIL_BYTES);
        let now = Instant::now();
        let (host, project, dir) = ("host#0", "/git/plan", "-git-plan");
        let id = "sess-delta-1";
        let name = format!("{id}.jsonl");
        let m = manifest(id, "/git/plan", "busy", 200);
        let first = "{\"type\":\"assistant\",\"model\":\"claude-opus-4-8\",\"message\":{}}\n";
        let ck = remote_tail::CKSUM_PREFIX;
        let raw = probe_reply(
            &m,
            &format!("{ck}11 22\n{name}"),
            &tx_frame(&name, 'W', 0, first),
            &format!("{ck}33 44\n{{\"effortLevel\":\"high\"}}"),
        );
        let reply =
            read_claude_probe_reply(&mut cache, host, project, &ProbeHeld::default(), &raw, now);
        assert_eq!(reply.tails, vec![(name.clone(), first.to_owned())]);
        assert_eq!(reply.listing, name);
        assert!(
            reply.git.contains("# branch.head main"),
            "git: {:?}",
            reply.git
        );

        // Next tick: the client offers what it holds, and the remote answers
        // with only the appended line and same-markers for the blocks.
        let held = ProbeHeld {
            tails: cache.held_sizes(host, dir, now),
            listing: cache.held_block(host, &listing_label(dir)),
            settings: cache.held_block(host, SETTINGS_BLOCK),
            git: cache.held_block(host, &git_label(project)),
        };
        assert_eq!(held.tails, vec![(name.clone(), first.len() as u64)]);
        assert_eq!(
            held.listing.as_ref().map(|h| h.token.as_str()),
            Some("11 22")
        );
        assert_eq!(
            held.settings.as_ref().map(|h| h.token.as_str()),
            Some("33 44")
        );
        let second = "{\"type\":\"assistant\",\"model\":\"claude-sonnet-4-6\",\"message\":{}}\n";
        let same = remote_tail::SAME_MARK;
        let raw = probe_reply(
            &m,
            same,
            &tx_frame(&name, 'D', first.len(), second),
            &format!("{same}\n"),
        );
        let reply = read_claude_probe_reply(&mut cache, host, project, &held, &raw, now);
        assert_eq!(
            reply.tails,
            vec![(name.clone(), format!("{first}{second}"))]
        );
        assert_eq!(reply.listing, name);
        assert_eq!(
            muxdock_core::project_view::claude_code::parse_effort_level(&reply.settings).as_deref(),
            Some("high")
        );
        let transcripts: HashSet<&str> = reply.listing.lines().collect();
        let tails: std::collections::HashMap<&str, &str> = reply
            .tails
            .iter()
            .map(|(n, t)| (n.as_str(), t.as_str()))
            .collect();
        let status = resolve_remote_status(&reply.manifests, &transcripts, &tails, "", "/git/plan");
        assert_eq!(status.model.as_deref(), Some("claude-sonnet-4-6"));
    }

    #[test]
    fn probe_reply_transcript_text_cannot_fake_the_git_or_settings_blocks() {
        let mut cache = ProbeCache::new(REMOTE_STATUS_TAIL_BYTES);
        // A session working on this very code writes sentinels into its
        // transcript; only the announced payload length may decide.
        let payload = format!(
            "x\n{GIT_SENTINEL}\n# branch.head fake\n{SETTINGS_SENTINEL}\n{{\"effortLevel\":\"low\"}}\n"
        );
        let raw = probe_reply(
            "{}",
            "a.jsonl",
            &tx_frame("a.jsonl", 'W', 0, &payload),
            "{\"effortLevel\":\"high\"}",
        );
        let reply = read_claude_probe_reply(
            &mut cache,
            "h#0",
            "/d",
            &ProbeHeld::default(),
            &raw,
            Instant::now(),
        );
        assert_eq!(reply.tails, vec![("a.jsonl".to_owned(), payload)]);
        assert!(
            reply.git.contains("branch.head main"),
            "git: {:?}",
            reply.git
        );
        assert_eq!(
            muxdock_core::project_view::claude_code::parse_effort_level(&reply.settings).as_deref(),
            Some("high")
        );
        // A listing without a cksum line is used as is.
        assert_eq!(reply.listing, "a.jsonl");
    }

    #[test]
    fn an_unchanged_git_block_is_reused_across_panes_and_tools() {
        let mut cache = ProbeCache::new(REMOTE_STATUS_TAIL_BYTES);
        let now = Instant::now();
        let (host, project) = ("host#0", "/git/plan");
        let ck = remote_tail::CKSUM_PREFIX;
        let same = remote_tail::SAME_MARK;
        let text = format!(
            "# branch.head main\n# branch.ab +2 -0\n? frontend/public/a.png\n\
             {GIT_WSTAT_SENTINEL}\n{GIT_SSTAT_SENTINEL}\n{GIT_WT_SENTINEL}\n\
             /git/plan\n.git\n.git"
        );
        let raw = probe_reply_with_git("{}", "", b"", &format!("{ck}55 66\n{text}"), "");
        let reply =
            read_claude_probe_reply(&mut cache, host, project, &ProbeHeld::default(), &raw, now);
        assert_eq!(reply.git, text);
        let first = parse_remote_git(&reply.git, project).unwrap();
        assert_eq!((first.branch.as_str(), first.ahead), ("main", 2));

        // Another Claude pane in the same project: the remote only says "same".
        let held = ProbeHeld {
            git: cache.held_block(host, &git_label(project)),
            ..ProbeHeld::default()
        };
        assert_eq!(held.git.as_ref().map(|h| h.token.as_str()), Some("55 66"));
        let raw = probe_reply_with_git("{}", "", b"", same, "");
        let reply = read_claude_probe_reply(&mut cache, host, project, &held, &raw, now);
        assert_eq!(parse_remote_git(&reply.git, project), Some(first.clone()));

        // A Codex pane there shares the copy, also when its reply opens with
        // the git block (no rollout found yet).
        let held_git = cache.held_block(host, &git_label(project));
        let stdout = format!("{GIT_SENTINEL}\n{same}\n");
        let st = parse_codex_status_reply(&stdout, project, None, |block| {
            cache.resolve_block(host, &git_label(project), held_git.as_ref(), block)
        });
        assert_eq!(st.git, Some(first));
        // Another project's copy is not offered.
        assert!(cache.held_block(host, &git_label("/git/other")).is_none());
    }

    /// Live check of ADR-0256 against a real host: a second probe sends far
    /// less, and every transcript window that did not change meanwhile equals
    /// a plain `tail -c` of the file.
    /// `MUXDOCK_TEST_SSH_HOST=user@host MUXDOCK_TEST_SSH_PROJECT=/remote/repo
    /// cargo test -p muxdock probe_deltas_rebuild -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs MUXDOCK_TEST_SSH_HOST/MUXDOCK_TEST_SSH_PROJECT and ssh access"]
    fn probe_deltas_rebuild_plain_tails_live() {
        let (Ok(host), Ok(project)) = (
            std::env::var("MUXDOCK_TEST_SSH_HOST"),
            std::env::var("MUXDOCK_TEST_SSH_PROJECT"),
        ) else {
            eprintln!("skipped: MUXDOCK_TEST_SSH_HOST/PROJECT are not set");
            return;
        };
        let key = format!("{host}#0");
        let dir = muxdock_core::project_view::encode_project_path(&project);
        let mut cache = ProbeCache::new(REMOTE_STATUS_TAIL_BYTES);
        let mut sizes = Vec::new();
        let mut last = ClaudeProbeReply::default();
        for _ in 0..3 {
            let held = ProbeHeld {
                tails: cache.held_sizes(&key, &dir, Instant::now()),
                listing: cache.held_block(&key, &listing_label(&dir)),
                settings: cache.held_block(&key, SETTINGS_BLOCK),
                git: cache.held_block(&key, &git_label(&project)),
            };
            let script = remote_claude_probe_command(None, "", "", &project, &held);
            let out = ssh_script_output(&host, None, &script).unwrap();
            assert!(
                out.success(),
                "stderr: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            sizes.push(out.stdout.len());
            last = read_claude_probe_reply(
                &mut cache,
                &key,
                &project,
                &held,
                &out.stdout,
                Instant::now(),
            );
        }
        eprintln!("reply bytes per probe: {sizes:?}");
        assert!(!last.tails.is_empty(), "no transcripts under {project}");
        assert!(
            sizes[2] * 4 < sizes[0],
            "later probes must send far less: {sizes:?}"
        );
        let mut checked = 0;
        for (name, window) in &last.tails {
            let plain = ssh_script_output_once(
                &host,
                None,
                &format!(
                    "f=\"$HOME/.claude/projects/{dir}/{name}\"; wc -c < \"$f\"; tail -c {REMOTE_STATUS_TAIL_BYTES} \"$f\""
                ),
            )
            .unwrap();
            let (size_line, body) = plain
                .stdout
                .split_at(plain.stdout.iter().position(|&b| b == b'\n').unwrap() + 1);
            let size: u64 = String::from_utf8_lossy(size_line).trim().parse().unwrap();
            let held = cache
                .held_sizes(&key, &dir, Instant::now())
                .into_iter()
                .find(|(n, _)| n == name)
                .map(|(_, s)| s);
            if held != Some(size) {
                eprintln!("{name}: written to meanwhile, not compared");
                continue;
            }
            assert_eq!(window.as_str(), String::from_utf8_lossy(body), "{name}");
            checked += 1;
        }
        eprintln!(
            "compared {checked} of {} windows byte for byte",
            last.tails.len()
        );
        assert!(checked > 0, "every transcript changed during the check");
    }

    /// Live check of ADR-0261: the git block goes out once, later probes get
    /// the same-marker, and the held copy parses like a fresh full block.
    /// `MUXDOCK_TEST_SSH_HOST=user@host MUXDOCK_TEST_SSH_PROJECT=/remote/repo
    /// cargo test -p muxdock git_block_is_sent_once -- --ignored --nocapture`.
    #[test]
    #[ignore = "needs MUXDOCK_TEST_SSH_HOST/MUXDOCK_TEST_SSH_PROJECT and ssh access"]
    fn git_block_is_sent_once_live() {
        let (Ok(host), Ok(project)) = (
            std::env::var("MUXDOCK_TEST_SSH_HOST"),
            std::env::var("MUXDOCK_TEST_SSH_PROJECT"),
        ) else {
            eprintln!("skipped: MUXDOCK_TEST_SSH_HOST/PROJECT are not set");
            return;
        };
        let key = format!("{host}#0");
        let label = git_label(&project);
        let mut cache = ProbeCache::new(REMOTE_STATUS_TAIL_BYTES);
        let probe = |held: Option<HeldBlock>, cache: &mut ProbeCache| {
            let out =
                ssh_script_output(&host, None, &git_subcommand(&project, held.as_ref())).unwrap();
            assert!(
                out.success(),
                "stderr: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            let (_, block) = split_at_sentinel(&text, GIT_SENTINEL);
            let resolved = cache.resolve_block(&key, &label, held.as_ref(), block);
            (out.stdout.len(), resolved)
        };
        let mut sizes = Vec::new();
        let mut last = String::new();
        for _ in 0..3 {
            let held = cache.held_block(&key, &label);
            let (size, resolved) = probe(held, &mut cache);
            sizes.push(size);
            last = resolved;
        }
        let (full_size, full) = probe(None, &mut cache);
        eprintln!("git reply bytes per probe: {sizes:?}, full block {full_size}");
        assert!(
            parse_remote_git(&full, &project).is_some(),
            "{project} is not a repo"
        );
        assert!(
            sizes[1..].iter().any(|&size| size < 64),
            "a later probe must get the same-marker: {sizes:?}"
        );
        if full_size == sizes[0] {
            assert_eq!(
                parse_remote_git(&last, &project),
                parse_remote_git(&full, &project)
            );
        } else {
            eprintln!("the repo changed during the check; held copy not compared");
        }
    }

    #[test]
    fn remote_search_command_escapes_and_prunes() {
        let cmd = super::remote_search_command("/git/plan", "a*b.docx");
        // cd into the shell-escaped project, prune node_modules, glob-escaped name.
        assert!(cmd.contains("cd \"/git/plan\""), "cmd: {cmd}");
        assert!(cmd.contains("-name node_modules -o"), "cmd: {cmd}");
        assert!(cmd.contains(r#"-name "*a\\*b.docx""#), "cmd: {cmd}");
        assert!(cmd.contains("head -n 200"), "cmd: {cmd}");
    }

    #[test]
    fn terminal_scrollback_defaults_when_missing() {
        assert_eq!(parse_terminal_scrollback_rows(""), DEFAULT_SCROLLBACK_ROWS);
        assert_eq!(
            parse_terminal_scrollback_rows("[terminal]\n"),
            DEFAULT_SCROLLBACK_ROWS
        );
    }

    #[test]
    fn terminal_scrollback_reads_terminal_section() {
        assert_eq!(
            parse_terminal_scrollback_rows("[terminal]\nscrollback_rows = 1234\n"),
            1234
        );
    }

    #[test]
    fn terminal_scrollback_allows_zero_to_disable_history() {
        assert_eq!(
            parse_terminal_scrollback_rows("[terminal]\nscrollback_rows = 0\n"),
            0
        );
    }

    #[test]
    fn terminal_scrollback_clamps_unreasonably_large_values() {
        assert_eq!(
            parse_terminal_scrollback_rows("[terminal]\nscrollback_rows = 999999\n"),
            MAX_SCROLLBACK_ROWS
        );
    }

    #[test]
    fn terminal_scrollback_ignores_negative_values() {
        assert_eq!(
            parse_terminal_scrollback_rows("[terminal]\nscrollback_rows = -1\n"),
            DEFAULT_SCROLLBACK_ROWS
        );
    }

    #[test]
    fn claude_fullscreen_defaults_to_false() {
        assert!(!parse_claude_fullscreen(""));
        assert!(!parse_claude_fullscreen("[claude]\n"));
    }

    #[test]
    fn claude_fullscreen_reads_claude_section() {
        assert!(parse_claude_fullscreen("[claude]\nfullscreen = true\n"));
        assert!(!parse_claude_fullscreen("[claude]\nfullscreen = false\n"));
    }

    #[test]
    fn claude_fullscreen_ignores_non_bool() {
        assert!(!parse_claude_fullscreen("[claude]\nfullscreen = \"yes\"\n"));
    }

    #[test]
    fn codex_fullscreen_defaults_to_false() {
        assert!(!parse_codex_fullscreen(""));
        assert!(!parse_codex_fullscreen("[codex]\n"));
    }

    #[test]
    fn codex_fullscreen_reads_codex_section() {
        assert!(parse_codex_fullscreen("[codex]\nfullscreen = true\n"));
        assert!(!parse_codex_fullscreen("[codex]\nfullscreen = false\n"));
    }

    #[test]
    fn codex_fullscreen_ignores_non_bool() {
        assert!(!parse_codex_fullscreen("[codex]\nfullscreen = \"yes\"\n"));
    }

    #[test]
    fn keep_agent_pane_defaults_to_true() {
        assert!(parse_keep_agent_pane_on_exit(""));
        assert!(parse_keep_agent_pane_on_exit("[ui]\n"));
    }

    #[test]
    fn keep_agent_pane_reads_ui_section() {
        assert!(parse_keep_agent_pane_on_exit(
            "[ui]\nkeep_agent_pane_on_exit = true\n"
        ));
        assert!(!parse_keep_agent_pane_on_exit(
            "[ui]\nkeep_agent_pane_on_exit = false\n"
        ));
    }

    #[test]
    fn keep_agent_pane_ignores_non_bool() {
        assert!(parse_keep_agent_pane_on_exit(
            "[ui]\nkeep_agent_pane_on_exit = \"no\"\n"
        ));
    }

    /// An install tag speaking this build's protocol.
    fn proto_tag(version: &str) -> String {
        format!("{version}-p{PROTOCOL_VERSION}")
    }

    fn inspection(installed_sha: Option<&str>, versions: &[&str]) -> Inspection {
        Inspection {
            arch: RemoteArch::LinuxX86_64,
            installed_sha: installed_sha.map(str::to_string),
            helper_tags: versions.iter().map(|version| proto_tag(version)).collect(),
        }
    }

    #[test]
    fn plan_runs_our_helper_when_its_sha_matches() {
        let found = inspection(Some("abcd"), &["0.1.32", "0.1.33"]);
        assert_eq!(plan_helper(&found, "ABCD", "0.1.33"), HelperPlan::Own);
    }

    #[test]
    fn plan_stands_in_an_older_helper_while_ours_uploads() {
        // nova on 2026-11-27: 0.1.33 missing, 0.1.32 and a 1.0.0 dev build present.
        let found = inspection(None, &["0.1.30", "0.1.32", "1.0.0"]);
        assert_eq!(
            plan_helper(&found, "abcd", "0.1.33"),
            HelperPlan::StandIn(proto_tag("0.1.32"))
        );
    }

    #[test]
    fn plan_installs_first_when_nothing_usable_is_there() {
        assert_eq!(
            plan_helper(&inspection(None, &[]), "abcd", "0.1.33"),
            HelperPlan::InstallFirst
        );
        assert_eq!(
            plan_helper(&inspection(None, &["0.2.0"]), "abcd", "0.1.33"),
            HelperPlan::InstallFirst,
            "a newer helper is not a stand-in"
        );
        // Another build of our own version still speaks our protocol, so it
        // stands in while the upload replaces it.
        assert_eq!(
            plan_helper(&inspection(Some("ffff"), &["0.1.33"]), "abcd", "0.1.33"),
            HelperPlan::StandIn(proto_tag("0.1.33"))
        );
    }

    #[test]
    fn install_slot_allows_one_upload_and_backs_off_after_a_failure() {
        let mut slots = std::collections::HashMap::new();
        let key: HostKey = ("nova".into(), None);
        let other: HostKey = ("homebox".into(), Some(2222));
        let t0 = Instant::now();

        assert!(try_claim_install(&mut slots, &key, t0));
        assert!(
            !try_claim_install(&mut slots, &key, t0),
            "one upload per host"
        );
        assert!(
            try_claim_install(&mut slots, &other, t0),
            "hosts are independent"
        );

        release_install(&mut slots, &key, false, t0);
        let soon = t0 + INSTALL_RETRY_AFTER / 2;
        assert!(
            !try_claim_install(&mut slots, &key, soon),
            "backs off after a failure"
        );
        let later = t0 + INSTALL_RETRY_AFTER;
        assert!(try_claim_install(&mut slots, &key, later));

        release_install(&mut slots, &key, true, later);
        assert!(!slots.contains_key(&key), "success clears the slot");
        assert!(try_claim_install(&mut slots, &key, later));
    }

    // -- SSH Codex fast-tick status ----------------------------------------

    #[test]
    fn is_safe_session_id_gates_injection() {
        assert!(is_safe_session_id("019ece2b-d4ea-7821-9165-854a02ce4571"));
        assert!(is_safe_session_id("abc_123-XYZ"));
        assert!(!is_safe_session_id(""));
        assert!(!is_safe_session_id("a b")); // space
        assert!(!is_safe_session_id("a;rm -rf")); // shell metacharacters
        assert!(!is_safe_session_id("a/../b")); // path traversal / slash
        assert!(!is_safe_session_id("$(x)"));
    }

    // -- Session Connect transcript delta ------------------------------------

    fn claude_spec(project_path: &str, session_id: &str) -> TranscriptSpec {
        TranscriptSpec::Claude {
            project_path: project_path.to_owned(),
            session_id: session_id.to_owned(),
        }
    }

    #[test]
    fn transcript_delta_script_reads_the_claude_range() {
        let script = remote_transcript_delta_script(
            &claude_spec("/git/mytrade", "6c7f2da6-ab_1"),
            100,
            4096,
        )
        .unwrap();
        assert!(
            script.starts_with("f=\"$HOME/.claude/projects/-git-mytrade/6c7f2da6-ab_1.jsonl\"; "),
            "script: {script}"
        );
        for part in [
            "if [ -n \"$f\" ] && [ -f \"$f\" ]; then wc -c < \"$f\"; ",
            &format!("echo '{TRANSCRIPT_DELTA_SENTINEL}'; "),
            "tail -c +101 \"$f\" 2>/dev/null | head -c 4096; ",
            &format!("else echo '{TRANSCRIPT_DELTA_MISSING}'; fi"),
        ] {
            assert!(script.contains(part), "missing {part:?} in {script}");
        }
        assert!(!script.contains("; ;"), "script: {script}");
    }

    #[test]
    fn transcript_delta_script_names_the_claude_project_dir_without_shell_metacharacters() {
        // Claude Code turns every non-alphanumeric character into `-`
        // (ADR-0285), so no `$`, `` ` `` or `"` of the path reaches the script.
        let script =
            remote_transcript_delta_script(&claude_spec("/srv/a$b`c\"d", "abc"), 0, 1).unwrap();
        assert!(
            script.contains("projects/-srv-a-b-c-d/abc.jsonl"),
            "script: {script}"
        );
        assert!(!script.contains("a$b"), "script: {script}");
    }

    #[test]
    fn transcript_delta_script_reads_the_newest_codex_rollout() {
        let id = "019ece2b-d4ea-7821-9165-854a02ce4571";
        let script = remote_transcript_delta_script(
            &TranscriptSpec::Codex {
                session_id: id.to_owned(),
            },
            0,
            1_048_576,
        )
        .unwrap();
        assert!(
            script.starts_with(&format!(
                "CDIR=\"${{CODEX_HOME:-$HOME/.codex}}\"; \
                 f=$(ls -1t \"$CDIR\"/sessions/*/*/*/*-{id}.jsonl 2>/dev/null | head -n 1); if "
            )),
            "script: {script}"
        );
        assert!(
            script.contains("tail -c +1 \"$f\" 2>/dev/null | head -c 1048576; "),
            "script: {script}"
        );
        assert!(!script.contains("; ;"), "script: {script}");
    }

    #[test]
    fn transcript_delta_script_rejects_unsafe_session_ids() {
        for id in ["", "a b", "a;rm -rf", "a/../b", "$(x)", "\"x\""] {
            assert_eq!(
                remote_transcript_delta_script(&claude_spec("/git/orchard", id), 0, 1),
                None,
                "{id:?}"
            );
            assert_eq!(
                remote_transcript_delta_script(
                    &TranscriptSpec::Codex {
                        session_id: id.to_owned()
                    },
                    0,
                    1
                ),
                None,
                "{id:?}"
            );
        }
    }

    #[test]
    fn transcript_delta_script_saturates_the_start_offset() {
        let script =
            remote_transcript_delta_script(&claude_spec("/git/orchard", "abc"), u64::MAX, 1)
                .unwrap();
        assert!(
            script.contains(&format!("tail -c +{} ", u64::MAX)),
            "script: {script}"
        );
    }

    #[test]
    fn parse_transcript_delta_keeps_raw_bytes_after_the_first_sentinel() {
        // The range ends mid-character and itself quotes the sentinel line.
        let mut reply = format!("1234\n{TRANSCRIPT_DELTA_SENTINEL}\n{{\"a\":1}}\n").into_bytes();
        let body_start = reply.len() - "{\"a\":1}\n".len();
        reply.extend_from_slice(format!("{TRANSCRIPT_DELTA_SENTINEL}\n").as_bytes());
        reply.extend_from_slice(&[0xe4, 0xb8]);
        let delta = parse_remote_transcript_delta(&reply).unwrap();
        assert_eq!(delta.file_len, 1234);
        assert_eq!(delta.bytes, reply[body_start..].to_vec());
    }

    #[test]
    fn parse_transcript_delta_reads_padded_sizes_after_shell_noise() {
        // BSD `wc -c` pads the count; a chatty rc file may print first.
        let reply = format!("welcome to vega\n      42\n{TRANSCRIPT_DELTA_SENTINEL}\nxyz");
        let delta = parse_remote_transcript_delta(reply.as_bytes()).unwrap();
        assert_eq!(delta.file_len, 42);
        assert_eq!(delta.bytes, b"xyz");
    }

    #[test]
    fn parse_transcript_delta_accepts_an_empty_range() {
        let reply = format!("42\n{TRANSCRIPT_DELTA_SENTINEL}\n");
        assert_eq!(
            parse_remote_transcript_delta(reply.as_bytes()),
            Ok(RemoteDelta {
                bytes: Vec::new(),
                file_len: 42,
            })
        );
    }

    #[test]
    fn parse_transcript_delta_reports_a_missing_transcript() {
        let reply = format!("{TRANSCRIPT_DELTA_MISSING}\n");
        let error = parse_remote_transcript_delta(reply.as_bytes()).unwrap_err();
        assert!(error.contains("does not exist"), "{error}");
    }

    #[test]
    fn parse_transcript_delta_rejects_garbage() {
        for reply in [
            String::new(),
            "sh: wc: not found\n".to_owned(),
            format!("{TRANSCRIPT_DELTA_SENTINEL}\nbody"),
            format!("twelve\n{TRANSCRIPT_DELTA_SENTINEL}\nbody"),
            format!("12\nx{TRANSCRIPT_DELTA_SENTINEL}\nbody"),
            format!("12\n{TRANSCRIPT_DELTA_SENTINEL}"),
        ] {
            assert!(
                parse_remote_transcript_delta(reply.as_bytes()).is_err(),
                "accepted {reply:?}"
            );
        }
    }

    #[test]
    fn parse_codex_status_output_extracts_task_action_and_git() {
        // Head carries the prompt, tail the tool call (newer remote Codex uses
        // `exec_command`/`cmd`), then the git block — all sentinel-framed.
        let head = r#"{"type":"event_msg","payload":{"type":"user_message","message":"检查一下当前改动"}}"#;
        let tail = r#"{"type":"response_item","payload":{"type":"function_call","name":"exec_command","arguments":"{\"cmd\":\"git status\"}"}}"#;
        let combined = format!(
            "{head}\n{CODEX_TAIL_SENTINEL}\n{tail}\n{GIT_SENTINEL}\n{}",
            git_block(
                "# branch.oid abc\n# branch.head main\n# branch.ab +2 -0\n",
                "",
                "",
                "",
            )
        );
        let st = parse_codex_status_output(&combined, "/git/kestrelgen");
        assert_eq!(st.task.as_deref(), Some("检查一下当前改动"));
        assert_eq!(st.action.as_deref(), Some("Run · git status"));
        assert_eq!(st.hint, None, "Codex status is the OSC title, not here");
        let g = st.git.expect("git parsed");
        assert_eq!(g.branch, "main");
        assert_eq!(g.ahead, 2);
    }

    #[test]
    fn remote_codex_cwd_fallback_skips_subagent_rollouts() {
        let script = codex_cwd_fallback_resolve("/git/kestrelgen", Some(42_000));

        assert!(
            script.contains("*\"\\\"cwd\\\":\\\"/git/kestrelgen\\\"\"*"),
            "script must still match the requested cwd: {script}"
        );
        assert!(
            script.contains("[ \"$mt\" -lt 40 ] && continue;"),
            "cwd fallback must ignore rollouts older than the launch cutoff: {script}"
        );
        assert!(
            script.contains("\\\"thread_source\\\":\\\"subagent\\\""),
            "cwd fallback must skip legacy Codex subagent rollouts: {script}"
        );
        assert!(
            script.contains("\\\"source\\\":{\\\"subagent\\\":"),
            "cwd fallback must skip current structured subagent rollouts: {script}"
        );
    }

    #[test]
    fn parse_codex_status_output_distinguishes_missing_empty_and_populated_children() {
        use muxdock_core::agent_dock::ChildAgentStatus;

        let parent = r#"{"timestamp":"2026-08-04T01:00:00Z","type":"session_meta","payload":{"id":"parent-id","cwd":"/git/x","source":"cli"}}"#;
        let child_meta = r#"{"timestamp":"2026-08-04T01:00:01Z","type":"session_meta","payload":{"id":"child-id","cwd":"/git/x","source":{"subagent":{"thread_spawn":{"parent_thread_id":"parent-id","depth":1,"agent_path":"/root/tests","agent_nickname":"Lagrange","agent_role":"worker"}}}}}"#;
        let started = r#"{"timestamp":"2026-08-04T01:00:02Z","type":"event_msg","payload":{"type":"task_started"}}"#;

        let missing = format!("{parent}\n{CODEX_TAIL_SENTINEL}\n{GIT_SENTINEL}\n");
        assert_eq!(
            parse_codex_status_output(&missing, "/git/x").child_agents,
            None
        );

        let empty =
            format!("{parent}\n{CODEX_TAIL_SENTINEL}\n{CODEX_CHILDREN_SENTINEL}\n{GIT_SENTINEL}\n");
        assert_eq!(
            parse_codex_status_output(&empty, "/git/x").child_agents,
            Some(Vec::new())
        );

        let populated = format!(
            "{parent}\n{CODEX_TAIL_SENTINEL}\n{CODEX_CHILDREN_SENTINEL}\n{CODEX_CHILD_SENTINEL}\n{child_meta}\n{started}\n{GIT_SENTINEL}\n"
        );
        let children = parse_codex_status_output(&populated, "/git/x")
            .child_agents
            .unwrap();
        assert_eq!(children.len(), 1);
        assert_eq!(children[0].name, "Lagrange");
        assert_eq!(children[0].status, ChildAgentStatus::Running);
    }

    #[test]
    fn parse_codex_status_output_prefers_newest_prompt_block() {
        // Current Codex writes prompts as `item_completed` / `UserMessage`, and a
        // long turn pushes the prompt out of both 64 KB windows. The prompt
        // block is newest-first (`tac | grep`); a trailing `/goal` is skipped.
        let item = |text: &str| {
            format!(
                r#"{{"type":"event_msg","payload":{{"type":"item_completed","item":{{"type":"UserMessage","id":"i","content":[{{"type":"text","text":"{text}","text_elements":[]}}]}}}}}}"#
            )
        };
        let head = format!(
            "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"sess-1\"}}}}\n{}",
            item("第一个任务")
        );
        let tail = r#"{"type":"response_item","payload":{"type":"function_call","name":"exec_command","arguments":"{\"cmd\":\"cargo test\"}"}}"#;
        let prompts = [item("/goal"), item("最新任务"), item("更早的任务")].join("\n");
        let combined = format!(
            "{head}\n{CODEX_TAIL_SENTINEL}\n{tail}\n{CODEX_CHILDREN_SENTINEL}\n{CODEX_NAME_SENTINEL}\n{CODEX_PROMPT_SENTINEL}\n{prompts}\n{GIT_SENTINEL}\n"
        );

        let st = parse_codex_status_output(&combined, "/home/u/install");
        assert_eq!(st.task.as_deref(), Some("最新任务"));
        assert_eq!(st.action.as_deref(), Some("Run · cargo test"));

        // No `tac` on the remote: an empty prompt block falls back to the head.
        let without_tac = format!(
            "{head}\n{CODEX_TAIL_SENTINEL}\n{tail}\n{CODEX_CHILDREN_SENTINEL}\n{CODEX_NAME_SENTINEL}\n{CODEX_PROMPT_SENTINEL}\n{GIT_SENTINEL}\n"
        );
        assert_eq!(
            parse_codex_status_output(&without_tac, "/home/u/install")
                .task
                .as_deref(),
            Some("第一个任务")
        );
    }

    #[test]
    fn remote_codex_status_script_scans_back_for_both_prompt_shapes() {
        let script = remote_codex_status_script("abc-123", "/home/u/install", None, None, None);
        let prompt_section = script
            .split(CODEX_PROMPT_SENTINEL)
            .nth(1)
            .expect("script must emit the prompt section");
        assert!(
            prompt_section.contains(&format!(
                "tac \"$f\" 2>/dev/null | head -c {}",
                muxdock_core::project_view::codex::LAST_TASK_SCAN_CAP
            )),
            "{prompt_section}"
        );
        assert!(prompt_section.contains(r#"-e '"type":"user_message"'"#));
        assert!(prompt_section.contains(r#"-e '"type":"UserMessage"'"#));
    }

    #[test]
    fn parse_codex_status_output_task_falls_back_to_head() {
        // Long single-turn rollout: the only prompt is in the head, the tail has
        // just the tool call. The task must still surface (the nova kestrelgen bug).
        let head = r#"{"type":"event_msg","payload":{"type":"user_message","message":"总结一下工程现状"}}"#;
        let tail = r#"{"type":"response_item","payload":{"type":"function_call","name":"exec_command","arguments":"{\"cmd\":\"ls\"}"}}"#;
        let combined = format!(
            "{head}\n{CODEX_TAIL_SENTINEL}\n{tail}\n{GIT_SENTINEL}\n{}",
            git_block("", "", "", "")
        );
        let st = parse_codex_status_output(&combined, "/git/kestrelgen");
        assert_eq!(st.task.as_deref(), Some("总结一下工程现状"));
        assert_eq!(st.action.as_deref(), Some("Run · ls"));
    }

    #[test]
    fn parse_codex_status_output_extracts_context_usage_from_tail() {
        let tail = r#"{"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"total_tokens":999999},"last_token_usage":{"total_tokens":204041},"model_context_window":258400}}}"#;
        let combined = format!("{CODEX_TAIL_SENTINEL}\n{tail}\n{GIT_SENTINEL}\n");

        let st = parse_codex_status_output(&combined, "/git/kestrelgen");

        let usage = st
            .usage
            .expect("SSH Codex fast status should carry context usage");
        assert_eq!(usage.used_tokens, 204_041);
        assert_eq!(usage.limit_tokens, 258_400);
    }

    #[test]
    fn parse_codex_status_output_extracts_live_model_and_effort() {
        let tail = r#"{"type":"turn_context","payload":{"model":"gpt-5.6-sol","effort":"medium"}}"#;
        let combined = format!("{CODEX_TAIL_SENTINEL}\n{tail}\n{GIT_SENTINEL}\n");

        let st = parse_codex_status_output(&combined, "/git/kestrelgen");

        assert_eq!(st.model.as_deref(), Some("gpt-5.6-sol"));
        assert_eq!(st.effort.as_deref(), Some("medium"));
    }

    #[test]
    fn parse_codex_status_output_extracts_session_id_from_meta_head() {
        let head = r#"{"timestamp":"2026-07-07T13:52:58.061Z","type":"session_meta","payload":{"session_id":"019f3cda-646c-7720-8bea-f13d29eaae45","id":"019f3cda-646c-7720-8bea-f13d29eaae45","timestamp":"2026-07-07T13:52:53.359Z","cwd":"/git/kestrelgen","thread_source":"user"}}"#;
        let tail = r#"{"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"total_tokens":173102},"model_context_window":258400}}}"#;
        let combined = format!("{head}\n{CODEX_TAIL_SENTINEL}\n{tail}\n{GIT_SENTINEL}\n");

        let st = parse_codex_status_output(&combined, "/git/kestrelgen");

        assert_eq!(
            st.session_id.as_deref(),
            Some("019f3cda-646c-7720-8bea-f13d29eaae45")
        );
    }

    #[test]
    fn parse_codex_status_output_extracts_current_thread_name() {
        let id = "019f3cda-646c-7720-8bea-f13d29eaae45";
        let head = format!(r#"{{"type":"session_meta","payload":{{"id":"{id}"}}}}"#);
        let index = format!(
            r#"{{"id":"{id}","thread_name":"Current thread name","updated_at":"2026-10-05T12:01:00Z"}}"#
        );
        let combined = format!(
            "{head}\n{CODEX_TAIL_SENTINEL}\n{CODEX_NAME_SENTINEL}\n{index}\n{GIT_SENTINEL}\n"
        );

        let st = parse_codex_status_output(&combined, "/git/kestrelgen");

        assert_eq!(st.summary.as_deref(), Some("Current thread name"));
    }

    #[test]
    fn remote_codex_status_script_exit_ignores_best_effort_probes() {
        // `ssh` reports the last command's status and the caller drops all output
        // on non-zero, so a trailing `git rev-parse` in a non-repo cwd (exit 128)
        // used to blank the whole card. See `remote_codex_status_script`.
        for project_path in ["/home/u/not-a-repo", ""] {
            let script = remote_codex_status_script("abc-123", project_path, None, None, None);
            assert!(
                script.ends_with("; true"),
                "script must end in `true` so a failed probe stays exit 0: {script}"
            );
        }
    }

    #[test]
    fn remote_codex_status_script_probes_resume_only_while_armed() {
        let idle = remote_codex_status_script("abc-123", "/git/p", None, None, None);
        assert!(!idle.contains(CODEX_RESUME_SENTINEL));

        let armed =
            remote_codex_status_script("abc-123", "/git/p", None, Some(1_795_690_440_999), None);
        let probe = armed
            .split_once(CODEX_RESUME_SENTINEL)
            .map(|(_, probe)| probe)
            .expect("an armed resume appends the probe");
        assert!(probe.contains("\"$CDIR\"/thread-writer-locks/*.lock"));
        assert!(probe.contains("[ \"$mt\" -lt 1795690440 ]"));
        assert!(
            armed.ends_with("; true"),
            "the probe must not decide the exit status: {armed}"
        );
    }

    #[test]
    fn parse_codex_status_reply_picks_the_resumed_thread_from_the_probe() {
        let current = r#"{"timestamp":"2026-11-25T00:00:00.000Z","type":"session_meta","payload":{"id":"current","timestamp":"2026-11-25T00:00:00.000Z","cwd":"/git/p","thread_source":"user"}}"#;
        let child = r#"{"timestamp":"2026-11-20T00:00:00.000Z","type":"session_meta","payload":{"id":"child","timestamp":"2026-11-20T00:00:00.000Z","cwd":"/git/p","source":{"subagent":{"thread_spawn":{"parent_thread_id":"resumed","depth":1"#;
        let resumed = r#"{"timestamp":"2026-11-23T13:29:06.150Z","type":"session_meta","payload":{"id":"resumed","timestamp":"2026-11-23T13:29:06.150Z","cwd":"/git/p","thread_source":"user","base_instructions":{"text":"cut"#;
        let stdout = format!(
            "{current}\n{CODEX_TAIL_SENTINEL}\n\n{GIT_SENTINEL}\n{}\n{CODEX_RESUME_SENTINEL}\n\
             {CODEX_RESUME_LOCK_MARK} 1795690461\n{child}\n\
             {CODEX_RESUME_LOCK_MARK} 1795690460\n{resumed}\n\n\
             {CODEX_RESUME_WRITTEN_MARK} 1795690470\n{current}\n\n",
            git_block("# branch.head main", "", "", "")
        );
        let mut excluded = std::collections::BTreeSet::new();
        excluded.insert("current".to_string());
        let resume = CodexResumeProbe {
            since_ms: 1_795_690_440_000,
            excluded_ids: &excluded,
        };

        let st = parse_codex_status_reply(&stdout, "/git/p", Some(resume), str::to_owned);

        assert_eq!(st.resumed_session_id.as_deref(), Some("resumed"));
        // The rest still describes the thread the probe was given.
        assert_eq!(st.session_id.as_deref(), Some("current"));
        assert_eq!(st.git.map(|git| git.branch).as_deref(), Some("main"));
        assert!(
            parse_codex_status_reply(&stdout, "/git/p", None, str::to_owned)
                .resumed_session_id
                .is_none()
        );
    }

    #[test]
    fn parse_codex_status_output_keeps_rollout_when_cwd_is_not_a_repo() {
        let head = r#"{"type":"session_meta","payload":{"id":"sess-1","cwd":"/home/u/install"}}"#;
        let tail = r#"{"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"total_tokens":196099},"model_context_window":258400}}}"#;
        let combined = format!(
            "{head}\n{CODEX_TAIL_SENTINEL}\n{tail}\n{GIT_SENTINEL}\n{}",
            git_block("", "", "", "")
        );

        let st = parse_codex_status_output(&combined, "/home/u/install");

        assert_eq!(st.session_id.as_deref(), Some("sess-1"));
        assert_eq!(st.usage.map(|usage| usage.limit_tokens), Some(258_400));
        assert!(st.git.is_none(), "a non-repo cwd has no git line");
    }

    #[test]
    fn parse_codex_status_output_no_rollout_still_parses_git() {
        // Before the id resolves, the rollout section is absent but git runs.
        let combined = format!(
            "{GIT_SENTINEL}\n{}",
            git_block("# branch.head main\n", "", "", "")
        );
        let st = parse_codex_status_output(&combined, "/git/kestrelgen");
        assert_eq!(st.task, None);
        assert_eq!(st.action, None);
        assert!(st.git.is_some());
    }

    #[test]
    fn parse_codex_status_output_empty_is_default() {
        let st = parse_codex_status_output("", "");
        assert_eq!(st.task, None);
        assert_eq!(st.action, None);
        assert!(st.git.is_none());
    }

    #[test]
    fn remote_status_extracts_ai_title_from_matched_tail() {
        use std::collections::{HashMap, HashSet};
        let manifests = r#"{"sessionId":"sid","cwd":"/proj","status":"busy","name":"kebab-name"}"#;
        let transcripts: HashSet<&str> = std::iter::once("sid.jsonl").collect();
        let tail = concat!(
            "{\"type\":\"ai-title\",\"aiTitle\":\"Generated title\",\"sessionId\":\"sid\"}\n",
            "{\"type\":\"last-prompt\",\"lastPrompt\":\"do the thing\"}\n",
        );
        let mut tails: HashMap<&str, &str> = HashMap::new();
        tails.insert("sid.jsonl", tail);
        let st = resolve_remote_status_excluding(
            manifests,
            &transcripts,
            &tails,
            "sid",
            "",
            "/proj",
            &HashSet::new(),
        );
        assert_eq!(st.ai_title.as_deref(), Some("Generated title"));
        assert_eq!(st.summary.as_deref(), Some("kebab-name"));
        assert_eq!(st.task.as_deref(), Some("do the thing"));
    }

    #[test]
    fn remote_status_title_prefers_the_rename_title() {
        use std::collections::{HashMap, HashSet};
        let manifests = r#"{"sessionId":"sid","cwd":"/proj","status":"busy","name":"proj-a1"}"#;
        let transcripts: HashSet<&str> = std::iter::once("sid.jsonl").collect();
        let tail = concat!(
            "{\"type\":\"custom-title\",\"customTitle\":\"SSH 会话检查\",\"sessionId\":\"sid\"}\n",
            "{\"type\":\"ai-title\",\"aiTitle\":\"Generated title\",\"sessionId\":\"sid\"}\n",
        );
        let mut tails: HashMap<&str, &str> = HashMap::new();
        tails.insert("sid.jsonl", tail);
        let st = resolve_remote_status_excluding(
            manifests,
            &transcripts,
            &tails,
            "sid",
            "",
            "/proj",
            &HashSet::new(),
        );
        assert_eq!(st.ai_title.as_deref(), Some("SSH 会话检查"));
    }

    #[test]
    fn probe_timeout_secs_defaults_when_missing() {
        assert_eq!(parse_probe_timeout_secs(""), 20);
        assert_eq!(parse_probe_timeout_secs("[other]\nx = 1\n"), 20);
        assert_eq!(parse_probe_timeout_secs("[remote]\nother_key = 1\n"), 20);
    }

    #[test]
    fn probe_timeout_secs_parses_a_value() {
        assert_eq!(
            parse_probe_timeout_secs("[remote]\nprobe_timeout_secs = 45\n"),
            45
        );
    }

    #[test]
    fn probe_timeout_secs_clamps_out_of_range() {
        assert_eq!(
            parse_probe_timeout_secs("[remote]\nprobe_timeout_secs = 2\n"),
            5
        );
        assert_eq!(
            parse_probe_timeout_secs("[remote]\nprobe_timeout_secs = 9999\n"),
            120
        );
    }

    #[test]
    fn probe_timeout_secs_defaults_on_garbage() {
        assert_eq!(
            parse_probe_timeout_secs("[remote]\nprobe_timeout_secs = \"nope\"\n"),
            20
        );
        assert_eq!(parse_probe_timeout_secs("not valid toml ["), 20);
    }

    #[test]
    fn remote_claude_prompts_parse_from_framed_block() {
        let block = format!(
            "{p}aaaa.jsonl===\n{l1}\n{p}bbbb.jsonl===\n{l2}\n",
            p = TXFILE_SENTINEL_PREFIX,
            l1 = r#"{"type":"user","message":{"role":"user","content":"alpha"}}"#,
            l2 = r#"{"type":"user","message":{"role":"user","content":"beta"}}"#,
        );
        let mut got: Vec<String> = parse_tails_block(&block)
            .into_values()
            .flat_map(muxdock_core::project_view::claude_code::parse_user_prompts)
            .collect();
        got.sort();
        assert_eq!(got, vec!["alpha".to_string(), "beta".to_string()]);
    }

    #[test]
    fn remote_codex_prompts_parse_from_framed_block() {
        let block = format!(
            "{p}r1.jsonl===\n{l}\n",
            p = TXFILE_SENTINEL_PREFIX,
            l = r#"{"payload":{"type":"user_message","message":"do it"}}"#,
        );
        let got: Vec<String> = parse_tails_block(&block)
            .into_values()
            .flat_map(muxdock_core::project_view::codex::parse_user_prompts)
            .map(|e| e.text)
            .collect();
        assert_eq!(got, vec!["do it".to_string()]);
    }

    #[test]
    fn parse_remote_codex_prompt_frames_can_include_slash_commands() {
        let block = format!(
            "{p}rollout-2026-07-03T10-00-00-11111111-2222-3333-4444-555555555555.jsonl===\n{l1}\n{l2}\n",
            p = TXFILE_SENTINEL_PREFIX,
            l1 = r#"{"payload":{"type":"user_message","message":"do it"}}"#,
            l2 = r#"{"payload":{"type":"user_message","message":"/context"}}"#,
        );

        let default = parse_remote_codex_prompt_frames(
            &block,
            muxdock_core::command_palette::SlashCommandPolicy::Exclude,
        );
        assert_eq!(
            default.iter().map(|p| p.text.as_str()).collect::<Vec<_>>(),
            vec!["do it"]
        );

        let with_slash = parse_remote_codex_prompt_frames(
            &block,
            muxdock_core::command_palette::SlashCommandPolicy::Include,
        );
        assert_eq!(
            with_slash
                .iter()
                .map(|p| p.text.as_str())
                .collect::<Vec<_>>(),
            vec!["do it", "/context"]
        );
        assert_eq!(
            with_slash[1].session_id.as_deref(),
            Some("11111111-2222-3333-4444-555555555555")
        );
    }
}
