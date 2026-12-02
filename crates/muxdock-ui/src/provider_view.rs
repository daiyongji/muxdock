use iced::widget::{button, column, container, pick_list, row, scrollable, text};
use iced::{Color, Element, Length, Padding};
use muxdock_core::provider::{ApiMode, BalanceInfo, Provider};
use muxdock_theme::ThemeTokens;
use std::time::{Duration, Instant};

use crate::i18n::{tr, tr_owned};
use crate::layout::LayoutScale;
use crate::modal::{modal_card_style, modal_shell};
use crate::standard_text_edit::text_input;
use crate::style::with_alpha;
use crate::theme_ext::ToIced;

#[derive(Debug, Clone)]
pub enum DeviceFlowState {
    Requesting,
    Polling {
        device_code: String,
        user_code: String,
        verification_uri: String,
        interval: Duration,
        expires_at: Instant,
        next_poll: Instant,
    },
    Exchanging,
    Done,
    Error(String),
}

#[derive(Debug, Clone)]
pub struct ProviderViewEntry {
    pub provider: Provider,
    pub has_key: bool,
    pub balance: Option<BalanceInfo>,
    pub fetching: bool,
}

#[derive(Debug, Clone)]
pub struct ProviderEditState {
    pub provider_id: Option<String>,
    pub name: String,
    pub notes: String,
    pub website: String,
    pub api_mode: ApiMode,
    pub base_url: String,
    pub api_key: String,
    pub models: Vec<String>,
    pub default_model_index: Option<usize>,
    pub models_input: String,
    pub balance_unit: String,
    pub balance_endpoint: String,
    pub advanced_open: bool,
    pub error: Option<String>,
    pub github_login: Option<String>,
    pub device_flow: Option<DeviceFlowState>,
}

impl Default for ProviderEditState {
    fn default() -> Self {
        Self {
            provider_id: None,
            name: String::new(),
            notes: String::new(),
            website: String::new(),
            api_mode: ApiMode::Anthropic,
            base_url: String::new(),
            api_key: String::new(),
            models: Vec::new(),
            default_model_index: None,
            models_input: String::new(),
            balance_unit: String::new(),
            balance_endpoint: String::new(),
            advanced_open: false,
            error: None,
            github_login: None,
            device_flow: None,
        }
    }
}

#[derive(Debug, Clone)]
pub enum EditField {
    Name,
    Notes,
    Website,
    BaseUrl,
    ApiKey,
    ModelsInput,
    BalanceUnit,
    BalanceEndpoint,
}

const API_MODE_OPTIONS: &[ApiMode] = &[
    ApiMode::Anthropic,
    ApiMode::OpenAiCompatible,
    ApiMode::Bedrock,
    ApiMode::Vertex,
    ApiMode::GitHubCopilot,
    ApiMode::Custom,
];

fn api_mode_to_str(mode: ApiMode) -> &'static str {
    match mode {
        ApiMode::Anthropic => "Anthropic",
        ApiMode::OpenAiCompatible => "OpenAI",
        ApiMode::Bedrock => "Bedrock",
        ApiMode::Vertex => "Vertex",
        ApiMode::GitHubCopilot => "GitHub Copilot",
        ApiMode::Custom => "Custom",
    }
}

// ---------------------------------------------------------------------------
// Public: provider list content (shared by Settings and the legacy sidebar)
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
pub(crate) fn provider_list_body<'a, Message: Clone + 'a>(
    providers: &'a [ProviderViewEntry],
    on_refresh: impl Fn(String) -> Message + Clone + 'a,
    on_edit: impl Fn(String) -> Message + Clone + 'a,
    on_add: Message,
    theme: &'a ThemeTokens,
    layout_scale: LayoutScale,
) -> Element<'a, Message> {
    let mut col = column![].spacing(0).padding(Padding {
        top: layout_scale.padding_sm(),
        right: 0.0,
        bottom: layout_scale.padding_sm(),
        left: 0.0,
    });

    if providers.is_empty() {
        col = col.push(empty_state(theme, layout_scale));
    } else {
        for entry in providers {
            col = col.push(provider_row(
                entry,
                &on_refresh,
                &on_edit,
                theme,
                layout_scale,
            ));
        }
    }

    col = col.push(add_button(on_add, theme, layout_scale));

    col.into()
}

