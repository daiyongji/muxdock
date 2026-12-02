//! Pure model + fuzzy scorer for the command palette (Ctrl+Shift+P).
//!
//! No I/O: the bin assembles inputs (open sessions, the focused project's
//! stored session catalog, launcher model, and prompt history) and this module
//! ranks/filters them.

use crate::agent_dock::launcher::{LauncherModel, RecentRow};
use crate::dock::SessionId;
use crate::project_view::{AgentTool, ProjectTarget, SessionEntry};

/// Case-insensitive subsequence fuzzy score. `None` when `query` is not a
/// subsequence of `haystack`; higher is a better match. Empty query → `Some(0)`.
///
/// Bonuses: a contiguous run of matches, a match at a word start (string start
/// or just after a separator), and shorter haystacks. Pure and allocation-light.
#[must_use]
pub fn score(query: &str, haystack: &str) -> Option<i32> {
    if query.is_empty() {
        return Some(0);
    }
    let q: Vec<char> = query.chars().flat_map(char::to_lowercase).collect();
    let h: Vec<char> = haystack.chars().flat_map(char::to_lowercase).collect();
    let mut qi = 0usize;
    let mut total: i32 = 0;
    let mut run: i32 = 0;
    let mut prev: Option<usize> = None;
    for (hi, &hc) in h.iter().enumerate() {
        if qi < q.len() && hc == q[qi] {
            let mut pts = 1;
            if prev == Some(hi.wrapping_sub(1)) {
                run += 1;
                pts += run * 2;
            } else {
                run = 0;
            }
            let word_start = hi == 0
                || matches!(
                    h.get(hi - 1),
                    Some(' ' | '/' | '\\' | '_' | '-' | '.' | ':')
                );
            if word_start {
                pts += 4;
            }
            total += pts;
            prev = Some(hi);
            qi += 1;
        }
    }
    if qi == q.len() {
        total -= i32::try_from(h.len()).unwrap_or(i32::MAX) / 16;
        Some(total)
    } else {
        None
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn empty_query_matches_anything() {
        assert_eq!(score("", "whatever"), Some(0));
    }

    #[test]
    fn non_subsequence_is_none() {
        assert!(score("xyz", "agent_dock").is_none());
        assert!(score("dockk", "dock").is_none());
    }

    #[test]
    fn subsequence_matches() {
        assert!(score("ad", "agent_dock").is_some());
        assert!(score("dock", "dock").is_some());
    }

    #[test]
    fn exact_short_beats_scattered_long() {
        let exact = score("plan", "plan").unwrap();
        let scattered = score("plan", "placeholder analysis").unwrap();
        assert!(exact > scattered, "exact={exact} scattered={scattered}");
    }

    #[test]
    fn contiguous_beats_gapped() {
        let contig = score("dock", "dock widget").unwrap();
        let gapped = score("dock", "dxoxcxk").unwrap();
        assert!(contig > gapped, "contig={contig} gapped={gapped}");
    }

    #[test]
    fn word_start_beats_midword() {
        // 'd' at a word start (after space) scores higher than a mid-word 'd'.
        let start = score("d", "a dock").unwrap();
        let mid = score("d", "aardvark").unwrap();
        assert!(start > mid, "start={start} mid={mid}");
    }

    #[test]
    fn is_case_insensitive() {
        assert!(score("DOCK", "agent_dock").is_some());
    }
}

/// Newest-kept prompt-history size after dedup.
///
/// Generous so several days of a project's prompts survive the cap (the
/// empty-query view still shows only `EMPTY_SECTION_CAP`; typing fuzzy-filters
/// the whole set).
pub const PROMPT_CAP: usize = 1000;
/// Per-category cap for the empty-query grouped view.
pub const EMPTY_SECTION_CAP: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PaletteCategory {
    Content,
    Session,
    Launch,
    Prompt,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PaletteAction {
    /// Read cached content without launching a process.
    PreviewCachedContent(String),
    /// Open the exact live session or recorded target/tool/native id.
    OpenCachedSession(String),
    /// Switch to an already-open session's tab.
    ActivateSession(SessionId),
    /// Resume a recent session by its index into `recent_store.load()` — the
    /// same index `Message::LauncherResumeRecent` consumes.
    ResumeRecent(usize),
    LaunchProject {
        project_id: String,
        agent: AgentTool,
    },
    LaunchLocation {
        target: ProjectTarget,
        path: String,
        agent: AgentTool,
    },
    /// Inject this full (untruncated) prompt into the focused session, un-sent.
    InjectPrompt(String),
    /// Open the session this prompt came from — jump to its tab if already open,
    /// else resume it (`--resume <id>`) in the focused session's project/tool.
    OpenSession { session_id: String },
    /// Resume a stored session discovered from the focused project's complete
    /// session catalog. The tool is explicit because the catalog spans agents.
    OpenHistoricalSession { session_id: String, tool: AgentTool },
    /// Open the Settings overlay.
    OpenSettings,
    /// Open the transient bearer-invite dialog for a relayed live session.
    JoinLiveSession,
    /// Open the one-click Agent Bridge loopback self-test.
    AgentBridgeTest,
    /// Open the scheduled-input dialog for the focused owned Agent session.
    ScheduleInput,
}

/// An open session the bin shapes for the Session category.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenSessionInput {
    pub id: SessionId,
    /// Agent transcript id when it has resolved. Used to merge the live row
    /// with the same entry from the stored session catalog.
    pub session_id: Option<String>,
    pub title: String,
    pub subtitle: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteItem {
    pub category: PaletteCategory,
    pub label: String,
    pub subtitle: Option<String>,
    pub action: PaletteAction,
    /// Optional secondary action (Alt+Enter / row button). Prompts with a known
    /// session set this to [`PaletteAction::OpenSession`]; everything else `None`.
    pub secondary: Option<PaletteAction>,
}

impl PaletteItem {
    /// The text a query is scored against: label plus subtitle, so typing a
    /// host/agent/age token in the subtitle still matches.
    #[must_use]
    pub fn haystack(&self) -> String {
        self.subtitle
            .as_ref()
            .map_or_else(|| self.label.clone(), |s| format!("{} {}", self.label, s))
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PaletteModel {
    pub items: Vec<PaletteItem>,
}

/// A past user prompt plus the time it was entered.
///
/// `ts_ms` is epoch **milliseconds** when the source records it (Claude's
/// `history.jsonl` carries a numeric `timestamp`; Codex rollouts carry an ISO
/// `timestamp`), else `None` — in which case no time is shown for that row.
///
/// `session_id` is the session this prompt belongs to, when the source records
/// it (Claude's `history.jsonl` carries a `sessionId` per line; a Codex rollout
/// file *is* one session, so the caller tags each prompt with the rollout
/// filename's id). `None` when unknown — that row offers no open-session action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptEntry {
    pub ts_ms: Option<i64>,
    pub text: String,
    pub session_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlashCommandPolicy {
    Exclude,
    Include,
}

impl SlashCommandPolicy {
    #[must_use]
    pub fn allows(self, text: &str) -> bool {
        match self {
            Self::Exclude => !text.starts_with('/'),
            Self::Include => true,
        }
    }
}

/// Compact Chinese relative time for a prompt's epoch-ms timestamp against
/// `now_ms`: `刚刚 / 5分钟前 / 3小时前 / 昨天 / 5天前 / 2周前 / 3个月前 / 1年前`.
///
/// A future timestamp (clock skew) reads `刚刚`. Months/years are approximate
/// (30/365-day buckets) — this is a "how long ago" hint, not a calendar date,
/// so no date dependency is needed.
#[must_use]
pub fn format_relative_zh(ts_ms: i64, now_ms: i64) -> String {
    let secs = (now_ms - ts_ms) / 1000;
    if secs < 60 {
        return "刚刚".to_string();
    }
    let mins = secs / 60;
    if mins < 60 {
        return format!("{mins}分钟前");
    }
    let hours = mins / 60;
    if hours < 24 {
        return format!("{hours}小时前");
    }
    let days = hours / 24;
    if days == 1 {
        return "昨天".to_string();
    }
    if days < 7 {
        return format!("{days}天前");
    }
    if days < 30 {
        return format!("{}周前", days / 7);
    }
    if days < 365 {
        return format!("{}个月前", days / 30);
    }
    format!("{}年前", days / 365)
}

/// Dedup consecutive identical prompts, drop empties, keep the newest `cap`.
///
/// Input is oldest→newest; output preserves that order. The caller
/// (`collect_prompt_history`) reverses to newest-first for display. Dedup is on
/// the trimmed text; the first entry of a consecutive run keeps its timestamp.
#[must_use]
pub fn dedup_and_cap(prompts: Vec<PromptEntry>, cap: usize) -> Vec<PromptEntry> {
    let mut out: Vec<PromptEntry> = Vec::new();
    for p in prompts {
        let t = p.text.trim();
        if t.is_empty() {
            continue;
        }
        if out.last().map(|e| e.text.as_str()) == Some(t) {
            continue;
        }
        out.push(PromptEntry {
            ts_ms: p.ts_ms,
            text: t.to_string(),
            session_id: p.session_id,
        });
    }
    if out.len() > cap {
        out = out.split_off(out.len() - cap);
    }
    out
}

fn cat_priority(c: PaletteCategory) -> u8 {
    match c {
        PaletteCategory::Content => 3,
        PaletteCategory::Session => 0,
        PaletteCategory::Launch => 1,
        PaletteCategory::Prompt => 2,
    }
}

fn open_session_item(session: &OpenSessionInput, historical: Option<&SessionEntry>) -> PaletteItem {
    let label = historical
        .filter(|entry| !entry.title.trim().is_empty())
        .map_or_else(|| session.title.clone(), |entry| clip_prompt(&entry.title));
    let subtitle = historical.map_or_else(
        || session.subtitle.clone(),
        |_| {
            session.subtitle.as_ref().map_or_else(
                || Some(session.title.clone()),
                |sub| Some(format!("{} · {sub}", session.title)),
            )
        },
    );
    PaletteItem {
        category: PaletteCategory::Session,
        label,
        subtitle,
        action: PaletteAction::ActivateSession(session.id),
        secondary: None,
    }
}

fn recent_session_item(
    index: usize,
    recent: &RecentRow,
    historical: Option<&SessionEntry>,
) -> PaletteItem {
    let existing_identity = recent
        .ai_title
        .as_ref()
        .or(recent.name.as_ref())
        .or(recent.summary.as_ref());
    let label = historical
        .filter(|entry| !entry.title.trim().is_empty())
        .map(|entry| clip_prompt(&entry.title))
        .or_else(|| existing_identity.cloned())
        .unwrap_or_else(|| recent.project_name.clone());
    let mut subtitle = format!("{} · {}", recent.project_name, recent.agent.display_name());
    if let Some(badge) = &recent.target_badge {
        subtitle.push_str(" · ");
        subtitle.push_str(badge);
    } else if recent.host_unknown {
        subtitle.push_str(" · 主机不明");
    }
    subtitle.push_str(" · ");
    subtitle.push_str(&recent.age_label);
    if let Some(identity) = existing_identity
        && identity != &label
    {
        subtitle.push_str(" · ");
        subtitle.push_str(&clip_prompt(identity));
    }
    PaletteItem {
        category: PaletteCategory::Session,
        label,
        subtitle: Some(subtitle),
        action: PaletteAction::ResumeRecent(index),
        secondary: None,
    }
}

fn historical_session_item(entry: &SessionEntry, now_ms: i64) -> PaletteItem {
    let label = if entry.title.trim().is_empty() {
        entry.id.clone()
    } else {
        clip_prompt(&entry.title)
    };
    let age = entry
        .updated_at
        .duration_since(std::time::UNIX_EPOCH)
        .ok()
        .and_then(|duration| i64::try_from(duration.as_millis()).ok())
        .map(|updated_ms| format_relative_zh(updated_ms, now_ms));
    let subtitle = age.map_or_else(
        || Some(entry.tool.display_name().to_string()),
        |age| Some(format!("{} · {age}", entry.tool.display_name())),
    );
    PaletteItem {
        category: PaletteCategory::Session,
        label,
        subtitle,
        action: PaletteAction::OpenHistoricalSession {
            session_id: entry.id.clone(),
            tool: entry.tool.clone(),
        },
        secondary: None,
    }
}

fn build_session_items(
    open: &[OpenSessionInput],
    launcher: &LauncherModel,
    history: &[SessionEntry],
    now_ms: i64,
) -> Vec<PaletteItem> {
    use std::collections::{HashMap, HashSet};

    // History is newest-first. Iterate it in reverse when building the map so
    // a duplicate transcript id resolves back to the newest catalog entry.
    let history_by_id: HashMap<&str, &SessionEntry> = history
        .iter()
        .rev()
        .filter(|entry| !entry.id.is_empty())
        .map(|entry| (entry.id.as_str(), entry))
        .collect();
    let mut represented_ids = HashSet::<String>::new();
    let mut items = Vec::new();

    for session in open {
        let historical = session
            .session_id
            .as_deref()
            .filter(|id| !id.is_empty())
            .and_then(|id| {
                represented_ids.insert(id.to_string());
                history_by_id.get(id).copied()
            });
        items.push(open_session_item(session, historical));
    }
    for (index, recent) in launcher.recent.iter().enumerate() {
        if !recent.session_id.is_empty() && !represented_ids.insert(recent.session_id.clone()) {
            continue;
        }
        let historical = history_by_id.get(recent.session_id.as_str()).copied();
        items.push(recent_session_item(index, recent, historical));
    }
    for entry in history {
        if entry.id.is_empty() || !represented_ids.insert(entry.id.clone()) {
            continue;
        }
        items.push(historical_session_item(entry, now_ms));
    }
    items
}

/// Assemble all palette items from the bin's data. `history` and `prompts`
/// are newest-first; `now_ms` is the current wall-clock epoch-ms used to
/// render relative times.
#[must_use]
pub fn build_palette_model(
    open: &[OpenSessionInput],
    launcher: &LauncherModel,
    history: &[SessionEntry],
    prompts: &[PromptEntry],
    now_ms: i64,
) -> PaletteModel {
    // Session: open sessions first, then resumable recents, then the focused
    // project's complete stored catalog. Merge matching ids so the same live
    // or recent session does not appear twice.
    let mut items = build_session_items(open, launcher, history, now_ms);

    // Launch: projects, then ad-hoc locations.
    for p in &launcher.projects {
        items.push(PaletteItem {
            category: PaletteCategory::Launch,
            label: p.project_name.clone(),
            subtitle: p.target_badge.clone(),
            action: PaletteAction::LaunchProject {
                project_id: p.project_id.clone(),
                agent: p.default_agent.clone(),
            },
            secondary: None,
        });
    }
    for l in &launcher.locations {
        items.push(PaletteItem {
            category: PaletteCategory::Launch,
            label: l.name.clone(),
            subtitle: l.target_badge.clone().or_else(|| Some(l.path.clone())),
            action: PaletteAction::LaunchLocation {
                target: l.target.clone(),
                path: l.path.clone(),
                agent: l.default_agent.clone(),
            },
            secondary: None,
        });
    }

    // Static commands (app-level actions that don't require a session).
    items.push(PaletteItem {
        category: PaletteCategory::Launch,
        label: "Join Live Session...".to_string(),
        subtitle: Some("Connect with a MuxDock invite".to_string()),
        action: PaletteAction::JoinLiveSession,
        secondary: None,
    });
    items.push(PaletteItem {
        category: PaletteCategory::Launch,
        label: "Test Agent Bridge".to_string(),
        subtitle: Some("Run an encrypted local Host ↔ Client smoke test".to_string()),
        action: PaletteAction::AgentBridgeTest,
        secondary: None,
    });
    items.push(PaletteItem {
        category: PaletteCategory::Launch,
        label: "Settings".to_string(),
        subtitle: Some("Open settings".to_string()),
        action: PaletteAction::OpenSettings,
        secondary: None,
    });

    // Prompt history (already newest-first). The subtitle is the relative time.
    // A prompt with a known session offers an open-session secondary action.
    for p in prompts {
        items.push(PaletteItem {
            category: PaletteCategory::Prompt,
            label: clip_prompt(&p.text),
            subtitle: p.ts_ms.map(|ts| format_relative_zh(ts, now_ms)),
            action: PaletteAction::InjectPrompt(p.text.clone()),
            secondary: p
                .session_id
                .clone()
                .map(|session_id| PaletteAction::OpenSession { session_id }),
        });
    }

    PaletteModel { items }
}

/// Single-line display clip of a prompt (full text rides the action).
fn clip_prompt(s: &str) -> String {
    let one_line: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut cap = one_line.len().min(120);
    while !one_line.is_char_boundary(cap) {
        cap -= 1;
    }
    if cap < one_line.len() {
        format!("{}…", &one_line[..cap])
    } else {
        one_line
    }
}

/// Ranked item indices. Empty query → category-grouped source order, capped per
/// section. Non-empty → flat by score desc, tie-broken by category then order.
#[must_use]
pub fn rank(model: &PaletteModel, query: &str, active: Option<PaletteCategory>) -> Vec<usize> {
    let in_scope = |c: PaletteCategory| active.is_none_or(|a| a == c);
    if query.trim().is_empty() {
        // Scoping to a single category via the pill means "browse all of this
        // one", so show the full category uncapped; the per-section cap only
        // keeps the unscoped "All" multi-section view compact.
        let section_cap = if active.is_some() {
            usize::MAX
        } else {
            EMPTY_SECTION_CAP
        };
        let mut out = Vec::new();
        for cat in [
            PaletteCategory::Content,
            PaletteCategory::Session,
            PaletteCategory::Launch,
            PaletteCategory::Prompt,
        ] {
            if !in_scope(cat) {
                continue;
            }
            out.extend(
                model
                    .items
                    .iter()
                    .enumerate()
                    .filter(|(_, it)| it.category == cat)
                    .take(section_cap)
                    .map(|(i, _)| i),
            );
        }
        return out;
    }
    let mut scored: Vec<(usize, i32)> = model
        .items
        .iter()
        .enumerate()
        .filter(|(_, it)| in_scope(it.category))
        .filter_map(|(i, it)| score(query, &it.haystack()).map(|s| (i, s)))
        .collect();
    scored.sort_by(|a, b| {
        b.1.cmp(&a.1)
            .then(
                cat_priority(model.items[a.0].category)
                    .cmp(&cat_priority(model.items[b.0].category)),
            )
            .then(a.0.cmp(&b.0))
    });
    scored.into_iter().map(|(i, _)| i).collect()
}

#[cfg(test)]
mod model_tests {
    use super::*;

    fn model() -> PaletteModel {
        PaletteModel {
            items: vec![
                PaletteItem {
                    category: PaletteCategory::Session,
                    label: "plan".into(),
                    subtitle: Some("plan · claude · 2h".into()),
                    action: PaletteAction::ActivateSession(SessionId(0)),
                    secondary: None,
                },
                PaletteItem {
                    category: PaletteCategory::Launch,
                    label: "mytrade".into(),
                    subtitle: None,
                    action: PaletteAction::LaunchProject {
                        project_id: "project-mytrade".into(),
                        agent: AgentTool::Codex,
                    },
                    secondary: None,
                },
                PaletteItem {
                    category: PaletteCategory::Prompt,
                    label: "fix the auth bug".into(),
                    subtitle: None,
                    action: PaletteAction::InjectPrompt("fix the auth bug".into()),
                    secondary: None,
                },
            ],
        }
    }

    #[test]
    fn empty_query_groups_by_category_in_order() {
        let r = rank(&model(), "", None);
        assert_eq!(r, vec![0, 1, 2]);
    }

    #[test]
    fn active_category_scopes_empty_query() {
        let r = rank(&model(), "", Some(PaletteCategory::Launch));
        assert_eq!(r, vec![1]);
    }

    #[test]
    fn scoped_empty_query_shows_full_category_uncapped() {
        // A model with more prompts than the per-section cap.
        let n = EMPTY_SECTION_CAP + 4;
        let items: Vec<PaletteItem> = (0..n)
            .map(|i| PaletteItem {
                category: PaletteCategory::Prompt,
                label: format!("prompt {i}"),
                subtitle: None,
                action: PaletteAction::InjectPrompt(format!("prompt {i}")),
                secondary: None,
            })
            .collect();
        let model = PaletteModel { items };
        // Pill scoped to Prompt + empty query: browse the whole category.
        let scoped = rank(&model, "", Some(PaletteCategory::Prompt));
        assert_eq!(scoped.len(), n);
        // Unscoped "All" empty query: still capped per section for compactness.
        let unscoped = rank(&model, "", None);
        assert_eq!(unscoped.len(), EMPTY_SECTION_CAP);
    }

    #[test]
    fn query_filters_and_ranks() {
        let r = rank(&model(), "plan", None);
        assert_eq!(r, vec![0]); // only the session matches "plan"
    }

    #[test]
    fn query_matches_subtitle_token() {
        let r = rank(&model(), "claude", None);
        assert_eq!(r, vec![0]); // "claude" only in the session subtitle
    }

    fn pe(text: &str) -> PromptEntry {
        PromptEntry {
            ts_ms: None,
            text: text.into(),
            session_id: None,
        }
    }

    fn texts(v: &[PromptEntry]) -> Vec<&str> {
        v.iter().map(|e| e.text.as_str()).collect()
    }

    #[test]
    fn dedup_drops_consecutive_and_empties() {
        let v = dedup_and_cap(vec![pe("a"), pe("a"), pe(""), pe(" b "), pe("a")], 10);
        assert_eq!(texts(&v), vec!["a", "b", "a"]);
    }

    #[test]
    fn dedup_keeps_newest_cap() {
        let v = dedup_and_cap(vec![pe("1"), pe("2"), pe("3")], 2);
        assert_eq!(texts(&v), vec!["2", "3"]);
    }

    #[test]
    fn dedup_keeps_first_run_timestamp_and_session_id() {
        let v = dedup_and_cap(
            vec![
                PromptEntry {
                    ts_ms: Some(100),
                    text: "a".into(),
                    session_id: Some("sess-1".into()),
                },
                PromptEntry {
                    ts_ms: Some(200),
                    text: "a".into(),
                    session_id: Some("sess-2".into()),
                },
            ],
            10,
        );
        assert_eq!(
            v,
            vec![PromptEntry {
                ts_ms: Some(100),
                text: "a".into(),
                session_id: Some("sess-1".into()),
            }]
        );
    }

    #[test]
    fn relative_time_buckets() {
        let now = 1_000_000_000_000i64;
        let day = 86_400_000i64;
        assert_eq!(format_relative_zh(now - 30_000, now), "刚刚");
        assert_eq!(format_relative_zh(now - 5 * 60_000, now), "5分钟前");
        assert_eq!(format_relative_zh(now - 3 * 3_600_000, now), "3小时前");
        assert_eq!(format_relative_zh(now - 25 * 3_600_000, now), "昨天");
        assert_eq!(format_relative_zh(now - 5 * day, now), "5天前");
        assert_eq!(format_relative_zh(now - 20 * day, now), "2周前");
        assert_eq!(format_relative_zh(now - 60 * day, now), "2个月前");
        assert_eq!(format_relative_zh(now - 400 * day, now), "1年前");
        // A future timestamp (clock skew) collapses to 刚刚.
        assert_eq!(format_relative_zh(now + 10_000, now), "刚刚");
    }

    #[test]
    fn build_maps_sources_to_categories() {
        use crate::agent_dock::launcher::{LocationRow, ProjectRow, RecentRow};
        let launcher = LauncherModel {
            recent: vec![RecentRow {
                project_id: None,
                project_name: "api".into(),
                agent: AgentTool::ClaudeCode,
                session_id: "x".into(),
                summary: Some("do the thing".into()),
                name: None,
                ai_title: None,
                context: None,
                target_badge: Some("ssh · nova".into()),
                host_unknown: false,
                age_label: "3h".into(),
            }],
            locations: vec![LocationRow {
                name: "scratch".into(),
                path: "/home/me/scratch".into(),
                target: ProjectTarget::Local,
                target_badge: None,
                is_missing: false,
                default_agent: AgentTool::Codex,
                agents: vec![],
            }],
            projects: vec![ProjectRow {
                project_id: "project-muxdock".into(),
                project_name: "muxdock".into(),
                target_badge: None,
                default_agent: AgentTool::ClaudeCode,
                agents: vec![],
            }],
        };
        let open = vec![OpenSessionInput {
            id: SessionId(7),
            session_id: None,
            title: "muxdock".into(),
            subtitle: Some("shell".into()),
        }];
        let m = build_palette_model(&open, &launcher, &[], &[pe("reuse me")], 0);
        // open session, recent, project, location, join, bridge, settings, prompt
        assert_eq!(m.items.len(), 8);
        assert_eq!(m.items[0].category, PaletteCategory::Session);
        assert!(matches!(
            m.items[0].action,
            PaletteAction::ActivateSession(SessionId(7))
        ));
        assert!(matches!(m.items[1].action, PaletteAction::ResumeRecent(0)));
        assert_eq!(m.items[2].category, PaletteCategory::Launch);
        assert!(matches!(m.items[4].action, PaletteAction::JoinLiveSession));
        assert!(matches!(m.items[5].action, PaletteAction::AgentBridgeTest));
        assert!(matches!(m.items[6].action, PaletteAction::OpenSettings));
        assert_eq!(m.items[7].category, PaletteCategory::Prompt);
        assert!(matches!(&m.items[7].action, PaletteAction::InjectPrompt(s) if s == "reuse me"));
        // No session id on this prompt → no secondary open-session action.
        assert!(m.items[7].secondary.is_none());
    }

    #[test]
    fn prompt_with_session_id_gets_open_session_secondary() {
        let launcher = LauncherModel::default();
        let with_id = PromptEntry {
            ts_ms: None,
            text: "find the bug".into(),
            session_id: Some("abc-123".into()),
        };
        let m = build_palette_model(&[], &launcher, &[], &[with_id, pe("no id")], 0);
        // Static join/bridge/settings commands precede prompts.
        assert!(matches!(m.items[0].action, PaletteAction::JoinLiveSession));
        assert!(matches!(m.items[1].action, PaletteAction::AgentBridgeTest));
        assert!(matches!(m.items[2].action, PaletteAction::OpenSettings));
        // First prompt has an id → OpenSession secondary; second has none → None.
        assert_eq!(
            m.items[3].secondary,
            Some(PaletteAction::OpenSession {
                session_id: "abc-123".into()
            })
        );
        assert!(m.items[4].secondary.is_none());
        // The primary action is still inject for both.
        assert!(
            matches!(&m.items[3].action, PaletteAction::InjectPrompt(s) if s == "find the bug")
        );
    }

    #[test]
    fn stored_history_is_searchable_and_merges_live_and_recent_rows() {
        use crate::agent_dock::launcher::{LauncherModel, RecentRow};
        use std::time::{Duration, UNIX_EPOCH};

        let open = vec![OpenSessionInput {
            id: SessionId(3),
            session_id: Some("live-id".into()),
            title: "zk migration".into(),
            subtitle: Some("Codex".into()),
        }];
        let launcher = LauncherModel {
            recent: vec![
                RecentRow {
                    project_id: None,
                    project_name: "zk migration".into(),
                    agent: AgentTool::Codex,
                    session_id: "live-id".into(),
                    summary: None,
                    name: None,
                    ai_title: Some("duplicate live recent".into()),
                    context: None,
                    target_badge: None,
                    host_unknown: false,
                    age_label: "5m".into(),
                },
                RecentRow {
                    project_id: None,
                    project_name: "zk migration".into(),
                    agent: AgentTool::Codex,
                    session_id: "recent-id".into(),
                    summary: None,
                    name: None,
                    ai_title: Some("schema rollout".into()),
                    context: None,
                    target_badge: None,
                    host_unknown: false,
                    age_label: "1h".into(),
                },
            ],
            ..LauncherModel::default()
        };
        let history = vec![
            SessionEntry {
                id: "live-id".into(),
                tool: AgentTool::Codex,
                title: "set USERSPACE1 for the current schema".into(),
                started_at: UNIX_EPOCH,
                updated_at: UNIX_EPOCH + Duration::from_secs(30),
                size_bytes: 1,
            },
            SessionEntry {
                id: "recent-id".into(),
                tool: AgentTool::Codex,
                title: "verify recent mapping".into(),
                started_at: UNIX_EPOCH,
                updated_at: UNIX_EPOCH + Duration::from_secs(20),
                size_bytes: 1,
            },
            SessionEntry {
                id: "older-id".into(),
                tool: AgentTool::ClaudeCode,
                title: "older session record".into(),
                started_at: UNIX_EPOCH,
                updated_at: UNIX_EPOCH + Duration::from_secs(10),
                size_bytes: 1,
            },
        ];

        let model = build_palette_model(&open, &launcher, &history, &[], 60_000);
        let sessions: Vec<_> = model
            .items
            .iter()
            .filter(|item| item.category == PaletteCategory::Session)
            .collect();
        assert_eq!(sessions.len(), 3, "live/recent ids must not be duplicated");
        assert_eq!(sessions[0].label, "set USERSPACE1 for the current schema");
        assert!(matches!(
            sessions[0].action,
            PaletteAction::ActivateSession(SessionId(3))
        ));
        assert_eq!(sessions[1].label, "verify recent mapping");
        assert!(matches!(sessions[1].action, PaletteAction::ResumeRecent(1)));
        assert_eq!(sessions[2].label, "older session record");
        assert!(matches!(
            &sessions[2].action,
            PaletteAction::OpenHistoricalSession { session_id, tool }
                if session_id == "older-id" && *tool == AgentTool::ClaudeCode
        ));
        assert_eq!(
            rank(&model, "USERSPACE1", Some(PaletteCategory::Session)),
            vec![0]
        );
    }
}
