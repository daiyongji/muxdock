use iced::widget::{Space, button, column, container, svg, text, tooltip};
use iced::{Color, Element, Length, Padding};
use muxdock_theme::ThemeTokens;

use crate::i18n::tr;
use crate::layout::LayoutScale;
use crate::style::workbench_chrome_style;
use crate::theme_ext::ToIced;

const GEAR_ICON: &[u8] = include_bytes!("../../../assets/icons/gear.svg");

const PROJECTS_ICON: &[u8] = br##"
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round">
  <path d="M6 4.5h8l4 4v11H6z"/>
  <path d="M14 4.5v4h4"/>
  <path d="M8.75 12h6.5"/>
  <path d="M8.75 15.25h5"/>
</svg>
"##;

const AGENT_ICON: &[u8] = br##"
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round">
  <path d="M12 5.25V3.5"/>
  <path d="M7.25 8.5h9.5A2.25 2.25 0 0 1 19 10.75v5A2.25 2.25 0 0 1 16.75 18h-9.5A2.25 2.25 0 0 1 5 15.75v-5A2.25 2.25 0 0 1 7.25 8.5z"/>
  <path d="M8.5 18v2"/>
  <path d="M15.5 18v2"/>
  <path d="M9.25 13h.01"/>
  <path d="M14.75 13h.01"/>
</svg>
"##;

const MANAGERS_ICON: &[u8] = br##"
<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="#000" stroke-width="1.7" stroke-linecap="round" stroke-linejoin="round">
  <rect x="8" y="3.5" width="8" height="5" rx="1.5"/>
  <path d="M12 8.5v4M5.5 16v-3.5h13V16"/>
  <rect x="2.5" y="16" width="6" height="4.5" rx="1.25"/>
  <rect x="15.5" y="16" width="6" height="4.5" rx="1.25"/>
</svg>
"##;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SideViewKind {
    Projects,
    AgentDock,
    Managers,
}

pub fn activity_bar<'a, Message: Clone + 'a>(
    projects_open: bool,
    agent_dock_open: bool,
    managers_open: bool,
    on_toggle: impl Fn(SideViewKind) -> Message + 'a,
    on_settings: Message,
    theme: &'a ThemeTokens,
    layout_scale: LayoutScale,
) -> Element<'a, Message> {
    let projects_btn = activity_button(
        SideViewKind::Projects,
        "Projects",
        projects_open,
        on_toggle(SideViewKind::Projects),
        theme,
        layout_scale,
    );
    let agent_dock_btn = activity_button(
        SideViewKind::AgentDock,
        "Agent Dock",
        agent_dock_open,
        on_toggle(SideViewKind::AgentDock),
        theme,
        layout_scale,
    );
    let managers_btn = activity_button(
        SideViewKind::Managers,
        "Orchestrators",
        managers_open,
        on_toggle(SideViewKind::Managers),
        theme,
        layout_scale,
    );
    let gear_btn = gear_button(on_settings, theme, layout_scale);

    let chrome = workbench_chrome_style(theme, layout_scale);
    let bg = chrome.background.to_iced();
    let border_color = chrome.separator.to_iced();
    let border_width = chrome.structural_border_width;

    container(
        column![
            agent_dock_btn,
            projects_btn,
            managers_btn,
            Space::new().height(Length::Fill),
            gear_btn
        ]
        .width(Length::Fill)
        .spacing(layout_scale.activity_button_gap())
        .padding(Padding {
            top: layout_scale.padding_md(),
            right: 0.0,
            bottom: layout_scale.padding_md(),
            left: 0.0,
        }),
    )
    .width(Length::Fixed(layout_scale.activity_bar_width()))
    .height(Length::Fill)
    .style(move |_t| iced::widget::container::Style {
        background: Some(iced::Background::Color(bg)),
        border: iced::Border {
            color: border_color,
            width: border_width,
            radius: 0.0.into(),
        },
        ..Default::default()
    })
    .into()
}

