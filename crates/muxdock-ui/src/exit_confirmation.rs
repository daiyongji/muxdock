//! Configurable application-exit confirmation dialog.

use iced::widget::{button, column, container, row, text};
use iced::{Alignment, Background, Border, Element, Length};
use muxdock_theme::ThemeTokens;

use crate::i18n::tr;
use crate::layout::LayoutScale;
use crate::modal::{modal_card_style, modal_shell};
use crate::theme_ext::ToIced;

/// Render the modal shown before a configured main-window exit.
pub fn exit_confirmation<'a, Message: Clone + 'a>(
    on_confirm: Message,
    on_cancel: Message,
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let title = text(tr("Close MuxDock?"))
        .size(layout.text_size_lg())
        .color(theme.text_primary.to_iced());
    let description = text(tr(
        "All running sessions will be closed gracefully before MuxDock exits.",
    ))
    .size(layout.text_size_md())
    .color(theme.text_secondary.to_iced());

    let cancel = button(text(tr("Cancel")).size(layout.text_size_md()))
        .padding([layout.padding_xs(), layout.padding_md()])
        .style(secondary_button_style(theme, layout))
        .on_press(on_cancel.clone());
    let close = button(text(tr("Close MuxDock")).size(layout.text_size_md()))
        .padding([layout.padding_xs(), layout.padding_md()])
        .style(primary_button_style(theme, layout))
        .on_press(on_confirm);
    let actions = row![cancel, close]
        .spacing(layout.padding_sm())
        .align_y(Alignment::Center);

    let card = container(
        column![
            title,
            description,
            container(actions)
                .width(Length::Fill)
                .align_x(Alignment::End)
        ]
        .spacing(layout.padding_lg()),
    )
    .width(Length::Fixed(layout.scale(440.0)))
    .padding(layout.padding_xl())
    .style(modal_card_style(theme, layout));

    modal_shell(card.into(), on_cancel, theme)
}

fn primary_button_style(
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + 'static {
    let active = theme.accent.to_iced();
    let hover = theme.accent_hover.to_iced();
    let foreground = theme.selection_fg.to_iced();
    move |_theme, status| button::Style {
        background: Some(Background::Color(match status {
            button::Status::Hovered | button::Status::Pressed => hover,
            _ => active,
        })),
        text_color: foreground,
        border: Border {
            radius: layout.border_radius_sm().into(),
            ..Border::default()
        },
        ..Default::default()
    }
}

fn secondary_button_style(
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + 'static {
    let active = theme.bg_input.to_iced();
    let hover = theme.hover.to_iced();
    let pressed = theme.pressed.to_iced();
    let foreground = theme.text_primary.to_iced();
    let border = theme.border.to_iced();
    move |_theme, status| button::Style {
        background: Some(Background::Color(match status {
            button::Status::Hovered => hover,
            button::Status::Pressed => pressed,
            _ => active,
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
