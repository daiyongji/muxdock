//! File-backed recent-launch store — persists the last N agent launches
//! (resume *and* fresh) to `<data_dir>/muxdock/recent_sessions.json`.
//!
//! Powers the Agent Dock "+ New ▾" launcher's Recent section. Recorded
//! locally as each launch happens so the popover opens instantly without
//! the expensive per-project SSH/WSL session-reader probes (which is why
//! the sidebar loads those lazily). Corrupt / missing / IO-error → empty.
//!
//! Atomic write: `recent_sessions.json.tmp` → rename (same as
//! `FileSessionStore::save` / `FileMruStore::save`).

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

use muxdock_core::project_catalog::ResolvedProject;

/// How many recent launches to keep. Older entries are evicted.
pub const RECENT_CAP: usize = 12;

const FILE_NAME: &str = "recent_sessions.json";

/// One launch record. Identity is the agent session (see [`same_session`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecentLaunch {
    /// Stable configured-project identity. Older/ad-hoc records omit it and
    /// continue to join by their display snapshot.
    #[serde(default)]
    pub project_id: Option<String>,
    /// Matches `Project.name` — the popover's join key to project config.
    pub project_name: String,
    /// Agent CLI: "claude" | "codex" | "opencode" (stable wire string,
    /// independent of the `AgentTool` enum's Rust representation).
    pub agent: String,
    /// Resume id (`claude --resume <id>` etc.). Empty for a fresh launch
    /// whose real id isn't known yet (reconciled later by the dock poll).
    pub session_id: String,
    /// Last known session title (may be a placeholder for fresh launches).
    pub title: String,
    /// Epoch-ms of the last launch/resume of this record.
    pub ts_ms: i64,
    /// Kebab session name (manifest `name`), snapshotted while the session was
    /// live. `None` for older entries / sessions never seen live this build.
    #[serde(default)]
    pub name: Option<String>,
    /// Generated session summary (`ai-title`), snapshotted while live. Used for
    /// remote rows; local Claude rows re-read it fresh from the transcript.
    #[serde(default)]
    pub ai_title: Option<String>,
    /// Latest user prompt, snapshotted while live (for remote rows; local rows
    /// re-read it fresh).
    #[serde(default)]
    pub task: Option<String>,
    /// Context tokens used at snapshot time (input-side). Paired with
    /// `context_limit`; both required to render `used/limit`.
    #[serde(default)]
    pub context_used: Option<u64>,
    /// Model context window at snapshot time.
    #[serde(default)]
    pub context_limit: Option<u64>,
}

/// File-backed recent-launch list under `<data_dir>/muxdock/`.
pub struct FileRecentStore {
    /// `None` when `data_dir()` is unavailable — store is a silent sink.
    path: Option<PathBuf>,
}

impl FileRecentStore {
    /// Resolve the store path under `data_dir()`. Creates the parent
    /// directory if needed; logs but never errors.
    #[must_use]
    pub fn new() -> Self {
        let path = super::paths::data_dir().map(|p| {
            if let Err(e) = std::fs::create_dir_all(&p) {
                eprintln!(
                    "[muxdock-platform] failed to create recent-store dir {}: {e}",
                    p.display()
                );
            }
            p.join(FILE_NAME)
        });
        Self { path }
    }

    /// All entries, newest (`ts_ms` desc) first, one per session (older
    /// duplicates are merged into the newest). Missing / corrupt → empty.
    #[must_use]
    pub fn load(&self) -> Vec<RecentLaunch> {
        normalize(self.read())
    }

