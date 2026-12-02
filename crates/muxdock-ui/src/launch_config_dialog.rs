//! Pre-launch configuration modal (N19). Rendered appearance is manual
//! acceptance — needs a display.

use iced::advanced::text::Wrapping;
use iced::widget::{button, checkbox, column, container, pick_list, row, text, text_editor};
use iced::{Element, Length, Padding};
use muxdock_core::launch_preset::{
    ClaudePermissionMode, CodexSandbox, EffortLevel, FieldCaps, LaunchPreset, PermKind,
    PermissionSetting, field_caps,
};
use muxdock_core::project_view::{AgentTool, ProjectTarget};
use muxdock_theme::ThemeTokens;

use crate::i18n::{tr, tr_owned};
use crate::layout::LayoutScale;
use crate::modal::{modal_card_style, modal_shell};
use crate::standard_text_edit::{text_editor as standard_text_editor, text_input};
use crate::style::with_alpha;
use crate::theme_ext::ToIced;

// ---------------------------------------------------------------------------
// Preset filtering
// ---------------------------------------------------------------------------

/// Presets applicable to a given tool — the launch-config dropdown shows only
/// these, so a foreign-tool preset can never be selected/applied (N19).
#[must_use]
pub fn presets_for_tool<'a>(
    presets: &'a [LaunchPreset],
    tool: &AgentTool,
) -> Vec<&'a LaunchPreset> {
    presets.iter().filter(|p| &p.tool == tool).collect()
}

// ---------------------------------------------------------------------------
// Display wrappers for enum pick_list options
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PermOption(ClaudePermissionMode);

impl std::fmt::Display for PermOption {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(tr(match self.0 {
            ClaudePermissionMode::Default => "Default",
            ClaudePermissionMode::AcceptEdits => "Auto-accept edits",
            ClaudePermissionMode::Plan => "Plan",
            ClaudePermissionMode::Auto => "Auto",
            ClaudePermissionMode::BypassPermissions => "Bypass (skip all)",
        }))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SandboxOption(CodexSandbox);

impl std::fmt::Display for SandboxOption {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(tr(match self.0 {
            CodexSandbox::ReadOnly => "ReadOnly",
            CodexSandbox::WorkspaceWrite => "WorkspaceWrite",
            CodexSandbox::DangerFullAccess => "DangerFullAccess",
        }))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct EffortOption(EffortLevel);

impl std::fmt::Display for EffortOption {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(tr(match self.0 {
            EffortLevel::Minimal => "Minimal",
            EffortLevel::Low => "Low",
            EffortLevel::Medium => "Medium",
            EffortLevel::High => "High",
        }))
    }
}

/// A named model choice for the pick_list. `value == None` is "Default" (omit
/// `--model`). Display shows the friendly label.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ModelOption {
    label: String,
    value: Option<String>,
}

impl std::fmt::Display for ModelOption {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.label)
    }
}

// A "临时" sentinel entry for the preset pick_list.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PresetOption {
    id: Option<String>, // None = ad-hoc / 临时
    label: String,
}

impl std::fmt::Display for PresetOption {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.label)
    }
}

// ---------------------------------------------------------------------------
// Public state
// ---------------------------------------------------------------------------

/// Modal state. `based_on`/`dirty` drive the `[更新预设]`/`[另存为预设]` controls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchConfigState {
    pub tool: AgentTool,
    pub target: ProjectTarget,
    /// Preset id this config started from, `None` = 临时.
    pub based_on: Option<String>,
    pub dirty: bool,
    pub model: Option<String>,
    pub permission: Option<PermissionSetting>,
    pub effort: Option<EffortLevel>,
    pub provider_id: Option<String>,
    pub remember_default: bool,
    /// Custom environment variables for the launched agent.
    pub env: Vec<(String, String)>,
}

