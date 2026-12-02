//! `workbench_io` — persist + restore a window's dock workbench across
//! restarts. Mirrors `ui_config`'s file-I/O ethos (config dir, forgiving
//! reads, never panics), but owns the bigger workbench document.
//!
//! The pure `dock::layout_io` engine serializes a single `DockTree`'s
//! *structure*; this layer maps each terminal's ephemeral `SessionId`
//! ↔ its stable **profile id** (via the live `sessions` arena) and
//! stitches the center tree + the sidebar width into one document:
//!
//! ```text
//! version 4
//! side_panel_mode auto
//! side_panel_px 250
//! center (tabs active=0 t:"claude-main")
//! ```
//!
//! Terminals respawn by profile id on restore (intended: auto-launch of
//! shells/agents at boot). A terminal whose profile is gone — or a
//! fallback shell with an empty profile id — is dropped.

use std::path::PathBuf;

use muxdock_core::dock::{DockTree, to_sexpr_with};
use muxdock_ui::SidePanelSizing;

use crate::WindowState;
use crate::session::{TerminalSession, sidx};

fn workbench_path() -> Option<PathBuf> {
    Some(muxdock_platform::config_dir()?.join("workbench.sexpr"))
}

/// Region names accepted on parse. Only `center` is written now; the rest
/// are tolerated (and ignored) when reading an older layout file.
const REGION_NAMES: [&str; 4] = ["center", "left", "right", "bottom"];

/// Serialize a window's workbench to the on-disk document. Terminals are
/// keyed by profile id via the live `sessions` arena; a session with no
/// profile (fallback shell) resolves to `None` and is dropped.
#[must_use]
#[allow(
    clippy::cast_possible_truncation,
    clippy::needless_borrows_for_generic_args
)]
pub fn serialize(win: &WindowState, sessions: &[Option<TerminalSession>]) -> String {
    let resolve = |id: muxdock_core::dock::SessionId| -> Option<String> {
        let idx = sidx(id);
        sessions
            .get(idx)
            .and_then(|s| s.as_ref())
            .map(|s| s.profile_id.clone())
            .filter(|p| !p.is_empty())
    };

    let mut out = String::with_capacity(256);
    out.push_str("version 4\n");
    out.push_str(if win.side_panel_sizing.is_auto() {
        "side_panel_mode auto\n"
    } else {
        "side_panel_mode custom\n"
    });
    let _ = std::fmt::Write::write_fmt(
        &mut out,
        format_args!(
            "side_panel_px {}\n",
            win.side_panel_sizing.persisted_width() as i32
        ),
    );
    // `to_sexpr_with` emits "version 4\ntree <body>\n"; keep only the node
    // body so the center region is one line.
    let body = strip_tree_header(&to_sexpr_with(&win.tree, &resolve));
    out.push_str("center ");
    out.push_str(&body);
    out.push('\n');
    out
}

/// Strip the `version N\ntree ` header (and trailing newline) from a
/// `to_sexpr*` document, leaving just the node sexpr.
fn strip_tree_header(doc: &str) -> String {
    doc.lines()
        .find_map(|l| l.trim().strip_prefix("tree ").map(str::to_string))
        .unwrap_or_default()
}

/// Parsed sizes + per-region tree *bodies* (node sexprs), ready to feed
/// to `from_sexpr_with` once a spawn-resolver is available. Trees are
/// rebuilt by the caller (it owns `&mut MuxDockApp` for spawning).
pub struct ParsedWorkbench {
    /// Responsive mode plus any custom width. A legacy document containing
    /// only `side_panel_px`/`left_px` maps to Custom so upgrades preserve the
    /// user's established layout.
    pub side_panel_sizing: Option<SidePanelSizing>,
    /// Region name → its node-sexpr body (wrapped back into a `tree` line
    /// so `from_sexpr_with` can parse it). Only `center` is applied on
    /// restore; legacy side/bottom regions are tolerated and ignored.
    pub regions: Vec<(String, String)>,
}

