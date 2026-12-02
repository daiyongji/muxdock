use iced::widget::{container, mouse_area, row, text, tooltip};
use iced::{Background, Border, Element, Length, Padding};
use muxdock_theme::ThemeTokens;

use crate::i18n::tr;
use crate::layout::{
    LayoutScale, SIDE_PANEL_CONTENT_MIN_WIDTH, SIDE_PANEL_DEFAULT_WIDTH, SIDE_PANEL_MAX_WIDTH,
    SIDE_PANEL_MIN_WIDTH, SIDE_PANEL_RESIZE_HIT_WIDTH,
};
use crate::style::workbench_chrome_style;
use crate::theme_ext::ToIced;

#[derive(Debug, Clone)]
pub struct SidePanelResizeActions<Message> {
    pub is_auto: bool,
    pub on_drag_start: Message,
    pub on_reset_auto: Message,
}

/// A side panel area: the activity bar, plus at most one content panel
/// (the VS Code sidebar). When `content` is `None` the sidebar is collapsed
/// and only the activity bar shows.
pub fn side_panel<'a, Message: Clone + 'a>(
    activity_bar: Element<'a, Message>,
    content: Option<Element<'a, Message>>,
    width: f32,
    resize: SidePanelResizeActions<Message>,
    theme: &'a ThemeTokens,
    layout_scale: LayoutScale,
) -> Element<'a, Message> {
    let Some(content) = content else {
        return row![activity_bar].height(Length::Fill).spacing(0).into();
    };

    let chrome = workbench_chrome_style(theme, layout_scale);
    let bg = chrome.background.to_iced();
    let border_color = chrome.separator.to_iced();
    let border_width = chrome.structural_border_width;
    let w = layout_scale
        .scale_side_panel_width(width.clamp(SIDE_PANEL_MIN_WIDTH, SIDE_PANEL_MAX_WIDTH));
    // Below the content floor, keep the floor layout and show only its left
    // part, so the start of each name stays readable (ADR-0215).
    let content = crate::narrow_clip::wrap(
        content,
        layout_scale.scale_side_panel_width(SIDE_PANEL_CONTENT_MIN_WIDTH),
    );

    let content_area = container(content)
        .width(Length::Fixed(w))
        .height(Length::Fill)
        .style(move |_t| iced::widget::container::Style {
            background: Some(iced::Background::Color(bg)),
            border: iced::Border {
                color: border_color,
                width: border_width,
                radius: 0.0.into(),
            },
            ..Default::default()
        });

    row![
        activity_bar,
        content_area,
        drag_handle(resize, theme, layout_scale)
    ]
    .height(Length::Fill)
    .spacing(0)
    .into()
}

fn drag_handle<'a, Message: Clone + 'a>(
    actions: SidePanelResizeActions<Message>,
    theme: &'a ThemeTokens,
    layout_scale: LayoutScale,
) -> Element<'a, Message> {
    // Match the surrounding workbench separator. The resize cursor + generous
    // hit area still identify this subtle hairline as draggable.
    let line = workbench_chrome_style(theme, layout_scale)
        .separator
        .to_iced();
    let line_w = layout_scale.border_thin();
    let hit_width = layout_scale.scale(SIDE_PANEL_RESIZE_HIT_WIDTH);
    let handle = mouse_area(
        container(
            container(iced::widget::text(""))
                .width(Length::Fixed(line_w))
                .height(Length::Fill)
                .style(move |_t| iced::widget::container::Style {
                    background: Some(iced::Background::Color(line)),
                    ..Default::default()
                }),
        )
        .width(Length::Fixed(hit_width))
        .height(Length::Fill)
        .center_x(Length::Fixed(hit_width)),
    )
    .interaction(iced::mouse::Interaction::ResizingHorizontally)
    .on_press(actions.on_drag_start)
    .on_double_click(actions.on_reset_auto);

    // Name the divider and call Auto what it is to the user, the default
    // width: "double-click for Auto" sent people double-clicking the panes.
    let hint = if actions.is_auto {
        "Sidebar width: default, follows the window · drag this divider to resize"
    } else {
        "Sidebar width: custom · double-click this divider to restore the default"
    };
    let bubble_bg = theme.bg_overlay.to_iced();
    let label_fg = theme.text_primary.to_iced();
    tooltip(
        handle,
        container(
            text(tr(hint))
                .size(layout_scale.text_size_sm())
                .color(label_fg),
        )
        .padding(Padding::from([
            layout_scale.padding_xs(),
            layout_scale.padding_sm(),
        ]))
        .style(move |_t| container::Style {
            background: Some(Background::Color(bubble_bg)),
            border: Border {
                radius: layout_scale.border_radius_sm().into(),
                ..Default::default()
            },
            ..Default::default()
        }),
        tooltip::Position::Right,
    )
    .into()
}

#[must_use]
pub fn clamp_panel_width(width: f32) -> f32 {
    width.clamp(SIDE_PANEL_MIN_WIDTH, SIDE_PANEL_MAX_WIDTH)
}

#[must_use]
pub const fn default_panel_width() -> f32 {
    SIDE_PANEL_DEFAULT_WIDTH
}
