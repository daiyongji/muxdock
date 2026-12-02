//! File-backed input schedules, repeat plans and bounded generated history.

use muxdock_core::scheduled_input::{REPEAT_HISTORY_CAP, ScheduledInput, trim_repeat_history};
use std::io::Write;
use std::path::PathBuf;

pub const SCHEDULED_INPUT_CAP: usize = 128;
const FILE_NAME: &str = "scheduled_inputs.json";

/// Local durable store for pending and recently completed schedules.
pub struct FileScheduledInputStore {
    path: Option<PathBuf>,
}

impl FileScheduledInputStore {
    /// An in-memory-only application fixture must never read or write user schedules.
    #[must_use]
    pub const fn disabled() -> Self {
        Self { path: None }
    }
    /// Use an explicit store location, including isolated runtime fixtures.
    #[must_use]
    pub fn for_path(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    #[must_use]
    pub fn new() -> Self {
        let path = super::paths::data_dir().map(|dir| {
            if let Err(error) = std::fs::create_dir_all(&dir) {
                eprintln!(
                    "[muxdock-platform] failed to create scheduled-input dir {}: {error}",
                    dir.display()
                );
            }
            dir.join(FILE_NAME)
        });
        Self { path }
    }

    #[must_use]
    pub fn load(&self) -> Vec<ScheduledInput> {
        let Some(path) = &self.path else {
            return Vec::new();
        };
        let text = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
            Err(error) => {
                eprintln!(
                    "[muxdock-platform] scheduled-input load failed at {}: {error}",
                    path.display()
                );
                return Vec::new();
            }
        };
        let mut schedules: Vec<ScheduledInput> = serde_json::from_str(&text).unwrap_or_default();
        schedules.sort_by_key(|item| (item.is_removable(), item.due_at_ms));
        let mut tasks = 0;
        schedules.retain(|item| {
            if item.repeat_origin.is_some() {
                return true;
            }
            tasks += 1;
            !item.is_removable() || tasks <= SCHEDULED_INPUT_CAP
        });
        trim_repeat_history(&mut schedules, REPEAT_HISTORY_CAP);
        schedules
    }

    pub fn replace(&self, schedules: &[ScheduledInput]) {
        if self.path.is_none() {
            return;
        }
        if let Err(error) = self.try_replace(schedules) {
            eprintln!("[muxdock-platform] scheduled-input save failed: {error}");
        }
    }

    /// Scheduled delivery requires a durable sending intent before touching the PTY.
    ///
    /// # Errors
    /// Reports an unavailable path, serialization failure or file write/sync/rename failure.
    pub fn try_replace(&self, schedules: &[ScheduledInput]) -> std::io::Result<()> {
        let path = self.path.as_ref().ok_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "Scheduled-input storage is unavailable",
            )
        })?;
        let body = serde_json::to_string_pretty(schedules).map_err(std::io::Error::other)?;
        let tmp = path.with_extension("json.tmp");
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(body.as_bytes())?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&tmp, path)
    }
}

impl Default for FileScheduledInputStore {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use muxdock_core::scheduled_input::ScheduledInput;

