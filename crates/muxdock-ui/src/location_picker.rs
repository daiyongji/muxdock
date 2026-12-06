//! Keyboard-first ad-hoc location picker (Local / WSL / SSH).
//!
//! The SSH entry follows the useful overlap between VS Code Remote-SSH and
//! Zed Remote Projects: one quick-pick input filters `~/.ssh/config` hosts and
//! also accepts a new destination, then a second step chooses the remote
//! working folder. Local targets enter the one-step folder browser directly.

use iced::widget::{Space, button, column, container, row, scrollable, svg, text};
use iced::{Alignment, Background, Border, Color, Element, Length, Padding};
use muxdock_core::agent_dock::launcher::ALL_AGENTS;
use muxdock_core::agent_dock::location_picker::{LocationPickerState, PickerKind, PickerStep};
use muxdock_core::project_view::{AgentTool, BrowserStatus, SshMode};
use muxdock_core::ssh_config::HostAlias;
use muxdock_core::tool::ToolKind;
use muxdock_theme::ThemeTokens;

use crate::i18n::{tr, tr_owned};
use crate::layout::LayoutScale;
use crate::modal::{modal_card_style, modal_shell};
use crate::settings_controls::{input_style_fn, section_rule};
use crate::standard_text_edit::text_input;
use crate::style::{icon_button_style, truncate_end, truncate_middle};
use crate::theme_ext::ToIced;

/// Stable ID used by the app to autofocus the SSH quick-pick input.
pub const SSH_DESTINATION_INPUT_ID: &str = "muxdock-location-picker-ssh-destination";
/// Stable ID used to autofocus the path bar for the one-step Local picker.
pub const PATH_INPUT_ID: &str = "muxdock-location-picker-path";
/// Stable ID used to keep the keyboard-highlighted SSH alias visible.
pub const SSH_ALIAS_LIST_ID: &str = "muxdock-location-picker-ssh-alias-list";

const CARD_WIDTH: f32 = 620.0;
const CARD_HEIGHT: f32 = 600.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LocationPickerSshField {
    Host,
    User,
    Port,
    Password,
}

const FOLDER_ICON: &[u8] = br##"
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round">
  <path d="M3.5 6.75h6l1.75 2h9.25v8.5a2 2 0 0 1-2 2h-13a2 2 0 0 1-2-2z"/>
  <path d="M3.5 9h17"/>
</svg>
"##;

const PARENT_ICON: &[u8] = br##"
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round">
  <path d="M12 19V6"/>
  <path d="m7 11 5-5 5 5"/>
</svg>
"##;

/// All callbacks the picker needs.
#[allow(clippy::too_many_arguments)]
pub fn location_picker<'a, Message: Clone + 'a>(
    state: &'a LocationPickerState,
    on_close: Message,
    on_back: Message,
    on_wsl_distro: impl Fn(String) -> Message + 'a,
    on_ssh_destination: impl Fn(String) -> Message + 'a,
    on_ssh_alias: impl Fn(String) -> Message + Clone + 'a,
    on_ssh_submit: Message,
    on_ssh_field: impl Fn(LocationPickerSshField, String) -> Message + Clone + 'a,
    on_begin_browse: Message,
    on_path_changed: impl Fn(String) -> Message + 'a,
    on_path_submit: Message,
    on_entry_clicked: impl Fn(String) -> Message + Clone + 'a,
    on_toggle_hidden: Message,
    on_agent_selected: impl Fn(AgentTool) -> Message + Clone + 'a,
    on_accept: Message,
    theme: &'a ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    let (title, subtitle) = dialog_copy(state);
    let header = dialog_header(title, subtitle, on_close.clone(), theme, scale);
    let body: Element<'a, Message> = match state.step {
        PickerStep::Select => select_step(
            state,
            on_wsl_distro,
            on_ssh_destination,
            on_ssh_alias,
            on_ssh_submit.clone(),
            theme,
            scale,
        ),
        PickerStep::Browse => browse_step(
            state,
            on_path_changed,
            on_path_submit,
            on_entry_clicked,
            on_toggle_hidden,
            on_ssh_field,
            on_agent_selected,
            theme,
            scale,
        ),
    };

    let footer = action_footer(
        state,
        on_close.clone(),
        on_back,
        on_ssh_submit,
        on_begin_browse,
        on_accept,
        theme,
        scale,
    );

    let mut content = column![header, section_rule(theme)];
    if state.kind != PickerKind::Local {
        content = content
            .push(step_indicator(state, theme, scale))
            .push(section_rule(theme));
    }
    let content = content
        .push(
            container(body)
                .width(Length::Fill)
                .height(Length::Fill)
                .padding(Padding::from([scale.padding_lg(), scale.padding_xl()])),
        )
        .push(section_rule(theme))
        .push(footer)
        .height(Length::Fill);

    let card = container(content)
        .width(Length::Fill)
        .max_width(scale.scale(CARD_WIDTH))
        .height(Length::Fill)
        .max_height(scale.scale(CARD_HEIGHT))
        .style(modal_card_style(theme, scale));

    modal_shell(card.into(), on_close, theme)
}

