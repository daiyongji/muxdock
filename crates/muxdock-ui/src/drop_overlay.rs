//! `drop_overlay` — a single translucent landing region for a dragged view.
//!
//! Mirrors the engine's actual drop result (whole pane for a tab/center
//! merge, the exact 50% half for a split), so the highlight always
//! matches what release produces. Does not consume mouse events.

use iced::widget::{Space, column, container, row};
use iced::{Element, Length};
use muxdock_core::dock::Side;
use muxdock_theme::ThemeTokens;

use crate::style::with_alpha;
use crate::theme_ext::ToIced;

/// What the drop will produce on the target leaf.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum DropPreview {
    /// Merge into the leaf's tab group — the whole pane is the footprint.
    Whole,
    /// Split the leaf on `side` — the new pane takes that 50% half.
    Split(Side),
}

/// Paint the landing footprint for `preview` over a leaf body.
///
/// Exactly one region is ever drawn (the place the view lands); there are
/// no dim "available zone" cells, so nothing shows where the view would
/// *not* go. The split case relies on the engine always splitting 50/50
/// (`DockTree::split` halves the target's weight), which the two equal
/// `FillPortion(1)` slots reproduce pixel-for-pixel.
pub fn drop_overlay<'a, Message: 'a>(
    theme: &ThemeTokens,
    preview: DropPreview,
) -> Element<'a, Message> {
    let accent = theme.accent.to_iced();
    let fill = with_alpha(theme.accent, 0.20).to_iced();

    // A solid accent-bordered, translucent-filled box.
    let landing = move || -> Element<'a, Message> {
        container(Space::new().width(Length::Fill).height(Length::Fill))
            .width(Length::Fill)
            .height(Length::Fill)
            .style(move |_t| iced::widget::container::Style {
                background: Some(iced::Background::Color(fill)),
                border: iced::Border {
                    color: accent,
                    width: 1.0,
                    radius: 0.0.into(),
                },
                ..Default::default()
            })
            .into()
    };
    let gap =
        || -> Element<'a, Message> { Space::new().width(Length::Fill).height(Length::Fill).into() };

    match preview {
        DropPreview::Whole => landing(),
        DropPreview::Split(Side::Left) => row![
            container(landing())
                .width(Length::FillPortion(1))
                .height(Length::Fill),
            container(gap())
                .width(Length::FillPortion(1))
                .height(Length::Fill),
        ]
        .width(Length::Fill)
        .height(Length::Fill)
        .into(),
        DropPreview::Split(Side::Right) => row![
            container(gap())
                .width(Length::FillPortion(1))
                .height(Length::Fill),
            container(landing())
                .width(Length::FillPortion(1))
                .height(Length::Fill),
        ]
        .width(Length::Fill)
        .height(Length::Fill)
        .into(),
        DropPreview::Split(Side::Top) => column![
            container(landing())
                .width(Length::Fill)
                .height(Length::FillPortion(1)),
            container(gap())
                .width(Length::Fill)
                .height(Length::FillPortion(1)),
        ]
        .width(Length::Fill)
        .height(Length::Fill)
        .into(),
        DropPreview::Split(Side::Bottom) => column![
            container(gap())
                .width(Length::Fill)
                .height(Length::FillPortion(1)),
            container(landing())
                .width(Length::Fill)
                .height(Length::FillPortion(1)),
        ]
        .width(Length::Fill)
        .height(Length::Fill)
        .into(),
    }
}
