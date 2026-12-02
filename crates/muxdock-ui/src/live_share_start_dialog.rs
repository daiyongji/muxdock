//! Start Live Share modal. A configured broker remains the convenient default,
//! while a one-off server can be entered without mutating global settings.

use std::fmt;

use iced::widget::{button, column, container, pick_list, row, text};
use iced::{Alignment, Background, Border, Element, Length, Padding};
use muxdock_theme::{Color, ThemeTokens};

use crate::i18n::{tr, tr_owned};
use crate::layout::LayoutScale;
use crate::modal::{modal_card_style, modal_shell};
use crate::standard_text_edit::text_input;
use crate::style::{truncate_end, with_alpha};
use crate::theme_ext::ToIced;

pub const LIVE_SHARE_SERVER_INPUT_ID: &str = "muxdock-live-share-server-input";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveShareServerMode {
    Configured,
    Manual,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveShareServerOption {
    pub label: String,
    pub url: String,
}

impl fmt::Display for LiveShareServerOption {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} — {}", self.label, self.url)
    }
}

pub struct LiveShareStartMsgs<Message> {
    pub on_mode: fn(LiveShareServerMode) -> Message,
    pub on_server: fn(LiveShareServerOption) -> Message,
    pub on_manual_input: fn(String) -> Message,
    pub on_start: Message,
    pub on_cancel: Message,
}

#[allow(clippy::too_many_arguments)]
pub fn live_share_start_dialog<'a, Message: Clone + 'a>(
    session_label: &str,
    servers: &'a [LiveShareServerOption],
    selected: Option<&'a LiveShareServerOption>,
    mode: LiveShareServerMode,
    manual_server: &'a str,
    connecting: bool,
    error: Option<&'a str>,
    msgs: LiveShareStartMsgs<Message>,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let LiveShareStartMsgs {
        on_mode,
        on_server,
        on_manual_input,
        on_start,
        on_cancel,
    } = msgs;
    let can_start = can_start(mode, selected, manual_server, connecting);
    let mut form = column![
        dialog_intro(session_label, theme, layout),
        server_selection_section(
            servers,
            selected,
            mode,
            manual_server,
            connecting,
            can_start,
            on_mode,
            on_server,
            on_manual_input,
            on_start.clone(),
            theme,
            layout,
        ),
    ]
    .spacing(layout.padding_md());

    if connecting {
        form = form.push(feedback_panel(
            "CONNECTING SECURELY",
            tr("Creating the encrypted room and preparing your invite. You can cancel without stopping the terminal."),
            theme.info,
            theme,
            layout,
        ));
    } else if let Some(error) = error {
        form = form.push(feedback_panel(
            "COULDN'T START SHARING",
            error,
            theme.error,
            theme,
            layout,
        ));
    }

    form = form
        .push(interactive_access_notice(theme, layout))
        .push(dialog_footer(
            connecting,
            error.is_some(),
            can_start,
            on_start,
            on_cancel.clone(),
            theme,
            layout,
        ));

    let card = container(form.padding(layout.padding_xl()))
        .width(Length::Fixed(layout.scale(620.0)))
        .style(modal_card_style(theme, layout));
    modal_shell(card.into(), on_cancel, theme)
}

fn dialog_intro<'a, Message: 'a>(
    session_label: &str,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let session_label = truncate_end(session_label, 72);
    column![
        column![
            text(tr("Share this session"))
                .size(layout.text_size_xl())
                .color(theme.text_primary.to_iced()),
            text(tr(
                "Create a private invite for someone to join the terminal you are using now."
            ))
            .size(layout.text_size_sm())
            .color(theme.text_secondary.to_iced()),
        ]
        .spacing(layout.padding_xs()),
        column![
            field_label("CURRENT SESSION", theme, layout),
            text(session_label)
                .size(layout.text_size_md())
                .color(theme.text_primary.to_iced()),
        ]
        .spacing(2),
    ]
    .spacing(layout.padding_md())
    .into()
}