fn dialog_copy(state: &LocationPickerState) -> (&'static str, &'static str) {
    match (state.kind, state.step) {
        (PickerKind::Local, _) => (
            "Choose Local Folder",
            "Type or browse to the working directory for the new agent session.",
        ),
        (PickerKind::Ssh, PickerStep::Select) => (
            "Connect to SSH Host",
            "Choose a configured host or enter a new SSH destination.",
        ),
        (PickerKind::Ssh, PickerStep::Browse) => (
            "Choose Remote Folder",
            "Pick the working directory for the new agent session.",
        ),
        (PickerKind::Wsl, PickerStep::Select) => (
            "Open a WSL Folder",
            "Choose the Linux distribution that contains your project.",
        ),
        (PickerKind::Wsl, PickerStep::Browse) => (
            "Choose WSL Folder",
            "Pick the working directory for the new agent session.",
        ),
    }
}

fn dialog_header<'a, Message: Clone + 'a>(
    title: &'static str,
    subtitle: &'static str,
    on_close: Message,
    theme: &'a ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    let accent = theme.accent.to_iced();
    let accent_muted = theme.accent_muted.to_iced();
    let icon = container(crate::tool_icon::host_icon(accent, scale.scale(20.0)))
        .width(Length::Fixed(scale.scale(36.0)))
        .height(Length::Fixed(scale.scale(36.0)))
        .align_x(Alignment::Center)
        .align_y(Alignment::Center)
        .style(move |_t| container::Style {
            background: Some(Background::Color(accent_muted)),
            border: Border {
                color: accent,
                width: 0.0,
                radius: scale.border_radius_sm().into(),
            },
            ..Default::default()
        });

    let labels = column![
        text(tr(title))
            .size(scale.text_size_header())
            .color(theme.text_primary.to_iced()),
        text(tr(subtitle))
            .size(scale.text_size_sm())
            .color(theme.text_secondary.to_iced()),
    ]
    .spacing(scale.padding_xs());

    let close = button(text("×").size(scale.text_size_xl()))
        .width(Length::Fixed(scale.icon_button_size()))
        .height(Length::Fixed(scale.icon_button_size()))
        .padding(0)
        .style(icon_button_style(theme, false, scale))
        .on_press(on_close);

    container(
        row![icon, labels, Space::new().width(Length::Fill), close]
            .align_y(Alignment::Center)
            .spacing(scale.padding_md()),
    )
    .padding(Padding::from([scale.padding_lg(), scale.padding_xl()]))
    .into()
}

fn step_indicator<'a, Message: 'a>(
    state: &LocationPickerState,
    theme: &ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    let first_label = match state.kind {
        PickerKind::Local => "Folder",
        PickerKind::Ssh => "Host",
        PickerKind::Wsl => "Distribution",
    };
    let on_second = state.step == PickerStep::Browse;
    let connector = container(Space::new())
        .width(Length::Fixed(scale.scale(52.0)))
        .height(Length::Fixed(scale.border_thin()))
        .style({
            let color = if on_second {
                theme.accent.to_iced()
            } else {
                theme.border.to_iced()
            };
            move |_t| container::Style {
                background: Some(Background::Color(color)),
                ..Default::default()
            }
        });

    container(
        row![
            step_label("1", first_label, !on_second, on_second, theme, scale),
            connector,
            step_label("2", "Folder", on_second, false, theme, scale),
        ]
        .align_y(Alignment::Center)
        .spacing(scale.padding_sm()),
    )
    .width(Length::Fill)
    .padding(Padding::from([scale.padding_md(), scale.padding_xl()]))
    .into()
}

fn step_label<'a, Message: 'a>(
    number: &'static str,
    label: &'static str,
    active: bool,
    complete: bool,
    theme: &ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    let fg = if active || complete {
        theme.text_primary.to_iced()
    } else {
        theme.text_muted.to_iced()
    };
    let circle_bg = if active || complete {
        theme.accent_muted.to_iced()
    } else {
        theme.bg_input.to_iced()
    };
    let circle_border = if active || complete {
        theme.accent.to_iced()
    } else {
        theme.border.to_iced()
    };
    let marker = if complete { "✓" } else { number };
    let circle = container(text(marker).size(scale.text_size_sm()).color(fg))
        .width(Length::Fixed(scale.scale(22.0)))
        .height(Length::Fixed(scale.scale(22.0)))
        .align_x(Alignment::Center)
        .align_y(Alignment::Center)
        .style(move |_t| container::Style {
            background: Some(Background::Color(circle_bg)),
            border: Border {
                color: circle_border,
                width: scale.border_thin(),
                radius: scale.scale(11.0).into(),
            },
            ..Default::default()
        });
    row![circle, text(tr(label)).size(scale.text_size_sm()).color(fg)]
        .spacing(scale.padding_sm())
        .align_y(Alignment::Center)
        .into()
}

