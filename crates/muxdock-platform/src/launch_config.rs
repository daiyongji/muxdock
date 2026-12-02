//! File-backed launch-config store — presets + per-row default bindings,
//! persisted to `<config_dir>/muxdock/launch_config.json`. App-managed via the
//! launch-config modal. Atomic write (`.tmp` → rename), corrupt/missing →
//! defaults. See spec 2026-06-25-pre-launch-config-design.

use std::collections::HashMap;
use std::path::PathBuf;

use muxdock_core::launch_preset::{
    BindingScope, LaunchPreset, binding_key, legacy_project_binding_key,
};
use muxdock_core::project_catalog::ResolvedProject;
use muxdock_core::project_view::AgentTool;
use serde::{Deserialize, Serialize};

const FILE_NAME: &str = "launch_config.json";

/// Whole-file shape. `defaults` maps `binding_key` → preset id.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LaunchConfigFile {
    #[serde(default)]
    pub presets: Vec<LaunchPreset>,
    #[serde(default)]
    pub defaults: HashMap<String, String>,
}

/// File-backed launch config under `<config_dir>/muxdock/`.
pub struct FileLaunchConfig {
    /// `None` when `config_dir()` is unavailable — store is a silent sink.
    path: Option<PathBuf>,
}

impl FileLaunchConfig {
    #[must_use]
    pub fn new() -> Self {
        let path = super::paths::config_dir().map(|p| {
            if let Err(e) = std::fs::create_dir_all(&p) {
                eprintln!(
                    "[muxdock-platform] failed to create launch-config dir {}: {e}",
                    p.display()
                );
            }
            p.join(FILE_NAME)
        });
        Self { path }
    }

    #[must_use]
    pub fn load(&self) -> LaunchConfigFile {
        let Some(path) = &self.path else {
            return LaunchConfigFile::default();
        };
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return LaunchConfigFile::default();
            }
            Err(e) => {
                eprintln!(
                    "[muxdock-platform] launch-config load failed at {}: {e}",
                    path.display()
                );
                return LaunchConfigFile::default();
            }
        };
        serde_json::from_str(&text).unwrap_or_default()
    }

    /// Insert or replace a preset by `id`. Atomic save.
    pub fn upsert_preset(&self, preset: &LaunchPreset) {
        let mut file = self.load();
        file.presets.retain(|p| p.id != preset.id);
        file.presets.push(preset.clone());
        self.save(&file);
    }

    /// Remove a preset by id and drop any defaults pointing at it. Atomic save.
    pub fn delete_preset(&self, id: &str) {
        let mut file = self.load();
        let presets_before = file.presets.len();
        let defaults_before = file.defaults.len();
        file.presets.retain(|p| p.id != id);
        file.defaults.retain(|_, v| v != id);
        if file.presets.len() != presets_before || file.defaults.len() != defaults_before {
            self.save(&file);
        }
    }

    /// Bind `key` (a `binding_key`) to a preset id. Atomic save.
    pub fn set_default(&self, key: &str, preset_id: &str) {
        let mut file = self.load();
        file.defaults.insert(key.to_owned(), preset_id.to_owned());
        self.save(&file);
    }

    /// Clear a per-row default. Atomic save.
    pub fn clear_default(&self, key: &str) {
        let mut file = self.load();
        if file.defaults.remove(key).is_some() {
            self.save(&file);
        }
    }

    /// Copy unambiguous legacy name-keyed project defaults into the stable-ID
    /// namespace. Legacy keys are deliberately retained for rollback/read
    /// compatibility.
    pub fn migrate_project_bindings(&self, projects: &[ResolvedProject]) {
        let mut file = self.load();
        let mut changed = false;
        for project in projects {
            if projects
                .iter()
                .filter(|candidate| candidate.project.name == project.project.name)
                .count()
                != 1
            {
                continue;
            }
            for agent in [AgentTool::ClaudeCode, AgentTool::Codex, AgentTool::OpenCode] {
                let legacy = legacy_project_binding_key(&project.project.name, &agent);
                let stable = binding_key(
                    &BindingScope::Project {
                        id: project.id.clone(),
                        name: project.project.name.clone(),
                    },
                    &agent,
                );
                if !file.defaults.contains_key(&stable)
                    && let Some(preset_id) = file.defaults.get(&legacy).cloned()
                {
                    file.defaults.insert(stable, preset_id);
                    changed = true;
                }
            }
        }
        if changed {
            self.save(&file);
        }
    }

    fn save(&self, file: &LaunchConfigFile) {
        let Some(path) = &self.path else { return };
        let body = match serde_json::to_string_pretty(file) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("[muxdock-platform] launch-config serialize failed: {e}");
                return;
            }
        };
        let tmp = path.with_extension("json.tmp");
        if let Err(e) = std::fs::write(&tmp, &body) {
            eprintln!(
                "[muxdock-platform] launch-config save failed: write {} → {e}",
                tmp.display()
            );
            return;
        }
        if let Err(e) = std::fs::rename(&tmp, path) {
            eprintln!(
                "[muxdock-platform] launch-config save failed: rename {} → {} → {e}",
                tmp.display(),
                path.display()
            );
        }
    }
}

