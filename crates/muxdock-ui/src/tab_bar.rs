//! `tab_bar` — horizontal tab strip rendered above each pane group.

use iced::widget::{button, container, mouse_area, row, scrollable, text, tooltip};
use iced::{Alignment, Color, Element, Length, Padding};
use muxdock_theme::ThemeTokens;

use crate::badges::status_dot;
use crate::sparkle::running_sparkle;
use crate::style::{SemanticTone, danger_icon_button_style, truncate_end, workbench_chrome_style};
use crate::theme_ext::ToIced;
use crate::tool_icon::tool_icon;
use muxdock_core::tool::ToolKind;

pub use crate::tab_scroll::TabBarViewportHandle;

/// Tab label is capped to this many characters before rendering. The
/// width estimate ([`estimated_tab_edges`]) applies the same cap so the
/// drag insertion index lines up with what the user sees. A capped label
/// shows in full on hover. 24 fits a session name plus a short status
/// such as `[共享·控制]`; the strip scrolls when tabs overflow.
const TAB_LABEL_CAP: usize = 24;

/// Average glyph advance as a fraction of font size for the proportional
/// UI font. The UI uses iced's default (proportional) font, so exact tab
/// widths aren't derivable from a fixed cell size; this approximates them
/// well enough to pick an insertion slot. The marker itself is spliced
/// into the real tab row, so its drawn position is exact regardless.
const CHAR_ADVANCE_FACTOR: f32 = 0.55;

#[derive(Clone, Debug)]
pub struct TabInfo {
    pub label: String,
    pub active: bool,
    pub index: usize,
    /// Tool identity → leading icon. `None` for non-session panel tabs
    /// (Sessions / Agents / Providers), which show no icon.
    pub tool: Option<ToolKind>,
    /// Agent-status tone. Tints the icon; `None` = plain shell (neutral).
    pub status: Option<SemanticTone>,
}

/// Estimated cumulative right edge of each tab, in order.
///
/// Edges are px relative to the strip's left edge. Feeds
/// `muxdock_core::dock::hit_test_within_leaf` so a drag-to-merge picks the
/// tab slot under the cursor. Estimate only — see [`CHAR_ADVANCE_FACTOR`].
#[must_use]
#[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
pub fn estimated_tab_edges(tabs: &[TabInfo], layout: crate::layout::LayoutScale) -> Vec<i32> {
    let gap = layout.tab_gap();
    let pad_h = layout.tab_padding_h();
    let close_pad = layout.tab_close_padding();
    let mut edges = Vec::with_capacity(tabs.len());
    let mut acc = 0.0f32;
    for (i, tab) in tabs.iter().enumerate() {
        if i > 0 {
            acc += gap;
        }
        let mut w = 0.0f32;
        // Session tabs have a leading tool icon (tab_icon_size square).
        // Panel tabs have none.
        if tab.tool.is_some() {
            w += pad_h + layout.tab_icon_size();
        }
        // Agent tabs add a small status dot after the icon.
        if tab.status.is_some() {
            w += pad_h + layout.status_dot_size();
        }
        let label_chars = truncate_end(&tab.label, TAB_LABEL_CAP).chars().count() as f32;
        w += pad_h + label_chars * layout.text_size_md() * CHAR_ADVANCE_FACTOR + pad_h;
        // Close button: symmetric padding around the ✕ glyph.
        w += close_pad + layout.text_size_sm() * CHAR_ADVANCE_FACTOR + close_pad;
        acc += w;
        edges.push(acc.round() as i32);
    }
    edges
}

/// A thin vertical accent bar marking a drag insertion slot in the strip.
fn insert_marker_bar<'a, Message: 'a>(
    theme: &ThemeTokens,
    layout_scale: crate::layout::LayoutScale,
) -> Element<'a, Message> {
    let accent = theme.accent.to_iced();
    container(text(""))
        .width(Length::Fixed(2.0 * layout_scale.ui_scale))
        .height(Length::Fill)
        .style(move |_t| iced::widget::container::Style {
            background: Some(iced::Background::Color(accent)),
            ..Default::default()
        })
        .into()
}