#[allow(clippy::too_many_arguments)]
fn select_step<'a, Message: Clone + 'a>(
    state: &'a LocationPickerState,
    on_wsl_distro: impl Fn(String) -> Message + 'a,
    on_ssh_destination: impl Fn(String) -> Message + 'a,
    on_ssh_alias: impl Fn(String) -> Message + Clone + 'a,
    on_ssh_submit: Message,
    theme: &'a ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    match state.kind {
        PickerKind::Local => status_panel("Loading local folders…", theme, scale),
        PickerKind::Ssh => ssh_quick_pick(
            state,
            on_ssh_destination,
            on_ssh_alias,
            on_ssh_submit,
            theme,
            scale,
        ),
        PickerKind::Wsl => wsl_select(state, on_wsl_distro, theme, scale),
    }
}

fn ssh_quick_pick<'a, Message: Clone + 'a>(
    state: &'a LocationPickerState,
    on_destination: impl Fn(String) -> Message + 'a,
    on_alias: impl Fn(String) -> Message + Clone + 'a,
    on_submit: Message,
    theme: &'a ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    let input = text_input(
        tr("Search SSH hosts or enter user@hostname"),
        &state.ssh.destination,
    )
    .id(iced::widget::Id::new(SSH_DESTINATION_INPUT_ID))
    .on_input(on_destination)
    .on_submit(on_submit.clone())
    .padding(Padding::from([scale.padding_sm(), scale.padding_md()]))
    .size(scale.text_size_md())
    .style(input_style_fn(theme, scale, state.ssh.error.is_some()));

    let mut top = column![
        text(tr("SSH destination"))
            .size(scale.text_size_sm())
            .color(theme.text_secondary.to_iced()),
        input,
        text(tr(
            "Use an SSH config alias, user@host[:port], or ssh user@host -p 2222."
        ))
        .size(scale.text_size_xs())
        .color(theme.text_muted.to_iced()),
    ]
    .spacing(scale.padding_xs());
    if let Some(error) = &state.ssh.error {
        top = top.push(
            text(error.as_str())
                .size(scale.text_size_sm())
                .color(theme.error.to_iced()),
        );
    }

    let section_title = row![
        text(tr("SSH CONFIG"))
            .size(scale.sidebar_section_header_size())
            .color(theme.text_muted.to_iced()),
        Space::new().width(Length::Fill),
        text("~/.ssh/config")
            .size(scale.text_size_xs())
            .color(theme.text_muted.to_iced()),
    ];

    let list = ssh_alias_list(state, on_alias, on_submit, theme, scale);
    column![top, section_title, list]
        .spacing(scale.padding_md())
        .height(Length::Fill)
        .into()
}

fn ssh_alias_list<'a, Message: Clone + 'a>(
    state: &'a LocationPickerState,
    on_alias: impl Fn(String) -> Message + Clone + 'a,
    on_submit: Message,
    theme: &'a ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    if !state.ssh.aliases_loaded {
        return status_panel("Loading SSH hosts…", theme, scale);
    }

    let visible = state.visible_ssh_alias_indices();
    if visible.is_empty() {
        if state.ssh.destination.trim().is_empty() {
            return empty_alias_panel(theme, scale);
        }
        if state.can_submit_ssh() {
            return new_destination_row(&state.ssh.destination, on_submit, theme, scale);
        }
        return invalid_destination_panel(theme, scale);
    }

    let mut rows = column![].spacing(scale.padding_xs());
    for idx in visible {
        let alias = &state.ssh.aliases[idx];
        rows = rows.push(ssh_alias_row(
            alias,
            state.ssh.alias_idx == Some(idx),
            on_alias.clone(),
            theme,
            scale,
        ));
    }
    container(
        scrollable(rows)
            .id(iced::widget::Id::new(SSH_ALIAS_LIST_ID))
            .height(Length::Fill)
            .style(crate::style::auto_hide_scrollable_style(theme)),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .padding(scale.padding_xs())
    .style(list_surface_style(theme, scale))
    .into()
}

fn ssh_alias_row<'a, Message: Clone + 'a>(
    alias: &'a HostAlias,
    selected: bool,
    on_alias: impl Fn(String) -> Message + 'a,
    theme: &'a ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    let (primary, secondary) = alias_copy(alias);
    let fg = if selected {
        theme.selection_fg.to_iced()
    } else {
        theme.text_primary.to_iced()
    };
    let muted = if selected {
        theme.selection_fg.to_iced()
    } else {
        theme.text_secondary.to_iced()
    };
    let labels = column![
        text(primary).size(scale.text_size_md()).color(fg),
        text(secondary).size(scale.text_size_sm()).color(muted),
    ]
    .spacing(scale.padding_xs() / 2.0)
    .width(Length::Fill);
    let selection_cue: Element<'a, Message> = if selected {
        text(tr("Enter"))
            .size(scale.text_size_xs())
            .color(muted)
            .into()
    } else {
        Space::new().width(Length::Fixed(scale.scale(30.0))).into()
    };
    let content = row![
        crate::tool_icon::host_icon(fg, scale.scale(18.0)),
        labels,
        text(tr("SSH config"))
            .size(scale.text_size_xs())
            .color(muted),
        selection_cue,
    ]
    .spacing(scale.padding_md())
    .align_y(Alignment::Center);
    button(content)
        .width(Length::Fill)
        .padding(Padding::from([scale.padding_sm(), scale.padding_md()]))
        .style(quick_pick_row_style(theme, selected, scale))
        .on_press(on_alias(alias.alias.clone()))
        .into()
}

