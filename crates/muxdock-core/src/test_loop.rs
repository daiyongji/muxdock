//! Pure logic for the Test Loop.
//!
//! Builds the request injected into a computer-controlling test agent, the
//! harvest-readiness gate, the report wrapped for re-injection into the
//! source pane, and the editable request-envelope dialog state. Impure I/O
//! (PTY injection, file polling) lives in the `muxdock` bin; the dialog *view*
//! lives in `muxdock-ui`.
//!
//! muxdock does not control the GUI itself — that is the test agent's
//! computer-control MCP (Playwright / Codex native / Open Computer Use),
//! orthogonal to this module. See
//! `docs/superpowers/specs/2026-06-19-test-loop-design.md`.

use std::fmt;

/// Inputs for the request prompt injected into the test agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestEnvelope {
    /// Correlation id, e.g. `tl-<epoch_ms>-<seq>` (filesystem-safe).
    pub id: String,
    /// The selected test requirement (verbatim).
    pub requirement: String,
    /// How to launch/reach the app under test (may be empty).
    pub launch_hint: String,
    /// Human label for the source project (cwd leaf).
    pub project_label: String,
}

/// Outcome parsed from a report's leading `RESULT:` line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestResult {
    Pass,
    Fail,
    Unknown,
}

/// Agent-relative path the test agent must write its report to. Forward
/// slashes — the agent writes it relative to its own cwd (POSIX or Windows
/// both accept `/`).
#[must_use]
pub fn report_rel_path(id: &str) -> String {
    format!(".muxdock/reports/{id}.md")
}

/// Build the prompt injected into the test agent.
#[must_use]
pub fn compose_request(env: &RequestEnvelope) -> String {
    let rel = report_rel_path(&env.id);
    let app = if env.launch_hint.trim().is_empty() {
        String::new()
    } else {
        format!("{}\n", env.launch_hint.trim())
    };
    format!(
        "[muxdock automated GUI test request — id: {id}]\n\
You are a GUI test agent. Using your computer-control/browser tools, drive the \
application below yourself and run the test. Do not ask me to run anything.\n\
\n\
## App under test\n\
{app}Project: {project}\n\
\n\
## Test requirement\n\
{req}\n\
\n\
## How to report\n\
When finished, write your full report (markdown) to this exact path, and only \
there:\n\
  {rel}\n\
Make the file's FIRST line exactly `RESULT: PASS` or `RESULT: FAIL`. Then \
describe what you did, what you observed (reference screenshot paths if useful), \
and any discrepancies from the requirement.\n",
        id = env.id,
        app = app,
        project = env.project_label,
        req = env.requirement,
        rel = rel,
    )
}

/// Wrap a harvested report for injection back into the source pane.
#[must_use]
pub fn assemble_report_injection(report: &str, requirement: &str) -> String {
    let summary: String = requirement.chars().take(80).collect();
    format!(
        "[automated GUI test report — for: {summary}]\n{report}",
        summary = summary.trim(),
        report = report.trim_end(),
    )
}

/// Read the leading `RESULT:` marker (case-insensitive, leading ws tolerated).
#[must_use]
pub fn parse_result_marker(report: &str) -> TestResult {
    let first = report
        .lines()
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match first.strip_prefix("result:").map(str::trim) {
        Some(s) if s.starts_with("pass") => TestResult::Pass,
        Some(s) if s.starts_with("fail") => TestResult::Fail,
        _ => TestResult::Unknown,
    }
}

/// 1-tick stability gate against partial writes: ready iff the file is
/// non-empty and its size is unchanged since the previous poll.
#[must_use]
pub fn report_ready(prev_size: Option<u64>, cur_size: u64) -> bool {
    cur_size > 0 && prev_size == Some(cur_size)
}

/// One eligible test-agent target in the dialog's picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TargetChoice {
    /// Session arena index.
    pub idx: usize,
    /// Display label (`<tool> · <cwd-leaf>`).
    pub label: String,
}

impl fmt::Display for TargetChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.label)
    }
}

/// Editable request-envelope dialog state. Held as `Option<_>` on the app;
/// the view lives in `muxdock-ui::test_request_dialog`.
#[derive(Debug, Clone)]
pub struct TestRequestState {
    /// Source pane index (where the report is injected back).
    pub source_idx: usize,
    /// Editable requirement (prefilled from the selection).
    pub requirement: String,
    /// Editable launch/access hint (prefilled from the hint store).
    pub launch_hint: String,
    /// Eligible local targets to choose from.
    pub targets: Vec<TargetChoice>,
    /// Currently chosen target.
    pub selected: Option<TargetChoice>,
}

