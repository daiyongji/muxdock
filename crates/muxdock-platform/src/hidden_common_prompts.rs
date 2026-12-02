use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::PathBuf;

pub const HIDDEN_COMMON_PROMPTS_CAP: usize = 512;

const FILE_NAME: &str = "hidden_common_prompts.json";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HiddenCommonPromptScope {
    pub tool: String,
    pub target: String,
    pub project_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HiddenCommonPrompt {
    pub scope: HiddenCommonPromptScope,
    pub prompt_key: String,
    pub hidden_at_ms: i64,
}

pub struct FileHiddenCommonPrompts {
    path: Option<PathBuf>,
}

impl FileHiddenCommonPrompts {
    #[must_use]
    pub fn new() -> Self {
        let path = super::paths::data_dir().map(|p| {
            if let Err(e) = std::fs::create_dir_all(&p) {
                eprintln!(
                    "[muxdock-platform] failed to create hidden-common-prompts dir {}: {e}",
                    p.display()
                );
            }
            p.join(FILE_NAME)
        });
        Self { path }
    }

    #[must_use]
    pub fn load(&self) -> Vec<HiddenCommonPrompt> {
        let Some(path) = &self.path else {
            return Vec::new();
        };
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
            Err(e) => {
                eprintln!(
                    "[muxdock-platform] hidden-common-prompts load failed at {}: {e}",
                    path.display()
                );
                return Vec::new();
            }
        };
        let mut v: Vec<HiddenCommonPrompt> = serde_json::from_str(&text).unwrap_or_default();
        v.sort_by_key(|item| std::cmp::Reverse(item.hidden_at_ms));
        v.truncate(HIDDEN_COMMON_PROMPTS_CAP);
        v
    }

    #[must_use]
    pub fn keys_for_scope(&self, scope: &HiddenCommonPromptScope) -> HashSet<String> {
        self.load()
            .into_iter()
            .filter(|item| &item.scope == scope)
            .map(|item| item.prompt_key)
            .collect()
    }

    pub fn hide(&self, item: &HiddenCommonPrompt) {
        if item.prompt_key.trim().is_empty() {
            return;
        }
        let mut all = self.load();
        all.retain(|existing| {
            !(existing.scope == item.scope && existing.prompt_key == item.prompt_key)
        });
        all.push(item.clone());
        all.sort_by_key(|entry| std::cmp::Reverse(entry.hidden_at_ms));
        all.truncate(HIDDEN_COMMON_PROMPTS_CAP);
        self.save(&all);
    }

    fn save(&self, entries: &[HiddenCommonPrompt]) {
        let Some(path) = &self.path else {
            return;
        };
        let body = match serde_json::to_string_pretty(entries) {
            Ok(b) => b,
            Err(e) => {
                eprintln!("[muxdock-platform] hidden-common-prompts serialize failed: {e}");
                return;
            }
        };
        let tmp = path.with_extension("json.tmp");
        if let Err(e) = std::fs::write(&tmp, &body) {
            eprintln!(
                "[muxdock-platform] hidden-common-prompts save failed: write {} -> {e}",
                tmp.display()
            );
            return;
        }
        if let Err(e) = std::fs::rename(&tmp, path) {
            eprintln!(
                "[muxdock-platform] hidden-common-prompts save failed: rename {} -> {} -> {e}",
                tmp.display(),
                path.display()
            );
        }
    }
}

impl Default for FileHiddenCommonPrompts {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn isolated(tag: &str) -> (FileHiddenCommonPrompts, PathBuf) {
        let tmp =
            std::env::temp_dir().join(format!("muxdock-hiddenprompt-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let store = FileHiddenCommonPrompts {
            path: Some(tmp.join(FILE_NAME)),
        };
        (store, tmp)
    }

    fn scope(project_path: &str) -> HiddenCommonPromptScope {
        HiddenCommonPromptScope {
            tool: "codex".to_string(),
            target: "local".to_string(),
            project_path: project_path.to_string(),
        }
    }

    #[test]
    fn hide_round_trips_keys_for_one_scope_only() {
        let (store, _tmp) = isolated("scope");
        store.hide(&HiddenCommonPrompt {
            scope: scope("D:/git/app"),
            prompt_key: "/context".to_string(),
            hidden_at_ms: 100,
        });
        store.hide(&HiddenCommonPrompt {
            scope: scope("D:/git/other"),
            prompt_key: "build".to_string(),
            hidden_at_ms: 200,
        });

        assert_eq!(
            store.keys_for_scope(&scope("D:/git/app")),
            HashSet::from(["/context".to_string()])
        );
        assert_eq!(
            store.keys_for_scope(&scope("D:/git/other")),
            HashSet::from(["build".to_string()])
        );
    }

    #[test]
    fn hide_upserts_by_scope_and_prompt_key() {
        let (store, _tmp) = isolated("upsert");
        store.hide(&HiddenCommonPrompt {
            scope: scope("D:/git/app"),
            prompt_key: "/context".to_string(),
            hidden_at_ms: 100,
        });
        store.hide(&HiddenCommonPrompt {
            scope: scope("D:/git/app"),
            prompt_key: "/context".to_string(),
            hidden_at_ms: 300,
        });

        let all = store.load();
        assert_eq!(all.len(), 1);
        assert_eq!(all[0].hidden_at_ms, 300);
    }
}