fn alias_copy(alias: &HostAlias) -> (String, String) {
    let primary = truncate_end(&alias.alias, 42);
    let host = alias.host.as_deref().unwrap_or(&alias.alias);
    let endpoint = alias
        .user
        .as_deref()
        .filter(|user| !user.is_empty())
        .map_or_else(|| host.to_string(), |user| format!("{user}@{host}"));
    let endpoint = alias
        .port
        .map_or_else(|| endpoint.clone(), |port| format!("{endpoint}:{port}"));
    (primary, truncate_middle(&endpoint, 68))
}

fn new_destination_row<'a, Message: Clone + 'a>(
    destination: &str,
    on_submit: Message,
    theme: &'a ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    let endpoint = truncate_middle(destination.trim(), 68);
    let labels = column![
        text(tr_owned(format!("Connect to {endpoint}")))
            .size(scale.text_size_md())
            .color(theme.text_primary.to_iced()),
        text(tr("New SSH connection"))
            .size(scale.text_size_sm())
            .color(theme.text_secondary.to_iced()),
    ]
    .spacing(scale.padding_xs() / 2.0)
    .width(Length::Fill);
    let content = row![
        crate::tool_icon::host_icon(theme.accent.to_iced(), scale.scale(18.0)),
        labels,
        text(tr("Enter"))
            .size(scale.text_size_xs())
            .color(theme.text_muted.to_iced()),
    ]
    .spacing(scale.padding_md())
    .align_y(Alignment::Center);
    button(content)
        .width(Length::Fill)
        .padding(Padding::from([scale.padding_sm(), scale.padding_md()]))
        .style(quick_pick_row_style(theme, true, scale))
        .on_press(on_submit)
        .into()
}

fn empty_alias_panel<'a, Message: 'a>(
    theme: &ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    let content = column![
        crate::tool_icon::host_icon(theme.text_muted.to_iced(), scale.scale(24.0)),
        text(tr("No SSH hosts found"))
            .size(scale.text_size_md())
            .color(theme.text_primary.to_iced()),
        text(tr(
            "Enter a destination above. Advanced SSH options are not supported while browsing."
        ))
        .size(scale.text_size_sm())
        .color(theme.text_muted.to_iced()),
    ]
    .align_x(Alignment::Center)
    .spacing(scale.padding_sm());
    container(content)
        .width(Length::Fill)
        .height(Length::Fill)
        .center_x(Length::Fill)
        .center_y(Length::Fill)
        .style(list_surface_style(theme, scale))
        .into()
}

fn invalid_destination_panel<'a, Message: 'a>(
    theme: &ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    container(
        column![
            text(tr("Check the SSH destination above"))
                .size(scale.text_size_md())
                .color(theme.text_primary.to_iced()),
            text(tr(
                "Type user@host[:port], or put other SSH options in ~/.ssh/config and choose that host."
            ))
            .size(scale.text_size_sm())
            .color(theme.text_muted.to_iced()),
        ]
        .spacing(scale.padding_sm())
        .align_x(Alignment::Center),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .center_x(Length::Fill)
    .center_y(Length::Fill)
    .style(list_surface_style(theme, scale))
    .into()
}

fn wsl_select<'a, Message: Clone + 'a>(
    state: &'a LocationPickerState,
    on_wsl_distro: impl Fn(String) -> Message + 'a,
    theme: &'a ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    if !state.wsl.loaded {
        return status_panel("Loading WSL distributions…", theme, scale);
    }
    if state.wsl.distros.is_empty() {
        return status_panel("No WSL distributions found", theme, scale);
    }

    // Keep the choices in the dialog's normal widget tree. The previous
    // pick_list opened its menu in a separate iced overlay layer, which could
    // end up behind the window-root modal stack and appear completely inert.
    let mut choices = column![].spacing(scale.padding_xs());
    for (idx, distro) in state.wsl.distros.iter().enumerate() {
        let selected = state.wsl.selected_idx == Some(idx);
        let marker = if selected { "●" } else { "○" };
        let message = on_wsl_distro(distro.clone());
        choices = choices.push(
            button(
                row![
                    text(marker).size(scale.text_size_sm()).color(if selected {
                        theme.accent.to_iced()
                    } else {
                        theme.text_muted.to_iced()
                    }),
                    text(distro.as_str())
                        .size(scale.text_size_md())
                        .color(theme.text_primary.to_iced()),
                ]
                .spacing(scale.padding_sm())
                .align_y(Alignment::Center),
            )
            .width(Length::Fill)
            .padding(Padding::from([scale.padding_sm(), scale.padding_md()]))
            .style(quick_pick_row_style(theme, selected, scale))
            .on_press(message),
        );
    }

    column![
        text(tr("Linux distribution"))
            .size(scale.text_size_sm())
            .color(theme.text_secondary.to_iced()),
        choices,
        text(tr(
            "The folder browser opens inside the selected distribution."
        ))
        .size(scale.text_size_xs())
        .color(theme.text_muted.to_iced()),
    ]
    .spacing(scale.padding_sm())
    .into()
}

