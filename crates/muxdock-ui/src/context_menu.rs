//! A small overlay menu shown on right-click inside a terminal pane or transient
//! search result list.

use iced::widget::{Space, button, column, container, row, rule, text};
use iced::{Alignment, Element, Length, Padding, Size};

use muxdock_theme::ThemeTokens;

use crate::layout::LayoutScale;
use crate::theme_ext::ToIced;

#[derive(Clone, Debug)]
pub struct ContextMenuItem<Message> {
    pub label: String,
    pub shortcut: Option<String>,
    pub enabled: bool,
    pub on_activate: Message,
    pub separator_after: bool,
}

const ITEM_HEIGHT: f32 = 28.0;
const CHILD_SPACING: f32 = 2.0;
const SEPARATOR_HEIGHT: f32 = 1.0;

fn count_to_f32(count: usize) -> f32 {
    u16::try_from(count).map_or_else(|_| f32::from(u16::MAX), f32::from)
}

#[must_use]
pub fn context_menu_size(item_count: usize, separator_count: usize, layout: LayoutScale) -> Size {
    let child_count = item_count.saturating_add(separator_count);
    let spacing_count = child_count.saturating_sub(1);
    Size::new(
        layout.context_menu_width() + layout.padding_sm() * 2.0,
        layout.padding_sm() * 2.0
            + count_to_f32(item_count) * layout.scale(ITEM_HEIGHT)
            + count_to_f32(separator_count) * SEPARATOR_HEIGHT
            + count_to_f32(spacing_count) * layout.scale(CHILD_SPACING),
    )
}

#[must_use]
pub fn context_menu<'a, Message: 'a + Clone>(
    items: Vec<ContextMenuItem<Message>>,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let mut col = column![]
        .spacing(2)
        .width(Length::Fixed(layout.context_menu_width()));
    let item_count = items.len();
    for (i, item) in items.into_iter().enumerate() {
        let ContextMenuItem {
            label,
            shortcut,
            enabled,
            on_activate,
            separator_after,
        } = item;
        let fg = if enabled {
            theme.text_primary.to_iced()
        } else {
            theme.text_disabled.to_iced()
        };
        let shortcut_fg = if enabled {
            theme.text_secondary.to_iced()
        } else {
            theme.text_disabled.to_iced()
        };
        let mut content = row![
            text(label).size(layout.text_size_xl()).color(fg),
            Space::new().width(Length::Fill),
        ]
        .spacing(layout.padding_lg())
        .align_y(Alignment::Center)
        .width(Length::Fill);
        if let Some(shortcut) = shortcut {
            content = content.push(
                text(shortcut)
                    .size(layout.text_size_md())
                    .color(shortcut_fg),
            );
        }
        let btn = if enabled {
            button(content).on_press(on_activate)
        } else {
            button(content)
        }
        .width(Length::Fill)
        .height(Length::Fixed(layout.scale(ITEM_HEIGHT)))
        .padding(Padding::from([layout.padding_sm(), layout.padding_md()]))
        .style({
            let bg = theme.bg_elevated.to_iced();
            let hover = theme.hover.to_iced();
            move |_t, status| iced::widget::button::Style {
                background: Some(iced::Background::Color(match status {
                    iced::widget::button::Status::Hovered => hover,
                    _ => bg,
                })),
                text_color: fg,
                border: iced::Border {
                    radius: 0.0.into(),
                    width: 0.0,
                    color: iced::Color::TRANSPARENT,
                },
                ..Default::default()
            }
        });
        col = col.push(btn);
        if separator_after && i + 1 < item_count {
            let border_color = theme.border.to_iced();
            col = col.push(
                rule::horizontal(1).style(move |_t| iced::widget::rule::Style {
                    color: border_color,
                    radius: 0.0.into(),
                    fill_mode: iced::widget::rule::FillMode::Full,
                    snap: false,
                }),
            );
        }
    }
    container(col)
        .padding(Padding::from(layout.padding_sm()))
        .width(Length::Shrink)
        .style(move |_t| iced::widget::container::Style {
            background: Some(iced::Background::Color(theme.bg_elevated.to_iced())),
            border: iced::Border {
                radius: layout.border_radius_sm().into(),
                width: 1.0,
                color: theme.border.to_iced(),
            },
            ..Default::default()
        })
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_menu_size_accounts_for_padding_rows_separators_and_spacing() {
        let size = context_menu_size(3, 1, LayoutScale::identity());

        assert!((size.width - 228.0).abs() < f32::EPSILON);
        assert!((size.height - 99.0).abs() < f32::EPSILON);
    }
}
