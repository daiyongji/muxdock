use iced::widget::{button, column, container, row, scrollable, text};
use iced::{Element, Length, Padding};
use muxdock_core::project_view::{AgentTool, SessionEntry};
use muxdock_core::tool::ToolKind;
use muxdock_theme::ThemeTokens;

use crate::i18n::{tr, tr_owned};
use crate::layout::LayoutScale;
use crate::standard_text_edit::text_input;
use crate::style::{SemanticTone, tone_color};
use crate::theme_ext::ToIced;
use crate::tool_icon::tool_icon;

// ── State types ──────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct SessionViewState {
    pub name: String,
    pub expanded: bool,
    pub tool_groups: Vec<ToolGroupState>,
    pub loading: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ToolGroupState {
    pub tool: AgentTool,
    pub expanded: bool,
    pub sessions: Vec<SessionEntry>,
    pub show_all: bool,
}

pub const SESSIONS_VISIBLE_LIMIT: usize = 10;

// ── Public entry point ───────────────────────────────────────────────────────

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn session_view<'a, Message: Clone + 'a, S: ::std::hash::BuildHasher>(
    project: &'a SessionViewState,
    search_visible: bool,
    search_query: &str,
    open_session_ids: &'a std::collections::HashSet<String, S>,
    focused_session_id: Option<&'a str>,
    on_toggle_tool: impl Fn(AgentTool) -> Message + Clone + 'a,
    on_select_session: impl Fn(SessionEntry) -> Message + Clone + 'a,
    on_toggle_collapse: impl Fn(AgentTool) -> Message + Clone + 'a,
    on_search_input: impl Fn(String) -> Message + 'a,
    spinner_frame: usize,
    theme: &'a ThemeTokens,
    layout_scale: LayoutScale,
) -> Element<'a, Message> {
    let mut col = column![].spacing(0);

    if search_visible {
        col = col.push(search_bar(
            search_query,
            on_search_input,
            theme,
            layout_scale,
        ));
    }

    let query_lower = search_query.to_lowercase();
    let is_searching = search_visible && !search_query.is_empty();

    if project.loading {
        col = col.push(loading_row(spinner_frame, theme, layout_scale));
    } else if let Some(err) = &project.error {
        col = col.push(error_row(err, theme, layout_scale));
    } else {
        for group in &project.tool_groups {
            let filtered_sessions: Vec<&SessionEntry> = if is_searching {
                group
                    .sessions
                    .iter()
                    .filter(|s| s.title.to_lowercase().contains(&query_lower))
                    .collect()
            } else {
                group.sessions.iter().collect()
            };

            if is_searching && filtered_sessions.is_empty() {
                continue;
            }

            let on_toggle = on_toggle_tool.clone();
            col = col.push(tool_group_row(group, &on_toggle, theme, layout_scale));

            if is_searching || group.expanded {
                let visible_sessions = if is_searching || group.show_all {
                    &filtered_sessions[..]
                } else {
                    let limit = SESSIONS_VISIBLE_LIMIT.min(filtered_sessions.len());
                    &filtered_sessions[..limit]
                };

                for session in visible_sessions {
                    let on_select = on_select_session.clone();
                    let is_open = open_session_ids.contains(&session.id);
                    let is_focused = focused_session_id.is_some_and(|fid| fid == session.id);
                    col = col.push(session_row(
                        session,
                        is_open,
                        is_focused,
                        &on_select,
                        theme,
                        layout_scale,
                    ));
                }

                if !is_searching && filtered_sessions.len() > SESSIONS_VISIBLE_LIMIT {
                    let remaining = filtered_sessions.len() - SESSIONS_VISIBLE_LIMIT;
                    let on_collapse = on_toggle_collapse.clone();
                    col = col.push(collapse_row(
                        remaining,
                        group.show_all,
                        on_collapse(group.tool.clone()),
                        theme,
                        layout_scale,
                    ));
                }
            }
        }
    }

    if is_searching {
        let any_match = project.tool_groups.iter().any(|g| {
            g.sessions
                .iter()
                .any(|s| s.title.to_lowercase().contains(&query_lower))
        });
        if !any_match {
            col = col.push(
                container(
                    text(tr("No sessions found"))
                        .size(layout_scale.text_size_md())
                        .color(theme.text_secondary.to_iced()),
                )
                .padding(layout_scale.padding_md()),
            );
        }
    }

    scrollable(col)
        .height(Length::Fill)
        .style(crate::style::auto_hide_scrollable_style(theme))
        .into()
}

// ── Tool group row ────────────────────────────────────────────────────────────