impl LaunchConfigState {
    /// A blank "临时" config for `(tool, target)`.
    #[must_use]
    pub fn blank(tool: AgentTool, target: ProjectTarget) -> Self {
        Self {
            tool,
            target,
            based_on: None,
            dirty: false,
            model: None,
            permission: None,
            effort: None,
            provider_id: None,
            remember_default: false,
            env: Vec::new(),
        }
    }

    /// Build the `LaunchPreset` the current fields describe, with `id`/`name`.
    #[must_use]
    pub fn to_preset(&self, id: String, name: String) -> LaunchPreset {
        LaunchPreset {
            id,
            name,
            tool: self.tool.clone(),
            model: self.model.clone(),
            permission: self.permission,
            effort: self.effort,
            provider_id: self.provider_id.clone(),
            env: self.env.clone(),
        }
    }
}

// ---------------------------------------------------------------------------
// Pure reducer
// ---------------------------------------------------------------------------

/// Fill the editable fields from a library preset, clearing `dirty`.
pub fn apply_preset(state: &mut LaunchConfigState, preset: &LaunchPreset) {
    state.based_on = Some(preset.id.clone());
    state.dirty = false;
    state.model.clone_from(&preset.model);
    state.permission = preset.permission;
    state.effort = preset.effort;
    state.provider_id.clone_from(&preset.provider_id);
    state.env.clone_from(&preset.env);
}

// ---------------------------------------------------------------------------
// Provider name helper
// ---------------------------------------------------------------------------

/// A minimal entry used by the view to show provider names in the pick_list.
pub struct ProviderEntry {
    pub id: String,
    pub name: String,
}

impl std::fmt::Display for ProviderEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.name)
    }
}

// ---------------------------------------------------------------------------
// View
// ---------------------------------------------------------------------------

const PERM_OPTIONS: &[PermOption] = &[
    PermOption(ClaudePermissionMode::Default),
    PermOption(ClaudePermissionMode::AcceptEdits),
    PermOption(ClaudePermissionMode::Plan),
    PermOption(ClaudePermissionMode::Auto),
    PermOption(ClaudePermissionMode::BypassPermissions),
];

const SANDBOX_OPTIONS: &[SandboxOption] = &[
    SandboxOption(CodexSandbox::ReadOnly),
    SandboxOption(CodexSandbox::WorkspaceWrite),
    SandboxOption(CodexSandbox::DangerFullAccess),
];

const EFFORT_OPTIONS: &[EffortOption] = &[
    EffortOption(EffortLevel::Minimal),
    EffortOption(EffortLevel::Low),
    EffortOption(EffortLevel::Medium),
    EffortOption(EffortLevel::High),
];

/// Derive a display label for the target (used in the modal title).
fn target_label(target: &ProjectTarget) -> String {
    match target {
        ProjectTarget::Local => tr("Local").to_owned(),
        ProjectTarget::Wsl { distro } => format!("WSL ({distro})"),
        ProjectTarget::Ssh { host, .. } => host.clone(),
    }
}