#[allow(
    clippy::needless_pass_by_value,
    clippy::too_many_lines,
    clippy::too_many_arguments
)]
pub fn tab_bar<'a, Message>(
    tabs: Vec<TabInfo>,
    insert_marker: Option<usize>,
    group_focused: bool,
    viewport: Option<TabBarViewportHandle>,
    on_press: impl Fn(usize) -> Message + 'a,
    on_close: impl Fn(usize) -> Message + 'a,
    theme: &'a ThemeTokens,
    layout_scale: crate::layout::LayoutScale,
    anim_frame: u32,
) -> Element<'a, Message>
where
    Message: Clone + 'a,
{
    let active = tabs.iter().position(|tab| tab.active);
    let tab_children = (0..tabs.len())
        .map(|index| index + usize::from(insert_marker.is_some_and(|marker| marker <= index)))
        .collect();
    let mut items: Vec<Element<'a, Message>> = Vec::with_capacity(tabs.len());
    let chrome = workbench_chrome_style(theme, layout_scale);
    for tab in &tabs {
        let idx = tab.index;
        let is_active = tab.active;
        // Light themes connect the white active tab to the white terminal over
        // a gray strip; dark themes retain the established raised surface.
        let bg = if is_active {
            chrome.active_tab_background.to_iced()
        } else {
            Color::TRANSPARENT
        };
        let fg = if is_active {
            theme.text_primary.to_iced()
        } else {
            theme.text_muted.to_iced()
        };
        let accent = theme.accent.to_iced();

        let label = text(truncate_end(&tab.label, TAB_LABEL_CAP))
            .size(layout_scale.text_size_md())
            .color(fg);
        let close_btn = button(
            text("\u{2715}")
                .size(layout_scale.text_size_sm())
                .color(theme.text_muted.to_iced()),
        )
        .padding(Padding {
            top: 0.0,
            right: layout_scale.tab_close_padding(),
            bottom: 0.0,
            left: layout_scale.tab_close_padding(),
        })
        .style(danger_icon_button_style(theme, layout_scale))
        .on_press(on_close(idx));

        // The tool icon renders in its own colours (None) so official brand
        // logos are not recoloured. Until the bundled assets are the real
        // colour logos they are monochrome, so tint them with the tab
        // foreground for now: `Some(fg)`. Live status is shown by a separate
        // dot, not by tinting the icon.
        let mut tab_body = row![].align_y(Alignment::Center);
        if let Some(tool) = tab.tool {
            tab_body = tab_body.push(
                container(tool_icon(tool, Some(fg), layout_scale.tab_icon_size())).padding(
                    Padding {
                        top: 0.0,
                        right: 0.0,
                        bottom: 0.0,
                        left: layout_scale.tab_padding_h(),
                    },
                ),
            );
        }
        if let Some(tone) = tab.status {
            // A running session gets the animated sparkle; every other state
            // keeps the static dot. Same `status_dot_size()` footprint, so the
            // `estimated_tab_edges` width math is unchanged.
            let indicator: Element<'a, Message> = if tone == SemanticTone::Running {
                running_sparkle(anim_frame, tone, theme, layout_scale)
            } else {
                status_dot(tone, true, theme, layout_scale)
            };
            tab_body = tab_body.push(container(indicator).padding(Padding {
                top: 0.0,
                right: 0.0,
                bottom: 0.0,
                left: layout_scale.tab_padding_h(),
            }));
        }
        let label = container(label).padding(Padding {
            top: layout_scale.tab_padding_v(),
            right: layout_scale.tab_padding_h(),
            bottom: layout_scale.tab_padding_v(),
            left: layout_scale.tab_padding_h(),
        });
        // A cut-off label (a long session name or status) reads in full on hover.
        if tab.label.chars().count() > TAB_LABEL_CAP {
            let tooltip_background = theme.bg_overlay.to_iced();
            let tooltip_text = theme.text_primary.to_iced();
            tab_body = tab_body.push(tooltip(
                label,
                container(
                    text(tab.label.clone())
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
                tooltip::Position::Bottom,
            ));
        } else {
            tab_body = tab_body.push(label);
        }
        tab_body = tab_body.push(close_btn);

        // Square, borderless body — the active background alone separates it.
        // Fills the strip height and centers its content so the icon + label
        // sit on the vertical midline (and the active bg spans the full strip,
        // VSCode-style) rather than hugging the top edge.
        let body = container(mouse_area(tab_body).on_press(on_press(idx)))
            .height(Length::Fill)
            .align_y(iced::alignment::Vertical::Center)
            .style(move |_t| iced::widget::container::Style {
                background: Some(iced::Background::Color(bg)),
                ..Default::default()
            });

        // Top accent line: a thin bar pinned to the top edge, colored only on
        // the active tab *of the focused group*. In a split, every group keeps
        // its active tab connected to content (`bg_base`), but only the focused
        // group lights the accent — so just one tab reads as "selected"
        // workbench-wide (VSCode-style).
        let accent_color = if is_active && group_focused {
            accent
        } else {
            Color::TRANSPARENT
        };
        let accent_h = layout_scale.tab_accent_border();
        let top_accent = container(
            container(text(""))
                .width(Length::Fill)
                .height(Length::Fixed(accent_h))
                .style(move |_t| iced::widget::container::Style {
                    background: Some(iced::Background::Color(accent_color)),
                    ..Default::default()
                }),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .align_y(iced::alignment::Vertical::Top);

        let tab_container = iced::widget::stack![body, top_accent];
        items.push(tab_container.into());
    }

    // Drag insertion marker: a thin accent bar spliced into the row at the
    // target slot. Because it's a real row child, iced lays it out between
    // the actual tabs, so its drawn x is exact even though the slot index
    // was chosen from an estimate.
    if let Some(m) = insert_marker {
        items.insert(m.min(items.len()), insert_marker_bar(theme, layout_scale));
    }

    let tabs_row = iced::widget::Row::with_children(items).spacing(layout_scale.tab_gap());
    let bar_bg = chrome.background.to_iced();
    let border_color = chrome.separator.to_iced();

    let scrollbar_size = 6.0 * layout_scale.ui_scale;
    let tabs_scroll = scrollable(tabs_row)
        .width(Length::Fill)
        .height(Length::Fill)
        .direction(scrollable::Direction::Horizontal(
            scrollable::Scrollbar::new()
                .width(scrollbar_size)
                .scroller_width(scrollbar_size)
                .spacing(1.0 * layout_scale.ui_scale),
        ))
        .style(move |iced_theme, status| {
            let mut style = scrollable::default(iced_theme, status);
            style.horizontal_rail.background = Some(border_color.into());
            style.horizontal_rail.scroller.background = theme.text_muted.to_iced().into();
            style
        });
    container(Element::new(crate::tab_scroll::TabScroll {
        content: tabs_scroll.into(),
        active,
        tab_children,
        viewport,
    }))
    .width(Length::Fill)
    .height(Length::Fixed(layout_scale.tab_bar_height()))
    .style(move |_t| iced::widget::container::Style {
        background: Some(iced::Background::Color(bar_bg)),
        border: iced::Border {
            color: border_color,
            width: layout_scale.border_thin(),
            radius: 0.0.into(),
        },
        ..Default::default()
    })
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tabinfo_carries_optional_status() {
        let t = TabInfo {
            label: "x".into(),
            active: true,
            index: 0,
            tool: Some(ToolKind::Shell),
            status: Some(SemanticTone::Running),
        };
        assert_eq!(t.status, Some(SemanticTone::Running));
    }

    fn ti(label: &str, status: Option<SemanticTone>) -> TabInfo {
        TabInfo {
            label: label.into(),
            active: false,
            index: 0,
            tool: Some(ToolKind::Shell),
            status,
        }
    }

    #[test]
    fn estimated_edges_match_count_and_increase() {
        let ls = crate::layout::LayoutScale::identity();
        let tabs = [ti("alpha", None), ti("beta", Some(SemanticTone::Running))];
        let edges = estimated_tab_edges(&tabs, ls);
        assert_eq!(edges.len(), 2);
        assert!(edges[0] > 0, "first edge past the left margin");
        assert!(edges[1] > edges[0], "edges are cumulative, strictly rising");
    }

    #[test]
    fn estimated_edges_empty_is_empty() {
        let ls = crate::layout::LayoutScale::identity();
        assert!(estimated_tab_edges(&[], ls).is_empty());
    }
}