fn tool_group_row<'a, Message: Clone + 'a>(
    group: &ToolGroupState,
    on_toggle: &(impl Fn(AgentTool) -> Message + 'a),
    theme: &'a ThemeTokens,
    layout_scale: LayoutScale,
) -> Element<'a, Message> {
    let chevron = if group.expanded {
        "\u{25BC}"
    } else {
        "\u{25B6}"
    };
    let primary = theme.text_primary.to_iced();
    let hover_bg = theme.hover.to_iced();
    let pressed_bg = theme.pressed.to_iced();

    let label = row![
        text(chevron)
            .size(layout_scale.text_size_xs())
            .color(primary),
        tool_icon(
            ToolKind::from(group.tool.clone()),
            Some(primary),
            layout_scale.text_size_md(),
        ),
        text(group.tool.display_name())
            .size(layout_scale.text_size_md())
            .color(primary),
    ]
    .spacing(5)
    .align_y(iced::Alignment::Center)
    .padding(Padding {
        top: layout_scale.padding_xs(),
        right: layout_scale.padding_sm(),
        bottom: layout_scale.padding_xs(),
        left: layout_scale.padding_xl(),
    });

    button(label)
        .width(Length::Fill)
        .padding(0)
        .style(move |_t, status| {
            let bg = match status {
                button::Status::Hovered => Some(iced::Background::Color(hover_bg)),
                button::Status::Pressed => Some(iced::Background::Color(pressed_bg)),
                _ => None,
            };
            button::Style {
                background: bg,
                text_color: primary,
                border: iced::Border {
                    radius: layout_scale.border_radius_sm().into(),
                    ..Default::default()
                },
                ..Default::default()
            }
        })
        .on_press(on_toggle(group.tool.clone()))
        .into()
}

// ── Session row ───────────────────────────────────────────────────────────────

fn session_row<'a, Message: Clone + 'a>(
    session: &'a SessionEntry,
    is_open: bool,
    is_focused: bool,
    on_select: &(impl Fn(SessionEntry) -> Message + 'a),
    theme: &'a ThemeTokens,
    layout_scale: LayoutScale,
) -> Element<'a, Message> {
    let dot_color = if is_focused || is_open {
        theme.accent.to_iced()
    } else {
        theme.text_secondary.to_iced()
    };
    let dot_char = if is_open { "\u{25CF}" } else { "\u{25CB}" };

    let primary = theme.text_primary.to_iced();
    let secondary = theme.text_secondary.to_iced();
    let hover_bg = theme.hover.to_iced();
    let pressed_bg = theme.pressed.to_iced();
    let focused_bg = if is_focused {
        Some(iced::Background::Color(theme.hover.to_iced()))
    } else {
        None
    };

    let size_str = format_size(session.size_bytes);
    let age_str = format_age(session.updated_at);

    let label = row![
        text(dot_char)
            .size(layout_scale.text_size_sm())
            .color(dot_color),
        text(&session.title)
            .size(layout_scale.text_size_md())
            .color(primary)
            .width(Length::Fill),
        text(size_str)
            .size(layout_scale.text_size_sm())
            .color(secondary),
        text(age_str)
            .size(layout_scale.text_size_sm())
            .color(secondary),
    ]
    .spacing(layout_scale.padding_sm())
    .padding(Padding {
        top: layout_scale.padding_xs(),
        right: layout_scale.padding_md(),
        bottom: layout_scale.padding_xs(),
        left: layout_scale.scale(32.0),
    });

    button(label)
        .width(Length::Fill)
        .padding(0)
        .style(move |_t, status| {
            let bg = match status {
                button::Status::Hovered => Some(iced::Background::Color(hover_bg)),
                button::Status::Pressed => Some(iced::Background::Color(pressed_bg)),
                _ => focused_bg,
            };
            button::Style {
                background: bg,
                text_color: primary,
                border: iced::Border {
                    radius: layout_scale.border_radius_sm().into(),
                    ..Default::default()
                },
                ..Default::default()
            }
        })
        .on_press(on_select(session.clone()))
        .into()
}

// ── Collapse row ──────────────────────────────────────────────────────────────

