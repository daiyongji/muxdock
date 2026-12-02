use iced::widget::{button, column, container, row, scrollable, text};
use iced::{Color, Element, Length, Padding};
use muxdock_theme::ThemeTokens;

use crate::i18n::tr;
use crate::layout::LayoutScale;
use crate::theme_ext::ToIced;

#[derive(Clone, Debug)]
pub struct ProfileEntry {
    pub id: String,
    pub name: String,
    pub icon: String,
    pub color: String,
}

#[allow(clippy::needless_pass_by_value)]
pub fn sidebar<'a, Message, F>(
    profiles: Vec<ProfileEntry>,
    visible: bool,
    on_launch: F,
    theme: &'a ThemeTokens,
    layout_scale: LayoutScale,
) -> Element<'a, Message>
where
    Message: Clone + 'a,
    F: Fn(String) -> Message + 'a,
{
    if !visible {
        return container(text("")).width(Length::Fixed(0.0)).into();
    }

    let mut col = column![sidebar_header(theme, layout_scale)]
        .spacing(2)
        .padding(layout_scale.padding_sm());
    for entry in profiles {
        col = col.push(profile_row(entry, &on_launch, theme, layout_scale));
    }

    let bg = theme.bg_surface.to_iced();
    let border_color = theme.border_subtle.to_iced();

    container(scrollable(col).height(Length::Fill))
        .width(Length::Fixed(layout_scale.side_panel_default_width()))
        .height(Length::Fill)
        .style(move |_t| iced::widget::container::Style {
            background: Some(iced::Background::Color(bg)),
            border: iced::Border {
                color: border_color,
                width: layout_scale.border_thin(),
                radius: 0.0.into(),
            },
            ..Default::default()
        })
        .into()
}

fn sidebar_header<'a, Message: 'a>(
    theme: &ThemeTokens,
    layout_scale: LayoutScale,
) -> Element<'a, Message> {
    let color = theme.text_muted.to_iced();
    container(
        text(tr("Profiles"))
            .size(layout_scale.sidebar_section_header_size())
            .color(color),
    )
    .padding(Padding {
        top: layout_scale.padding_sm(),
        right: layout_scale.padding_md(),
        bottom: layout_scale.padding_sm(),
        left: layout_scale.padding_md(),
    })
    .into()
}

#[allow(clippy::needless_pass_by_value)]
fn profile_row<'a, Message, F>(
    entry: ProfileEntry,
    on_launch: &F,
    theme: &'a ThemeTokens,
    layout_scale: LayoutScale,
) -> Element<'a, Message>
where
    Message: Clone + 'a,
    F: Fn(String) -> Message,
{
    let dot_colour = parse_hex_color(&entry.color).unwrap_or_else(|| theme.text_muted.to_iced());

    let icon: Element<'a, Message> = if entry.icon.is_empty() {
        container(text(""))
            .width(Length::Fixed(10.0))
            .height(Length::Fixed(10.0))
            .style(move |_t| iced::widget::container::Style {
                background: Some(iced::Background::Color(dot_colour)),
                border: iced::Border {
                    radius: 5.0.into(),
                    ..Default::default()
                },
                ..Default::default()
            })
            .into()
    } else {
        text(entry.icon.clone())
            .size(layout_scale.text_size_xl())
            .into()
    };

    let text_color = theme.text_primary.to_iced();
    let hover_bg = theme.hover.to_iced();
    let pressed_bg = theme.pressed.to_iced();

    let row_body = row![
        container(icon).padding(Padding {
            top: layout_scale.padding_sm(),
            right: 0.0,
            bottom: 0.0,
            left: layout_scale.padding_sm(),
        }),
        container(
            text(entry.name.clone())
                .size(layout_scale.text_size_xl())
                .color(text_color)
        )
        .padding(Padding {
            top: layout_scale.padding_xs(),
            right: layout_scale.padding_sm(),
            bottom: layout_scale.padding_xs(),
            left: layout_scale.padding_md(),
        })
        .width(Length::Fill),
    ]
    .width(Length::Fill);

    let id = entry.id;
    button(row_body)
        .padding(Padding {
            top: layout_scale.padding_xs(),
            right: layout_scale.padding_sm(),
            bottom: layout_scale.padding_xs(),
            left: layout_scale.padding_sm(),
        })
        .width(Length::Fill)
        .style(move |_t, status| {
            let bg = match status {
                button::Status::Hovered => Some(iced::Background::Color(hover_bg)),
                button::Status::Pressed => Some(iced::Background::Color(pressed_bg)),
                _ => None,
            };
            button::Style {
                background: bg,
                text_color,
                border: iced::Border {
                    radius: layout_scale.border_radius_sm().into(),
                    ..Default::default()
                },
                ..Default::default()
            }
        })
        .on_press(on_launch(id))
        .into()
}

fn parse_hex_color(hex: &str) -> Option<Color> {
    let s = hex.strip_prefix('#')?;
    if s.len() != 6 {
        return None;
    }
    let r = u8::from_str_radix(&s[0..2], 16).ok()?;
    let g = u8::from_str_radix(&s[2..4], 16).ok()?;
    let b = u8::from_str_radix(&s[4..6], 16).ok()?;
    Some(Color::from_rgb(
        f32::from(r) / 255.0,
        f32::from(g) / 255.0,
        f32::from(b) / 255.0,
    ))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn parse_hex_basic() {
        let c = parse_hex_color("#FF8000").unwrap();
        assert!((c.r - 1.0).abs() < 1e-3);
        assert!((c.g - 0.502).abs() < 1e-2);
        assert!((c.b - 0.0).abs() < 1e-3);
    }

    #[test]
    fn parse_hex_lowercase_works() {
        assert!(parse_hex_color("#abcdef").is_some());
    }

    #[test]
    fn parse_hex_rejects_garbage() {
        assert!(parse_hex_color("").is_none());
        assert!(parse_hex_color("not-hex").is_none());
        assert!(parse_hex_color("#12345").is_none());
        assert!(parse_hex_color("#1234567").is_none());
    }
}