/// Parse the document into the sidebar width + region bodies. Returns
/// `None` if there is no recognizable content (caller falls back to the
/// default layout).
#[must_use]
pub fn parse(text: &str) -> Option<ParsedWorkbench> {
    let mut side_panel_mode = None;
    let mut side_panel_px = None;
    let mut left_px = None;
    let mut regions = Vec::new();
    for raw in text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() || line == "version 4" {
            continue;
        }
        if let Some(v) = line.strip_prefix("side_panel_mode ") {
            side_panel_mode = Some(v.trim());
        } else if let Some(v) = line.strip_prefix("side_panel_px ") {
            side_panel_px = v.trim().parse().ok();
        } else if let Some(v) = line.strip_prefix("left_px ") {
            // Legacy field: an old layout's left-panel width maps to the
            // single sidebar.
            left_px = v.trim().parse().ok();
        } else if let Some((name, body)) = line.split_once(' ')
            && REGION_NAMES.contains(&name)
        {
            // Re-wrap as a `tree` line so `from_sexpr_with` parses it.
            regions.push((name.to_string(), format!("version 4\ntree {body}")));
        }
    }
    if regions.is_empty() {
        return None;
    }
    let legacy_width = side_panel_px.or(left_px);
    let side_panel_sizing = match side_panel_mode {
        Some("auto") => Some(SidePanelSizing::Auto),
        Some("custom") => Some(SidePanelSizing::custom(
            legacy_width.unwrap_or(muxdock_ui::layout::SIDE_PANEL_DEFAULT_WIDTH),
        )),
        _ => legacy_width.map(SidePanelSizing::custom),
    };
    Some(ParsedWorkbench {
        side_panel_sizing,
        regions,
    })
}

/// Read the workbench document from disk. Missing/unreadable → `None`.
#[must_use]
pub fn load_text() -> Option<String> {
    let path = workbench_path()?;
    std::fs::read_to_string(&path).ok()
}

/// Write the workbench document. Logs and returns on any I/O failure —
/// never panics.
pub fn save_text(text: &str) {
    let Some(path) = workbench_path() else {
        eprintln!("[muxdock] workbench_io: no config dir; cannot persist layout");
        return;
    };
    if let Some(parent) = path.parent()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        eprintln!("[muxdock] workbench_io: mkdir failed: {e}");
        return;
    }
    if let Err(e) = std::fs::write(&path, text) {
        eprintln!("[muxdock] workbench_io: write failed: {e}");
    }
}

/// True if `tree` is the empty-state root (no tabs) — a region that
/// rebuilt to nothing should collapse to `None`.
#[must_use]
pub fn is_empty_tree(tree: &DockTree) -> bool {
    let root = tree.root();
    tree.tabs_of(root).is_some_and(|(t, _)| t.is_empty())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn legacy_sidebar_width_restores_as_custom() {
        let parsed = parse("version 4\nside_panel_px 326\ncenter (tabs active=0)\n").unwrap();
        assert_eq!(
            parsed.side_panel_sizing,
            Some(SidePanelSizing::Custom(326.0))
        );
    }

    #[test]
    fn explicit_auto_mode_ignores_compatibility_width() {
        let parsed =
            parse("version 4\nside_panel_mode auto\nside_panel_px 250\ncenter (tabs active=0)\n")
                .unwrap();
        assert_eq!(parsed.side_panel_sizing, Some(SidePanelSizing::Auto));
    }

    #[test]
    fn explicit_custom_mode_restores_width() {
        let parsed =
            parse("version 4\nside_panel_mode custom\nside_panel_px 312\ncenter (tabs active=0)\n")
                .unwrap();
        assert_eq!(
            parsed.side_panel_sizing,
            Some(SidePanelSizing::Custom(312.0))
        );
    }

    #[test]
    fn serialization_writes_mode_and_compatibility_width() {
        let mut win = WindowState::new_main(iced::Size::new(1_200.0, 800.0));
        let auto = serialize(&win, &[]);
        assert!(auto.contains("side_panel_mode auto\n"));
        assert!(auto.contains("side_panel_px 250\n"));

        win.side_panel_sizing = SidePanelSizing::custom(312.0);
        let custom = serialize(&win, &[]);
        assert!(custom.contains("side_panel_mode custom\n"));
        assert!(custom.contains("side_panel_px 312\n"));
    }
}