    fn read(&self) -> Vec<RecentLaunch> {
        let Some(path) = &self.path else {
            return Vec::new();
        };
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
            Err(e) => {
                eprintln!(
                    "[muxdock-platform] recent load failed at {}: {e}",
                    path.display()
                );
                return Vec::new();
            }
        };
        serde_json::from_str(&text).unwrap_or_default()
    }

    /// Upsert by session ([`same_session`]), bump `ts_ms`, re-sort
    /// newest-first, cap, atomic save.
    ///
    /// Merge-preserves snapshot fields: if the incoming `launch` has `None`
    /// for a snapshot field (`name`/`ai_title`/`task`/`context_used`/
    /// `context_limit`) but the matched existing entry had `Some`, the existing
    /// value is carried forward. This ensures a resume "bump-recency" `record()`
    /// call (which passes `None` for all snapshot fields) does not wipe
    /// enrichment that was snapshotted while the session was live.
    pub fn record(&self, launch: &RecentLaunch) {
        let mut all = self.load();
        // Find and remove the matching entry, capturing it for snapshot merging.
        let mut merged = launch.clone();
        all.retain(|r| {
            if same_session(r, launch) {
                fill_from_older(&mut merged, r.clone());
                false
            } else {
                true
            }
        });
        all.push(merged);
        all.sort_by_key(|b| std::cmp::Reverse(b.ts_ms));
        all.truncate(RECENT_CAP);
        self.save(&all);
    }

    /// Overwrite the store with `entries` (caller is responsible for ordering
    /// and capping). Used by the launcher prune to drop entries whose Claude
    /// transcript no longer exists on disk. Atomic save; silent sink when the
    /// store path is unavailable.
    pub fn replace(&self, entries: &[RecentLaunch]) {
        self.save(entries);
    }

    /// Fix entries where `title` diverged from `project_name` (e.g. SSH
    /// sessions recorded before the title was derived from the remote path).
    /// No-op when every entry is already correct.
    pub fn migrate_titles(&self) {
        let mut all = self.load();
        let mut changed = false;
        for r in &mut all {
            if r.title != r.project_name {
                r.title = r.project_name.clone();
                changed = true;
            }
        }
        if changed {
            self.save(&all);
        }
    }

    /// Best-effort legacy join: attach a stable ID only when a project name is
    /// unique in the current catalog. Ambiguous snapshots remain unchanged.
    /// Also rewrites the file once without the duplicates [`Self::load`] merges.
    pub fn migrate_project_ids(&self, projects: &[ResolvedProject]) {
        let raw = self.read();
        let mut all = normalize(raw.clone());
        let mut changed = all != raw;
        for recent in &mut all {
            if recent.project_id.is_some() {
                continue;
            }
            let mut matches = projects
                .iter()
                .filter(|project| project.project.name == recent.project_name);
            let Some(first) = matches.next() else {
                continue;
            };
            if matches.next().is_none() {
                recent.project_id = Some(first.id.clone());
                changed = true;
            }
        }
        if changed {
            self.save(&all);
        }
    }

    fn save(&self, entries: &[RecentLaunch]) {
        let Some(path) = &self.path else {
            return;
        };
        let body = match serde_json::to_string_pretty(entries) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("[muxdock-platform] recent serialize failed: {e}");
                return;
            }
        };
        let tmp = path.with_extension("json.tmp");
        if let Err(e) = std::fs::write(&tmp, &body) {
            eprintln!(
                "[muxdock-platform] recent save failed: write {} → {e}",
                tmp.display()
            );
            return;
        }
        if let Err(e) = std::fs::rename(&tmp, path) {
            eprintln!(
                "[muxdock-platform] recent save failed: rename {} → {} → {e}",
                tmp.display(),
                path.display()
            );
        }
    }
}

/// Whether two records describe the same agent session.
///
/// Session ids are tool-issued UUIDs, so agent + id pick the session. The
/// project only has to agree: equal ids when both records carry one, else
/// equal names. Records written before the close and resume paths carried
/// a project id have none, and the same session's launch record has one;
/// requiring both to be `None` or both `Some` listed one session twice.
fn same_session(left: &RecentLaunch, right: &RecentLaunch) -> bool {
    left.agent == right.agent
        && left.session_id == right.session_id
        && match (&left.project_id, &right.project_id) {
            (Some(left), Some(right)) => left == right,
            _ => left.project_name == right.project_name,
        }
}

