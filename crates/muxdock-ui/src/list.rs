//! Shared list-surface primitives.
//!
//! A panel header with a title and trailing icon-button action slot, a
//! fixed-height list row, and empty / loading / error placeholder rows. Used
//! by Sessions, Agent Dock, and Providers so all three panels share one
//! interaction language.

use iced::widget::{button, column, container, row, text};
use iced::{Alignment, Background, Border, Color, Element, Length, Padding};
use muxdock_theme::ThemeTokens;

use crate::icons::Icon;
use crate::layout::LayoutScale;
use crate::style::{SemanticTone, danger_icon_button_style, icon_button_style, tone_color};
use crate::theme_ext::ToIced;

/// A panel header: title on the leading edge, optional trailing actions.
/// Actions are `(Icon, Message)` pairs rendered as square icon buttons.
#[must_use]
pub fn panel_header<'a, Message: Clone + 'a>(
    title: impl Into<String>,
    actions: Vec<(Icon, Message)>,
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let title_el = text(title.into())
        .size(layout.text_size_header())
        .color(theme.text_primary.to_iced());

    let mut bar = row![title_el]
        .align_y(Alignment::Center)
        .spacing(layout.padding_sm());
    let spacer: Element<'a, Message> = container(text("")).width(Length::Fill).into();
    bar = bar.push(spacer);

    for (icon, msg) in actions {
        let size = layout.icon_button_size();
        let btn = button(
            container(
                text(icon.glyph())
                    .size(layout.text_size_md())
                    .color(theme.text_muted.to_iced()),
            )
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .center_y(Length::Fill),
        )
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .padding(0)
        .style(icon_button_style(theme, false, layout))
        .on_press(msg);
        bar = bar.push(btn);
    }

    let bg = theme.bg_surface.to_iced();
    let border = theme.border_subtle.to_iced();
    let border_w = layout.border_thin();
    container(bar)
        .width(Length::Fill)
        .height(Length::Fixed(layout.panel_header_height()))
        .padding(Padding {
            top: 0.0,
            right: layout.padding_md(),
            bottom: 0.0,
            left: layout.padding_md(),
        })
        .style(move |_t| container::Style {
            background: Some(Background::Color(bg)),
            border: Border {
                color: border,
                width: border_w,
                radius: 0.0.into(),
            },
            ..Default::default()
        })
        .into()
}

/// A fixed-height clickable list row.
///
/// `selected` paints an accent rail and surface background; hovering
/// highlights. `leading` is an optional element (status dot, chevron,
/// icon); `content` fills the remaining width.
#[must_use]
pub fn list_row<'a, Message: Clone + 'a>(
    leading: Option<Element<'a, Message>>,
    content: Element<'a, Message>,
    trailing: Option<Element<'a, Message>>,
    selected: bool,
    on_press: Message,
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let accent = theme.accent.to_iced();
    // The rail width is fixed in both states so the row never reflows when
    // selection changes; only the fill color differs.
    let rail_color = if selected { accent } else { Color::TRANSPARENT };
    let rail = container(text(""))
        .width(Length::Fixed(layout.pane_focus_border()))
        .height(Length::Fill)
        .style(move |_t| container::Style {
            background: Some(Background::Color(rail_color)),
            ..Default::default()
        });

    let mut inner = row![rail]
        .align_y(Alignment::Center)
        .spacing(layout.padding_sm());
    if let Some(lead) = leading {
        inner = inner.push(lead);
    }
    inner = inner.push(container(content).width(Length::Fill));
    if let Some(tr) = trailing {
        inner = inner.push(tr);
    }

    let hover = theme.hover.to_iced();
    let surface = theme.bg_surface.to_iced();
    button(
        container(inner)
            .padding(Padding {
                top: 0.0,
                right: layout.padding_md(),
                bottom: 0.0,
                left: 0.0,
            })
            .height(Length::Fixed(layout.list_row_height()))
            .center_y(Length::Fixed(layout.list_row_height())),
    )
    .padding(0)
    .width(Length::Fill)
    .style(move |_t, status| {
        let bg = if selected {
            surface
        } else {
            match status {
                button::Status::Hovered | button::Status::Pressed => hover,
                _ => Color::TRANSPARENT,
            }
        };
        button::Style {
            background: Some(Background::Color(bg)),
            text_color: Color::WHITE,
            border: Border::default(),
            ..Default::default()
        }
    })
    .on_press(on_press)
    .into()
}

/// One-line placeholder for an empty panel: muted message + optional single
/// primary action label as a button.
#[must_use]
pub fn empty_state<'a, Message: Clone + 'a>(
    message: impl Into<String>,
    action: Option<(impl Into<String>, Message)>,
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let msg = text(message.into())
        .size(layout.text_size_sm())
        .color(theme.text_muted.to_iced());
    let mut col = column![msg].spacing(layout.padding_md());
    if let Some((label, msg)) = action {
        let accent = theme.accent.to_iced();
        let btn = button(text(label.into()).size(layout.text_size_sm()))
            .padding(Padding {
                top: layout.padding_xs(),
                right: layout.padding_md(),
                bottom: layout.padding_xs(),
                left: layout.padding_md(),
            })
            .style(move |_t, _s| button::Style {
                background: None,
                text_color: accent,
                border: Border::default(),
                ..Default::default()
            })
            .on_press(msg);
        col = col.push(btn);
    }
    container(col)
        .padding(layout.padding_xl())
        .width(Length::Fill)
        .center_x(Length::Fill)
        .into()
}

/// Muted single-line loading placeholder.
#[must_use]
pub fn loading_state<'a, Message: 'a>(
    message: impl Into<String>,
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    container(
        text(message.into())
            .size(layout.text_size_sm())
            .color(theme.text_muted.to_iced()),
    )
    .padding(layout.padding_xl())
    .width(Length::Fill)
    .center_x(Length::Fill)
    .into()
}

/// Error placeholder: error-toned message with optional retry action.
#[must_use]
pub fn error_state<'a, Message: Clone + 'a>(
    message: impl Into<String>,
    retry: Option<(impl Into<String>, Message)>,
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let err = tone_color(theme, SemanticTone::Error).to_iced();
    let msg = text(message.into()).size(layout.text_size_sm()).color(err);
    let mut col = column![msg].spacing(layout.padding_md());
    if let Some((label, msg)) = retry {
        let btn = button(text(label.into()).size(layout.text_size_sm()))
            .padding(Padding {
                top: layout.padding_xs(),
                right: layout.padding_md(),
                bottom: layout.padding_xs(),
                left: layout.padding_md(),
            })
            .style(danger_icon_button_style(theme, layout))
            .on_press(msg);
        col = col.push(btn);
    }
    container(col)
        .padding(layout.padding_xl())
        .width(Length::Fill)
        .center_x(Length::Fill)
        .into()
}