#[allow(clippy::too_many_arguments)]
pub fn provider_list_view<'a, Message: Clone + 'a>(
    providers: &'a [ProviderViewEntry],
    on_refresh: impl Fn(String) -> Message + Clone + 'a,
    on_edit: impl Fn(String) -> Message + Clone + 'a,
    on_add: Message,
    theme: &'a ThemeTokens,
    layout_scale: LayoutScale,
) -> Element<'a, Message> {
    scrollable(provider_list_body(
        providers,
        on_refresh,
        on_edit,
        on_add,
        theme,
        layout_scale,
    ))
    .height(Length::Fill)
    .style(crate::style::auto_hide_scrollable_style(theme))
    .into()
}

// ---------------------------------------------------------------------------
// Public: modal dialog overlay
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn provider_dialog<'a, Message: Clone + 'a>(
    state: &'a ProviderEditState,
    on_field_changed: impl Fn(EditField, String) -> Message + Clone + 'a,
    on_preset: impl Fn(ApiMode) -> Message + Clone + 'a,
    on_add_tag: Message,
    on_remove_tag: impl Fn(usize) -> Message + Clone + 'a,
    on_set_default: impl Fn(usize) -> Message + Clone + 'a,
    on_toggle_advanced: Message,
    on_save: Message,
    on_cancel: Message,
    on_delete: impl Fn(String) -> Message + Clone + 'a,
    on_scrim_click: Message,
    on_copilot_sign_in: Message,
    on_copilot_cancel_flow: Message,
    on_copilot_sign_out: Message,
    on_copilot_refresh_models: Message,
    on_copilot_open_browser: Message,
    on_copilot_copy_code: Message,
    has_oauth_token: bool,
    exclude_modes: &[ApiMode],
    theme: &'a ThemeTokens,
    layout_scale: LayoutScale,
) -> Element<'a, Message> {
    let label_color = theme.text_secondary.to_iced();
    let label_size = layout_scale.text_size_sm();

    // --- Preset tabs row ---
    let preset_tabs = {
        let mut tabs = row![].spacing(4.0);
        for &mode in API_MODE_OPTIONS {
            if exclude_modes.contains(&mode) {
                continue;
            }
            let is_active = state.api_mode == mode;
            let accent = theme.accent.to_iced();
            let accent_soft = with_alpha(theme.accent, 0.18).to_iced();
            let text_primary = theme.text_primary.to_iced();
            let text_secondary = theme.text_secondary.to_iced();
            let bg_surface = theme.bg_surface.to_iced();
            let border_color = theme.border_subtle.to_iced();
            let on_preset_clone = on_preset.clone();
            tabs = tabs.push(
                button(
                    text(api_mode_to_str(mode))
                        .size(layout_scale.text_size_sm())
                        .color(if is_active {
                            text_primary
                        } else {
                            text_secondary
                        }),
                )
                .padding(Padding {
                    top: layout_scale.padding_xs(),
                    right: layout_scale.padding_md(),
                    bottom: layout_scale.padding_xs(),
                    left: layout_scale.padding_md(),
                })
                .style(move |_t, _s| button::Style {
                    background: Some(iced::Background::Color(if is_active {
                        accent_soft
                    } else {
                        bg_surface
                    })),
                    text_color: if is_active {
                        text_primary
                    } else {
                        text_secondary
                    },
                    border: iced::Border {
                        radius: layout_scale.border_radius_sm().into(),
                        color: if is_active { accent } else { border_color },
                        width: layout_scale.border_thin(),
                    },
                    ..Default::default()
                })
                .on_press(on_preset_clone(mode)),
            );
        }
        tabs
    };

    // --- Name field ---
    let on_name = on_field_changed.clone();
    let name_input = labeled_input(
        "Name",
        &state.name,
        "Provider name",
        move |v| on_name(EditField::Name, v),
        label_color,
        label_size,
        false,
        layout_scale,
    );

    // --- ID (read-only slug) ---
    let slug = state.provider_id.as_ref().map_or_else(
        || {
            if state.name.trim().is_empty() {
                "(auto)".to_string()
            } else {
                muxdock_core::profile::loader::slugify(state.name.trim())
            }
        },
        Clone::clone,
    );
    let id_row = row![
        text(tr("ID"))
            .size(label_size)
            .color(label_color)
            .width(Length::Fixed(80.0)),
        text(slug)
            .size(layout_scale.text_size_md())
            .color(theme.text_muted.to_iced()),
    ]
    .spacing(layout_scale.padding_md())
    .align_y(iced::Alignment::Center);

    // --- Notes field ---
    let on_notes = on_field_changed.clone();
    let notes_input = labeled_input(
        "Notes",
        &state.notes,
        "Optional notes",
        move |v| on_notes(EditField::Notes, v),
        label_color,
        label_size,
        false,
        layout_scale,
    );

    // --- Website field ---
    let on_website = on_field_changed.clone();
    let website_input = labeled_input(
        "Website",
        &state.website,
        "https://example.com",
        move |v| on_website(EditField::Website, v),
        label_color,
        label_size,
        false,
        layout_scale,
    );

    // --- API Mode pick_list ---
    let selected_mode = Some(state.api_mode);
    let mode_row = row![
        text(tr("API Mode"))
            .size(label_size)
            .color(label_color)
            .width(Length::Fixed(80.0)),
        pick_list(API_MODE_OPTIONS, selected_mode, on_preset,)
            .text_size(layout_scale.text_size_md())
            .width(Length::Fill),
    ]
    .spacing(layout_scale.padding_md())
    .align_y(iced::Alignment::Center);

    // --- Endpoint field ---
    let on_url = on_field_changed.clone();
    let url_input = labeled_input(
        "Endpoint",
        &state.base_url,
        "https://api.example.com/v1",
        move |v| on_url(EditField::BaseUrl, v),
        label_color,
        label_size,
        false,
        layout_scale,
    );

    // --- API Key field ---
    let on_key = on_field_changed.clone();
    let key_input = labeled_input(
        "API Key",
        &state.api_key,
        "sk-...",
        move |v| on_key(EditField::ApiKey, v),
        label_color,
        label_size,
        true,
        layout_scale,
    );

    // --- Model tags section ---
    let models_label = text(tr("Models")).size(label_size).color(label_color);

    // Build pill elements into a Vec, then wrap via Row::with_children.
    let mut pill_elements: Vec<Element<'a, Message>> = Vec::new();
    for (idx, model_name) in state.models.iter().enumerate() {
        let is_default = state.default_model_index == Some(idx);
        pill_elements.push(model_pill(
            idx,
            model_name,
            is_default,
            on_set_default.clone(),
            on_remove_tag.clone(),
            theme,
            layout_scale,
        ));
    }
    let pills_row = iced::widget::Row::with_children(pill_elements)
        .spacing(4.0)
        .wrap();

    let on_models_input = on_field_changed.clone();
    let models_add_input = text_input(tr("add model…"), &state.models_input)
        .on_input(move |v| on_models_input(EditField::ModelsInput, v))
        .on_submit(on_add_tag)
        .size(layout_scale.text_size_sm())
        .width(Length::Fill);

    let models_section =
        column![models_label, pills_row, models_add_input,].spacing(layout_scale.padding_sm());

    // --- Advanced collapsible ---
    let adv_label = if state.advanced_open {
        format!("\u{25BC} {}", tr("Advanced"))
    } else {
        format!("\u{25BA} {}", tr("Advanced"))
    };
    let adv_toggle_btn = button(
        text(adv_label)
            .size(label_size)
            .color(theme.text_muted.to_iced()),
    )
    .padding(Padding::from([2.0, 0.0]))
    .style(|_t, _s| button::Style {
        background: None,
        ..Default::default()
    })
    .on_press(on_toggle_advanced);

    let mut advanced_col = column![adv_toggle_btn].spacing(layout_scale.padding_sm());
    if state.advanced_open {
        let on_unit = on_field_changed.clone();
        let unit_input = labeled_input(
            "Bal. Unit",
            &state.balance_unit,
            "USD / credits",
            move |v| on_unit(EditField::BalanceUnit, v),
            label_color,
            label_size,
            false,
            layout_scale,
        );
        let ep_input = labeled_input(
            "Bal. URL",
            &state.balance_endpoint,
            "https://api.example.com/balance",
            move |v| on_field_changed(EditField::BalanceEndpoint, v),
            label_color,
            label_size,
            false,
            layout_scale,
        );
        advanced_col = advanced_col.push(unit_input).push(ep_input);
    }

    // --- Button row ---
    let save_bg = with_alpha(theme.success, 0.25).to_iced();
    let save_color = theme.success.to_iced();
    let save_disabled = matches!(
        state.device_flow,
        Some(
            DeviceFlowState::Polling { .. }
                | DeviceFlowState::Requesting
                | DeviceFlowState::Exchanging
        )
    );
    let mut save_btn = button(text(tr("Save")).size(layout_scale.text_size_sm()).color(
        if save_disabled {
            theme.text_muted.to_iced()
        } else {
            save_color
        },
    ))
    .padding(Padding {
        top: 4.0,
        right: layout_scale.padding_md(),
        bottom: 4.0,
        left: layout_scale.padding_md(),
    })
    .style(move |_t, _s| button::Style {
        background: Some(iced::Background::Color(save_bg)),
        text_color: save_color,
        border: iced::Border {
            radius: layout_scale.border_radius_sm().into(),
            color: save_color,
            width: layout_scale.border_thin(),
        },
        ..Default::default()
    });
    if !save_disabled {
        save_btn = save_btn.on_press(on_save);
    }

    let cancel_btn = button(
        text(tr("Cancel"))
            .size(layout_scale.text_size_sm())
            .color(theme.text_secondary.to_iced()),
    )
    .padding(Padding {
        top: 4.0,
        right: layout_scale.padding_md(),
        bottom: 4.0,
        left: layout_scale.padding_md(),
    })
    .style(small_button_style(theme, layout_scale))
    .on_press(on_cancel);

    let mut btn_row = row![].spacing(layout_scale.padding_sm());

    // Delete button (left-aligned, only when editing existing)
    if let Some(ref id) = state.provider_id {
        let del_id = id.clone();
        let error_color = theme.error.to_iced();
        let del_bg = with_alpha(theme.error, 0.2).to_iced();
        let del_btn = button(
            text(tr("Delete"))
                .size(layout_scale.text_size_sm())
                .color(error_color),
        )
        .padding(Padding {
            top: 4.0,
            right: layout_scale.padding_md(),
            bottom: 4.0,
            left: layout_scale.padding_md(),
        })
        .style(move |_t, _s| button::Style {
            background: Some(iced::Background::Color(del_bg)),
            text_color: error_color,
            border: iced::Border {
                radius: layout_scale.border_radius_sm().into(),
                color: del_bg,
                width: layout_scale.border_thin(),
            },
            ..Default::default()
        })
        .on_press(on_delete(del_id));
        btn_row = btn_row.push(del_btn);
    }

    btn_row = btn_row
        .push(iced::widget::Space::new().width(Length::Fill))
        .push(cancel_btn)
        .push(save_btn);

    // --- Assemble form ---
    let mut form_col = column![
        preset_tabs,
        name_input,
        id_row,
        notes_input,
        website_input,
        mode_row,
    ]
    .spacing(layout_scale.padding_md());

    if state.api_mode == ApiMode::GitHubCopilot {
        form_col = form_col.push(copilot_auth_panel(
            state,
            has_oauth_token,
            on_copilot_sign_in,
            on_copilot_cancel_flow,
            on_copilot_sign_out,
            on_copilot_refresh_models,
            on_copilot_open_browser,
            on_copilot_copy_code,
            on_set_default,
            on_remove_tag,
            theme,
            layout_scale,
        ));
    } else {
        form_col = form_col
            .push(url_input)
            .push(key_input)
            .push(models_section);
    }

    form_col = form_col.push(advanced_col);

    if let Some(ref err) = state.error {
        form_col = form_col.push(
            text(tr_owned(format!("Error: {err}")))
                .size(layout_scale.text_size_sm())
                .color(theme.error.to_iced()),
        );
    }

    form_col = form_col.push(btn_row);

    // --- Card ---
    let card = container(container(scrollable(form_col).height(Length::Shrink)).max_height(560.0))
        .width(Length::Fixed(500.0))
        .padding(layout_scale.padding_xl())
        .style(modal_card_style(theme, layout_scale));

    modal_shell(card.into(), on_scrim_click, theme)
}