impl Default for FileLaunchConfig {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use muxdock_core::project_catalog::ResolvedProject;
    use muxdock_core::project_view::AgentTool;
    use muxdock_core::project_view::{Project, ProjectTarget};

    fn isolated(tag: &str) -> FileLaunchConfig {
        let tmp =
            std::env::temp_dir().join(format!("muxdock-launchcfg-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        FileLaunchConfig {
            path: Some(tmp.join(FILE_NAME)),
        }
    }

    fn p(id: &str) -> LaunchPreset {
        LaunchPreset {
            id: id.into(),
            name: id.into(),
            tool: AgentTool::ClaudeCode,
            model: Some("opus".into()),
            permission: None,
            effort: None,
            provider_id: None,
            env: Vec::new(),
        }
    }

    fn project(id: &str, name: &str, path: &str) -> ResolvedProject {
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
    fn load_missing_is_default() {
        assert_eq!(isolated("missing").load(), LaunchConfigFile::default());
    }

    #[test]
    fn upsert_then_load() {
        let s = isolated("upsert");
        s.upsert_preset(&p("a"));
        s.upsert_preset(&p("b"));
        s.upsert_preset(&p("a")); // replace, not duplicate
        let f = s.load();
        assert_eq!(f.presets.len(), 2);
    }

    #[test]
    fn delete_preset_drops_defaults_pointing_at_it() {
        let s = isolated("delete");
        s.upsert_preset(&p("a"));
        s.set_default("loc|local|/x|claude", "a");
        s.delete_preset("a");
        let f = s.load();
        assert!(f.presets.is_empty());
        assert!(f.defaults.is_empty(), "orphaned default must be cleared");
    }

    #[test]
    fn set_and_clear_default() {
        let s = isolated("default");
        s.set_default("proj|muxdock|codex", "a");
        assert_eq!(
            s.load()
                .defaults
                .get("proj|muxdock|codex")
                .map(String::as_str),
            Some("a")
        );
        s.clear_default("proj|muxdock|codex");
        assert!(s.load().defaults.is_empty());
    }

    #[test]
    fn project_binding_migration_copies_unique_legacy_key_and_keeps_it() {
        let s = isolated("project-id-migrate");
        s.set_default("proj|muxdock|codex", "preset-a");
        s.migrate_project_bindings(&[project("project-1", "muxdock", "D:/muxdock")]);
        let file = s.load();
        assert_eq!(
            file.defaults
                .get("proj-id|project-1|codex")
                .map(String::as_str),
            Some("preset-a")
        );
        assert_eq!(
            file.defaults.get("proj|muxdock|codex").map(String::as_str),
            Some("preset-a")
        );
    }

    #[test]
    fn ambiguous_project_name_does_not_migrate_binding() {
        let s = isolated("project-id-ambiguous");
        s.set_default("proj|same|claude", "preset-a");
        s.migrate_project_bindings(&[
            project("one", "same", "D:/one"),
            project("two", "same", "D:/two"),
        ]);
        assert!(!s.load().defaults.contains_key("proj-id|one|claude"));
    }

    #[test]
    fn corrupt_loads_default() {
        let s = isolated("corrupt");
        std::fs::write(s.path.as_ref().unwrap(), b"{not json").unwrap();
        assert_eq!(s.load(), LaunchConfigFile::default());
    }

    #[test]
    fn delete_preset_clears_orphan_default_with_no_matching_preset() {
        let s = isolated("orphan-only");
        // Set a default pointing at a preset id that was never created
        s.set_default("loc|local|/x|claude", "ghost");
        // Verify the orphan is on disk
        assert!(s.load().defaults.contains_key("loc|local|/x|claude"));
        // Delete the orphaned preset
        s.delete_preset("ghost");
        // Reload and verify the orphan was persisted as cleared
        assert!(
            s.load().defaults.is_empty(),
            "orphaned default must be persisted as cleared"
        );
    }
}
