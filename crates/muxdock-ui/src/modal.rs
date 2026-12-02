//! Shared modal chrome: a dismissable scrim plus a centered card.
//!
//! `modal_shell` stacks a translucent full-screen scrim (dismiss-on-click)
//! under a centered card; `modal_card_style` is the shared card container
//! style so dialogs and the shutdown overlay frame their content identically.

use iced::widget::{container, mouse_area};
use iced::{Background, Border, Element, Length, Padding};
use muxdock_theme::ThemeTokens;

use crate::layout::LayoutScale;
use crate::style::with_alpha;
use crate::theme_ext::ToIced;

/// Translucent scrim alpha for modal backdrops.
const SCRIM_ALPHA: f32 = 0.72;

/// The shared card container style: surface background, theme border, the
/// standard modal corner radius.
pub fn modal_card_style(
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> impl Fn(&iced::Theme) -> container::Style + 'static {
    let bg = theme.bg_surface.to_iced();
    let border = theme.border.to_iced();
    let width = layout.border_thin();
    let radius = layout.modal_radius();
    move |_t| container::Style {
        background: Some(Background::Color(bg)),
        border: Border {
            color: border,
            width,
            radius: radius.into(),
        },
        ..Default::default()
    }
}

/// Stack `card` over a dismissable scrim. Clicking the scrim (outside the
/// card) fires `on_dismiss`; clicks on the card — including its blank areas —
/// do not.
///
/// The card is wrapped in [`iced::widget::opaque`] so it *captures* mouse
/// presses over its whole bounds. Without it, a plain `container` returns
/// `event::Status::Ignored` for a press on blank card space, and in a `stack!`
/// that uncaptured press propagates down to the scrim's `mouse_area` below,
/// firing `on_dismiss` — i.e. clicking anywhere on the card except an
/// interactive widget would close the dialog. Z-order alone does not block
/// propagation in iced; only capturing does.
pub fn modal_shell<'a, Message: Clone + 'a>(
    card: Element<'a, Message>,
    on_dismiss: Message,
    theme: &ThemeTokens,
) -> Element<'a, Message> {
    modal_shell_with_padding(card, on_dismiss, theme, Padding::ZERO)
}

/// Constrain a centered card to the inset viewport while keeping the scrim full-screen.
pub fn modal_shell_with_padding<'a, Message: Clone + 'a>(
    card: Element<'a, Message>,
    on_dismiss: Message,
    theme: &ThemeTokens,
    padding: Padding,
) -> Element<'a, Message> {
    let scrim_bg = with_alpha(theme.bg_overlay, SCRIM_ALPHA).to_iced();
    let scrim = mouse_area(
        container(iced::widget::Space::new())
            .width(Length::Fill)
            .height(Length::Fill)
            .style(move |_t| container::Style {
                background: Some(Background::Color(scrim_bg)),
                ..Default::default()
            }),
    )
    .on_press(on_dismiss);

    let centered = container(iced::widget::opaque(card))
        .padding(padding)
        .width(Length::Fill)
        .height(Length::Fill)
        .center_x(Length::Fill)
        .center_y(Length::Fill);

    iced::widget::stack![scrim, centered].into()
}
