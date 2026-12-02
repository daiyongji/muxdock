//! `pane_header` — one-line strip rendered above each terminal pane.

use iced::widget::{button, container, mouse_area, row, text};
use iced::{Element, Length, Padding};
use muxdock_theme::ThemeTokens;

use crate::layout::LayoutScale;
use crate::style::{danger_icon_button_style, truncate_start};
use crate::theme_ext::ToIced;

#[derive(Clone, Debug)]
pub struct PaneHeaderInfo {
    pub profile_name: String,
    pub cwd: String,
    pub focused: bool,
}

#[allow(clippy::needless_pass_by_value)]
pub fn pane_header<'a, Message>(
    info: PaneHeaderInfo,
    on_focus: Message,
    on_close: Message,
    theme: &'a ThemeTokens,
    layout_scale: LayoutScale,
) -> Element<'a, Message>
where
    Message: Clone + 'a,
{
    let focus_color = if info.focused {
        theme.accent.to_iced()
    } else {
        theme.border_subtle.to_iced()
    };

    let focus_bar = container(text(""))
        .width(Length::Fixed(layout_scale.pane_focus_border()))
        .height(Length::Fill)
        .style(move |_t| iced::widget::container::Style {
            background: Some(iced::Background::Color(focus_color)),
            ..Default::default()
        });

    let label = if info.cwd.is_empty() {
        info.profile_name.clone()
    } else {
        format!(
            "{} \u{00B7} {}",
            info.profile_name,
            truncate_start(&info.cwd, 32)
        )
    };
    let title_color = if info.focused {
        theme.text_primary.to_iced()
    } else {
        theme.text_secondary.to_iced()
    };
    let title = text(label)
        .size(layout_scale.text_size_lg())
        .color(title_color);

    let body = row![
        focus_bar,
        container(title)
            .padding(Padding {
                top: layout_scale.padding_sm(),
                right: layout_scale.padding_md(),
                bottom: layout_scale.padding_sm(),
                left: layout_scale.padding_md(),
            })
            .width(Length::Fill),
    ]
    .width(Length::Fill);

    let close_btn = button(
        text("\u{2715}")
            .size(layout_scale.text_size_xl())
            .color(theme.text_secondary.to_iced()),
    )
    .padding(Padding {
        top: layout_scale.padding_xs(),
        right: layout_scale.padding_md(),
        bottom: layout_scale.padding_xs(),
        left: layout_scale.padding_md(),
    })
    .style(danger_icon_button_style(theme, layout_scale))
    .on_press(on_close);

    let bg_colour = if info.focused {
        theme.bg_surface.to_iced()
    } else {
        theme.bg_elevated.to_iced()
    };

    let header_row = row![
        mouse_area(body).on_press(on_focus),
        container(close_btn).padding(Padding {
            top: layout_scale.padding_xs(),
            right: layout_scale.padding_sm(),
            bottom: layout_scale.padding_xs(),
            left: layout_scale.padding_sm(),
        }),
    ]
    .width(Length::Fill);

    container(header_row)
        .width(Length::Fill)
        .height(Length::Fixed(layout_scale.pane_header_height()))
        .style(move |_t| iced::widget::container::Style {
            background: Some(iced::Background::Color(bg_colour)),
            ..Default::default()
        })
        .into()
}