// ---------------------------------------------------------------------------
// Private helpers (unchanged from original)
// ---------------------------------------------------------------------------

fn empty_state<'a, Message: 'a>(
    theme: &ThemeTokens,
    layout_scale: LayoutScale,
) -> Element<'a, Message> {
    let color = theme.text_muted.to_iced();
    container(
        text(tr("No providers configured.\nClick + Add Provider below."))
            .size(layout_scale.text_size_md())
            .color(color),
    )
    .padding(layout_scale.padding_md())
    .into()
}

fn provider_row<'a, Message: Clone + 'a>(
    entry: &'a ProviderViewEntry,
    on_refresh: &(impl Fn(String) -> Message + Clone + 'a),
    on_edit: &(impl Fn(String) -> Message + Clone + 'a),
    theme: &'a ThemeTokens,
    layout_scale: LayoutScale,
) -> Element<'a, Message> {
    let dot_color = if entry.has_key {
        theme.success.to_iced()
    } else {
        theme.text_muted.to_iced()
    };

    let dot = text("\u{25CF}")
        .size(layout_scale.text_size_sm())
        .color(dot_color);
    let name = text(&entry.provider.name)
        .size(layout_scale.text_size_xl())
        .color(theme.text_primary.to_iced());

    let model_text = if entry.provider.default_model.is_empty() {
        tr("no model").to_string()
    } else {
        entry.provider.default_model.clone()
    };
    let model = text(model_text)
        .size(layout_scale.text_size_sm())
        .color(theme.text_muted.to_iced());

    let balance_text = format_balance(entry);
    let balance = text(balance_text)
        .size(layout_scale.text_size_sm())
        .color(theme.text_muted.to_iced());

    let info_col = column![name, model, balance].spacing(2);
    let header_row = row![dot, info_col].spacing(6);

    let mut actions = row![].spacing(layout_scale.padding_sm());
    let id = entry.provider.id.clone();

    let on_edit_clone = on_edit.clone();
    let edit_id = id.clone();
    actions = actions.push(
        button(
            text(tr("Edit"))
                .size(layout_scale.text_size_xs())
                .color(theme.text_secondary.to_iced()),
        )
        .padding(Padding {
            top: layout_scale.padding_xs(),
            right: layout_scale.padding_md(),
            bottom: layout_scale.padding_xs(),
            left: layout_scale.padding_md(),
        })
        .style(small_button_style(theme, layout_scale))
        .on_press(on_edit_clone(edit_id)),
    );

    if entry.has_key {
        let on_ref = on_refresh.clone();
        actions = actions.push(
            button(
                text(tr("Refresh"))
                    .size(layout_scale.text_size_xs())
                    .color(theme.text_secondary.to_iced()),
            )
            .padding(Padding {
                top: layout_scale.padding_xs(),
                right: layout_scale.padding_md(),
                bottom: layout_scale.padding_xs(),
                left: layout_scale.padding_md(),
            })
            .style(small_button_style(theme, layout_scale))
            .on_press(on_ref(id)),
        );
    }

    let content = column![header_row, actions]
        .spacing(layout_scale.padding_sm())
        .padding(Padding {
            top: layout_scale.padding_md(),
            right: layout_scale.padding_md(),
            bottom: layout_scale.padding_md(),
            left: layout_scale.padding_md(),
        });

    container(content).width(Length::Fill).into()
}

#[allow(clippy::too_many_arguments)]
fn labeled_input<'a, Message: Clone + 'a>(
    label: &'static str,
    value: &'a str,
    placeholder: &'static str,
    on_change: impl Fn(String) -> Message + 'a,
    label_color: Color,
    label_size: f32,
    secure: bool,
    layout_scale: LayoutScale,
) -> Element<'a, Message> {
    let input = if secure {
        text_input(tr(placeholder), value)
            .on_input(on_change)
            .size(layout_scale.text_size_md())
            .secure(true)
            .width(Length::Fill)
    } else {
        text_input(tr(placeholder), value)
            .on_input(on_change)
            .size(layout_scale.text_size_md())
            .width(Length::Fill)
    };
    row![
        text(tr(label))
            .size(label_size)
            .color(label_color)
            .width(Length::Fixed(80.0)),
        input,
    ]
    .spacing(layout_scale.padding_md())
    .align_y(iced::Alignment::Center)
    .into()
}

