//! Filesystem-path lookups through one immutable process scope.
//! Normal user lookups return `Option<PathBuf>` —
//! `dirs` returns `None` on platforms where the concept doesn't apply,
//! and we propagate that rather than papering over with hardcoded paths.
//!
//! Convention: every function appends `"muxdock"` to the platform's standard
//! directory so config / data / cache / crash files don't collide with
//! other apps.
//!
//! Per ADR-0006 the actual file IO is done by callers (`session::SessionStore`
//! file impl will live elsewhere), not here. This module is just `dirs`
//! plumbing + the muxdock subdir. An explicit app_scope installation instead
//! selects its new config/data/cache tree and disables every legacy path.

use std::path::PathBuf;

#[cfg(test)]
const APP_NAME: &str = "muxdock";
#[cfg(test)]
const LEGACY_APP_NAME: &str = "doyen";

/// Per-user config directory, e.g.
/// - Windows: `%APPDATA%\muxdock` (`C:\Users\u\AppData\Roaming\muxdock`).
/// - macOS: `~/Library/Application Support/muxdock`.
/// - Linux: `$XDG_CONFIG_HOME/muxdock` or `~/.config/muxdock`.
#[must_use]
pub fn config_dir() -> Option<PathBuf> {
    crate::app_scope::directories().config.clone()
}

/// Legacy config directory used before ADR-0017 renamed the app to MuxDock.
#[must_use]
pub fn legacy_config_dir() -> Option<PathBuf> {
    crate::app_scope::directories().legacy_config.clone()
}

/// Per-user data directory (typically same as `config_dir` on Windows).
/// On macOS / Linux it differs (`~/Library/Application Support/muxdock`
/// vs `~/.local/share/muxdock`).
#[must_use]
pub fn data_dir() -> Option<PathBuf> {
    crate::app_scope::directories().data.clone()
}

/// Legacy data directory used before ADR-0017 renamed the app to MuxDock.
#[must_use]
pub fn legacy_data_dir() -> Option<PathBuf> {
    crate::app_scope::directories().legacy_data.clone()
}

/// Per-user cache directory. Different from data on every platform —
/// the OS may prune cache entries under disk pressure.
#[must_use]
pub fn cache_dir() -> Option<PathBuf> {
    crate::app_scope::directories().cache.clone()
}

/// Legacy cache directory used before ADR-0017 renamed the app to MuxDock.
#[must_use]
pub fn legacy_cache_dir() -> Option<PathBuf> {
    crate::app_scope::directories().legacy_cache.clone()
}

/// Crash-dump directory. Lives under `cache_dir/crash` so the OS treats
/// it as expendable. ADR-0007 promised "crash dumps and screenshots in
/// %LOCALAPPDATA%\muxdock\crash"; on macOS / Linux we put them under
/// `cache_dir`.
#[must_use]
pub fn crash_dir() -> Option<PathBuf> {
    cache_dir().map(|p| p.join("crash"))
}

/// Copy selected pre-rename `doyen` config/data into the new `muxdock`
/// locations. Existing new files win, and legacy directories are never
/// removed.
pub fn migrate_legacy_dirs() {
    if crate::app_scope::is_isolated() {
        return;
    }
    if let (Some(old), Some(new)) = (legacy_config_dir(), config_dir()) {
        migrate_children(
            &old,
            &new,
            &["config.toml", "projects.toml", "providers.toml", "themes"],
        );
    }
    if let (Some(old), Some(new)) = (legacy_data_dir(), data_dir()) {
        migrate_children(
            &old,
            &new,
            &[
                "hidden_common_prompts.json",
                "scheduled_inputs.json",
                "launch_config.json",
                "mru.txt",
                "recent_locations.json",
                "recent_sessions.json",
                "sessions",
                "testloop_hints.json",
                "workbench.sexpr",
            ],
        );
    }
}

fn migrate_children(old_root: &std::path::Path, new_root: &std::path::Path, names: &[&str]) {
    if !old_root.exists() {
        return;
    }
    for name in names {
        let old = old_root.join(name);
        let new = new_root.join(name);
        if let Err(e) = copy_if_missing(&old, &new) {
            eprintln!(
                "[muxdock-platform] legacy migration skipped {} -> {}: {e}",
                old.display(),
                new.display()
            );
        }
    }
}

fn copy_if_missing(src: &std::path::Path, dst: &std::path::Path) -> std::io::Result<()> {
    if !src.exists() || dst.exists() {
        return Ok(());
    }
    if src.is_dir() {
        copy_dir_if_missing(src, dst)
    } else {
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(src, dst).map(|_| ())
    }
}

fn copy_dir_if_missing(src: &std::path::Path, dst: &std::path::Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let child_src = entry.path();
        let child_dst = dst.join(entry.file_name());
        copy_if_missing(&child_src, &child_dst)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn config_dir_ends_with_muxdock() {
        let p = config_dir().unwrap();
        assert_eq!(p.file_name().unwrap(), APP_NAME);
    }

    #[test]
    fn data_dir_ends_with_muxdock() {
        let p = data_dir().unwrap();
        assert_eq!(p.file_name().unwrap(), APP_NAME);
    }

    #[test]
    fn cache_dir_ends_with_muxdock() {
        let p = cache_dir().unwrap();
        assert_eq!(p.file_name().unwrap(), APP_NAME);
    }

    #[test]
    fn legacy_dirs_end_with_doyen() {
        assert_eq!(
            legacy_config_dir().unwrap().file_name().unwrap(),
            LEGACY_APP_NAME
        );
        assert_eq!(
            legacy_data_dir().unwrap().file_name().unwrap(),
            LEGACY_APP_NAME
        );
        assert_eq!(
            legacy_cache_dir().unwrap().file_name().unwrap(),
            LEGACY_APP_NAME
        );
    }

    #[test]
    fn migrate_children_copies_missing_entries_without_overwriting() {
        let root = unique_temp_dir("migrate");
        let old = root.join("doyen");
        let new = root.join("muxdock");
        std::fs::create_dir_all(old.join("themes")).unwrap();
        std::fs::create_dir_all(&new).unwrap();
        std::fs::write(old.join("config.toml"), "old-config").unwrap();
        std::fs::write(old.join("themes").join("dark.toml"), "theme").unwrap();
        std::fs::write(new.join("config.toml"), "new-config").unwrap();

        migrate_children(&old, &new, &["config.toml", "themes", "missing.toml"]);

        assert_eq!(
            std::fs::read_to_string(new.join("config.toml")).unwrap(),
            "new-config"
        );
        assert_eq!(
            std::fs::read_to_string(new.join("themes").join("dark.toml")).unwrap(),
            "theme"
        );
        assert!(!new.join("missing.toml").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn crash_dir_is_under_cache() {
        let crash = crash_dir().unwrap();
        let cache = cache_dir().unwrap();
        assert!(
            crash.starts_with(&cache),
            "crash {crash:?} not under cache {cache:?}"
        );
        assert_eq!(crash.file_name().unwrap(), "crash");
    }

    fn unique_temp_dir(name: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "muxdock-paths-{name}-{}-{nanos}",
            std::process::id()
        ))
    }
}
