//! Floating find panel — VS Code-style overlay at the top-right of a terminal pane.

use iced::widget::{button, container, row, text, tooltip};
use iced::{Alignment, Element, Length, Padding};

use muxdock_theme::ThemeTokens;

use crate::i18n::{tr, tr_owned};
use crate::icons::Icon;
use crate::layout::LayoutScale;
use crate::standard_text_edit::text_input;
use crate::style::danger_icon_button_style;
use crate::terminal_state::FindState;
use crate::theme_ext::ToIced;

/// Stable widget Id for the find input — used to focus it on open.
pub const FIND_INPUT_ID: &str = "muxdock-find-input";

pub struct FindBarMessages<Message> {
    pub on_query_changed: Box<dyn Fn(String) -> Message>,
    pub on_next: Message,
    pub on_prev: Message,
    pub on_toggle_case: Message,
    pub on_toggle_regex: Message,
    pub on_close: Message,
}

#[must_use]
#[allow(clippy::too_many_lines)]
pub fn find_bar<'a, Message: 'a + Clone>(
    state: &FindState,
    msgs: FindBarMessages<Message>,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let text_size = layout.text_size_xl();
    let icon_size = layout.text_size_lg();
    let btn_radius = layout.find_button_radius();
    let btn_padding = layout.padding_xs();
    let inactive_tint = theme.text_secondary.to_iced();
    let active_tint = theme.accent.to_iced();

    // --- Input field ---
    let input = text_input(tr("Find"), &state.query)
        .id(FIND_INPUT_ID)
        .on_input(msgs.on_query_changed)
        .on_submit(msgs.on_next.clone())
        .size(text_size)
        .width(Length::Fill)
        .style(crate::settings_controls::input_style_fn(
            theme, layout, false,
        ));

    // --- Toggle buttons (Aa, .*) ---
    let case_btn = toggle_icon_button(
        crate::tool_icon::text_case_icon(
            if state.case_sensitive {
                active_tint
            } else {
                inactive_tint
            },
            icon_size,
        ),
        "Case sensitive",
        state.case_sensitive,
        msgs.on_toggle_case,
        theme,
        btn_radius,
        btn_padding,
        icon_size,
        layout,
    );
    let regex_btn = toggle_icon_button(
        crate::tool_icon::regex_icon(
            if state.regex {
                active_tint
            } else {
                inactive_tint
            },
            icon_size,
        ),
        "Regex",
        state.regex,
        msgs.on_toggle_regex,
        theme,
        btn_radius,
        btn_padding,
        icon_size,
        layout,
    );

    // --- Match counter ---
    let count_text = if state.matches.is_empty() {
        if state.query.is_empty() {
            String::new()
        } else {
            tr("No results").into()
        }
    } else {
        tr_owned(format!(
            "{} of {}",
            state.current.map_or(0, |i| i + 1),
            state.matches.len()
        ))
    };
    let counter = text(count_text)
        .size(layout.text_size_md())
        .color(theme.text_secondary.to_iced());

    // --- Navigation buttons ---
    let prev_btn = icon_button(
        crate::tool_icon::chevron_icon(true, theme.text_secondary.to_iced(), icon_size),
        "Previous match",
        msgs.on_prev,
        theme,
        btn_radius,
        btn_padding,
        icon_size,
        layout,
    );
    let next_btn = icon_button(
        crate::tool_icon::chevron_icon(false, theme.text_secondary.to_iced(), icon_size),
        "Next match",
        msgs.on_next,
        theme,
        btn_radius,
        btn_padding,
        icon_size,
        layout,
    );

    // --- Close button ---
    let close_btn = button(
        text(Icon::Close.glyph())
            .size(text_size)
            .color(theme.text_muted.to_iced()),
    )
    .padding(Padding::from(btn_padding))
    .style(danger_icon_button_style(theme, layout))
    .on_press(msgs.on_close);

    let mut content = row![
        input, case_btn, regex_btn, counter, prev_btn, next_btn, close_btn
    ]
    .spacing(layout.padding_xs())
    .align_y(Alignment::Center);

    if let Some(err) = &state.regex_error {
        content = content.push(
            text(tr_owned(format!("regex: {err}")))
                .size(layout.text_size_sm())
                .color(theme.error.to_iced()),
        );
    }

    // --- Panel container ---
    let panel_padding = layout.find_panel_padding();
    let panel_radius = layout.find_panel_radius();
    let border_color = theme.border.to_iced();
    let bg_color = theme.bg_elevated.to_iced();

    container(content)
        .padding(Padding::from(panel_padding))
        .width(Length::Fixed(layout.find_panel_width()))
        .style(move |_t| iced::widget::container::Style {
            background: Some(iced::Background::Color(bg_color)),
            border: iced::Border {
                radius: panel_radius.into(),
                width: 1.0,
                color: border_color,
            },
            ..Default::default()
        })
        .into()
}

