//! Pure model for the Agent Dock "+ New ▾" launcher popover.
//!
//! Joins the recent-launch list, the project config, and a per-project
//! last-used-agent map into a renderable model. No I/O — the app loads
//! the recent store and passes slices in.

use crate::project_catalog::ResolvedProject;
use crate::project_view::{AgentTool, ProjectTarget};
use std::collections::HashMap;

/// A resumable recent session row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentRow {
    pub project_id: Option<String>,
    pub project_name: String,
    pub agent: AgentTool,
    pub session_id: String,
    /// The session's latest summary (its most recent user prompt), shown as a
    /// muted second line. `None` when no transcript summary is available (e.g.
    /// a fresh launch, or a remote session whose transcript isn't read here) —
    /// the row then renders identity-only, never echoing the project name.
    pub summary: Option<String>,
    /// Kebab session name (chip). `None` ⇒ no chip.
    pub name: Option<String>,
    /// Generated session summary (`ai-title`), shown as a descriptive line.
    pub ai_title: Option<String>,
    /// Context window usage, rendered `used/limit`. `None` ⇒ hidden.
    pub context: Option<crate::agent_dock::SessionUsage>,
    /// `"ssh · <host>"` / `"wsl · <distro>"` for non-local targets; `None` for
    /// Local. Joined from the matching project so a recent SSH session reads
    /// which machine it targets.
    pub target_badge: Option<String>,
    /// A legacy record (no project id) whose name several configured projects
    /// share: the host is unknown, so the row says so and cannot resume.
    pub host_unknown: bool,
    /// Human age, e.g. "2h" (computed from `ts_ms` vs `now_ms`).
    pub age_label: String,
}

/// Which configured project a Recent record belongs to.
#[derive(Debug, Clone, Copy)]
pub enum RecentProject<'a> {
    Found(&'a ResolvedProject),
    /// No project id, and more than one project has the record's name.
    Ambiguous,
    Missing,
}

impl<'a> RecentProject<'a> {
    #[must_use]
    pub fn found(self) -> Option<&'a ResolvedProject> {
        match self {
            Self::Found(project) => Some(project),
            Self::Ambiguous | Self::Missing => None,
        }
    }
}

/// Resolve a Recent record's project.
///
/// A record with a project id belongs to that project only. A legacy record
/// without one joins by name, and only when the name is unique: two projects
/// named `kestrelgen` on different SSH hosts must not be guessed, or the row
/// shows and resumes on the wrong host.
#[must_use]
pub fn resolve_recent_project<'a>(
    projects: &'a [ResolvedProject],
    project_id: Option<&str>,
    project_name: &str,
) -> RecentProject<'a> {
    if let Some(id) = project_id {
        return projects
            .iter()
            .find(|p| p.id == id)
            .map_or(RecentProject::Missing, RecentProject::Found);
    }
    let mut named = projects.iter().filter(|p| p.project.name == project_name);
    match (named.next(), named.next()) {
        (Some(project), None) => RecentProject::Found(project),
        (Some(_), Some(_)) => RecentProject::Ambiguous,
        (None, _) => RecentProject::Missing,
    }
}

/// A "start fresh in this project" row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectRow {
    pub project_id: String,
    pub project_name: String,
    /// `"ssh · <host>"` / `"wsl · <distro>"` for non-local targets; `None`
    /// for Local. Carries the host/distro so an SSH row reads which machine
    /// it targets, not just that it is remote.
    pub target_badge: Option<String>,
    /// The agent the row's primary click launches (last-used, else default).
    pub default_agent: AgentTool,
    /// All selectable agents (the `▾` submenu), stable order.
    pub agents: Vec<AgentTool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LauncherModel {
    pub recent: Vec<RecentRow>,
    pub locations: Vec<LocationRow>,
    pub projects: Vec<ProjectRow>,
}

/// Which launcher popover is open. The header has two separate buttons
/// (`Recent ▾` and `+ New ▾`); only one popover shows at a time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LauncherMenu {
    Recent,
    New,
}

/// A minimal recent record the builder consumes (decoupled from the
/// platform store's `RecentLaunch` so `muxdock-core` doesn't depend on
/// `muxdock-platform`). The app maps `RecentLaunch` → this.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentInput {
    pub project_id: Option<String>,
    pub project_name: String,
    pub agent: AgentTool,
    pub session_id: String,
    /// The session's latest summary (most recent user prompt), if the app
    /// could read it. `None` ⇒ the row renders identity-only.
    pub summary: Option<String>,
    /// Kebab session name (chip). `None` ⇒ no chip.
    pub name: Option<String>,
    /// Generated session summary (`ai-title`), shown as a descriptive line.
    pub ai_title: Option<String>,
    /// Context window usage, rendered `used/limit`. `None` ⇒ hidden.
    pub context: Option<crate::agent_dock::SessionUsage>,
    pub ts_ms: i64,
}

