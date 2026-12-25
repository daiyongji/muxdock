//! Agent tabs that come back when `MuxDock` starts again (ADR-0299).
//!
//! `MuxDock` keeps a record of the local Agent tabs that are open, each with
//! the conversation it shows and when a person last used it. A quit, a crash
//! or a reboot leaves the record as it was; the next start resumes every tab
//! in it, the shared ones first, then the most recently used.

use serde::{Deserialize, Serialize};

use crate::project_view::Project;

/// A tab's last-use time alone is written again only after it moves this
/// far, so a tab in use rewrites the record at most once a minute.
pub const LAST_USED_WRITE_STEP_MS: i64 = 60_000;

/// One open Agent tab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenSession {
    /// Agent CLI wire name: `claude`, `codex` or `opencode`.
    pub agent: String,
    /// The conversation the tab resumes.
    pub session_id: String,
    /// Where the tab runs; local projects only.
    pub project: Project,
    /// Epoch milliseconds when a person last focused or typed in the tab.
    pub last_used_ms: i64,
}

impl OpenSession {
    /// `<agent>:<session id>`, the owner name of a saved Live Share room.
    #[must_use]
    pub fn owner(&self) -> String {
        format!("{}:{}", self.agent, self.session_id)
    }

    fn key(&self) -> (&str, &str) {
        (&self.agent, &self.session_id)
    }
}

/// The tabs to start, in start order: shared ones first, then the rest.
///
/// Each group runs by last use, newest first. Every recorded tab comes back
/// (no cap, 2026-12-15); a conversation recorded twice comes back once, with
/// its latest use.
#[must_use]
pub fn restore_order(
    sessions: Vec<OpenSession>,
    shared: impl Fn(&OpenSession) -> bool,
) -> Vec<OpenSession> {
    let mut unique: Vec<OpenSession> = Vec::with_capacity(sessions.len());
    for session in sessions {
        if session.session_id.is_empty() {
            continue;
        }
        match unique.iter_mut().find(|kept| kept.key() == session.key()) {
            Some(kept) if kept.last_used_ms < session.last_used_ms => *kept = session,
            Some(_) => {}
            None => unique.push(session),
        }
    }
    unique.sort_by_key(|session| std::cmp::Reverse(session.last_used_ms));
    let (first, rest): (Vec<_>, Vec<_>) = unique.into_iter().partition(|session| shared(session));
    first.into_iter().chain(rest).collect()
}

/// Whether `current` differs enough from the record as `written` to write it.
///
/// It does when a tab opened, closed or shows another conversation or
/// project, or when a last use moved by [`LAST_USED_WRITE_STEP_MS`] or more.
/// Order does not matter.
#[must_use]
pub fn needs_write(written: &[OpenSession], current: &[OpenSession]) -> bool {
    if written.len() != current.len() {
        return true;
    }
    current.iter().any(|session| {
        written
            .iter()
            .find(|old| old.key() == session.key())
            .is_none_or(|old| {
                old.project != session.project
                    || old.last_used_ms.abs_diff(session.last_used_ms)
                        >= LAST_USED_WRITE_STEP_MS.unsigned_abs()
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::project_view::ProjectTarget;

    fn tab(id: &str, last_used_ms: i64) -> OpenSession {
        OpenSession {
            agent: "claude".to_owned(),
            session_id: id.to_owned(),
            project: Project {
                name: "orchard".to_owned(),
                path: "D:\\code\\orchard".to_owned(),
                target: ProjectTarget::Local,
            },
            last_used_ms,
        }
    }

    fn ids(sessions: &[OpenSession]) -> Vec<&str> {
        sessions
            .iter()
            .map(|session| session.session_id.as_str())
            .collect()
    }

    #[test]
    fn restore_starts_shared_tabs_first_then_the_most_recently_used() {
        let order = restore_order(
            vec![tab("old", 100), tab("shared", 50), tab("new", 300)],
            |session| session.session_id == "shared",
        );
        assert_eq!(ids(&order), ["shared", "new", "old"]);
    }

    #[test]
    fn restore_brings_back_every_recorded_tab() {
        let saved: Vec<_> = (0..30).map(|n| tab(&format!("t{n}"), n)).collect();
        let order = restore_order(saved.clone(), |_| false);
        assert_eq!(order.len(), 30);
        assert_eq!(order[0].session_id, "t29");
        assert_eq!(order[29].session_id, "t0");

        let shared = ["t0", "t1"];
        let order = restore_order(saved, |session| {
            shared.contains(&session.session_id.as_str())
        });
        assert_eq!(order.len(), 30);
        assert_eq!(ids(&order[..3]), ["t1", "t0", "t29"]);
    }

    #[test]
    fn restore_starts_a_conversation_once_and_skips_empty_ids() {
        let order = restore_order(vec![tab("a", 100), tab("", 500), tab("a", 200)], |_| false);
        assert_eq!(order, [tab("a", 200)]);
    }

    #[test]
    fn record_is_written_when_tabs_change_not_for_small_use_steps() {
        let written = vec![tab("a", 0), tab("b", 0)];
        assert!(!needs_write(&written, &[tab("b", 0), tab("a", 0)]));
        assert!(!needs_write(&written, &[tab("a", 59_999), tab("b", 0)]));
        assert!(needs_write(&written, &[tab("a", 60_000), tab("b", 0)]));
        assert!(needs_write(&written, &[tab("a", 0)]));
        assert!(needs_write(&written, &[tab("a", 0), tab("c", 0)]));
        let mut moved = tab("b", 0);
        moved.project.path = "D:\\code\\sparrow".to_owned();
        assert!(needs_write(&written, &[tab("a", 0), moved]));
        assert!(needs_write(&[], &[tab("a", 0)]));
        assert!(!needs_write(&[], &[]));
    }

    #[test]
    fn owner_names_the_saved_room_owner() {
        assert_eq!(tab("abc", 0).owner(), "claude:abc");
    }
}