fn add_button<'a, Message: Clone + 'a>(
    on_add: Message,
    theme: &'a ThemeTokens,
    layout_scale: LayoutScale,
) -> Element<'a, Message> {
    container(
        button(
            text(tr("+ Add Provider"))
                .size(layout_scale.text_size_sm())
                .color(theme.text_secondary.to_iced()),
        )
        .padding(Padding {
            top: layout_scale.padding_sm(),
            right: layout_scale.padding_md(),
            bottom: layout_scale.padding_sm(),
            left: layout_scale.padding_md(),
        })
        .style(small_button_style(theme, layout_scale))
        .on_press(on_add),
    )
    .padding(Padding {
        top: layout_scale.padding_md(),
        right: layout_scale.padding_md(),
        bottom: layout_scale.padding_md(),
        left: layout_scale.padding_md(),
    })
    .into()
}

fn format_balance(entry: &ProviderViewEntry) -> String {
    if entry.fetching {
        return tr("Balance: loading...").to_string();
    }
    let Some(info) = &entry.balance else {
        if !entry.has_key {
            return tr("Balance: (no key)").to_string();
        }
        return tr("Balance: N/A").to_string();
    };
    match (info.total, info.remaining) {
        (Some(total), Some(remaining)) => tr_owned(format!(
            "Balance: {remaining:.1} / {total:.1} {}",
            info.unit
        )),
        (None, Some(remaining)) => {
            tr_owned(format!("Balance: {remaining:.1} {} remaining", info.unit))
        }
        _ => tr("Balance: N/A").to_string(),
    }
}