#[allow(clippy::too_many_arguments)]
fn toggle_icon_button<'a, Message: 'a + Clone>(
    icon: Element<'a, Message>,
    tip: &'static str,
    active: bool,
    on_press: Message,
    theme: &'a ThemeTokens,
    radius: f32,
    padding: f32,
    icon_size: f32,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let bg_active = theme.accent_muted.to_iced();
    let fg_active = theme.accent.to_iced();
    let fg_default = theme.text_secondary.to_iced();
    let hover_bg = theme.hover.to_iced();
    let btn = button(
        container(icon)
            .width(Length::Fixed(icon_size))
            .height(Length::Fixed(icon_size))
            .center_x(Length::Fixed(icon_size))
            .center_y(Length::Fixed(icon_size)),
    )
    .on_press(on_press)
    .padding(Padding::from(padding))
    .style(move |_t, status| {
        let background = if active {
            Some(iced::Background::Color(bg_active))
        } else {
            match status {
                iced::widget::button::Status::Hovered => Some(iced::Background::Color(hover_bg)),
                _ => None,
            }
        };
        let text_color = if active { fg_active } else { fg_default };
        iced::widget::button::Style {
            background,
            text_color,
            border: iced::Border {
                radius: radius.into(),
                width: 0.0,
                color: iced::Color::TRANSPARENT,
            },
            ..Default::default()
        }
    });
    tooltip_button(btn, tip, theme, layout)
}

#[allow(clippy::too_many_arguments)]
fn icon_button<'a, Message: 'a + Clone>(
    icon: Element<'a, Message>,
    tip: &'static str,
    on_press: Message,
    theme: &'a ThemeTokens,
    radius: f32,
    padding: f32,
    icon_size: f32,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let fg = theme.text_secondary.to_iced();
    let hover_bg = theme.hover.to_iced();
    let btn = button(
        container(icon)
            .width(Length::Fixed(icon_size))
            .height(Length::Fixed(icon_size))
            .center_x(Length::Fixed(icon_size))
            .center_y(Length::Fixed(icon_size)),
    )
    .on_press(on_press)
    .padding(Padding::from(padding))
    .style(move |_t, status| {
        let background = match status {
            iced::widget::button::Status::Hovered => Some(iced::Background::Color(hover_bg)),
            _ => None,
        };
        iced::widget::button::Style {
            background,
            text_color: fg,
            border: iced::Border {
                radius: radius.into(),
                width: 0.0,
                color: iced::Color::TRANSPARENT,
            },
            ..Default::default()
        }
    });
    tooltip_button(btn, tip, theme, layout)
}

fn tooltip_button<'a, Message: 'a + Clone>(
    button: iced::widget::Button<'a, Message>,
    tip: &'static str,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let bg = theme.bg_overlay.to_iced();
    let fg = theme.text_primary.to_iced();
    tooltip(
        button,
        container(text(tr(tip)).size(layout.text_size_sm()).color(fg))
            .padding(Padding::from([layout.padding_xs(), layout.padding_sm()]))
            .style(move |_t| iced::widget::container::Style {
                background: Some(iced::Background::Color(bg)),
                border: iced::Border {
                    radius: layout.border_radius_sm().into(),
                    ..Default::default()
                },
                ..Default::default()
            }),
        tooltip::Position::Bottom,
    )
    .into()
}
