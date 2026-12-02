//! Shared sidebar panel chrome.
//!
//! A header row (title + right-aligned actions) above a fill body. Used by
//! Projects / Agent Dock / Providers so the single VS Code-style sidebar looks
//! consistent regardless of which panel is active.

use iced::widget::{column, container, row, text};
use iced::{Alignment, Element, Length, Padding};
use muxdock_theme::ThemeTokens;

use crate::i18n::tr;
use crate::layout::LayoutScale;
use crate::style::workbench_chrome_style;
use crate::theme_ext::ToIced;

/// Wrap `body` under a header showing `title` on the left and `actions` on
/// the right. `actions` is any pre-built element (button row, or empty).
pub fn panel_chrome<'a, Message: 'a>(
    title: &'static str,
    actions: Element<'a, Message>,
    body: Element<'a, Message>,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let title_el = text(tr(title))
        .size(layout.sidebar_section_header_size())
        .color(theme.text_primary.to_iced());

    let spacer: Element<'a, Message> = container(text("")).width(Length::Fill).into();

    let chrome = workbench_chrome_style(theme, layout);
    let bg = chrome.background.to_iced();
    let border_color = chrome.separator.to_iced();

    let header = container(
        row![title_el, spacer, actions]
            .spacing(layout.padding_sm())
            .align_y(Alignment::Center)
            .padding(Padding {
                top: layout.padding_md(),
                right: layout.padding_md(),
                bottom: layout.padding_md(),
                left: layout.padding_md(),
            }),
    )
    .width(Length::Fill)
    .style(move |_t| container::Style {
        background: Some(iced::Background::Color(bg)),
        border: iced::Border {
            color: border_color,
            width: 0.0,
            radius: 0.0.into(),
        },
        ..Default::default()
    });

    let hairline = iced::widget::container(iced::widget::text(""))
        .width(Length::Fill)
        .height(Length::Fixed(layout.border_thin()))
        .style(move |_t| container::Style {
            background: Some(iced::Background::Color(border_color)),
            ..Default::default()
        });

    column![header, hairline, body]
        .spacing(0)
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_chrome_builds_for_each_panel_title() {
        // Headless construction smoke test: the element tree builds without
        // panic for representative titles. (Layout/paint needs a GPU; not here.)
        let theme = muxdock_theme::dark_plus();
        let layout = LayoutScale::identity();
        for title in ["Projects", "Agents", "Providers"] {
            let actions: Element<'_, ()> = container(text("")).into();
            let body: Element<'_, ()> = container(text("")).into();
            let _ = panel_chrome(title, actions, body, &theme, layout);
        }
    }
}