#[allow(clippy::too_many_arguments)]
fn browse_step<'a, Message: Clone + 'a>(
    state: &'a LocationPickerState,
    on_path_changed: impl Fn(String) -> Message + 'a,
    on_path_submit: Message,
    on_entry_clicked: impl Fn(String) -> Message + Clone + 'a,
    on_toggle_hidden: Message,
    on_ssh_field: impl Fn(LocationPickerSshField, String) -> Message + Clone + 'a,
    on_agent_selected: impl Fn(AgentTool) -> Message + Clone + 'a,
    theme: &'a ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    let (target, detail) = target_copy(state);
    let target_icon: Element<'a, Message> = if state.kind == PickerKind::Local {
        vector_icon(FOLDER_ICON, theme.accent.to_iced(), scale.scale(16.0))
    } else {
        crate::tool_icon::host_icon(theme.accent.to_iced(), scale.scale(16.0))
    };
    let target_header = row![
        target_icon,
        column![
            text(target)
                .size(scale.text_size_md())
                .color(theme.text_primary.to_iced()),
            text(detail)
                .size(scale.text_size_sm())
                .color(theme.text_secondary.to_iced()),
        ]
        .spacing(scale.padding_xs() / 2.0),
    ]
    .spacing(scale.padding_sm())
    .align_y(Alignment::Center);

    let hidden_label = if state.show_hidden {
        "Hide hidden"
    } else {
        "Show hidden"
    };
    let path_placeholder = if state.kind == PickerKind::Local {
        r"C:\folder or D:/folder"
    } else {
        "/remote/path"
    };
    let path_label = if state.kind == PickerKind::Local {
        "Local path"
    } else {
        "Remote path"
    };
    let path_row = row![
        text_input(path_placeholder, &state.browser.path)
            .id(iced::widget::Id::new(PATH_INPUT_ID))
            .on_input(on_path_changed)
            .on_submit(on_path_submit.clone())
            .width(Length::Fill)
            .padding(Padding::from([scale.padding_sm(), scale.padding_md()]))
            .size(scale.text_size_md())
            .style(input_style_fn(theme, scale, false)),
        button(text(tr(hidden_label)).size(scale.text_size_sm()))
            .padding(Padding::from([scale.padding_sm(), scale.padding_md()]))
            .style(toggle_button_style(theme, state.show_hidden, scale))
            .on_press(on_toggle_hidden),
    ]
    .spacing(scale.padding_sm())
    .align_y(Alignment::Center);
    let path_block = column![
        text(tr(path_label))
            .size(scale.text_size_sm())
            .color(theme.text_secondary.to_iced()),
        path_row,
        text(tr("Paste or type a valid folder, or choose one below."))
            .size(scale.text_size_xs())
            .color(theme.text_muted.to_iced()),
    ]
    .spacing(scale.padding_xs());

    let list = browse_status(
        state,
        on_path_submit,
        on_entry_clicked,
        on_ssh_field,
        theme,
        scale,
    );
    let agent_picker = agent_picker(state, on_agent_selected, theme, scale);
    let mut body = column![target_header, agent_picker, path_block];
    if let Some(error) = &state.launch_error {
        body = body.push(
            container(scrollable(
                text(error)
                    .size(scale.text_size_sm())
                    .color(theme.error.to_iced()),
            ))
            .max_height(scale.scale(130.0)),
        );
    }
    body.push(list)
        .spacing(scale.padding_md())
        .height(Length::Fill)
        .into()
}

fn agent_picker<'a, Message: Clone + 'a>(
    state: &LocationPickerState,
    on_agent_selected: impl Fn(AgentTool) -> Message + Clone + 'a,
    theme: &'a ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    let mut choices = row![].spacing(scale.padding_sm());
    for agent in ALL_AGENTS {
        let selected = state.agent == agent;
        let foreground = if selected {
            theme.text_primary.to_iced()
        } else {
            theme.text_secondary.to_iced()
        };
        let content = row![
            container(
                text(if selected { "✓" } else { " " })
                    .size(scale.text_size_sm())
                    .color(foreground),
            )
            .width(Length::Fixed(scale.scale(12.0)))
            .align_x(Alignment::Center),
            crate::tool_icon::tool_icon(
                ToolKind::from(agent.clone()),
                Some(foreground),
                scale.scale(16.0),
            ),
            text(agent.display_name())
                .size(scale.text_size_sm())
                .color(foreground),
        ]
        .spacing(scale.padding_xs())
        .align_y(Alignment::Center);
        choices = choices.push(
            button(content)
                .padding(Padding::from([scale.padding_sm(), scale.padding_md()]))
                .style(toggle_button_style(theme, selected, scale))
                .on_press(on_agent_selected.clone()(agent)),
        );
    }

    column![
        text(tr("Launch with"))
            .size(scale.text_size_sm())
            .color(theme.text_secondary.to_iced()),
        choices,
    ]
    .spacing(scale.padding_xs())
    .into()
}