fn activity_button<'a, Message: Clone + 'a>(
    kind: SideViewKind,
    tip: &'static str,
    active: bool,
    on_press: Message,
    theme: &'a ThemeTokens,
    layout_scale: LayoutScale,
) -> Element<'a, Message> {
    let fg = if active {
        theme.text_primary.to_iced()
    } else {
        theme.text_muted.to_iced()
    };
    let icon_size = 24.0 * layout_scale.ui_scale;
    let icon = activity_icon(kind, fg, icon_size);

    let btn = button(
        container(icon)
            .width(Length::Fill)
            .height(Length::Fixed(layout_scale.activity_button_size()))
            .center_x(Length::Fill)
            .center_y(Length::Fixed(layout_scale.activity_button_size())),
    )
    .width(Length::Fill)
    .padding(0)
    .style(activity_button_style(theme, active, layout_scale))
    .on_press(on_press);

    let tooltip_background = theme.bg_overlay.to_iced();
    let tooltip_text = theme.text_primary.to_iced();
    tooltip(
        btn,
        container(
            text(tr(tip))
                .size(layout_scale.text_size_sm())
                .color(tooltip_text),
        )
        .padding(Padding::from([
            layout_scale.padding_xs(),
            layout_scale.padding_sm(),
        ]))
        .style(move |_t| container::Style {
            background: Some(iced::Background::Color(tooltip_background)),
            border: iced::Border {
                radius: layout_scale.border_radius_sm().into(),
                ..Default::default()
            },
            ..Default::default()
        }),
        tooltip::Position::Right,
    )
    .into()
}

/// A gear button pinned to the bottom of the activity bar that opens Settings.
/// Always rendered in the muted (inactive) style — it is not a panel toggle.
fn gear_button<'a, Message: Clone + 'a>(
    on_press: Message,
    theme: &'a ThemeTokens,
    layout_scale: LayoutScale,
) -> Element<'a, Message> {
    let fg = theme.text_muted.to_iced();
    let icon_size = 24.0 * layout_scale.ui_scale;
    let icon = gear_icon_element(fg, icon_size);

    let btn = button(
        container(icon)
            .width(Length::Fill)
            .height(Length::Fixed(layout_scale.activity_button_size()))
            .center_x(Length::Fill)
            .center_y(Length::Fixed(layout_scale.activity_button_size())),
    )
    .width(Length::Fill)
    .padding(0)
    .style(activity_button_style(theme, false, layout_scale))
    .on_press(on_press);

    let tooltip_background = theme.bg_overlay.to_iced();
    let tooltip_text = theme.text_primary.to_iced();
    tooltip(
        btn,
        container(
            text(tr("Settings"))
                .size(layout_scale.text_size_sm())
                .color(tooltip_text),
        )
        .padding(Padding::from([
            layout_scale.padding_xs(),
            layout_scale.padding_sm(),
        ]))
        .style(move |_t| container::Style {
            background: Some(iced::Background::Color(tooltip_background)),
            border: iced::Border {
                radius: layout_scale.border_radius_sm().into(),
                ..Default::default()
            },
            ..Default::default()
        }),
        tooltip::Position::Right,
    )
    .into()
}

fn gear_icon_element<'a, Message: 'a>(color: Color, size: f32) -> Element<'a, Message> {
    let handle = svg::Handle::from_memory(GEAR_ICON);
    svg(handle)
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .style(move |_theme, _status| svg::Style { color: Some(color) })
        .into()
}

fn activity_icon<'a, Message: 'a>(
    kind: SideViewKind,
    color: Color,
    size: f32,
) -> Element<'a, Message> {
    let handle = svg::Handle::from_memory(activity_icon_bytes(kind));
    svg(handle)
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .style(move |_theme, _status| svg::Style { color: Some(color) })
        .into()
}

#[must_use]
fn activity_icon_bytes(kind: SideViewKind) -> &'static [u8] {
    match kind {
        SideViewKind::Projects => PROJECTS_ICON,
        SideViewKind::AgentDock => AGENT_ICON,
        SideViewKind::Managers => MANAGERS_ICON,
    }
}

fn activity_button_style(
    theme: &ThemeTokens,
    active: bool,
    layout: LayoutScale,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + 'static {
    let fg = if active {
        theme.text_primary.to_iced()
    } else {
        theme.text_muted.to_iced()
    };
    let radius = layout.activity_button_radius();

    move |_t, _status| button::Style {
        background: None,
        text_color: fg,
        border: iced::Border {
            radius: radius.into(),
            ..Default::default()
        },
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_activity_icon_svg_parses() {
        for kind in [
            SideViewKind::Projects,
            SideViewKind::AgentDock,
            SideViewKind::Managers,
        ] {
            let opt = resvg::usvg::Options::default();
            let parsed = resvg::usvg::Tree::from_data(activity_icon_bytes(kind), &opt);
            assert!(
                parsed.is_ok(),
                "{kind:?} svg failed to parse: {:?}",
                parsed.err()
            );
        }
    }

    #[test]
    fn gear_icon_svg_parses() {
        let opt = resvg::usvg::Options::default();
        let parsed = resvg::usvg::Tree::from_data(GEAR_ICON, &opt);
        assert!(
            parsed.is_ok(),
            "gear svg failed to parse: {:?}",
            parsed.err()
        );
    }
}