#[allow(clippy::too_many_arguments)]
fn server_selection_section<'a, Message: Clone + 'a>(
    servers: &'a [LiveShareServerOption],
    selected: Option<&'a LiveShareServerOption>,
    mode: LiveShareServerMode,
    manual_server: &'a str,
    connecting: bool,
    can_start: bool,
    on_mode: fn(LiveShareServerMode) -> Message,
    on_server: fn(LiveShareServerOption) -> Message,
    on_manual_input: fn(String) -> Message,
    on_start: Message,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let configured_detail = match servers {
        [] => tr("No default server saved in Settings").to_owned(),
        [_] => tr("Use the server saved in Settings").to_owned(),
        many => tr_owned(format!("Choose from {} saved servers", many.len())),
    };
    let configured_mode = server_mode_button(
        "Default server",
        configured_detail,
        mode == LiveShareServerMode::Configured,
        (on_mode)(LiveShareServerMode::Configured),
        !servers.is_empty() && !connecting,
        theme,
        layout,
    );
    let manual_mode = server_mode_button(
        "Use another server",
        tr("Enter a one-time URL without changing Settings").to_owned(),
        mode == LiveShareServerMode::Manual,
        (on_mode)(LiveShareServerMode::Manual),
        !connecting,
        theme,
        layout,
    );
    let server_field = match mode {
        LiveShareServerMode::Configured => {
            configured_server_field(servers, selected, connecting, on_server, theme, layout)
        }
        LiveShareServerMode::Manual => manual_server_field(
            manual_server,
            connecting,
            can_start,
            on_manual_input,
            on_start,
            theme,
            layout,
        ),
    };
    column![
        field_label("RELAY SERVER", theme, layout),
        column![configured_mode, manual_mode].spacing(layout.padding_xs()),
        server_field,
    ]
    .spacing(layout.padding_md())
    .into()
}

#[allow(clippy::too_many_arguments)]
fn manual_server_field<'a, Message: Clone + 'a>(
    manual_server: &'a str,
    connecting: bool,
    can_start: bool,
    on_manual_input: fn(String) -> Message,
    on_start: Message,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let mut input = text_input("wss://share.example.com/ws", manual_server)
        .id(LIVE_SHARE_SERVER_INPUT_ID)
        .padding(layout.padding_sm())
        .width(Length::Fill);
    if !connecting {
        input = input.on_input(on_manual_input);
    }
    if can_start {
        input = input.on_submit(on_start);
    }
    column![
        field_label("SERVER URL", theme, layout),
        input,
        text(tr("Use wss:// for remote servers. ws:// is limited to explicitly enabled loopback development."))
            .size(layout.text_size_sm())
            .color(theme.text_muted.to_iced()),
    ]
    .spacing(layout.padding_xs())
    .into()
}

#[allow(clippy::too_many_arguments)]
fn dialog_footer<'a, Message: Clone + 'a>(
    connecting: bool,
    has_error: bool,
    can_start: bool,
    on_start: Message,
    on_cancel: Message,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let start_label = if connecting {
        "Connecting…"
    } else if has_error {
        "Try again"
    } else {
        "Start sharing"
    };
    let mut start = button(text(tr(start_label)))
        .padding(Padding::from([layout.padding_sm(), layout.padding_lg()]))
        .style(primary_button_style(theme, layout));
    if can_start {
        start = start.on_press(on_start);
    }
    let cancel = button(text(tr(if connecting {
        "Cancel connection"
    } else {
        "Cancel"
    })))
    .padding(Padding::from([layout.padding_sm(), layout.padding_md()]))
    .style(secondary_button_style(theme, layout))
    .on_press(on_cancel);
    let footer_hint = if connecting {
        "Your local or SSH session keeps running if you cancel."
    } else {
        "The invite is copied to your clipboard after the connection is ready."
    };
    row![
        text(tr(footer_hint))
            .size(layout.text_size_sm())
            .color(theme.text_muted.to_iced())
            .width(Length::Fill),
        cancel,
        start,
    ]
    .spacing(layout.padding_sm())
    .align_y(Alignment::Center)
    .into()
}

fn can_start(
    mode: LiveShareServerMode,
    selected: Option<&LiveShareServerOption>,
    manual_server: &str,
    connecting: bool,
) -> bool {
    if connecting {
        return false;
    }
    match mode {
        LiveShareServerMode::Configured => selected.is_some(),
        LiveShareServerMode::Manual => !manual_server.trim().is_empty(),
    }
}

fn configured_server_field<'a, Message: Clone + 'a>(
    servers: &'a [LiveShareServerOption],
    selected: Option<&'a LiveShareServerOption>,
    connecting: bool,
    on_server: fn(LiveShareServerOption) -> Message,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    if let [server] = servers {
        return selected_server_summary(server, theme, layout);
    }
    if connecting {
        return selected.map_or_else(
            || {
                text(tr("No relay server selected"))
                    .size(layout.text_size_sm())
                    .color(theme.text_muted.to_iced())
                    .into()
            },
            |server| selected_server_summary(server, theme, layout),
        );
    }
    if servers.is_empty() {
        return text(tr(
            "Choose ‘Use another server’ to enter a one-time relay URL.",
        ))
        .size(layout.text_size_sm())
        .color(theme.text_muted.to_iced())
        .into();
    }
    column![
        field_label("SAVED SERVER", theme, layout),
        pick_list(servers.to_vec(), selected.cloned(), on_server)
            .placeholder(tr("Select a server"))
            .width(Length::Fill),
    ]
    .spacing(layout.padding_xs())
    .into()
}