/// Keep `newer`'s values and fill what it lacks from `older`: the project id
/// and the snapshot fields (a resume "bump-recency" record carries none of
/// them and must not wipe enrichment snapshotted while the session was live).
fn fill_from_older(newer: &mut RecentLaunch, older: RecentLaunch) {
    if newer.project_id.is_none() {
        newer.project_id = older.project_id;
    }
    if newer.name.is_none() {
        newer.name = older.name;
    }
    if newer.ai_title.is_none() {
        newer.ai_title = older.ai_title;
    }
    if newer.task.is_none() {
        newer.task = older.task;
    }
    if newer.context_used.is_none() {
        newer.context_used = older.context_used;
    }
    if newer.context_limit.is_none() {
        newer.context_limit = older.context_limit;
    }
}

/// Newest first, one record per session, capped.
fn normalize(mut entries: Vec<RecentLaunch>) -> Vec<RecentLaunch> {
    entries.sort_by_key(|b| std::cmp::Reverse(b.ts_ms));
    let mut kept: Vec<RecentLaunch> = Vec::with_capacity(entries.len());
    for entry in entries {
        if let Some(newer) = kept.iter_mut().find(|k| same_session(k, &entry)) {
            fill_from_older(newer, entry);
        } else {
            kept.push(entry);
        }
    }
    kept.truncate(RECENT_CAP);
    kept
}

impl Default for FileRecentStore {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use muxdock_core::project_view::{Project, ProjectTarget};