/// The launch-config modal.
///
/// # Callbacks
/// - `on_select_preset`: user picked a preset by id (`None` = 临时).
/// - `on_set_model`: user selected a model string.
/// - `on_set_permission`: user picked a Claude permission mode.
/// - `on_set_sandbox`: user picked a Codex sandbox.
/// - `on_set_effort`: user picked a Codex effort level.
/// - `on_set_provider`: user picked a provider by id (`None` = default).
/// - `on_toggle_remember`: user toggled the remember-default checkbox.
/// - `on_save_as`: save current fields as a new preset.
/// - `on_update_preset`: overwrite the `based_on` preset (shown only when `dirty` + `based_on`).
/// - `on_dismiss`: cancel / scrim click.
/// - `on_launch`: start the session with current fields.
/// - `on_set_name`: the "save as" preset name text changed.
///
/// `row_name` is the launcher row's display label (project / location leaf),
/// shown in the title. `save_name` seeds the name `text_input` ("" → auto-name
/// at save time). `model_options`, when non-empty, replaces the built-in model
/// list — the caller passes the selected provider's models for Local/WSL.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn launch_config_dialog<'a, Message: Clone + 'a>(
    state: &'a LaunchConfigState,
    presets: &'a [LaunchPreset],
    providers: &'a [ProviderEntry],
    row_name: &str,
    save_name: &str,
    model_options: &[String],
    on_select_preset: impl Fn(Option<String>) -> Message + Clone + 'a,
    on_set_model: impl Fn(Option<String>) -> Message + Clone + 'a,
    on_set_permission: impl Fn(PermissionSetting) -> Message + Clone + 'a,
    on_set_sandbox: impl Fn(PermissionSetting) -> Message + Clone + 'a,
    on_set_effort: impl Fn(EffortLevel) -> Message + Clone + 'a,
    on_set_provider: impl Fn(Option<String>) -> Message + Clone + 'a,
    on_toggle_remember: impl Fn(bool) -> Message + 'a,
    on_set_name: impl Fn(String) -> Message + Clone + 'a,
    env_content: &'a text_editor::Content,
    on_env_action: impl Fn(text_editor::Action) -> Message + 'a,
    on_save_as: Message,
    on_update_preset: Message,
    on_dismiss: Message,
    on_launch: Message,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let caps: FieldCaps = field_caps(&state.tool, &state.target);
    let label_color = theme.text_secondary.to_iced();
    let label_size = layout.text_size_sm();
    let input_size = layout.text_size_md();
    let lw = Length::Fixed(90.0 * layout.ui_scale); // label column width

    // --- Title ---
    // Prefer the launcher row's display label; fall back to the target label.
    let row_label = if row_name.is_empty() {
        target_label(&state.target)
    } else {
        row_name.to_owned()
    };
    let title_str = tr_owned(format!(
        "Launch {} · {}",
        row_label,
        state.tool.display_name()
    ));
    let title = text(title_str)
        .size(layout.text_size_xl())
        .color(theme.text_primary.to_iced());

    // --- Preset pick_list ---
    let filtered_presets = presets_for_tool(presets, &state.tool);
    let mut preset_options: Vec<PresetOption> = vec![PresetOption {
        id: None,
        label: tr("Temporary (not based on a preset)").to_owned(),
    }];
    for p in &filtered_presets {
        preset_options.push(PresetOption {
            id: Some(p.id.clone()),
            label: p.name.clone(),
        });
    }
    let selected_preset = state.based_on.as_ref().map_or_else(
        || {
            Some(PresetOption {
                id: None,
                label: tr("Temporary (not based on a preset)").to_owned(),
            })
        },
        |id| {
            preset_options
                .iter()
                .find(|o| o.id.as_deref() == Some(id.as_str()))
                .cloned()
        },
    );
    let preset_row = labeled_row(
        "Preset",
        pick_list(preset_options, selected_preset, move |opt: PresetOption| {
            on_select_preset(opt.id)
        })
        .text_size(input_size)
        .width(Length::Fill)
        .into(),
        label_color,
        label_size,
        lw,
        layout,
    );

    // --- Model field ---
    let model_row = if caps.model {
        // A selected provider's models override the named list (Local/WSL only;
        // SSH disables the provider field, so model_options is empty there).
        let choices: Vec<ModelOption> = if model_options.is_empty() {
            muxdock_core::launch_preset::model_choices(&state.tool)
                .into_iter()
                .map(|(label, value)| ModelOption {
                    label: if label == "Default" {
                        tr("Default").to_owned()
                    } else {
                        label.to_owned()
                    },
                    value: value.map(str::to_owned),
                })
                .collect()
        } else {
            let mut v = vec![ModelOption {
                label: tr("Default").to_owned(),
                value: None,
            }];
            v.extend(model_options.iter().map(|m| ModelOption {
                label: m.clone(),
                value: Some(m.clone()),
            }));
            v
        };
        // Show the current value's label; an unknown value (not in the list)
        // shows nothing selected (placeholder).
        let selected = choices.iter().find(|o| o.value == state.model).cloned();
        let model_pick = pick_list(choices, selected, move |o: ModelOption| {
            on_set_model(o.value)
        })
        .text_size(input_size)
        .width(Length::Fill)
        .placeholder(tr("(tool default)"));
        Some(labeled_row(
            "Model",
            model_pick.into(),
            label_color,
            label_size,
            lw,
            layout,
        ))
    } else {
        None
    };

    // --- Permission / Sandbox ---
    let perm_row: Option<Element<'a, Message>> = match caps.permission {
        PermKind::ClaudeMode => {
            let selected = state.permission.and_then(|p| {
                if let PermissionSetting::Claude(m) = p {
                    Some(PermOption(m))
                } else {
                    None
                }
            });
            Some(labeled_row(
                "Permission mode",
                pick_list(PERM_OPTIONS, selected, move |opt: PermOption| {
                    on_set_permission(PermissionSetting::Claude(opt.0))
                })
                .text_size(input_size)
                .width(Length::Fill)
                .into(),
                label_color,
                label_size,
                lw,
                layout,
            ))
        }
        PermKind::CodexSandbox => {
            let selected = state.permission.and_then(|p| {
                if let PermissionSetting::CodexSandbox(s) = p {
                    Some(SandboxOption(s))
                } else {
                    None
                }
            });
            Some(labeled_row(
                "Sandbox",
                pick_list(SANDBOX_OPTIONS, selected, move |opt: SandboxOption| {
                    on_set_sandbox(PermissionSetting::CodexSandbox(opt.0))
                })
                .text_size(input_size)
                .width(Length::Fill)
                .into(),
                label_color,
                label_size,
                lw,
                layout,
            ))
        }
        PermKind::None => None,
    };

    // --- Effort ---
    let effort_row = if caps.effort {
        let selected = state.effort.map(EffortOption);
        Some(labeled_row(
            "Effort",
            pick_list(EFFORT_OPTIONS, selected, move |opt: EffortOption| {
                on_set_effort(opt.0)
            })
            .text_size(input_size)
            .width(Length::Fill)
            .into(),
            label_color,
            label_size,
            lw,
            layout,
        ))
    } else {
        None
    };

    // --- Provider ---
    let provider_row: Element<'a, Message> = if caps.provider {
        let provider_ids: Vec<String> = providers.iter().map(|p| p.id.clone()).collect();
        let provider_labels: Vec<String> = providers.iter().map(|p| p.name.clone()).collect();
        let selected_label = state.provider_id.as_ref().and_then(|id| {
            providers
                .iter()
                .find(|p| &p.id == id)
                .map(|p| p.name.clone())
        });
        let on_prov_pick = move |name: String| {
            let id = provider_labels
                .iter()
                .zip(provider_ids.iter())
                .find(|(l, _)| *l == &name)
                .map(|(_, id)| id.clone());
            on_set_provider(id)
        };
        labeled_row(
            "Provider",
            pick_list(
                providers.iter().map(|p| p.name.clone()).collect::<Vec<_>>(),
                selected_label,
                on_prov_pick,
            )
            .placeholder(tr("(default)"))
            .text_size(input_size)
            .width(Length::Fill)
            .into(),
            label_color,
            label_size,
            lw,
            layout,
        )
    } else {
        labeled_row(
            "Provider",
            text(tr(
                "Remote authentication is provided by SSH and cannot be changed here.",
            ))
            .size(label_size)
            .color(theme.text_muted.to_iced())
            .into(),
            label_color,
            label_size,
            lw,
            layout,
        )
    };

    // --- Env editor (always shown, not gated by caps) ---
    let env_row = {
        let editor = standard_text_editor(env_content)
        .placeholder(tr("KEY=VALUE per line (e.g. ANTHROPIC_BASE_URL=…)"))
            // A long unbreakable value (a base64-ish auth token, a URL with no
            // spaces) must wrap at the glyph level instead of overflowing the box
            // edge invisibly; `WordOrGlyph` still breaks normal text on words.
            .wrapping(Wrapping::WordOrGlyph)
            .on_action(on_env_action);
        labeled_row(
            "Environment variables",
            editor.into(),
            label_color,
            label_size,
            lw,
            layout,
        )
    };

    // --- Preset name (seeds 另存为预设 / auto-name) ---
    let name_row = labeled_row(
        "Name",
        text_input(tr("(auto name)"), save_name)
            .on_input(on_set_name)
            .size(input_size)
            .width(Length::Fill)
            .into(),
        label_color,
        label_size,
        lw,
        layout,
    );

    // --- Remember checkbox ---
    let remember_check = checkbox(state.remember_default)
        .label(tr("Remember as default for this row"))
        .on_toggle(on_toggle_remember)
        .size(layout.text_size_md())
        .text_size(label_size);

    // --- Button row ---
    let accent = theme.accent.to_iced();
    let accent_soft = with_alpha(theme.accent, 0.22).to_iced();
    let border = theme.border.to_iced();
    let radius = layout.border_radius_sm();
    let fg = theme.text_primary.to_iced();
    let muted = theme.text_muted.to_iced();
    let hover = theme.hover.to_iced();

    let save_as_btn = button(text(tr("Save as preset…")).size(label_size).color(muted))
        .padding(Padding::from([layout.padding_xs(), layout.padding_md()]))
        .style(move |_t, _s| small_btn_style(border, radius))
        .on_press(on_save_as);

    let cancel_btn = button(text(tr("Cancel")).size(label_size).color(muted))
        .padding(Padding::from([layout.padding_xs(), layout.padding_md()]))
        .style(move |_t, _s| small_btn_style(border, radius))
        .on_press(on_dismiss.clone());

    let launch_btn = button(text(tr("Launch")).size(label_size).color(fg))
        .padding(Padding::from([layout.padding_xs(), layout.padding_md()]))
        .style(move |_t, status| {
            let bg = match status {
                button::Status::Hovered | button::Status::Pressed => hover,
                _ => accent,
            };
            button::Style {
                background: Some(iced::Background::Color(bg)),
                text_color: fg,
                border: iced::Border {
                    radius: radius.into(),
                    width: 0.0,
                    color: border,
                },
                ..Default::default()
            }
        })
        .on_press(on_launch);

    let mut btn_row = row![save_as_btn].spacing(layout.padding_sm());
    if state.based_on.is_some() && state.dirty {
        let update_btn = button(text(tr("Update preset")).size(label_size).color(accent))
            .padding(Padding::from([layout.padding_xs(), layout.padding_md()]))
            .style(move |_t, _s| button::Style {
                background: Some(iced::Background::Color(accent_soft)),
                text_color: accent,
                border: iced::Border {
                    radius: radius.into(),
                    color: accent,
                    width: layout.border_thin(),
                },
                ..Default::default()
            })
            .on_press(on_update_preset);
        btn_row = btn_row.push(update_btn);
    }
    btn_row = btn_row
        .push(iced::widget::Space::new().width(Length::Fill))
        .push(cancel_btn)
        .push(launch_btn);

    // --- Assemble form ---
    let mut form = column![title, preset_row].spacing(layout.padding_md());
    if let Some(r) = model_row {
        form = form.push(r);
    }
    if let Some(r) = perm_row {
        form = form.push(r);
    }
    if let Some(r) = effort_row {
        form = form.push(r);
    }
    form = form.push(provider_row);
    form = form.push(env_row);
    form = form
        .push(name_row)
        .push(remember_check)
        .push(btn_row)
        .padding(layout.padding_xl());

    let card = container(form)
        .width(Length::Fixed(460.0 * layout.ui_scale))
        .style(modal_card_style(theme, layout));

    modal_shell(card.into(), on_dismiss, theme)
}