fn collapse_row<'a, Message: Clone + 'a>(
    remaining: usize,
    show_all: bool,
    on_toggle: Message,
    theme: &'a ThemeTokens,
    layout_scale: LayoutScale,
) -> Element<'a, Message> {
    let secondary = theme.text_secondary.to_iced();
    let hover_bg = theme.hover.to_iced();
    let pressed_bg = theme.pressed.to_iced();

    let label_text = if show_all {
        tr("Show less").to_string()
    } else {
        tr_owned(format!("+ {remaining} more"))
    };

    let label = text(label_text)
        .size(layout_scale.text_size_sm())
        .color(secondary);

    button(container(label).padding(Padding {
        top: layout_scale.padding_xs(),
        right: layout_scale.padding_md(),
        bottom: layout_scale.padding_xs(),
        left: layout_scale.scale(32.0),
    }))
    .width(Length::Fill)
    .padding(0)
    .style(move |_t, status| {
        let bg = match status {
            button::Status::Hovered => Some(iced::Background::Color(hover_bg)),
            button::Status::Pressed => Some(iced::Background::Color(pressed_bg)),
            _ => None,
        };
        button::Style {
            background: bg,
            text_color: secondary,
            border: iced::Border {
                radius: layout_scale.border_radius_sm().into(),
                ..Default::default()
            },
            ..Default::default()
        }
    })
    .on_press(on_toggle)
    .into()
}

// ── Search bar ────────────────────────────────────────────────────────────────

fn search_bar<'a, Message: Clone + 'a>(
    query: &str,
    on_input: impl Fn(String) -> Message + 'a,
    _theme: &'a ThemeTokens,
    layout_scale: LayoutScale,
) -> Element<'a, Message> {
    container(
        text_input(tr("Search sessions..."), query)
            .on_input(on_input)
            .size(layout_scale.text_size_md())
            .padding(layout_scale.padding_xs()),
    )
    .padding(Padding {
        top: 0.0,
        right: layout_scale.padding_md(),
        bottom: layout_scale.padding_sm(),
        left: layout_scale.padding_md(),
    })
    .into()
}

// ── Loading / error rows ──────────────────────────────────────────────────────

fn loading_row<'a, Message: 'a>(
    spinner_frame: usize,
    theme: &ThemeTokens,
    layout_scale: LayoutScale,
) -> Element<'a, Message> {
    // ASCII bar spinner — guaranteed to render in iced's default sans font
    // (Fira Sans has no Braille block, which would tofu). The frame counter
    // is advanced by a timer subscription while loading.
    const FRAMES: [&str; 4] = ["|", "/", "-", "\\"];
    let glyph = FRAMES[spinner_frame % FRAMES.len()];
    let color = theme.text_secondary.to_iced();
    container(
        row![
            text(glyph).size(layout_scale.text_size_md()).color(color),
            text(tr("Loading sessions…"))
                .size(layout_scale.text_size_md())
                .color(color),
        ]
        .spacing(layout_scale.padding_sm()),
    )
    .padding(Padding {
        top: layout_scale.padding_xs(),
        right: layout_scale.padding_sm(),
        bottom: layout_scale.padding_xs(),
        left: layout_scale.padding_xl(),
    })
    .into()
}

fn error_row<'a, Message: 'a>(
    err: &'a str,
    theme: &ThemeTokens,
    layout_scale: LayoutScale,
) -> Element<'a, Message> {
    let color = tone_color(theme, SemanticTone::Error).to_iced();
    container(text(err).size(layout_scale.text_size_md()).color(color))
        .padding(Padding {
            top: layout_scale.padding_xs(),
            right: layout_scale.padding_sm(),
            bottom: layout_scale.padding_xs(),
            left: layout_scale.padding_xl(),
        })
        .into()
}

// ── Format helpers ────────────────────────────────────────────────────────────

fn format_size(bytes: u64) -> String {
    if bytes == 0 {
        return String::new();
    }
    if bytes < 1024 {
        format!("{bytes}B")
    } else if bytes < 1_048_576 {
        format!("{}K", bytes / 1024)
    } else {
        let mb = f64::from(u32::try_from(bytes / 1024).unwrap_or(u32::MAX)) / 1024.0;
        format!("{mb:.1}M")
    }
}

fn format_age(time: std::time::SystemTime) -> String {
    let elapsed = time.elapsed().unwrap_or_default();
    let secs = elapsed.as_secs();
    if secs < 60 {
        "now".to_string()
    } else if secs < 3600 {
        format!("{}m", secs / 60)
    } else if secs < 86400 {
        format!("{}h", secs / 3600)
    } else if secs < 604_800 {
        format!("{}d", secs / 86400)
    } else if secs < 2_592_000 {
        format!("{}w", secs / 604_800)
    } else {
        format!("{}d", secs / 86400)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_size_zero_is_empty() {
        assert_eq!(format_size(0), "");
    }

    #[test]
    fn format_size_bytes() {
        assert_eq!(format_size(512), "512B");
    }

    #[test]
    fn format_size_kilobytes() {
        assert_eq!(format_size(2048), "2K");
    }

    #[test]
    fn format_size_megabytes() {
        assert_eq!(format_size(1_572_864), "1.5M");
    }

    #[test]
    fn format_age_recent() {
        let now = std::time::SystemTime::now();
        assert_eq!(format_age(now), "now");
    }
}
