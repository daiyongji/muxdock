//! "Open this file?" confirmation modal for risky clicked links.
//!
//! Raised when a clicked path is large or an unknown/executable binary
//! (classified by `muxdock_core::pathopen`). Mirrors the scrim + center-card
//! pattern of the other dialogs; view-only, all state lives in the app.

use iced::widget::{button, column, container, row, text};
use iced::{Element, Length, Padding};
use muxdock_theme::ThemeTokens;

use crate::i18n::tr;
use crate::layout::LayoutScale;
use crate::modal::{modal_card_style, modal_shell};
use crate::theme_ext::ToIced;

/// A confirm dialog: `title` is the file name, `reason` explains why we ask.
/// `on_open` opens anyway; `on_cancel` (also the scrim dismiss) aborts.
pub fn open_confirm_dialog<'a, Message: Clone + 'a>(
    title: &str,
    reason: &str,
    on_open: Message,
    on_cancel: Message,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let heading = text(tr("Open this file?"))
        .size(layout.text_size_xl())
        .color(theme.text_primary.to_iced());

    let name = text(title.to_string())
        .size(layout.text_size_md())
        .color(theme.text_primary.to_iced());

    let why = text(reason.to_string())
        .size(layout.text_size_sm())
        .color(theme.text_secondary.to_iced());

    let cancel_btn = button(
        text(tr("Cancel"))
            .size(layout.text_size_sm())
            .color(theme.text_primary.to_iced()),
    )
    .padding(Padding::from([layout.padding_xs(), layout.padding_md()]))
    .on_press(on_cancel.clone());

    // Primary "Open anyway" — accent fill, like the other dialogs' confirm.
    let accent = theme.accent.to_iced();
    let fg_on = theme.text_primary.to_iced();
    let hover = theme.hover.to_iced();
    let border = theme.border.to_iced();
    let radius = layout.border_radius_sm();
    let open_btn = button(text(tr("Open anyway")).size(layout.text_size_sm()))
        .padding(Padding::from([layout.padding_xs(), layout.padding_md()]))
        .style(move |_t, status| {
            let bg = match status {
                button::Status::Hovered | button::Status::Pressed => hover,
                _ => accent,
            };
            button::Style {
                background: Some(iced::Background::Color(bg)),
                text_color: fg_on,
                border: iced::Border {
                    radius: radius.into(),
                    width: 0.0,
                    color: border,
                },
                ..Default::default()
            }
        })
        .on_press(on_open);

    let action_row = row![
        container(text("")).width(Length::Fill),
        cancel_btn,
        open_btn,
    ]
    .spacing(layout.padding_sm());

    let form = column![heading, name, why, action_row]
        .spacing(layout.padding_md())
        .padding(layout.padding_xl());

    let card = container(form)
        .width(Length::Fixed(440.0))
        .style(modal_card_style(theme, layout));

    modal_shell(card.into(), on_cancel, theme)
}