fn selected_server_summary<'a, Message: 'a>(
    server: &LiveShareServerOption,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let background = theme.bg_input.to_iced();
    let border = theme.border_subtle.to_iced();
    container(
        column![
            field_label("SERVER FROM SETTINGS", theme, layout),
            text(server.url.clone())
                .size(layout.text_size_sm())
                .color(theme.text_primary.to_iced())
                .width(Length::Fill),
        ]
        .spacing(layout.padding_xs()),
    )
    .padding(layout.padding_sm())
    .width(Length::Fill)
    .style(move |_theme| container::Style {
        background: Some(Background::Color(background)),
        border: Border {
            color: border,
            width: layout.border_thin(),
            radius: layout.border_radius_sm().into(),
        },
        ..Default::default()
    })
    .into()
}

fn server_mode_button<'a, Message: Clone + 'a>(
    title: &'static str,
    detail: String,
    selected: bool,
    on_press: Message,
    enabled: bool,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let marker_color = if selected {
        theme.accent
    } else if enabled {
        theme.text_muted
    } else {
        theme.text_disabled
    }
    .to_iced();
    let title_color = if enabled || selected {
        theme.text_primary
    } else {
        theme.text_disabled
    }
    .to_iced();
    let detail_color = if enabled || selected {
        theme.text_muted
    } else {
        theme.text_disabled
    }
    .to_iced();
    let content = row![
        text(if selected { "●" } else { "○" })
            .size(layout.text_size_md())
            .color(marker_color),
        column![
            text(tr(title))
                .size(layout.text_size_md())
                .color(title_color),
            text(detail).size(layout.text_size_sm()).color(detail_color),
        ]
        .spacing(2)
        .width(Length::Fill),
    ]
    .spacing(layout.padding_sm())
    .align_y(Alignment::Center);
    let mut control = button(content)
        .width(Length::Fill)
        .padding(Padding::from([layout.padding_sm(), layout.padding_md()]))
        .style(server_mode_button_style(theme, selected, layout));
    if enabled {
        control = control.on_press(on_press);
    }
    control.into()
}

fn field_label<'a, Message: 'a>(
    label: &'static str,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    text(tr(label))
        .size(layout.text_size_xs())
        .color(theme.text_muted.to_iced())
        .into()
}

fn feedback_panel<'a, Message: 'a>(
    heading: &'static str,
    detail: &'a str,
    tone: Color,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let background = with_alpha(tone, 0.10).to_iced();
    let border = with_alpha(tone, 0.55).to_iced();
    container(
        column![
            text(tr(heading))
                .size(layout.text_size_xs())
                .color(tone.to_iced()),
            text(detail)
                .size(layout.text_size_sm())
                .color(theme.text_primary.to_iced()),
        ]
        .spacing(layout.padding_xs()),
    )
    .padding(layout.padding_sm())
    .width(Length::Fill)
    .style(move |_theme| container::Style {
        background: Some(Background::Color(background)),
        border: Border {
            color: border,
            width: layout.border_thin(),
            radius: layout.border_radius_sm().into(),
        },
        ..Default::default()
    })
    .into()
}

fn interactive_access_notice<'a, Message: 'a>(
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let background = with_alpha(theme.warning, 0.08).to_iced();
    let border = with_alpha(theme.warning, 0.45).to_iced();
    container(
        column![
            text(tr("INVITE GRANTS INTERACTIVE ACCESS"))
                .size(layout.text_size_xs())
                .color(theme.warning.to_iced()),
            text(tr("Anyone with the invite can view this terminal, type commands, send files, and download files the session can access until you stop sharing."))
                .size(layout.text_size_sm())
                .color(theme.text_primary.to_iced()),
            text(tr("Terminal content is encrypted end to end; the relay cannot read it."))
                .size(layout.text_size_sm())
                .color(theme.text_muted.to_iced()),
        ]
        .spacing(layout.padding_xs()),
    )
    .padding(layout.padding_sm())
    .width(Length::Fill)
    .style(move |_theme| container::Style {
        background: Some(Background::Color(background)),
        border: Border {
            color: border,
            width: layout.border_thin(),
            radius: layout.border_radius_sm().into(),
        },
        ..Default::default()
    })
    .into()
}