fn target_copy(state: &LocationPickerState) -> (String, String) {
    match state.kind {
        PickerKind::Local => (tr("This computer").into(), tr("Local filesystem").into()),
        PickerKind::Wsl => {
            let distro = state
                .wsl
                .selected_idx
                .and_then(|idx| state.wsl.distros.get(idx))
                .map_or("WSL", String::as_str);
            (truncate_end(distro, 42), tr("WSL distribution").into())
        }
        PickerKind::Ssh => match state.ssh.mode.0 {
            SshMode::Alias => state
                .ssh
                .alias_idx
                .and_then(|idx| state.ssh.aliases.get(idx))
                .map_or_else(
                    || (tr("SSH host").into(), tr("Remote connection").into()),
                    alias_copy,
                ),
            SshMode::Manual => {
                let endpoint = if state.ssh.user.trim().is_empty() {
                    state.ssh.host.clone()
                } else {
                    format!("{}@{}", state.ssh.user, state.ssh.host)
                };
                let endpoint = if state.ssh.port.trim().is_empty() {
                    endpoint
                } else {
                    format!("{endpoint}:{}", state.ssh.port)
                };
                (
                    truncate_middle(&endpoint, 52),
                    tr("New SSH connection").into(),
                )
            }
        },
    }
}

#[allow(clippy::too_many_arguments)]
fn browse_status<'a, Message: Clone + 'a>(
    state: &'a LocationPickerState,
    on_retry: Message,
    on_entry: impl Fn(String) -> Message + Clone + 'a,
    on_ssh_field: impl Fn(LocationPickerSshField, String) -> Message + Clone + 'a,
    theme: &'a ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    match &state.browser.status {
        BrowserStatus::Loading => status_panel("Loading folders…", theme, scale),
        BrowserStatus::Error(message) => error_panel(message, on_retry, theme, scale),
        BrowserStatus::NeedsPassword(message) => {
            auth_panel(state, message, on_retry, on_ssh_field, theme, scale)
        }
        BrowserStatus::Idle => {
            let visible_entries = state.visible_entries();
            let mut entries = column![folder_row(
                tr("Parent directory"),
                Some(".."),
                PARENT_ICON,
                on_entry("..".into()),
                theme,
                scale,
            )]
            .spacing(scale.padding_xs());
            if visible_entries.is_empty() {
                let empty_message = if state.is_filtering_entries() {
                    "No matching folders."
                } else {
                    "No subfolders — you can start in this folder."
                };
                entries = entries.push(
                    container(
                        text(tr(empty_message))
                            .size(scale.text_size_sm())
                            .color(theme.text_muted.to_iced()),
                    )
                    .width(Length::Fill)
                    .padding(scale.padding_md())
                    .center_x(Length::Fill),
                );
            }
            for name in visible_entries {
                entries = entries.push(folder_row(
                    &truncate_end(name, 58),
                    None,
                    FOLDER_ICON,
                    on_entry.clone()(name.clone()),
                    theme,
                    scale,
                ));
            }
            container(
                scrollable(entries)
                    .height(Length::Fill)
                    .style(crate::style::auto_hide_scrollable_style(theme)),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .padding(scale.padding_xs())
            .style(list_surface_style(theme, scale))
            .into()
        }
    }
}

fn folder_row<'a, Message: Clone + 'a>(
    label: &str,
    secondary: Option<&str>,
    icon_bytes: &'static [u8],
    on_press: Message,
    theme: &'a ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    let mut labels = column![
        text(label.to_string())
            .size(scale.text_size_md())
            .color(theme.text_primary.to_iced())
    ]
    .spacing(scale.padding_xs() / 2.0)
    .width(Length::Fill);
    if let Some(secondary) = secondary {
        labels = labels.push(
            text(secondary.to_string())
                .size(scale.text_size_xs())
                .color(theme.text_muted.to_iced()),
        );
    }
    button(
        row![
            vector_icon(
                icon_bytes,
                theme.text_secondary.to_iced(),
                scale.scale(17.0)
            ),
            labels,
            text(tr("Open"))
                .size(scale.text_size_xs())
                .color(theme.text_muted.to_iced()),
        ]
        .spacing(scale.padding_md())
        .align_y(Alignment::Center),
    )
    .width(Length::Fill)
    .padding(Padding::from([scale.padding_sm(), scale.padding_md()]))
    .style(folder_row_style(theme, scale))
    .on_press(on_press)
    .into()
}