    fn isolated(tag: &str) -> (FileRecentStore, PathBuf) {
        let tmp = std::env::temp_dir().join(format!("muxdock-recent-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let store = FileRecentStore {
            path: Some(tmp.join(FILE_NAME)),
        };
        (store, tmp)
    }

    fn mk(project: &str, agent: &str, id: &str, ts: i64) -> RecentLaunch {
        RecentLaunch {
            project_id: None,
            project_name: project.to_string(),
            agent: agent.to_string(),
            session_id: id.to_string(),
            title: format!("{project}-{id}"),
            ts_ms: ts,
            name: None,
            ai_title: None,
            task: None,
            context_used: None,
            context_limit: None,
        }
    }

    fn resolved(id: &str, name: &str, path: &str) -> ResolvedProject {
        ResolvedProject {
            id: id.into(),
            project: Project {
                name: name.into(),
                path: path.into(),
                target: ProjectTarget::Local,
            },
        }
    }

    #[test]
    fn recent_launch_json_round_trip() {
        let r = RecentLaunch {
            project_id: None,
            project_name: "muxdock".to_string(),
            agent: "claude".to_string(),
            session_id: "abc123".to_string(),
            title: "fix auth bug".to_string(),
            ts_ms: 1_716_840_123_456,
            name: None,
            ai_title: None,
            task: None,
            context_used: None,
            context_limit: None,
        };
        let json = serde_json::to_string(&r).unwrap();
        let back: RecentLaunch = serde_json::from_str(&json).unwrap();
        assert_eq!(r, back);
    }

    #[test]
    fn load_missing_returns_empty() {
        let (store, _d) = isolated("missing");
        assert!(store.load().is_empty());
    }

    #[test]
    fn record_then_load_newest_first() {
        let (store, _d) = isolated("order");
        store.record(&mk("muxdock", "claude", "a", 100));
        store.record(&mk("plan", "codex", "b", 300));
        store.record(&mk("web", "opencode", "c", 200));
        let got = store.load();
        let ids: Vec<&str> = got.iter().map(|r| r.session_id.as_str()).collect();
        assert_eq!(ids, vec!["b", "c", "a"]); // by ts_ms desc
    }

    #[test]
    fn record_upserts_and_bumps_existing() {
        let (store, _d) = isolated("upsert");
        store.record(&mk("muxdock", "claude", "a", 100));
        store.record(&mk("muxdock", "claude", "a", 500)); // same identity, newer ts
        let got = store.load();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].ts_ms, 500);
    }

    #[test]
    fn record_prefers_project_id_over_renamed_snapshot() {
        let (store, _d) = isolated("id-upsert");
        let mut old = mk("old name", "claude", "a", 100);
        old.project_id = Some("project-1".into());
        store.record(&old);
        let mut renamed = mk("new name", "claude", "a", 500);
        renamed.project_id = Some("project-1".into());
        store.record(&renamed);
        let got = store.load();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].project_name, "new name");
    }

    #[test]
    fn legacy_project_id_migration_requires_unique_name() {
        let (store, _d) = isolated("id-migrate");
        store.record(&mk("one", "claude", "a", 100));
        store.record(&mk("duplicate", "claude", "b", 90));
        store.migrate_project_ids(&[
            resolved("p-one", "one", "D:/one"),
            resolved("p-a", "duplicate", "D:/a"),
            resolved("p-b", "duplicate", "D:/b"),
        ]);
        let got = store.load();
        assert_eq!(got[0].project_id.as_deref(), Some("p-one"));
        assert_eq!(got[1].project_id, None);
    }

    #[test]
    fn a_session_recorded_with_and_without_project_id_stays_one_row() {
        // The fresh-launch path records the project id; close and resume did
        // not, so one Codex session was listed twice (seen 2026-11-26).
        let (store, _d) = isolated("id-and-legacy");
        let mut launched = mk("kestrelgen", "codex", "s", 100);
        launched.project_id = Some("project-nova".into());
        launched.task = Some("fix the build".into());
        store.record(&launched);
        store.record(&mk("kestrelgen", "codex", "s", 200));
        let got = store.load();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].ts_ms, 200);
        assert_eq!(got[0].project_id.as_deref(), Some("project-nova"));
        assert_eq!(got[0].task.as_deref(), Some("fix the build"));
    }

    #[test]
    fn the_same_session_id_in_two_projects_stays_two_rows() {
        let (store, _d) = isolated("two-projects");
        let mut nova = mk("kestrelgen", "codex", "s", 100);
        nova.project_id = Some("project-nova".into());
        let mut vega = mk("kestrelgen", "codex", "s", 200);
        vega.project_id = Some("project-vega".into());
        store.record(&nova);
        store.record(&vega);
        assert_eq!(store.load().len(), 2);
    }

    #[test]
    fn duplicates_already_on_disk_are_merged_and_rewritten_once() {
        let (store, _d) = isolated("disk-duplicates");
        let mut identical_old = mk("muxdock", "claude", "a", 100);
        identical_old.project_id = Some("p-muxdock".into());
        identical_old.ai_title = Some("Old title".into());
        let mut identical_new = identical_old.clone();
        identical_new.ts_ms = 300;
        identical_new.ai_title = None;
        let mut with_id = mk("kestrelgen", "codex", "b", 200);
        with_id.project_id = Some("p-nova".into());
        let without_id = mk("kestrelgen", "codex", "b", 250);
        store.replace(&[identical_old, with_id, identical_new, without_id]);

        let got = store.load();
        let rows: Vec<_> = got
            .iter()
            .map(|r| (r.session_id.as_str(), r.ts_ms, r.project_id.as_deref()))
            .collect();
        assert_eq!(
            rows,
            [("a", 300, Some("p-muxdock")), ("b", 250, Some("p-nova"))]
        );
        assert_eq!(got[0].ai_title.as_deref(), Some("Old title"));

        store.migrate_project_ids(&[]);
        assert_eq!(store.read(), got, "migration rewrites the merged list");
    }

    #[test]
    fn record_caps_at_recent_cap() {
        let (store, _d) = isolated("cap");
        let cap = i64::try_from(RECENT_CAP).unwrap();
        for i in 0..(cap + 5) {
            store.record(&mk("p", "claude", &format!("id{i}"), i));
        }
        let got = store.load();
        assert_eq!(got.len(), RECENT_CAP);
        // Newest kept, oldest evicted.
        assert_eq!(got[0].ts_ms, cap + 4);
    }

    #[test]
    fn corrupt_file_loads_empty() {
        let (store, _d) = isolated("corrupt");
        std::fs::write(store.path.as_ref().unwrap(), b"{not json").unwrap();
        assert!(store.load().is_empty());
    }

    #[test]
    fn recent_launch_decodes_old_file_without_snapshot_fields() {
        // A file written before enrichment existed has none of the new keys.
        let json = r#"{"project_name":"muxdock","agent":"claude","session_id":"a","title":"muxdock","ts_ms":1}"#;
        let back: RecentLaunch = serde_json::from_str(json).unwrap();
        assert_eq!(back.name, None);
        assert_eq!(back.ai_title, None);
        assert_eq!(back.task, None);
        assert_eq!(back.context_used, None);
        assert_eq!(back.context_limit, None);
    }

    #[test]
    fn recent_launch_round_trips_snapshot_fields() {
        let r = RecentLaunch {
            project_id: None,
            project_name: "muxdock".into(),
            agent: "claude".into(),
            session_id: "a".into(),
            title: "muxdock".into(),
            ts_ms: 1,
            name: Some("fix-auth".into()),
            ai_title: Some("Fix the auth bug".into()),
            task: Some("please fix auth".into()),
            context_used: Some(38_000),
            context_limit: Some(1_000_000),
        };
        let json = serde_json::to_string(&r).unwrap();
        let back: RecentLaunch = serde_json::from_str(&json).unwrap();
        assert_eq!(r, back);
    }

    #[test]
    fn record_preserves_snapshot_when_incoming_is_none() {
        let (store, _d) = isolated("merge-preserve");
        // First record: has all snapshot fields populated.
        let with_snapshot = RecentLaunch {
            project_id: None,
            project_name: "muxdock".into(),
            agent: "claude".into(),
            session_id: "abc".into(),
            title: "muxdock".into(),
            ts_ms: 100,
            name: Some("fix-auth".into()),
            ai_title: Some("Fix the auth bug".into()),
            task: Some("please fix auth".into()),
            context_used: Some(38_000),
            context_limit: Some(1_000_000),
        };
        store.record(&with_snapshot);

        // Second record: same identity, newer ts, but all snapshot fields None
        // (a resume "bump-recency" call that doesn't know the enrichment).
        let bump = RecentLaunch {
            project_id: None,
            project_name: "muxdock".into(),
            agent: "claude".into(),
            session_id: "abc".into(),
            title: "muxdock".into(),
            ts_ms: 500,
            name: None,
            ai_title: None,
            task: None,
            context_used: None,
            context_limit: None,
        };
        store.record(&bump);

        let got = store.load();
        assert_eq!(got.len(), 1, "upsert keeps exactly one entry");
        let r = &got[0];
        // ts_ms must be bumped to the newer value.
        assert_eq!(r.ts_ms, 500, "ts_ms should be bumped");
        // Snapshot fields must survive from the original record.
        assert_eq!(
            r.name.as_deref(),
            Some("fix-auth"),
            "name must be preserved"
        );
        assert_eq!(
            r.ai_title.as_deref(),
            Some("Fix the auth bug"),
            "ai_title must be preserved"
        );
        assert_eq!(
            r.task.as_deref(),
            Some("please fix auth"),
            "task must be preserved"
        );
        assert_eq!(
            r.context_used,
            Some(38_000),
            "context_used must be preserved"
        );
        assert_eq!(
            r.context_limit,
            Some(1_000_000),
            "context_limit must be preserved"
        );
    }
}