/// A recorded ad-hoc location the app feeds to the builder (decoupled from the
/// platform `RecentLocation` so `muxdock-core` stays free of `muxdock-platform`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocationInput {
    pub target: ProjectTarget,
    pub path: String,
    pub last_agent: AgentTool,
    /// True only when the controller can establish that the location is gone.
    /// Remote targets remain false unless a future remote probe proves it.
    pub is_missing: bool,
}

/// A "relaunch fresh in this ad-hoc location" row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocationRow {
    /// Display name = the path's last segment.
    pub name: String,
    pub path: String,
    pub target: ProjectTarget,
    /// `"ssh · <host>"` / `"wsl · <distro>"` for non-local targets; `None`
    /// for Local. Carries the host/distro so an SSH row reads which machine
    /// it targets, not just that it is remote.
    pub target_badge: Option<String>,
    /// A known-missing location stays visible in the MRU but cannot launch.
    pub is_missing: bool,
    pub default_agent: AgentTool,
    /// All selectable agents (the `▾` submenu), stable order.
    pub agents: Vec<AgentTool>,
}

/// The three agents a launcher surface can start, in stable display order.
pub const ALL_AGENTS: [AgentTool; 3] =
    [AgentTool::ClaudeCode, AgentTool::Codex, AgentTool::OpenCode];

#[must_use]
pub fn build_launcher_model<S: std::hash::BuildHasher>(
    recent: &[RecentInput],
    locations: &[LocationInput],
    projects: &[ResolvedProject],
    last_agent: &HashMap<String, AgentTool, S>,
    now_ms: i64,
) -> LauncherModel {
    let recent_rows = recent
        .iter()
        .map(|r| {
            let project =
                resolve_recent_project(projects, r.project_id.as_deref(), &r.project_name);
            RecentRow {
                project_id: r.project_id.clone(),
                project_name: r.project_name.clone(),
                agent: r.agent.clone(),
                session_id: r.session_id.clone(),
                summary: r.summary.clone(),
                name: r.name.clone(),
                ai_title: r.ai_title.clone(),
                context: r.context,
                target_badge: project
                    .found()
                    .and_then(|p| target_badge(&p.project.target)),
                host_unknown: matches!(project, RecentProject::Ambiguous),
                age_label: age_label(r.ts_ms, now_ms),
            }
        })
        .collect();

    let location_rows = locations
        .iter()
        .map(|l| LocationRow {
            name: crate::project_view::last_path_segment(&l.path).to_string(),
            path: l.path.clone(),
            target: l.target.clone(),
            target_badge: target_badge(&l.target),
            is_missing: l.is_missing,
            default_agent: l.last_agent.clone(),
            agents: ALL_AGENTS.to_vec(),
        })
        .collect();

    let project_rows = projects
        .iter()
        .map(|p| ProjectRow {
            project_id: p.id.clone(),
            project_name: p.project.name.clone(),
            target_badge: target_badge(&p.project.target),
            default_agent: last_agent
                .get(&p.id)
                .or_else(|| last_agent.get(&p.project.name))
                .cloned()
                .unwrap_or(AgentTool::ClaudeCode),
            agents: ALL_AGENTS.to_vec(),
        })
        .collect();

    LauncherModel {
        recent: recent_rows,
        locations: location_rows,
        projects: project_rows,
    }
}

fn target_badge(target: &ProjectTarget) -> Option<String> {
    match target {
        ProjectTarget::Local => None,
        ProjectTarget::Wsl { distro } => Some(format!("wsl \u{00B7} {distro}")),
        ProjectTarget::Ssh { host, port, .. } => Some(port.map_or_else(
            || format!("ssh \u{00B7} {host}"),
            |p| format!("ssh \u{00B7} {host}:{p}"),
        )),
    }
}

/// Compact `used/limit` context label, e.g. `38k/1M`.
///
/// Whole-unit only: `k` for ≥1000 (floored), `M` for ≥`1_000_000` (floored),
/// raw below 1000.
#[must_use]
pub fn format_context(usage: crate::agent_dock::SessionUsage) -> String {
    fn compact(n: u64) -> String {
        if n >= 1_000_000 {
            format!("{}M", n / 1_000_000)
        } else if n >= 1_000 {
            format!("{}k", n / 1_000)
        } else {
            n.to_string()
        }
    }
    format!(
        "{}/{}",
        compact(usage.used_tokens),
        compact(usage.limit_tokens)
    )
}