fn status_panel<'a, Message: 'a>(
    message: &'static str,
    theme: &ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    container(
        column![
            crate::tool_icon::host_icon(theme.text_muted.to_iced(), scale.scale(24.0)),
            text(tr(message))
                .size(scale.text_size_sm())
                .color(theme.text_secondary.to_iced()),
        ]
        .spacing(scale.padding_sm())
        .align_x(Alignment::Center),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .center_x(Length::Fill)
    .center_y(Length::Fill)
    .style(list_surface_style(theme, scale))
    .into()
}

fn error_panel<'a, Message: Clone + 'a>(
    message: &str,
    on_retry: Message,
    theme: &'a ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    let content = column![
        text(tr("Couldn’t open this folder"))
            .size(scale.text_size_md())
            .color(theme.error.to_iced()),
        text(message.to_string())
            .size(scale.text_size_sm())
            .color(theme.text_secondary.to_iced())
            .width(Length::Fill),
        action_button(tr("Retry"), Some(on_retry), true, theme, scale),
    ]
    .spacing(scale.padding_sm())
    .align_x(Alignment::Center);
    container(content)
        .width(Length::Fill)
        .height(Length::Fill)
        .padding(scale.padding_xl())
        .center_x(Length::Fill)
        .center_y(Length::Fill)
        .style(list_surface_style(theme, scale))
        .into()
}

fn auth_panel<'a, Message: Clone + 'a>(
    state: &'a LocationPickerState,
    message: &str,
    on_retry: Message,
    on_ssh_field: impl Fn(LocationPickerSshField, String) -> Message + Clone + 'a,
    theme: &'a ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    let username = on_ssh_field.clone();
    let password = on_ssh_field;
    let content = column![
        text(tr("Authentication required"))
            .size(scale.text_size_md())
            .color(theme.text_primary.to_iced()),
        text(message.to_string())
            .size(scale.text_size_sm())
            .color(theme.text_secondary.to_iced()),
        text_input(tr("SSH username"), &state.ssh.user)
            .on_input(move |value| username(LocationPickerSshField::User, value))
            .on_submit(on_retry.clone())
            .padding(Padding::from([scale.padding_sm(), scale.padding_md()]))
            .size(scale.text_size_md())
            .style(input_style_fn(theme, scale, false)),
        text_input(tr("SSH password"), &state.ssh.password)
            .secure(true)
            .on_input(move |value| password(LocationPickerSshField::Password, value))
            .on_submit(on_retry.clone())
            .padding(Padding::from([scale.padding_sm(), scale.padding_md()]))
            .size(scale.text_size_md())
            .style(input_style_fn(theme, scale, false)),
        text(tr("Leave username blank to use the local username. The password is used for this connection only and is never saved."))
            .size(scale.text_size_xs())
            .color(theme.text_muted.to_iced()),
        action_button(tr("Retry connection"), Some(on_retry), true, theme, scale),
    ]
    .width(Length::Fixed(scale.scale(360.0)))
    .spacing(scale.padding_sm());
    container(content)
        .width(Length::Fill)
        .height(Length::Fill)
        .padding(scale.padding_xl())
        .center_x(Length::Fill)
        .center_y(Length::Fill)
        .style(list_surface_style(theme, scale))
        .into()
}

#[allow(clippy::too_many_arguments)]
fn action_footer<'a, Message: Clone + 'a>(
    state: &LocationPickerState,
    on_close: Message,
    on_back: Message,
    on_ssh_submit: Message,
    on_begin_browse: Message,
    on_accept: Message,
    theme: &'a ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    let (hint, left, primary_label, primary_message) = match state.step {
        PickerStep::Browse if state.kind == PickerKind::Local => (
            "Enter Open typed path  ·  Esc Close",
            None,
            tr_owned(format!("Start {}", state.agent.display_name())),
            state.can_accept().then_some(on_accept),
        ),
        PickerStep::Browse => (
            "Esc Back  ·  Enter Open typed path",
            Some((tr("Back"), on_back)),
            tr_owned(format!("Start {}", state.agent.display_name())),
            state.can_accept().then_some(on_accept),
        ),
        PickerStep::Select if state.kind == PickerKind::Ssh => (
            "↑↓ Select  ·  Enter Connect  ·  Esc Close",
            None,
            tr("Connect").to_string(),
            state.can_submit_ssh().then_some(on_ssh_submit),
        ),
        PickerStep::Select => (
            "Tab Move focus  ·  Esc Close",
            None,
            tr("Continue").to_string(),
            state.can_browse().then_some(on_begin_browse),
        ),
    };

    let mut actions = row![]
        .spacing(scale.padding_sm())
        .align_y(Alignment::Center);
    if let Some((label, message)) = left {
        actions = actions.push(action_button(label, Some(message), false, theme, scale));
    }
    actions = actions.push(Space::new().width(Length::Fill));
    actions = actions.push(action_button(
        tr("Cancel"),
        Some(on_close),
        false,
        theme,
        scale,
    ));
    actions = actions.push(action_button(
        &primary_label,
        primary_message,
        true,
        theme,
        scale,
    ));

    container(
        column![
            text(tr(hint))
                .size(scale.text_size_xs())
                .color(theme.text_muted.to_iced()),
            actions,
        ]
        .spacing(scale.padding_sm()),
    )
    .width(Length::Fill)
    .padding(Padding::from([scale.padding_md(), scale.padding_xl()]))
    .into()
}