    fn isolated(tag: &str) -> (FileScheduledInputStore, PathBuf) {
        let root = std::env::temp_dir().join(format!(
            "muxdock-scheduled-input-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        (
            FileScheduledInputStore {
                path: Some(root.join(FILE_NAME)),
            },
            root,
        )
    }

    #[test]
    fn replace_round_trips_and_sorts_active_before_finished() {
        let (store, root) = isolated("roundtrip");
        let mut sent = ScheduledInput::new(
            "sent".into(),
            0,
            "b".into(),
            "claude".into(),
            "app".into(),
            "done".into(),
            true,
            true,
            10,
            1,
        );
        sent.state = muxdock_core::scheduled_input::ScheduledInputState::Sent;
        let active = ScheduledInput::new(
            "active".into(),
            0,
            "a".into(),
            "codex".into(),
            "app".into(),
            "continue".into(),
            true,
            true,
            20,
            1,
        );
        store.replace(&[sent, active]);
        let loaded = store.load();
        assert_eq!(loaded[0].id, "active");
        assert_eq!(loaded[1].id, "sent");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn history_cleanup_stays_removed_after_reload_and_retains_pending_input() {
        use muxdock_core::scheduled_input::{
            ScheduledInputState, clear_finished_records, remove_finished_record,
        };
        let (store, root) = isolated("cleanup");
        let mut records: Vec<_> = [
            ScheduledInputState::Scheduled,
            ScheduledInputState::Sent,
            ScheduledInputState::Cancelled,
            ScheduledInputState::NeedsAttention,
        ]
        .into_iter()
        .enumerate()
        .map(|(index, state)| {
            let mut record = ScheduledInput::new(
                format!("record-{index}"),
                index,
                format!("original-transport-{index}"),
                "codex".into(),
                "app".into(),
                "continue".into(),
                true,
                true,
                20,
                1,
            );
            record.state = state;
            record.session_id = Some(format!("thread-{index}"));
            record
        })
        .collect();
        let pending = records[0].clone();
        store.replace(&records);
        assert!(remove_finished_record(&mut records, "record-1"));
        store.replace(&records);
        let reopened = FileScheduledInputStore {
            path: Some(root.join(FILE_NAME)),
        };
        assert_eq!(reopened.load(), records);
        assert_eq!(clear_finished_records(&mut records), 2);
        store.replace(&records);
        assert_eq!(reopened.load(), vec![pending]);
        assert!(!remove_finished_record(&mut records, "record-0"));
        records[0].state = ScheduledInputState::Cancelled;
        assert_eq!(clear_finished_records(&mut records), 1);
        store.replace(&records);
        assert!(reopened.load().is_empty());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn repeating_history_is_bounded_without_losing_paused_plan_or_failures() {
        use muxdock_core::scheduled_input::{ScheduledInputState, pause_restored_repeats};
        let (store, root) = isolated("repeat-history");
        let mut plan = ScheduledInput::new(
            "plan".into(),
            0,
            "transport".into(),
            "codex".into(),
            "app".into(),
            "check health".into(),
            true,
            true,
            1_000,
            0,
        );
        plan.set_repeat(60_000).unwrap();
        let mut records = Vec::new();
        for _ in 0..REPEAT_HISTORY_CAP + 12 {
            let due = plan.due_at_ms;
            records.push(plan.finish_repeat_round(due, true, None).unwrap());
        }
        let mut failed = records[0].clone();
        failed.id = "unconfirmed-round".into();
        failed.state = ScheduledInputState::NeedsAttention;
        records.push(failed.clone());
        plan.pause_repeat(None);
        records.push(plan.clone());
        store.try_replace(&records).unwrap();
        let mut loaded = store.load();
        assert_eq!(loaded.len(), REPEAT_HISTORY_CAP + 2);
        assert!(loaded.contains(&plan));
        assert!(loaded.contains(&failed));
        assert!(!pause_restored_repeats(&mut loaded));
        assert_eq!(
            muxdock_core::scheduled_input::clear_finished_records(&mut loaded),
            REPEAT_HISTORY_CAP + 1
        );
        store.try_replace(&loaded).unwrap();
        assert_eq!(store.load(), vec![plan]);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn store_never_truncates_live_legacy_tasks_to_make_room_for_history() {
        let (store, root) = isolated("preserve-active");
        let records: Vec<_> = (0..SCHEDULED_INPUT_CAP + 5)
            .map(|index| {
                ScheduledInput::new(
                    format!("active-{index}"),
                    index,
                    "owned".into(),
                    "codex".into(),
                    "app".into(),
                    "check".into(),
                    true,
                    true,
                    1_000,
                    0,
                )
            })
            .collect();
        store.try_replace(&records).unwrap();
        assert_eq!(store.load(), records);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn checked_store_failure_is_reported_before_delivery_can_be_attempted() {
        let root = tempfile::tempdir().unwrap();
        let store =
            FileScheduledInputStore::for_path(root.path().join("missing-parent/tasks.json"));
        assert!(store.try_replace(&[]).is_err());
        assert!(!root.path().join("missing-parent/tasks.json").exists());
    }
}