// ---------------------------------------------------------------------------
// Private helpers
// ---------------------------------------------------------------------------

/// A label + control row, label left-aligned at a fixed width.
fn labeled_row<'a, Message: 'a>(
    label: &'static str,
    control: Element<'a, Message>,
    label_color: iced::Color,
    label_size: f32,
    label_width: Length,
    layout: LayoutScale,
) -> Element<'a, Message> {
    row![
        text(tr(label))
            .size(label_size)
            .color(label_color)
            .width(label_width),
        control,
    ]
    .spacing(layout.padding_md())
    .align_y(iced::Alignment::Center)
    .into()
}

/// Shared minor-button style (no fill, border).
fn small_btn_style(border_color: iced::Color, radius: f32) -> button::Style {
    button::Style {
        background: None,
        text_color: border_color,
        border: iced::Border {
            radius: radius.into(),
            color: border_color,
            width: 1.0,
        },
        ..Default::default()
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn preset() -> LaunchPreset {
        LaunchPreset {
            id: "a".into(),
            name: "A".into(),
            tool: AgentTool::ClaudeCode,
            model: Some("opus".into()),
            permission: Some(PermissionSetting::Claude(ClaudePermissionMode::Plan)),
            effort: None,
            provider_id: Some("relay".into()),
            env: Vec::new(),
        }
    }

    #[test]
    fn apply_preset_copies_env_and_to_preset_round_trips() {
        let mut s = LaunchConfigState::blank(AgentTool::ClaudeCode, ProjectTarget::Local);
        assert!(s.env.is_empty());
        let mut p = preset();
        p.env = vec![("K".into(), "V".into())];
        apply_preset(&mut s, &p);
        assert_eq!(s.env, vec![("K".to_owned(), "V".to_owned())]);
        let built = s.to_preset("id".into(), "n".into());
        assert_eq!(built.env, s.env);
    }

    #[test]
    fn apply_preset_fills_fields_and_clears_dirty() {
        let mut s = LaunchConfigState::blank(AgentTool::ClaudeCode, ProjectTarget::Local);
        s.dirty = true;
        apply_preset(&mut s, &preset());
        assert_eq!(s.based_on.as_deref(), Some("a"));
        assert!(!s.dirty);
        assert_eq!(s.model.as_deref(), Some("opus"));
        assert_eq!(
            s.permission,
            Some(PermissionSetting::Claude(ClaudePermissionMode::Plan))
        );
    }

    #[test]
    fn to_preset_uses_current_fields() {
        let mut s = LaunchConfigState::blank(AgentTool::Codex, ProjectTarget::Local);
        s.effort = Some(EffortLevel::High);
        let p = s.to_preset("id1".into(), "Fast".into());
        assert_eq!(p.tool, AgentTool::Codex);
        assert_eq!(p.effort, Some(EffortLevel::High));
        assert_eq!(p.id, "id1");
    }

    #[test]
    fn presets_for_tool_filters_by_tool() {
        let mk = |id: &str, tool: AgentTool| LaunchPreset {
            id: id.into(),
            name: id.into(),
            tool,
            model: None,
            permission: None,
            effort: None,
            provider_id: None,
            env: Vec::new(),
        };
        let all = vec![
            mk("a", AgentTool::ClaudeCode),
            mk("b", AgentTool::Codex),
            mk("c", AgentTool::ClaudeCode),
        ];
        let claude = presets_for_tool(&all, &AgentTool::ClaudeCode);
        assert_eq!(claude.len(), 2);
        assert!(claude.iter().all(|p| p.tool == AgentTool::ClaudeCode));
        assert_eq!(presets_for_tool(&all, &AgentTool::OpenCode).len(), 0);
    }

    #[test]
    fn perm_option_labels_are_claude_friendly() {
        use muxdock_core::launch_preset::ClaudePermissionMode::*;
        assert_eq!(PermOption(Default).to_string(), "Default");
        assert_eq!(PermOption(AcceptEdits).to_string(), "Auto-accept edits");
        assert_eq!(PermOption(Plan).to_string(), "Plan");
        assert_eq!(PermOption(Auto).to_string(), "Auto");
        assert_eq!(
            PermOption(BypassPermissions).to_string(),
            "Bypass (skip all)"
        );
    }
}
