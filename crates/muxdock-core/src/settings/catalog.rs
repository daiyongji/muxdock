//! Declarative description of the settings UI: categories → sections → fields.
//!
//! Generic scalar rows render from `Field`; list-editor sections carry an
//! `Embedded` marker the UI maps to the existing Providers / Launch-Preset
//! editors; Shortcuts/About are `Static`.

use super::model::{FieldId, PRESENT_MODES};
use crate::tool::ToolKind;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CategoryId {
    Appearance,
    Terminal,
    Agents,
    Providers,
    Remote,
    Shortcuts,
    Advanced,
    About,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Apply {
    /// Applied to the running app immediately (zoom, theme).
    Live,
    /// Persisted now; needs a restart to take effect.
    Restart,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub value: String,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum FieldKind {
    Toggle,
    Number {
        min: f64,
        max: f64,
        step: f64,
        stepper: bool,
    },
    Text,
    /// Text whose empty string means "unset" (Option<String> field).
    OptText,
    /// A fixed dropdown. For `present_mode` an extra "Auto" choice maps to unset.
    Select(Vec<Choice>),
    /// Theme preview-card grid.
    ThemeSelect,
    /// Installed-font picker; optional=true prepends a "Default (synthesized)" entry mapping to OptStr(None).
    FontFamily {
        optional: bool,
    },
    /// Ordered font-fallback chip list.
    FontList,
    /// The icon a tool's sessions show: its current mark, 更换… (built-in
    /// marks or an image file) and 恢复默认 (ADR-0294).
    SessionIcon(ToolKind),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Field {
    pub id: FieldId,
    pub label: &'static str,
    pub description: &'static str,
    pub kind: FieldKind,
    pub apply: Apply,
    /// Dotted path in `config.toml`, e.g. `["ui", "zoom_level"]` or `["theme"]`.
    pub toml_path: &'static [&'static str],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EmbeddedKind {
    Providers,
    Presets,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StaticKind {
    Shortcuts,
    About,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SectionBody {
    Fields(Vec<Field>),
    Embedded(EmbeddedKind),
    Static(StaticKind),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Section {
    pub label: &'static str,
    pub body: SectionBody,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Category {
    pub id: CategoryId,
    pub label: &'static str,
    pub sections: Vec<Section>,
}

fn present_mode_choices() -> Vec<Choice> {
    let mut v = vec![Choice {
        value: String::new(),
        label: "Auto (backend default)".into(),
    }];
    v.extend(PRESENT_MODES.iter().map(|m| Choice {
        value: (*m).to_string(),
        label: (*m).to_string(),
    }));
    v
}

fn language_choices() -> Vec<Choice> {
    vec![
        Choice {
            value: "en".into(),
            label: "English".into(),
        },
        Choice {
            value: "zh-CN".into(),
            label: "简体中文".into(),
        },
    ]
}

const fn session_icon_description(tool: ToolKind) -> &'static str {
    match tool {
        ToolKind::ClaudeCode => "Icon on Claude Code tabs and Agent Dock cards.",
        ToolKind::Codex => "Icon on Codex tabs and Agent Dock cards.",
        ToolKind::OpenCode => "Icon on OpenCode tabs and Agent Dock cards.",
        ToolKind::Shell => "Icon on shell tabs and Agent Dock cards.",
    }
}

/// `[ui.icons]` in `config.toml`: one key per tool (ADR-0294).
const fn session_icon_toml_path(tool: ToolKind) -> &'static [&'static str] {
    match tool {
        ToolKind::ClaudeCode => &["ui", "icons", "claude_code"],
        ToolKind::Codex => &["ui", "icons", "codex"],
        ToolKind::OpenCode => &["ui", "icons", "opencode"],
        ToolKind::Shell => &["ui", "icons", "shell"],
    }
}

/// The full settings catalog.
#[must_use]
pub fn catalog() -> Vec<Category> {
    use Apply::{Live, Restart};
    use FieldKind::{
        FontFamily, FontList, Number, OptText, Select, SessionIcon, ThemeSelect, Toggle,
    };
    vec![
        Category {
            id: CategoryId::Appearance,
            label: "Appearance",
            sections: vec![
                Section {
                    label: "Language",
                    body: SectionBody::Fields(vec![Field {
                        id: FieldId::Language,
                        label: "Interface language",
                        description: "Language used by MuxDock menus, dialogs, and application chrome.",
                        kind: Select(language_choices()),
                        apply: Live,
                        toml_path: &["ui", "language"],
                    }]),
                },
                Section {
                    label: "Theme",
                    body: SectionBody::Fields(vec![Field {
                        id: FieldId::Theme,
                        label: "Theme",
                        description: "Color theme. Built-ins plus any themes/*.toml.",
                        kind: ThemeSelect,
                        apply: Live,
                        toml_path: &["theme"],
                    }]),
                },
                Section {
                    label: "Session icons",
                    body: SectionBody::Fields(
                        ToolKind::ALL
                            .into_iter()
                            .map(|tool| Field {
                                id: FieldId::session_icon(tool),
                                label: tool.display_name(),
                                description: session_icon_description(tool),
                                kind: SessionIcon(tool),
                                apply: Live,
                                toml_path: session_icon_toml_path(tool),
                            })
                            .collect(),
                    ),
                },
                Section {
                    label: "Interface scale",
                    body: SectionBody::Fields(vec![Field {
                        id: FieldId::ZoomLevel,
                        label: "Interface scale level",
                        description: "Scales menus and application chrome only. Range -8..8 in half-level steps.",
                        kind: Number {
                            min: -8.0,
                            max: 8.0,
                            step: 0.5,
                            stepper: true,
                        },
                        apply: Live,
                        toml_path: &["ui", "zoom_level"],
                    }]),
                },
                Section {
                    label: "Font",
                    body: SectionBody::Fields(vec![
                        Field {
                            id: FieldId::FontFamily,
                            label: "Family",
                            description: "Primary monospace font.",
                            kind: FontFamily { optional: false },
                            apply: Restart,
                            toml_path: &["font", "family"],
                        },
                        Field {
                            id: FieldId::FontSize,
                            label: "Size",
                            description: "Terminal font size in points. Ctrl+wheel changes this live.",
                            kind: Number {
                                min: 4.0,
                                max: 96.0,
                                step: 0.5,
                                stepper: true,
                            },
                            apply: Live,
                            toml_path: &["font", "size"],
                        },
                        Field {
                            id: FieldId::FontFallback,
                            label: "Fallback",
                            description: "Comma-separated fallback families for missing glyphs.",
                            kind: FontList,
                            apply: Restart,
                            toml_path: &["font", "fallback"],
                        },
                        Field {
                            id: FieldId::FontBoldFamily,
                            label: "Bold family",
                            description: "Optional explicit bold font (blank = synthesize).",
                            kind: FontFamily { optional: true },
                            apply: Restart,
                            toml_path: &["font", "bold_family"],
                        },
                        Field {
                            id: FieldId::FontItalicFamily,
                            label: "Italic family",
                            description: "Optional explicit italic font (blank = synthesize).",
                            kind: FontFamily { optional: true },
                            apply: Restart,
                            toml_path: &["font", "italic_family"],
                        },
                    ]),
                },
            ],
        },
        Category {
            id: CategoryId::Terminal,
            label: "Terminal",
            sections: vec![Section {
                label: "Behavior",
                body: SectionBody::Fields(vec![
                    Field {
                        id: FieldId::ScrollbackRows,
                        label: "Scrollback rows",
                        description: "Lines kept per pane. Changes apply immediately. Range 1..50000.",
                        kind: Number {
                            min: 1.0,
                            max: 50_000.0,
                            step: 100.0,
                            stepper: false,
                        },
                        apply: Live,
                        toml_path: &["terminal", "scrollback_rows"],
                    },
                    Field {
                        id: FieldId::KeepAgentPaneOnExit,
                        label: "Keep agent pane on exit",
                        description: "Leave an agent pane open (Enter to relaunch) when the child exits.",
                        kind: Toggle,
                        apply: Restart,
                        toml_path: &["ui", "keep_agent_pane_on_exit"],
                    },
                    Field {
                        id: FieldId::ClaudeFullscreen,
                        label: "Claude fullscreen renderer",
                        description: "Use Claude Code's alt-screen view instead of the classic inline view.",
                        kind: Toggle,
                        apply: Restart,
                        toml_path: &["claude", "fullscreen"],
                    },
                    Field {
                        id: FieldId::CodexFullscreen,
                        label: "Codex fullscreen renderer",
                        description: "Use Codex's faster alt-screen view for project sessions; persistent terminal scrollback is unavailable.",
                        kind: Toggle,
                        apply: Restart,
                        toml_path: &["codex", "fullscreen"],
                    },
                ]),
            }],
        },
        Category {
            id: CategoryId::Agents,
            label: "Agents & Launch",
            sections: vec![
                Section {
                    label: "Codex",
                    body: SectionBody::Fields(vec![Field {
                        id: FieldId::CodexCapacityRetry,
                        label: "Automatically retry model-capacity errors",
                        description: "Send Codex `continue` once when each selected-model capacity error appears.",
                        kind: Toggle,
                        apply: Live,
                        toml_path: &["codex", "auto_retry_capacity"],
                    }]),
                },
                Section {
                    label: "Launch presets",
                    body: SectionBody::Embedded(EmbeddedKind::Presets),
                },
            ],
        },
        Category {
            id: CategoryId::Providers,
            label: "Providers",
            sections: vec![Section {
                label: "Providers",
                body: SectionBody::Embedded(EmbeddedKind::Providers),
            }],
        },
        Category {
            id: CategoryId::Remote,
            label: "Remote",
            sections: vec![
                Section {
                    label: "Live Sessions",
                    body: SectionBody::Fields(vec![
                        Field {
                            id: FieldId::LiveShareBrokerUrl,
                            label: "Broker URL",
                            description: "Default WSS endpoint used to share the current session.",
                            kind: OptText,
                            apply: Restart,
                            toml_path: &["live_share", "broker_url"],
                        },
                        Field {
                            id: FieldId::LiveShareAllowInsecureLoopback,
                            label: "Allow insecure loopback broker",
                            description: "Permit ws:// only for localhost development brokers.",
                            kind: Toggle,
                            apply: Restart,
                            toml_path: &["live_share", "allow_insecure_loopback"],
                        },
                    ]),
                },
                Section {
                    label: "SSH Polling",
                    body: SectionBody::Fields(vec![
                        Field {
                            id: FieldId::RemoteStatusSecs,
                            label: "Live-status poll interval",
                            description: "Seconds between SSH live-status round-trips. Range 2..120.",
                            kind: Number {
                                min: 2.0,
                                max: 120.0,
                                step: 1.0,
                                stepper: false,
                            },
                            apply: Restart,
                            toml_path: &["ui", "remote_status_secs"],
                        },
                        Field {
                            id: FieldId::RemoteProbeTimeoutSecs,
                            label: "SSH probe timeout",
                            description: "Seconds before an SSH probe command times out. Range 5..120.",
                            kind: Number {
                                min: 5.0,
                                max: 120.0,
                                step: 1.0,
                                stepper: false,
                            },
                            apply: Restart,
                            toml_path: &["remote", "probe_timeout_secs"],
                        },
                    ]),
                },
            ],
        },
        Category {
            id: CategoryId::Shortcuts,
            label: "Keyboard Shortcuts",
            sections: vec![Section {
                label: "Shortcuts",
                body: SectionBody::Static(StaticKind::Shortcuts),
            }],
        },
        Category {
            id: CategoryId::Advanced,
            label: "Advanced",
            sections: vec![
                Section {
                    label: "Updates",
                    body: SectionBody::Fields(vec![Field {
                        id: FieldId::AutomaticUpdates,
                        label: "Automatic updates",
                        description: "Direct-download builds prepare signed updates in the background; installation stays explicit. Microsoft Store builds are updated by the Store.",
                        kind: Toggle,
                        apply: Live,
                        toml_path: &["update", "automatic"],
                    }]),
                },
                Section {
                    label: "Advanced",
                    body: SectionBody::Fields(vec![
                        Field {
                            id: FieldId::ConfirmOnClose,
                            label: "Confirm before closing MuxDock",
                            description: "Ask for confirmation before closing the main window and exiting MuxDock.",
                            kind: Toggle,
                            apply: Live,
                            toml_path: &["ui", "confirm_on_close"],
                        },
                        Field {
                            id: FieldId::ShutdownTimeoutMs,
                            label: "Shutdown timeout (ms)",
                            description: "Grace period for child processes to exit on close.",
                            kind: Number {
                                min: 0.0,
                                max: 60_000.0,
                                step: 100.0,
                                stepper: false,
                            },
                            apply: Restart,
                            toml_path: &["shutdown", "timeout_ms"],
                        },
                        Field {
                            id: FieldId::PresentMode,
                            label: "Present mode",
                            description: "wgpu surface present mode. Auto lets the backend choose.",
                            kind: Select(present_mode_choices()),
                            apply: Restart,
                            toml_path: &["ui", "present_mode"],
                        },
                    ]),
                },
            ],
        },
        Category {
            id: CategoryId::About,
            label: "About",
            sections: vec![Section {
                label: "About",
                body: SectionBody::Static(StaticKind::About),
            }],
        },
    ]
}

/// All `Field`s across the catalog, flattened.
#[must_use]
pub fn all_fields() -> Vec<Field> {
    catalog()
        .into_iter()
        .flat_map(|c| c.sections)
        .filter_map(|s| match s.body {
            SectionBody::Fields(f) => Some(f),
            _ => None,
        })
        .flatten()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_scalar_field_id_has_exactly_one_catalog_entry() {
        let fields = all_fields();
        for id in FieldId::ALL {
            let n = fields.iter().filter(|f| f.id == id).count();
            assert_eq!(n, 1, "{id:?} appears {n} times in the catalog (want 1)");
        }
        assert_eq!(fields.len(), FieldId::ALL.len(), "catalog has stray fields");
    }

    #[test]
    fn every_toml_path_is_non_empty() {
        for f in all_fields() {
            assert!(!f.toml_path.is_empty(), "{:?} has empty toml_path", f.id);
        }
    }

    #[test]
    fn live_fields_include_language_and_appearance_controls() {
        let live: Vec<_> = all_fields()
            .into_iter()
            .filter(|f| f.apply == Apply::Live)
            .map(|f| f.id)
            .collect();
        assert_eq!(
            live,
            vec![
                FieldId::Language,
                FieldId::Theme,
                FieldId::ClaudeCodeIcon,
                FieldId::CodexIcon,
                FieldId::OpenCodeIcon,
                FieldId::ShellIcon,
                FieldId::ZoomLevel,
                FieldId::FontSize,
                FieldId::ScrollbackRows,
                FieldId::CodexCapacityRetry,
                FieldId::AutomaticUpdates,
                FieldId::ConfirmOnClose,
            ]
        );
    }

    #[test]
    fn stepper_fields_have_dense_ranges() {
        // A stepper's +/- buttons must be a meaningful fine-adjustment unit, but the center value is directly
        // typeable, so the guard only rejects absurd step/range mismatches (e.g. step 1 over 0..50000).
        for f in all_fields() {
            if let FieldKind::Number {
                min,
                max,
                step,
                stepper: true,
            } = f.kind
            {
                assert!(
                    (max - min) / step <= 200.0,
                    "{:?} is a stepper but spans {} steps",
                    f.id,
                    (max - min) / step
                );
            }
        }
    }

    #[test]
    fn expected_control_kinds() {
        use crate::settings::model::FieldId as F;
        let kind = |id: F| {
            all_fields()
                .into_iter()
                .find(|f| f.id == id)
                .map(|f| f.kind)
        };
        assert!(matches!(kind(F::Language), Some(FieldKind::Select(_))));
        assert_eq!(kind(F::Theme), Some(FieldKind::ThemeSelect));
        let zoom_kind = kind(F::ZoomLevel);
        assert!(matches!(
            &zoom_kind,
            Some(FieldKind::Number { stepper: true, .. })
        ));
        let step = match zoom_kind {
            Some(FieldKind::Number { step, .. }) => step,
            _ => 0.0,
        };
        assert!((step - 0.5).abs() < f64::EPSILON);
        assert_eq!(kind(F::ConfirmOnClose), Some(FieldKind::Toggle));
        assert_eq!(kind(F::AutomaticUpdates), Some(FieldKind::Toggle));
        assert_eq!(kind(F::CodexCapacityRetry), Some(FieldKind::Toggle));
        assert!(matches!(
            kind(F::FontSize),
            Some(FieldKind::Number { stepper: true, .. })
        ));
        assert!(matches!(
            kind(F::ScrollbackRows),
            Some(FieldKind::Number { stepper: false, .. })
        ));
        assert_eq!(
            all_fields()
                .into_iter()
                .find(|field| field.id == F::ScrollbackRows)
                .map(|field| field.apply),
            Some(Apply::Live)
        );
        assert_eq!(
            kind(F::FontFamily),
            Some(FieldKind::FontFamily { optional: false })
        );
        assert_eq!(
            kind(F::FontBoldFamily),
            Some(FieldKind::FontFamily { optional: true })
        );
        assert_eq!(
            kind(F::FontItalicFamily),
            Some(FieldKind::FontFamily { optional: true })
        );
        assert_eq!(kind(F::FontFallback), Some(FieldKind::FontList));
        for tool in ToolKind::ALL {
            assert_eq!(
                kind(F::session_icon(tool)),
                Some(FieldKind::SessionIcon(tool))
            );
        }
        assert_eq!(kind(F::LiveShareBrokerUrl), Some(FieldKind::OptText));
    }

    #[test]
    fn font_family_kinds_match_value_types() {
        let s = crate::settings::model::Settings::default();
        for f in all_fields() {
            if let FieldKind::FontFamily { optional } = f.kind {
                let v = crate::settings::model::field_value(&s, f.id);
                if optional {
                    assert!(
                        matches!(v, crate::settings::model::FieldValue::OptStr(_)),
                        "{:?}",
                        f.id
                    );
                } else {
                    assert!(
                        matches!(v, crate::settings::model::FieldValue::Str(_)),
                        "{:?}",
                        f.id
                    );
                }
            }
        }
    }
}