fn small_button_style(
    theme: &ThemeTokens,
    layout_scale: LayoutScale,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + 'static {
    let normal = theme.bg_elevated.to_iced();
    let hover = theme.hover.to_iced();
    let pressed = theme.pressed.to_iced();
    let text = theme.text_secondary.to_iced();
    let border = theme.border.to_iced();
    move |_theme, status| button::Style {
        background: Some(iced::Background::Color(match status {
            button::Status::Hovered => hover,
            button::Status::Pressed => pressed,
            _ => normal,
        })),
        text_color: text,
        border: iced::Border {
            radius: layout_scale.border_radius_sm().into(),
            color: border,
            width: layout_scale.border_thin(),
        },
        ..Default::default()
    }
}

#[allow(clippy::too_many_arguments)]
fn model_pill<'a, Message: Clone + 'a>(
    idx: usize,
    model_name: &str,
    is_default: bool,
    on_set_default: impl Fn(usize) -> Message + Clone + 'a,
    on_remove_tag: impl Fn(usize) -> Message + Clone + 'a,
    theme: &'a ThemeTokens,
    layout_scale: LayoutScale,
) -> Element<'a, Message> {
    let accent = theme.accent.to_iced();
    let accent_soft = with_alpha(theme.accent, 0.15).to_iced();
    let bg_surface = theme.bg_surface.to_iced();
    let border_color = theme.border_subtle.to_iced();
    let text_secondary = theme.text_secondary.to_iced();
    let error_color = theme.error.to_iced();

    let pill_label = format!("{}{model_name}", if is_default { "\u{2605} " } else { "" });
    let left_btn = button(
        text(pill_label)
            .size(layout_scale.text_size_xs())
            .color(if is_default { accent } else { text_secondary }),
    )
    .padding(Padding {
        top: 2.0,
        right: 4.0,
        bottom: 2.0,
        left: 8.0,
    })
    .style(move |_t, _s| button::Style {
        background: Some(iced::Background::Color(if is_default {
            accent_soft
        } else {
            bg_surface
        })),
        text_color: if is_default { accent } else { text_secondary },
        border: iced::Border {
            radius: iced::border::Radius {
                top_left: 12.0,
                bottom_left: 12.0,
                top_right: 0.0,
                bottom_right: 0.0,
            },
            color: border_color,
            width: layout_scale.border_thin(),
        },
        ..Default::default()
    })
    .on_press(on_set_default(idx));

    let right_btn = button(
        text("\u{00D7}")
            .size(layout_scale.text_size_xs())
            .color(error_color),
    )
    .padding(Padding {
        top: 2.0,
        right: 8.0,
        bottom: 2.0,
        left: 4.0,
    })
    .style(move |_t, _s| button::Style {
        background: Some(iced::Background::Color(bg_surface)),
        text_color: error_color,
        border: iced::Border {
            radius: iced::border::Radius {
                top_left: 0.0,
                bottom_left: 0.0,
                top_right: 12.0,
                bottom_right: 12.0,
            },
            color: border_color,
            width: layout_scale.border_thin(),
        },
        ..Default::default()
    })
    .on_press(on_remove_tag(idx));

    row![left_btn, right_btn].spacing(0).into()
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn copilot_auth_panel<'a, Message: Clone + 'a>(
    state: &'a ProviderEditState,
    has_oauth_token: bool,
    on_sign_in: Message,
    on_cancel_flow: Message,
    on_sign_out: Message,
    on_refresh_models: Message,
    on_open_browser: Message,
    on_copy_code: Message,
    on_set_default: impl Fn(usize) -> Message + Clone + 'a,
    on_remove_tag: impl Fn(usize) -> Message + Clone + 'a,
    theme: &'a ThemeTokens,
    layout_scale: LayoutScale,
) -> Element<'a, Message> {
    let label_size = layout_scale.text_size_sm();
    let text_secondary = theme.text_secondary.to_iced();
    let text_muted = theme.text_muted.to_iced();
    let accent = theme.accent.to_iced();
    let error_color = theme.error.to_iced();

    let header = text(tr("GitHub Copilot"))
        .size(layout_scale.text_size_md())
        .color(text_secondary);

    let body: Element<'a, Message> = match &state.device_flow {
        Some(DeviceFlowState::Requesting) => text(tr("Requesting device code…"))
            .size(label_size)
            .color(text_muted)
            .into(),
        Some(DeviceFlowState::Polling {
            user_code,
            expires_at,
            ..
        }) => {
            let remaining = expires_at.saturating_duration_since(Instant::now());
            let mins = remaining.as_secs() / 60;
            let secs = remaining.as_secs() % 60;
            let code_text = text(user_code.clone())
                .size(layout_scale.text_size_xl())
                .color(accent);
            let copy_btn = button(text(tr("Copy")).size(label_size).color(text_secondary))
                .padding(Padding::from([2.0, 8.0]))
                .style(small_button_style(theme, layout_scale))
                .on_press(on_copy_code);
            let open_btn = button(
                text(tr("Open browser"))
                    .size(label_size)
                    .color(text_secondary),
            )
            .padding(Padding::from([2.0, 8.0]))
            .style(small_button_style(theme, layout_scale))
            .on_press(on_open_browser);
            let cancel_btn = button(text(tr("Cancel")).size(label_size).color(error_color))
                .padding(Padding::from([2.0, 8.0]))
                .style(small_button_style(theme, layout_scale))
                .on_press(on_cancel_flow);
            column![
                text(tr("Enter this code at github.com/login/device :"))
                    .size(label_size)
                    .color(text_secondary),
                row![code_text, copy_btn, open_btn]
                    .spacing(layout_scale.padding_sm())
                    .align_y(iced::Alignment::Center),
                text(tr_owned(format!(
                    "Waiting for authorization\u{2026} (expires in {mins:02}:{secs:02})"
                )))
                .size(label_size)
                .color(text_muted),
                row![iced::widget::Space::new().width(Length::Fill), cancel_btn],
            ]
            .spacing(layout_scale.padding_sm())
            .into()
        }
        Some(DeviceFlowState::Exchanging) => text(tr("Signing in…"))
            .size(label_size)
            .color(text_muted)
            .into(),
        Some(DeviceFlowState::Done) | None if has_oauth_token => {
            // State C — signed in
            let login = state.github_login.as_deref().unwrap_or("(unknown)");
            let sign_out_btn = button(text(tr("Sign out")).size(label_size).color(error_color))
                .padding(Padding::from([2.0, 8.0]))
                .style(small_button_style(theme, layout_scale))
                .on_press(on_sign_out);
            let refresh_btn = button(
                text(tr("Refresh models"))
                    .size(label_size)
                    .color(text_secondary),
            )
            .padding(Padding::from([2.0, 8.0]))
            .style(small_button_style(theme, layout_scale))
            .on_press(on_refresh_models);
            let mut pills: Vec<Element<'a, Message>> = Vec::new();
            for (idx, model_name) in state.models.iter().enumerate() {
                let is_default = state.default_model_index == Some(idx);
                pills.push(model_pill(
                    idx,
                    model_name,
                    is_default,
                    on_set_default.clone(),
                    on_remove_tag.clone(),
                    theme,
                    layout_scale,
                ));
            }
            let pills_row = iced::widget::Row::with_children(pills).spacing(4.0).wrap();
            column![
                text(tr_owned(format!("Signed in as @{login}")))
                    .size(label_size)
                    .color(text_secondary),
                pills_row,
                row![
                    refresh_btn,
                    iced::widget::Space::new().width(Length::Fill),
                    sign_out_btn
                ]
                .spacing(layout_scale.padding_sm()),
            ]
            .spacing(layout_scale.padding_sm())
            .into()
        }
        Some(DeviceFlowState::Error(msg)) => {
            let sign_in_btn = button(
                text(tr("Sign in with GitHub"))
                    .size(label_size)
                    .color(accent),
            )
            .padding(Padding::from([4.0, 12.0]))
            .style(small_button_style(theme, layout_scale))
            .on_press(on_sign_in);
            column![
                text(format!("\u{26A0} {msg}"))
                    .size(label_size)
                    .color(error_color),
                sign_in_btn,
            ]
            .spacing(layout_scale.padding_sm())
            .into()
        }
        Some(DeviceFlowState::Done) | None => {
            // State A — not signed in
            let sign_in_btn = button(
                text(tr("Sign in with GitHub"))
                    .size(label_size)
                    .color(accent),
            )
            .padding(Padding::from([4.0, 12.0]))
            .style(small_button_style(theme, layout_scale))
            .on_press(on_sign_in);
            column![
                text(tr("Not signed in."))
                    .size(label_size)
                    .color(text_muted),
                sign_in_btn,
            ]
            .spacing(layout_scale.padding_sm())
            .into()
        }
    };

    column![header, body]
        .spacing(layout_scale.padding_sm())
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_buttons_follow_light_theme_tokens() {
        let theme = muxdock_theme::light_plus();
        let style = small_button_style(&theme, LayoutScale::identity())(
            &iced::Theme::Dark,
            button::Status::Active,
        );
        assert_eq!(style.text_color, theme.text_secondary.to_iced());
        assert!(matches!(
            style.background,
            Some(iced::Background::Color(color)) if color == theme.bg_elevated.to_iced()
        ));
        assert_eq!(style.border.color, theme.border.to_iced());
    }
}
