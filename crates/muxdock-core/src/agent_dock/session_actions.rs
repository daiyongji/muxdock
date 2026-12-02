use std::collections::{HashMap, HashSet};
use std::hash::BuildHasher;

use crate::command_palette::PromptEntry;
use crate::tool::ToolKind;

pub const SESSION_PROMPT_MENU_CAP: usize = 8;
pub const SESSION_PROMPT_MENU_COLLAPSED_CAP: usize = 3;
pub const PROMPT_ROW_LABEL_CAP: usize = 96;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionPromptRow {
    pub label: String,
    pub text: String,
    pub subtitle: String,
    pub session_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionActionModel {
    pub session_idx: usize,
    pub tool: ToolKind,
    pub prompt_rows: Vec<SessionPromptRow>,
    pub can_transfer_claude_memory: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionPromptDisplay {
    pub row_indices: Vec<usize>,
    pub hidden_count: usize,
    pub show_more: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
// Mirrors the Agent Dock checkbox state; keeping fields explicit preserves the UI-facing API.
#[allow(clippy::struct_excessive_bools)]
pub struct MigrationChecklist {
    pub agents_rules: bool,
    pub codex_memory_index: bool,
    pub imported_claude_memory: bool,
    pub workflows_to_skills: bool,
    pub hooks_and_gates: bool,
    pub session_prompt_history: bool,
    pub dry_run_first: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MigrationChecklistItem {
    AgentsRules,
    CodexMemoryIndex,
    ImportedClaudeMemory,
    WorkflowsToSkills,
    HooksAndGates,
    SessionPromptHistory,
    DryRunFirst,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationPromptInput {
    pub checklist: MigrationChecklist,
    pub project_path: String,
    pub target_is_ssh: bool,
    pub imported_memory_root: String,
}

#[must_use]
pub fn default_migration_checklist() -> MigrationChecklist {
    MigrationChecklist {
        agents_rules: true,
        codex_memory_index: true,
        imported_claude_memory: true,
        workflows_to_skills: false,
        hooks_and_gates: false,
        session_prompt_history: false,
        dry_run_first: true,
    }
}

pub fn set_checklist_item(
    checklist: &mut MigrationChecklist,
    item: MigrationChecklistItem,
    value: bool,
) {
    match item {
        MigrationChecklistItem::AgentsRules => checklist.agents_rules = value,
        MigrationChecklistItem::CodexMemoryIndex => checklist.codex_memory_index = value,
        MigrationChecklistItem::ImportedClaudeMemory => checklist.imported_claude_memory = value,
        MigrationChecklistItem::WorkflowsToSkills => checklist.workflows_to_skills = value,
        MigrationChecklistItem::HooksAndGates => checklist.hooks_and_gates = value,
        MigrationChecklistItem::SessionPromptHistory => checklist.session_prompt_history = value,
        MigrationChecklistItem::DryRunFirst => checklist.dry_run_first = value,
    }
}

#[must_use]
pub fn build_session_action_model(
    session_idx: usize,
    tool: ToolKind,
    prompts: &[PromptEntry],
) -> SessionActionModel {
    build_session_action_model_with_hidden(session_idx, tool, prompts, &HashSet::new())
}

#[must_use]
pub fn build_session_action_model_with_hidden<S: BuildHasher>(
    session_idx: usize,
    tool: ToolKind,
    prompts: &[PromptEntry],
    hidden_prompt_keys: &HashSet<String, S>,
) -> SessionActionModel {
    SessionActionModel {
        session_idx,
        tool,
        prompt_rows: build_prompt_rows(prompts, hidden_prompt_keys),
        can_transfer_claude_memory: tool == ToolKind::Codex,
    }
}

#[must_use]
pub fn build_migration_prompt(input: &MigrationPromptInput) -> String {
    let mut lines = vec![
        "Inspect this project and migrate relevant Claude Code memory into Codex-native memory."
            .to_string(),
        format!("Project path: {}", input.project_path),
        String::new(),
        "Scope selected for this migration:".to_string(),
    ];

    let mut selected = false;
    push_selected(
        &mut lines,
        &mut selected,
        input.checklist.agents_rules,
        "- AGENTS.md rules: inspect existing agent instructions and preserve required rules for Codex.",
    );
    push_selected(
        &mut lines,
        &mut selected,
        input.checklist.codex_memory_index,
        "- docs/codex-memory/MEMORY.md historical project memory index: fold relevant entries into Codex memory references.",
    );
    if input.checklist.imported_claude_memory {
        selected = true;
        if input.target_is_ssh {
            lines.push(format!(
                "- archived imported Claude memory: use relevant local files under {} only after the user provides or pastes the needed excerpts.",
                input.imported_memory_root
            ));
            lines.push(
                "  For this SSH target, that imported Claude memory is local-only; do not try to read that path on the remote host."
                    .to_string(),
            );
        } else {
            lines.push(format!(
                "- archived imported Claude memory: read relevant local files under {}.",
                input.imported_memory_root
            ));
        }
    }
    push_selected(
        &mut lines,
        &mut selected,
        input.checklist.workflows_to_skills,
        "- workflows: identify reusable Claude workflows and propose Codex skills for the ones worth preserving.",
    );
    push_selected(
        &mut lines,
        &mut selected,
        input.checklist.hooks_and_gates,
        "- hooks and gates: convert them into Codex-native checks where possible, or document manual steps when not possible.",
    );
    push_selected(
        &mut lines,
        &mut selected,
        input.checklist.session_prompt_history,
        "- prompt history: extract common recurring prompts and suggest Codex-friendly reusable prompts or skills.",
    );
    if !selected {
        lines.push("- No optional memory sections are selected; inspect the project and report that there is no selected migration scope.".to_string());
    }

    lines.push(String::new());
    if input.checklist.dry_run_first {
        lines.push(
            "Start with a dry run: inspect sources, summarize proposed changes, and wait for review before applying edits."
                .to_string(),
        );
    } else {
        lines.push(
            "Apply the selected migration directly, keeping changes focused and documenting any skipped source."
                .to_string(),
        );
    }
    lines.push(
        "Keep the migration operational and concise; do not perform unrelated cleanup.".to_string(),
    );

    lines.join("\n")
}

fn prompt_row(prompt: &PromptEntry) -> SessionPromptRow {
    let session_id = prompt.session_id.clone().unwrap_or_default();
    SessionPromptRow {
        label: prompt_label(&prompt.text),
        text: prompt.text.clone(),
        subtitle: if session_id.is_empty() {
            "Previous prompt".to_string()
        } else {
            format!("Session {session_id}")
        },
        session_id,
    }
}

fn build_prompt_rows<S: BuildHasher>(
    prompts: &[PromptEntry],
    hidden_prompt_keys: &HashSet<String, S>,
) -> Vec<SessionPromptRow> {
    build_common_prompt_rows_with_hidden(prompts, hidden_prompt_keys)
}

#[must_use]
pub fn build_common_prompt_rows(prompts: &[PromptEntry]) -> Vec<SessionPromptRow> {
    build_common_prompt_rows_with_hidden(prompts, &HashSet::new())
}

#[must_use]
pub fn build_common_prompt_rows_with_hidden<S: BuildHasher>(
    prompts: &[PromptEntry],
    hidden_prompt_keys: &HashSet<String, S>,
) -> Vec<SessionPromptRow> {
    let mut counts: HashMap<String, CommonPromptCandidate> = HashMap::new();
    for (idx, prompt) in prompts.iter().enumerate() {
        let key = prompt_key(&prompt.text);
        if key.is_empty() {
            continue;
        }
        let candidate = counts
            .entry(key.clone())
            .or_insert_with(|| CommonPromptCandidate {
                key,
                entry: trimmed_prompt_entry(prompt),
                count: 0,
                newest_ts_ms: prompt.ts_ms,
                newest_index: idx,
            });
        candidate.count += 1;
        if occurrence_is_newer(
            prompt.ts_ms,
            idx,
            candidate.newest_ts_ms,
            candidate.newest_index,
        ) {
            candidate.entry = trimmed_prompt_entry(prompt);
            candidate.newest_ts_ms = prompt.ts_ms;
            candidate.newest_index = idx;
        }
    }

    let mut candidates: Vec<_> = counts
        .into_values()
        .filter(|candidate| candidate.count >= 2)
        .filter(|candidate| !hidden_prompt_keys.contains(&candidate.key))
        .collect();
    candidates.sort_by(common_prompt_order);
    candidates
        .into_iter()
        .take(SESSION_PROMPT_MENU_CAP)
        .map(|candidate| common_prompt_row(&candidate))
        .collect()
}

#[must_use]
pub fn session_prompt_display(
    prompt_rows: &[SessionPromptRow],
    expanded: bool,
) -> SessionPromptDisplay {
    let shown = if expanded {
        prompt_rows.len()
    } else {
        prompt_rows.len().min(SESSION_PROMPT_MENU_COLLAPSED_CAP)
    };
    let hidden_count = prompt_rows.len().saturating_sub(shown);
    SessionPromptDisplay {
        row_indices: (0..shown).collect(),
        hidden_count,
        show_more: hidden_count > 0,
    }
}

#[derive(Debug, Clone)]
struct CommonPromptCandidate {
    key: String,
    entry: PromptEntry,
    count: usize,
    newest_ts_ms: Option<i64>,
    newest_index: usize,
}

fn common_prompt_order(a: &CommonPromptCandidate, b: &CommonPromptCandidate) -> std::cmp::Ordering {
    b.count
        .cmp(&a.count)
        .then_with(|| b.newest_ts_ms.cmp(&a.newest_ts_ms))
        .then_with(|| a.newest_index.cmp(&b.newest_index))
        .then_with(|| a.key.cmp(&b.key))
}

fn occurrence_is_newer(
    candidate_ts: Option<i64>,
    candidate_index: usize,
    current_ts: Option<i64>,
    current_index: usize,
) -> bool {
    match (candidate_ts, current_ts) {
        (Some(candidate), Some(current)) => candidate > current,
        _ => candidate_index < current_index,
    }
}

fn trimmed_prompt_entry(prompt: &PromptEntry) -> PromptEntry {
    PromptEntry {
        ts_ms: prompt.ts_ms,
        text: prompt.text.trim().to_string(),
        session_id: prompt.session_id.clone(),
    }
}

fn common_prompt_row(candidate: &CommonPromptCandidate) -> SessionPromptRow {
    let mut row = prompt_row(&candidate.entry);
    row.subtitle = format!("Used {} times", candidate.count);
    row
}

fn prompt_label(text: &str) -> String {
    let first_line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("");
    let single_line = first_line.split_whitespace().collect::<Vec<_>>().join(" ");
    single_line.chars().take(PROMPT_ROW_LABEL_CAP).collect()
}

fn prompt_key(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[must_use]
pub fn common_prompt_hide_key(text: &str) -> String {
    prompt_key(text)
}

fn push_selected(lines: &mut Vec<String>, selected: &mut bool, enabled: bool, line: &'static str) {
    if enabled {
        *selected = true;
        lines.push(line.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prompt(text: &str, session_id: &str) -> PromptEntry {
        PromptEntry {
            ts_ms: None,
            text: text.to_string(),
            session_id: Some(session_id.to_string()),
        }
    }

    fn prompt_at(text: &str, session_id: &str, ts_ms: i64) -> PromptEntry {
        PromptEntry {
            ts_ms: Some(ts_ms),
            text: text.to_string(),
            session_id: Some(session_id.to_string()),
        }
    }

    #[test]
    fn default_checklist_selects_core_memory_items_and_dry_run() {
        let checklist = default_migration_checklist();

        assert!(checklist.agents_rules);
        assert!(checklist.codex_memory_index);
        assert!(checklist.imported_claude_memory);
        assert!(!checklist.workflows_to_skills);
        assert!(!checklist.hooks_and_gates);
        assert!(!checklist.session_prompt_history);
        assert!(checklist.dry_run_first);
    }

    #[test]
    fn set_checklist_item_changes_only_requested_field() {
        let mut checklist = default_migration_checklist();

        set_checklist_item(&mut checklist, MigrationChecklistItem::HooksAndGates, true);

        assert_eq!(
            checklist,
            MigrationChecklist {
                agents_rules: true,
                codex_memory_index: true,
                imported_claude_memory: true,
                workflows_to_skills: false,
                hooks_and_gates: true,
                session_prompt_history: false,
                dry_run_first: true,
            }
        );

        set_checklist_item(&mut checklist, MigrationChecklistItem::AgentsRules, false);

        assert_eq!(
            checklist,
            MigrationChecklist {
                agents_rules: false,
                codex_memory_index: true,
                imported_claude_memory: true,
                workflows_to_skills: false,
                hooks_and_gates: true,
                session_prompt_history: false,
                dry_run_first: true,
            }
        );
    }

    #[test]
    fn session_action_model_only_allows_claude_memory_transfer_for_codex() {
        let codex = build_session_action_model(2, ToolKind::Codex, &[]);
        assert_eq!(codex.session_idx, 2);
        assert_eq!(codex.tool, ToolKind::Codex);
        assert!(codex.can_transfer_claude_memory);

        for tool in [ToolKind::ClaudeCode, ToolKind::OpenCode, ToolKind::Shell] {
            let model = build_session_action_model(0, tool, &[]);
            assert!(!model.can_transfer_claude_memory, "{tool:?}");
        }
    }

    #[test]
    fn common_prompt_rows_only_include_prompts_used_at_least_twice() {
        let prompts = vec![
            prompt("one-off", "sid-1"),
            prompt("run full gate", "sid-new"),
            prompt("run full gate", "sid-old"),
            prompt("/context", "sid-c1"),
            prompt("/context", "sid-c2"),
        ];

        let model = build_session_action_model(0, ToolKind::Codex, &prompts);

        assert_eq!(
            model
                .prompt_rows
                .iter()
                .map(|row| row.text.as_str())
                .collect::<Vec<_>>(),
            vec!["run full gate", "/context"]
        );
        assert_eq!(model.prompt_rows[0].subtitle, "Used 2 times");
        assert_eq!(model.prompt_rows[1].subtitle, "Used 2 times");
    }

    #[test]
    fn common_prompt_rows_sort_by_count_then_newest_occurrence() {
        let prompts = vec![
            prompt("new twice", "new-1"),
            prompt("old thrice", "old-1"),
            prompt("new twice", "new-2"),
            prompt("old thrice", "old-2"),
            prompt("old thrice", "old-3"),
            prompt("older twice", "older-1"),
            prompt("older twice", "older-2"),
        ];

        let model = build_session_action_model(0, ToolKind::Codex, &prompts);

        assert_eq!(
            model
                .prompt_rows
                .iter()
                .map(|row| row.text.as_str())
                .collect::<Vec<_>>(),
            vec!["old thrice", "new twice", "older twice"]
        );
    }

    #[test]
    fn common_prompt_rows_sort_same_count_by_newest_timestamp() {
        let prompts = vec![
            prompt_at("input first older timestamp", "first-1", 100),
            prompt_at("input first older timestamp", "first-2", 100),
            prompt_at("input later newer timestamp", "later-1", 300),
            prompt_at("input later newer timestamp", "later-2", 300),
        ];

        let model = build_session_action_model(0, ToolKind::Codex, &prompts);

        assert_eq!(
            model
                .prompt_rows
                .iter()
                .map(|row| row.text.as_str())
                .collect::<Vec<_>>(),
            vec!["input later newer timestamp", "input first older timestamp"]
        );
    }

    #[test]
    fn common_prompt_rows_sort_equal_timestamps_by_newest_index() {
        let prompts = vec![
            prompt_at("z newest input", "z-new", 1_000),
            prompt_at("a older input", "a-old", 1_000),
            prompt_at("z newest input", "z-repeat", 1_000),
            prompt_at("a older input", "a-repeat", 1_000),
        ];

        let model = build_session_action_model(0, ToolKind::Codex, &prompts);

        assert_eq!(
            model
                .prompt_rows
                .iter()
                .map(|row| row.text.as_str())
                .collect::<Vec<_>>(),
            vec!["z newest input", "a older input"]
        );
    }

    #[test]
    fn common_prompt_rows_sort_mixed_timestamp_candidates_as_a_total_order() {
        let prompts = vec![
            prompt("no timestamp newest input", "no-ts-1"),
            prompt("no timestamp newest input", "no-ts-2"),
            prompt_at("timestamp older", "older-1", 100),
            prompt_at("timestamp older", "older-2", 100),
            prompt_at("timestamp newer", "newer-1", 300),
            prompt_at("timestamp newer", "newer-2", 300),
        ];

        let model = build_session_action_model(0, ToolKind::Codex, &prompts);

        assert_eq!(
            model
                .prompt_rows
                .iter()
                .map(|row| row.text.as_str())
                .collect::<Vec<_>>(),
            vec![
                "timestamp newer",
                "timestamp older",
                "no timestamp newest input"
            ]
        );
    }

    #[test]
    fn common_prompt_display_collapses_to_three_then_expands_all() {
        let prompts = vec![
            prompt("alpha", "a1"),
            prompt("alpha", "a2"),
            prompt("bravo", "b1"),
            prompt("bravo", "b2"),
            prompt("charlie", "c1"),
            prompt("charlie", "c2"),
            prompt("delta", "d1"),
            prompt("delta", "d2"),
        ];
        let model = build_session_action_model(0, ToolKind::Codex, &prompts);

        let collapsed = session_prompt_display(&model.prompt_rows, false);
        assert_eq!(collapsed.row_indices, vec![0, 1, 2]);
        assert_eq!(collapsed.hidden_count, 1);
        assert!(collapsed.show_more);

        let expanded = session_prompt_display(&model.prompt_rows, true);
        assert_eq!(expanded.row_indices, vec![0, 1, 2, 3]);
        assert_eq!(expanded.hidden_count, 0);
        assert!(!expanded.show_more);
    }

    #[test]
    fn hidden_common_prompt_keys_are_filtered_before_display() {
        let prompts = vec![
            prompt("alpha", "a1"),
            prompt("alpha", "a2"),
            prompt("bravo", "b1"),
            prompt("bravo", "b2"),
            prompt("charlie", "c1"),
            prompt("charlie", "c2"),
            prompt("delta", "d1"),
            prompt("delta", "d2"),
        ];
        let hidden = std::collections::HashSet::from([common_prompt_hide_key("bravo")]);

        let model = build_session_action_model_with_hidden(0, ToolKind::Codex, &prompts, &hidden);
        let collapsed = session_prompt_display(&model.prompt_rows, false);

        assert_eq!(
            collapsed
                .row_indices
                .iter()
                .map(|idx| model.prompt_rows[*idx].text.as_str())
                .collect::<Vec<_>>(),
            vec!["alpha", "charlie", "delta"]
        );
        assert!(!collapsed.show_more);
    }

    #[test]
    fn common_prompt_rows_keep_newest_full_text_for_injection() {
        let newest = "  repeated prompt\nwith newest body  ";
        let older = "repeated prompt with newest body";
        let prompts = vec![prompt(newest, "sid-new"), prompt(older, "sid-old")];

        let model = build_session_action_model(0, ToolKind::Codex, &prompts);

        assert_eq!(model.prompt_rows.len(), 1);
        assert_eq!(model.prompt_rows[0].text, newest.trim());
        assert_eq!(model.prompt_rows[0].label, "repeated prompt");
    }

    #[test]
    fn common_prompt_rows_clip_label_but_keep_full_trimmed_injection_text() {
        let full_text = format!(
            "  {}\nsecond line that must not appear in a menu label",
            "a".repeat(PROMPT_ROW_LABEL_CAP + 20)
        );
        let older_text = full_text.trim();
        let prompts = vec![prompt(&full_text, "sid-new"), prompt(older_text, "sid-old")];

        let model = build_session_action_model(0, ToolKind::Codex, &prompts);
        let row = &model.prompt_rows[0];

        assert_eq!(model.prompt_rows.len(), 1);
        assert_eq!(row.text, full_text.trim());
        assert_eq!(row.label, "a".repeat(PROMPT_ROW_LABEL_CAP));
        assert!(!row.label.starts_with(' '));
        assert!(!row.label.ends_with(' '));
        assert!(!row.label.contains('\n'));
    }

    #[test]
    fn migration_prompt_includes_only_selected_sections_and_dry_run_instruction() {
        let input = MigrationPromptInput {
            checklist: MigrationChecklist {
                agents_rules: true,
                codex_memory_index: false,
                imported_claude_memory: true,
                workflows_to_skills: false,
                hooks_and_gates: true,
                session_prompt_history: false,
                dry_run_first: true,
            },
            project_path: "D:\\git\\muxdock".to_string(),
            target_is_ssh: false,
            imported_memory_root: "C:\\Users\\bob\\.codex\\imported-claude-memory".to_string(),
        };

        let prompt = build_migration_prompt(&input);

        assert!(prompt.contains("D:\\git\\muxdock"));
        assert!(prompt.contains("AGENTS.md"));
        assert!(prompt.contains("imported Claude memory"));
        assert!(prompt.contains("hooks"));
        assert!(prompt.contains("dry run"));
        assert!(!prompt.contains("docs/codex-memory/MEMORY.md"));
        assert!(!prompt.contains("workflows"));
        assert!(!prompt.contains("prompt history"));
    }

    #[test]
    fn migration_prompt_omits_dry_run_instruction_when_not_selected() {
        let input = MigrationPromptInput {
            checklist: MigrationChecklist {
                agents_rules: false,
                codex_memory_index: false,
                imported_claude_memory: false,
                workflows_to_skills: false,
                hooks_and_gates: false,
                session_prompt_history: false,
                dry_run_first: false,
            },
            project_path: "/repo".to_string(),
            target_is_ssh: false,
            imported_memory_root: "/local/imported".to_string(),
        };

        let prompt = build_migration_prompt(&input);

        assert!(!prompt.contains("dry run"));
        assert!(!prompt.contains("review first"));
    }

    #[test]
    fn ssh_migration_prompt_says_imported_memory_is_local_only() {
        let input = MigrationPromptInput {
            checklist: MigrationChecklist {
                agents_rules: false,
                codex_memory_index: false,
                imported_claude_memory: true,
                workflows_to_skills: false,
                hooks_and_gates: false,
                session_prompt_history: false,
                dry_run_first: false,
            },
            project_path: "/git/muxdock".to_string(),
            target_is_ssh: true,
            imported_memory_root: "C:\\Users\\bob\\.codex\\imported-claude-memory".to_string(),
        };

        let prompt = build_migration_prompt(&input);

        assert!(prompt.contains("local-only"));
        assert!(prompt.contains("provides or pastes"));
        assert!(prompt.contains("do not try to read"));
        assert!(prompt.contains("C:\\Users\\bob\\.codex\\imported-claude-memory"));
        assert!(prompt.contains("remote host"));
    }
}
