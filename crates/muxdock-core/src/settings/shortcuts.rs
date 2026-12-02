//! Read-only keyboard-shortcut reference shown in the Settings overlay.
//! `id` is a stable string the bin matches against `input::Chord` for a
//! drift-guard test; the bin owns the actual chord matching.

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shortcut {
    pub id: &'static str,
    pub keys: &'static str,
    pub description: &'static str,
}

#[must_use]
pub fn shortcut_catalog() -> Vec<Shortcut> {
    vec![
        Shortcut {
            id: "open_settings",
            keys: "Ctrl+,",
            description: "Open settings",
        },
        Shortcut {
            id: "command_palette",
            keys: "Ctrl+Shift+P",
            description: "Command palette",
        },
        Shortcut {
            id: "new_tab",
            keys: "Ctrl+Shift+T",
            description: "New tab",
        },
        Shortcut {
            id: "close_focused",
            keys: "Ctrl+Shift+W",
            description: "Close focused pane/tab",
        },
        Shortcut {
            id: "toggle_side_panel",
            keys: "Ctrl+Shift+B",
            description: "Toggle side panel",
        },
        Shortcut {
            id: "split_horizontal",
            keys: "Ctrl+\\",
            description: "Split horizontally",
        },
        Shortcut {
            id: "split_vertical",
            keys: "Ctrl+Shift+\\",
            description: "Split vertically",
        },
        Shortcut {
            id: "font_increase",
            keys: "Ctrl+=",
            description: "Increase terminal font size",
        },
        Shortcut {
            id: "font_decrease",
            keys: "Ctrl+-",
            description: "Decrease terminal font size",
        },
        Shortcut {
            id: "font_reset",
            keys: "Ctrl+0",
            description: "Reset terminal font size",
        },
        Shortcut {
            id: "focus_left",
            keys: "Alt+Left",
            description: "Focus pane left",
        },
        Shortcut {
            id: "focus_right",
            keys: "Alt+Right",
            description: "Focus pane right",
        },
        Shortcut {
            id: "focus_up",
            keys: "Alt+Up",
            description: "Focus pane up",
        },
        Shortcut {
            id: "focus_down",
            keys: "Alt+Down",
            description: "Focus pane down",
        },
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_and_fields_non_empty() {
        let cat = shortcut_catalog();
        let mut ids: Vec<_> = cat.iter().map(|s| s.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), cat.len(), "duplicate shortcut id");
        for s in &cat {
            assert!(
                !s.keys.is_empty() && !s.description.is_empty(),
                "{} empty",
                s.id
            );
        }
    }
}
