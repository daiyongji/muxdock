//! Small status/label primitives.
//!
//! A filled or hollow status dot, a pill badge, and a provider/model chip.
//! Colors come from [`crate::style`] tone mapping so every surface agrees.

use iced::widget::{container, text};
use iced::{Background, Border, Element, Length, Padding};
use muxdock_theme::ThemeTokens;

use crate::layout::LayoutScale;
use crate::style::{SemanticTone, tone_color, with_alpha};
use crate::theme_ext::ToIced;

/// A small circular status indicator. `filled` paints solid; otherwise a
/// ring (transparent center with a tone-colored border).
#[must_use]
pub fn status_dot<'a, Message: 'a>(
    tone: SemanticTone,
    filled: bool,
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let color = tone_color(theme, tone).to_iced();
    let size = layout.status_dot_size();
    let (bg, border_w) = if filled {
        (Some(Background::Color(color)), 0.0)
    } else {
        (None, layout.border_thin())
    };
    container(text(""))
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .style(move |_t| container::Style {
            background: bg,
            border: Border {
                color,
                width: border_w,
                radius: (size / 2.0).into(),
            },
            ..Default::default()
        })
        .into()
}

/// A pill badge with a tone-tinted translucent background and tone text.
#[must_use]
pub fn badge<'a, Message: 'a>(
    label: impl Into<String>,
    tone: SemanticTone,
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let color = tone_color(theme, tone);
    let bg = with_alpha(color, 0.18).to_iced();
    let fg = color.to_iced();
    let radius = layout.badge_radius();
    let pad = layout.badge_padding_h();
    container(text(label.into()).size(layout.text_size_xs()).color(fg))
        .padding(Padding {
            top: 0.0,
            right: pad,
            bottom: 0.0,
            left: pad,
        })
        .height(Length::Fixed(layout.badge_height()))
        .center_y(Length::Fixed(layout.badge_height()))
        .style(move |_t| container::Style {
            background: Some(Background::Color(bg)),
            border: Border {
                radius: radius.into(),
                ..Default::default()
            },
            ..Default::default()
        })
        .into()
}

/// A neutral chip for provider/model labels: elevated background, muted
/// border, secondary text.
#[must_use]
pub fn chip<'a, Message: 'a>(
    label: impl Into<String>,
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let bg = theme.bg_elevated.to_iced();
    let border = theme.border_subtle.to_iced();
    let fg = theme.text_secondary.to_iced();
    let radius = layout.badge_radius();
    let pad = layout.badge_padding_h();
    let border_w = layout.border_thin();
    container(text(label.into()).size(layout.text_size_xs()).color(fg))
        .padding(Padding {
            top: 0.0,
            right: pad,
            bottom: 0.0,
            left: pad,
        })
        .height(Length::Fixed(layout.badge_height()))
        .center_y(Length::Fixed(layout.badge_height()))
        .style(move |_t| container::Style {
            background: Some(Background::Color(bg)),
            border: Border {
                color: border,
                width: border_w,
                radius: radius.into(),
            },
            ..Default::default()
        })
        .into()
}