impl TestRequestState {
    /// Build state, defaulting the selection to `default_target` when it is
    /// among `targets`, else the first target, else none.
    #[must_use]
    pub fn new(
        source_idx: usize,
        requirement: String,
        launch_hint: String,
        targets: Vec<TargetChoice>,
        default_target: Option<usize>,
    ) -> Self {
        let selected = default_target
            .and_then(|d| targets.iter().find(|t| t.idx == d).cloned())
            .or_else(|| targets.first().cloned());
        Self {
            source_idx,
            requirement,
            launch_hint,
            targets,
            selected,
        }
    }

    /// True when the request can be sent (a target chosen and a non-blank
    /// requirement).
    #[must_use]
    pub fn can_send(&self) -> bool {
        self.selected.is_some() && !self.requirement.trim().is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_rel_path_uses_forward_slashes() {
        assert_eq!(report_rel_path("tl-1-0"), ".muxdock/reports/tl-1-0.md");
    }

    #[test]
    fn compose_request_contains_all_parts() {
        let env = RequestEnvelope {
            id: "tl-9-0".into(),
            requirement: "Click Login, expect a dialog".into(),
            launch_hint: "cargo run -p muxdock".into(),
            project_label: "muxdock".into(),
        };
        let s = compose_request(&env);
        assert!(s.contains("tl-9-0"));
        assert!(s.contains("Click Login, expect a dialog"));
        assert!(s.contains("cargo run -p muxdock"));
        assert!(s.contains("muxdock"));
        assert!(s.contains(".muxdock/reports/tl-9-0.md"));
        assert!(s.contains("RESULT: PASS"));
        assert!(s.contains("RESULT: FAIL"));
    }

    #[test]
    fn compose_request_omits_empty_hint_line() {
        let env = RequestEnvelope {
            id: "tl-9-1".into(),
            requirement: "do X".into(),
            launch_hint: String::new(),
            project_label: "p".into(),
        };
        let s = compose_request(&env);
        assert!(s.contains("do X"));
        // With an empty hint the "App under test" body collapses straight to
        // the Project line — no dangling blank line before it.
        assert!(s.contains("## App under test\nProject: p"));
    }

    #[test]
    fn assemble_report_injection_wraps_with_header() {
        let out = assemble_report_injection("RESULT: PASS\nall good", "click login");
        assert!(out.contains("automated GUI test report"));
        assert!(out.contains("RESULT: PASS"));
        assert!(out.contains("all good"));
    }

    #[test]
    fn parse_result_marker_reads_first_line() {
        assert!(matches!(
            parse_result_marker("RESULT: PASS\nx"),
            TestResult::Pass
        ));
        assert!(matches!(
            parse_result_marker("  result: fail  \n"),
            TestResult::Fail
        ));
        assert!(matches!(
            parse_result_marker("no marker here"),
            TestResult::Unknown
        ));
        assert!(matches!(parse_result_marker(""), TestResult::Unknown));
    }

    #[test]
    fn report_ready_requires_nonzero_and_stable() {
        assert!(!report_ready(None, 0)); // absent / empty
        assert!(!report_ready(None, 50)); // first sighting
        assert!(!report_ready(Some(40), 50)); // still growing
        assert!(!report_ready(Some(50), 0)); // truncated to empty
        assert!(report_ready(Some(50), 50)); // stable, non-zero
    }

    fn targets() -> Vec<TargetChoice> {
        vec![
            TargetChoice {
                idx: 2,
                label: "codex · muxdock".into(),
            },
            TargetChoice {
                idx: 5,
                label: "claude · web".into(),
            },
        ]
    }

    #[test]
    fn new_defaults_selected_to_given_idx_when_present() {
        let s = TestRequestState::new(1, "req".into(), "hint".into(), targets(), Some(5));
        assert_eq!(s.selected.as_ref().map(|t| t.idx), Some(5));
    }

    #[test]
    fn new_falls_back_to_first_target_when_default_absent() {
        let s = TestRequestState::new(1, "req".into(), "hint".into(), targets(), Some(99));
        assert_eq!(s.selected.as_ref().map(|t| t.idx), Some(2));
    }

    #[test]
    fn can_send_requires_selection_and_nonblank_requirement() {
        let mut s = TestRequestState::new(1, "req".into(), String::new(), targets(), Some(2));
        assert!(s.can_send());
        s.requirement = "   ".into();
        assert!(!s.can_send());
        s.requirement = "req".into();
        s.selected = None;
        assert!(!s.can_send());
    }

    #[test]
    fn new_with_no_targets_has_no_selection() {
        let s = TestRequestState::new(1, "req".into(), String::new(), vec![], None);
        assert!(s.selected.is_none());
        assert!(!s.can_send());
    }
}