/// Compact age label from epoch-ms. Mirrors the sidebar's `format_age`
/// thresholds (now/m/h/d/w).
fn age_label(ts_ms: i64, now_ms: i64) -> String {
    let secs = ((now_ms - ts_ms).max(0) / 1000).cast_unsigned();
    if secs < 60 {
        "now".to_string()
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86_400 {
        format!("{}h", secs / 3600)
    } else if secs < 604_800 {
        format!("{}d", secs / 86_400)
    } else {
        format!("{}w", secs / 604_800)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project_view::Project;
    use std::collections::HashMap;

    fn proj(name: &str, target: ProjectTarget) -> ResolvedProject {
        ResolvedProject {
            id: format!("project-{name}"),
            project: Project {
                name: name.to_string(),
                path: format!("/p/{name}"),
                target,
            },
        }
    }

    fn ssh(host: &str) -> ProjectTarget {
        ProjectTarget::Ssh {
            host: host.to_string(),
            user: "u".to_string(),
            port: None,
        }
    }

    fn recent(project_id: Option<&str>, project_name: &str) -> RecentInput {
        RecentInput {
            project_id: project_id.map(str::to_owned),
            project_name: project_name.to_string(),
            agent: AgentTool::Codex,
            session_id: "s".to_string(),
            summary: None,
            name: None,
            ai_title: None,
            context: None,
            ts_ms: 0,
        }
    }

    #[test]
    fn same_named_projects_on_two_hosts_are_not_guessed() {
        // Two `kestrelgen` projects at the same path on nova and vega.
        let mut nova = proj("kestrelgen", ssh("nova"));
        nova.id = "project-nova".into();
        let mut vega = proj("kestrelgen", ssh("vega"));
        vega.id = "project-vega".into();
        let projects = vec![nova, vega, proj("muxdock", ProjectTarget::Local)];

        let by_id = resolve_recent_project(&projects, Some("project-vega"), "kestrelgen");
        assert_eq!(by_id.found().map(|p| p.id.as_str()), Some("project-vega"));
        assert!(matches!(
            resolve_recent_project(&projects, None, "kestrelgen"),
            RecentProject::Ambiguous
        ));
        assert_eq!(
            resolve_recent_project(&projects, None, "muxdock")
                .found()
                .map(|p| p.id.as_str()),
            Some("project-muxdock")
        );
        assert!(matches!(
            resolve_recent_project(&projects, Some("project-gone"), "muxdock"),
            RecentProject::Missing
        ));

        let rows = build_launcher_model(
            &[
                recent(Some("project-vega"), "kestrelgen"),
                recent(None, "kestrelgen"),
            ],
            &[],
            &projects,
            &HashMap::new(),
            0,
        )
        .recent;
        assert_eq!(rows[0].target_badge.as_deref(), Some("ssh \u{00B7} vega"));
        assert!(!rows[0].host_unknown);
        assert_eq!(
            rows[1].target_badge, None,
            "no guessed host for a legacy row"
        );
        assert!(rows[1].host_unknown);
    }

    #[test]
    fn target_badges_by_kind() {
        let projects = vec![
            proj("a", ProjectTarget::Local),
            proj(
                "b",
                ProjectTarget::Wsl {
                    distro: "Ubuntu".to_string(),
                },
            ),
            proj(
                "c",
                ProjectTarget::Ssh {
                    host: "h".to_string(),
                    user: "u".to_string(),
                    port: None,
                },
            ),
        ];
        let m = build_launcher_model(&[], &[] as &[LocationInput], &projects, &HashMap::new(), 0);
        assert_eq!(m.projects[0].target_badge, None);
        assert_eq!(
            m.projects[1].target_badge.as_deref(),
            Some("wsl \u{00B7} Ubuntu")
        );
        assert_eq!(
            m.projects[2].target_badge.as_deref(),
            Some("ssh \u{00B7} h")
        );
    }

    #[test]
    fn default_agent_falls_back_to_claude_code() {
        let projects = vec![proj("a", ProjectTarget::Local)];
        let m = build_launcher_model(&[], &[] as &[LocationInput], &projects, &HashMap::new(), 0);
        assert_eq!(m.projects[0].default_agent, AgentTool::ClaudeCode);
    }

    #[test]
    fn default_agent_uses_last_used() {
        let projects = vec![proj("a", ProjectTarget::Local)];
        let mut last = HashMap::new();
        last.insert("a".to_string(), AgentTool::Codex);
        let m = build_launcher_model(&[], &[] as &[LocationInput], &projects, &last, 0);
        assert_eq!(m.projects[0].default_agent, AgentTool::Codex);
    }

    #[test]
    fn recent_row_age_label_hours() {
        let recent = vec![RecentInput {
            project_id: None,
            project_name: "a".to_string(),
            agent: AgentTool::ClaudeCode,
            session_id: "x".to_string(),
            summary: None,
            name: None,
            ai_title: None,
            context: None,
            ts_ms: 0,
        }];
        let m = build_launcher_model(
            &recent,
            &[] as &[LocationInput],
            &[],
            &HashMap::new(),
            7_200_000,
        ); // 2h
        assert_eq!(m.recent[0].age_label, "2h");
    }

    #[test]
    fn recent_row_carries_summary_and_ssh_badge_from_project() {
        let projects = vec![proj(
            "api",
            ProjectTarget::Ssh {
                host: "box".to_string(),
                user: "u".to_string(),
                port: None,
            },
        )];
        let recent = vec![RecentInput {
            project_id: None,
            project_name: "api".to_string(),
            agent: AgentTool::ClaudeCode,
            session_id: "x".to_string(),
            summary: Some("fix the auth bug".to_string()),
            name: None,
            ai_title: None,
            context: None,
            ts_ms: 0,
        }];
        let m = build_launcher_model(
            &recent,
            &[] as &[LocationInput],
            &projects,
            &HashMap::new(),
            0,
        );
        assert_eq!(m.recent[0].summary.as_deref(), Some("fix the auth bug"));
        assert_eq!(
            m.recent[0].target_badge.as_deref(),
            Some("ssh \u{00B7} box")
        );
    }

    #[test]
    fn recent_row_no_badge_for_unknown_or_local_project() {
        let projects = vec![proj("a", ProjectTarget::Local)];
        let recent = vec![
            RecentInput {
                project_id: None,
                project_name: "a".to_string(),
                agent: AgentTool::ClaudeCode,
                session_id: "x".to_string(),
                summary: None,
                name: None,
                ai_title: None,
                context: None,
                ts_ms: 0,
            },
            RecentInput {
                project_id: None,
                project_name: "gone".to_string(),
                agent: AgentTool::ClaudeCode,
                session_id: "y".to_string(),
                summary: None,
                name: None,
                ai_title: None,
                context: None,
                ts_ms: 0,
            },
        ];
        let m = build_launcher_model(
            &recent,
            &[] as &[LocationInput],
            &projects,
            &HashMap::new(),
            0,
        );
        assert_eq!(m.recent[0].target_badge, None); // local
        assert_eq!(m.recent[1].target_badge, None); // unknown project
    }

    #[test]
    fn locations_become_rows_with_leaf_name_and_badge() {
        let locations = vec![
            LocationInput {
                target: ProjectTarget::Local,
                path: "/home/me/scratch".into(),
                last_agent: AgentTool::Codex,
                is_missing: true,
            },
            LocationInput {
                target: ProjectTarget::Ssh {
                    host: "box".into(),
                    user: "me".into(),
                    port: Some(2022),
                },
                path: "/srv/api".into(),
                last_agent: AgentTool::ClaudeCode,
                is_missing: false,
            },
        ];
        let m = build_launcher_model(&[], &locations, &[], &HashMap::new(), 0);
        assert_eq!(m.locations.len(), 2);
        assert_eq!(m.locations[0].name, "scratch");
        assert_eq!(m.locations[0].target_badge, None);
        assert!(m.locations[0].is_missing);
        assert_eq!(m.locations[0].default_agent, AgentTool::Codex);
        assert_eq!(m.locations[1].name, "api");
        assert_eq!(
            m.locations[1].target_badge.as_deref(),
            Some("ssh \u{00B7} box:2022")
        );
    }

    #[test]
    fn format_context_uses_compact_units() {
        use crate::agent_dock::SessionUsage;
        assert_eq!(
            format_context(SessionUsage {
                used_tokens: 38_000,
                limit_tokens: 1_000_000
            }),
            "38k/1M"
        );
        assert_eq!(
            format_context(SessionUsage {
                used_tokens: 152_300,
                limit_tokens: 200_000
            }),
            "152k/200k"
        );
        assert_eq!(
            format_context(SessionUsage {
                used_tokens: 512,
                limit_tokens: 200_000
            }),
            "512/200k"
        );
    }

    #[test]
    fn recent_row_carries_name_aititle_and_context() {
        use crate::agent_dock::SessionUsage;
        let recent = vec![RecentInput {
            project_id: None,
            project_name: "api".to_string(),
            agent: AgentTool::ClaudeCode,
            session_id: "x".to_string(),
            summary: Some("latest prompt".to_string()),
            name: Some("fix-auth".to_string()),
            ai_title: Some("Fix the auth bug".to_string()),
            context: Some(SessionUsage {
                used_tokens: 38_000,
                limit_tokens: 1_000_000,
            }),
            ts_ms: 0,
        }];
        let m = build_launcher_model(&recent, &[] as &[LocationInput], &[], &HashMap::new(), 0);
        assert_eq!(m.recent[0].name.as_deref(), Some("fix-auth"));
        assert_eq!(m.recent[0].ai_title.as_deref(), Some("Fix the auth bug"));
        assert_eq!(m.recent[0].summary.as_deref(), Some("latest prompt"));
        assert_eq!(m.recent[0].context.map(|c| c.used_tokens), Some(38_000));
    }
}