fn server_mode_button_style(
    theme: &ThemeTokens,
    selected: bool,
    layout: LayoutScale,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + 'static {
    let normal = theme.bg_elevated.to_iced();
    let selected_background = with_alpha(theme.accent, 0.13).to_iced();
    let hover = theme.hover.to_iced();
    let pressed = theme.pressed.to_iced();
    let disabled = theme.bg_input.to_iced();
    let border = if selected {
        theme.border_focus
    } else {
        theme.border
    }
    .to_iced();
    move |_theme, status| button::Style {
        background: Some(Background::Color(match status {
            button::Status::Hovered => hover,
            button::Status::Pressed => pressed,
            button::Status::Disabled => disabled,
            button::Status::Active if selected => selected_background,
            button::Status::Active => normal,
        })),
        border: Border {
            color: border,
            width: layout.border_thin(),
            radius: layout.border_radius_sm().into(),
        },
        ..Default::default()
    }
}

fn primary_button_style(
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + 'static {
    let accent = theme.accent.to_iced();
    let hover = theme.accent_hover.to_iced();
    let disabled = theme.accent_muted.to_iced();
    let text = theme.selection_fg.to_iced();
    let text_disabled = theme.text_disabled.to_iced();
    move |_theme, status| {
        let (background, foreground) = match status {
            button::Status::Disabled => (disabled, text_disabled),
            button::Status::Hovered | button::Status::Pressed => (hover, text),
            button::Status::Active => (accent, text),
        };
        button::Style {
            background: Some(Background::Color(background)),
            text_color: foreground,
            border: Border {
                radius: layout.border_radius_sm().into(),
                ..Border::default()
            },
            ..Default::default()
        }
    }
}

fn secondary_button_style(
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + 'static {
    let normal = theme.bg_input.to_iced();
    let hover = theme.hover.to_iced();
    let pressed = theme.pressed.to_iced();
    let foreground = theme.text_primary.to_iced();
    let border = theme.border.to_iced();
    move |_theme, status| button::Style {
        background: Some(Background::Color(match status {
            button::Status::Hovered => hover,
            button::Status::Pressed => pressed,
            _ => normal,
        })),
        text_color: foreground,
        border: Border {
            color: border,
            width: layout.border_thin(),
            radius: layout.border_radius_sm().into(),
        },
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn messages() -> LiveShareStartMsgs<()> {
        LiveShareStartMsgs {
            on_mode: |_| (),
            on_server: |_| (),
            on_manual_input: |_| (),
            on_start: (),
            on_cancel: (),
        }
    }

    #[test]
    fn dialog_builds_for_configured_manual_and_connecting_states() {
        let theme = muxdock_theme::dark_plus();
        let servers = vec![LiveShareServerOption {
            label: "Default".to_owned(),
            url: "wss://broker.example.com/ws".to_owned(),
        }];
        let _: Element<'_, ()> = live_share_start_dialog(
            "Claude Code · muxdock",
            &servers,
            servers.first(),
            LiveShareServerMode::Configured,
            "",
            false,
            None,
            messages(),
            &theme,
            LayoutScale::identity(),
        );
        let _: Element<'_, ()> = live_share_start_dialog(
            "SSH · production",
            &[],
            None,
            LiveShareServerMode::Manual,
            "wss://manual.example/ws",
            false,
            Some("unavailable"),
            messages(),
            &theme,
            LayoutScale::identity(),
        );
        let _: Element<'_, ()> = live_share_start_dialog(
            "Shell · local",
            &servers,
            servers.first(),
            LiveShareServerMode::Configured,
            "",
            true,
            None,
            messages(),
            &theme,
            LayoutScale::identity(),
        );
    }

    #[test]
    fn connecting_or_blank_choice_disables_start() {
        let server = LiveShareServerOption {
            label: "Default".to_owned(),
            url: "wss://broker.example/ws".to_owned(),
        };
        assert!(can_start(
            LiveShareServerMode::Configured,
            Some(&server),
            "",
            false
        ));
        assert!(!can_start(
            LiveShareServerMode::Configured,
            Some(&server),
            "",
            true
        ));
        assert!(!can_start(LiveShareServerMode::Manual, None, "   ", false));
        assert!(can_start(
            LiveShareServerMode::Manual,
            None,
            "wss://broker.example/ws",
            false
        ));
    }
}