fn action_button<'a, Message: Clone + 'a>(
    label: &str,
    on_press: Option<Message>,
    primary: bool,
    theme: &'a ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    let label = label.to_string();
    if primary {
        button(text(label).size(scale.text_size_sm()))
            .padding(Padding::from([scale.padding_sm(), scale.padding_lg()]))
            .style(primary_button_style(theme, scale))
            .on_press_maybe(on_press)
            .into()
    } else {
        button(text(label).size(scale.text_size_sm()))
            .padding(Padding::from([scale.padding_sm(), scale.padding_lg()]))
            .style(secondary_button_style(theme, scale))
            .on_press_maybe(on_press)
            .into()
    }
}

fn vector_icon<'a, Message: 'a>(
    bytes: &'static [u8],
    tint: Color,
    size: f32,
) -> Element<'a, Message> {
    svg(svg::Handle::from_memory(bytes))
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .style(move |_theme, _status| svg::Style { color: Some(tint) })
        .into()
}

fn list_surface_style(
    theme: &ThemeTokens,
    scale: LayoutScale,
) -> impl Fn(&iced::Theme) -> container::Style + 'static {
    let bg = theme.bg_elevated.to_iced();
    let border = theme.border_subtle.to_iced();
    move |_t| container::Style {
        background: Some(Background::Color(bg)),
        border: Border {
            color: border,
            width: scale.border_thin(),
            radius: scale.border_radius_sm().into(),
        },
        ..Default::default()
    }
}

fn quick_pick_row_style(
    theme: &ThemeTokens,
    selected: bool,
    scale: LayoutScale,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + 'static {
    let selected_bg = theme.selection.to_iced();
    let hover = theme.hover.to_iced();
    let fg = if selected {
        theme.selection_fg.to_iced()
    } else {
        theme.text_primary.to_iced()
    };
    move |_t, status| {
        let background = if selected {
            Some(Background::Color(selected_bg))
        } else {
            match status {
                button::Status::Hovered | button::Status::Pressed => Some(Background::Color(hover)),
                _ => None,
            }
        };
        button::Style {
            background,
            text_color: fg,
            border: Border {
                radius: scale.border_radius_sm().into(),
                ..Border::default()
            },
            ..Default::default()
        }
    }
}

fn folder_row_style(
    theme: &ThemeTokens,
    scale: LayoutScale,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + 'static {
    let hover = theme.hover.to_iced();
    let pressed = theme.pressed.to_iced();
    let fg = theme.text_primary.to_iced();
    move |_t, status| button::Style {
        background: match status {
            button::Status::Hovered => Some(Background::Color(hover)),
            button::Status::Pressed => Some(Background::Color(pressed)),
            _ => None,
        },
        text_color: fg,
        border: Border {
            radius: scale.border_radius_sm().into(),
            ..Border::default()
        },
        ..Default::default()
    }
}

fn toggle_button_style(
    theme: &ThemeTokens,
    active: bool,
    scale: LayoutScale,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + 'static {
    let fg = if active {
        theme.text_primary.to_iced()
    } else {
        theme.text_secondary.to_iced()
    };
    let active_bg = theme.accent_muted.to_iced();
    let normal_bg = theme.bg_input.to_iced();
    let hover = theme.hover.to_iced();
    let border = if active {
        theme.accent.to_iced()
    } else {
        theme.border.to_iced()
    };
    move |_t, status| button::Style {
        background: Some(Background::Color(match status {
            button::Status::Hovered | button::Status::Pressed => hover,
            _ if active => active_bg,
            _ => normal_bg,
        })),
        text_color: fg,
        border: Border {
            color: border,
            width: scale.border_thin(),
            radius: scale.border_radius_sm().into(),
        },
        ..Default::default()
    }
}

fn primary_button_style(
    theme: &ThemeTokens,
    scale: LayoutScale,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + 'static {
    let accent = theme.accent.to_iced();
    let hover = theme.accent_hover.to_iced();
    let disabled = theme.accent_muted.to_iced();
    let text = theme.selection_fg.to_iced();
    let text_disabled = theme.text_disabled.to_iced();
    move |_t, status| {
        let (bg, fg) = match status {
            button::Status::Disabled => (disabled, text_disabled),
            button::Status::Hovered | button::Status::Pressed => (hover, text),
            button::Status::Active => (accent, text),
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: fg,
            border: Border {
                radius: scale.border_radius_sm().into(),
                ..Border::default()
            },
            ..Default::default()
        }
    }
}

fn secondary_button_style(
    theme: &ThemeTokens,
    scale: LayoutScale,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + 'static {
    let bg = theme.bg_input.to_iced();
    let hover = theme.hover.to_iced();
    let border = theme.border.to_iced();
    let fg = theme.text_primary.to_iced();
    let disabled = theme.text_disabled.to_iced();
    move |_t, status| button::Style {
        background: Some(Background::Color(match status {
            button::Status::Hovered | button::Status::Pressed => hover,
            _ => bg,
        })),
        text_color: if matches!(status, button::Status::Disabled) {
            disabled
        } else {
            fg
        },
        border: Border {
            color: border,
            width: scale.border_thin(),
            radius: scale.border_radius_sm().into(),
        },
        ..Default::default()
    }
}
