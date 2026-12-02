use iced::alignment::Horizontal;
use iced::widget::{Space, button, column, container, row, scrollable, svg, text, tooltip};
use iced::{Alignment, Background, Border, Color, Element, Length, Padding};
use muxdock_core::project_settings::{
    HostConnectionStatus, ProjectGroupKey, ProjectTreeModel, ProjectTreeProject,
};
use muxdock_core::project_view::AgentTool;
use muxdock_theme::ThemeTokens;

use crate::i18n::tr;
use crate::layout::LayoutScale;
use crate::standard_text_edit::text_input;
use crate::style::{SemanticTone, auto_hide_scrollable_style, icon_button_style};
use crate::theme_ext::ToIced;

const SEARCH_ICON: &[u8] = include_bytes!("../../../assets/icons/search.svg");
const FOLDER_ICON: &[u8] = include_bytes!("../../../assets/icons/folder.svg");
const ADD_PROJECT_ICON: &[u8] = include_bytes!("../../../assets/icons/folder-plus.svg");
const ADD_HOST_ICON: &[u8] = include_bytes!("../../../assets/icons/server-plus.svg");
const SHARED_PROJECTS_ICON: &[u8] = include_bytes!("../../../assets/icons/users.svg");
const HISTORY_ICON: &[u8] = include_bytes!("../../../assets/icons/history.svg");
const MORE_ICON: &[u8] = include_bytes!("../../../assets/icons/ellipsis.svg");
const ADD_ICON: &[u8] = include_bytes!("../../../assets/icons/plus.svg");
const CHEVRON_RIGHT_ICON: &[u8] = include_bytes!("../../../assets/icons/chevron-right.svg");
const CHEVRON_DOWN_ICON: &[u8] = include_bytes!("../../../assets/icons/chevron-down.svg");
const CHEVRON_UP_ICON: &[u8] = include_bytes!("../../../assets/icons/chevron-up.svg");

/// Edge of an icon inside a square action button.
const ACTION_ICON_SIZE: f32 = 14.0;
/// Edge of the expand/collapse chevron.
const TREE_CHEVRON_SIZE: f32 = 12.0;
/// Width of the column holding the chevron, before the status dot.
const TREE_CHEVRON_COLUMN: f32 = 14.0;
/// Width of the auto-hidden scrollbar, kept inside the right content gutter.
const TREE_SCROLLBAR_WIDTH: f32 = 6.0;

pub fn project_actions<'a, Message: Clone + 'a>(
    on_shared_projects: Message,
    on_add_project: Message,
    on_add_host: Message,
    on_search: Message,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    row![
        header_action(SEARCH_ICON, "Search projects", on_search, theme, layout),
        header_action(
            ADD_PROJECT_ICON,
            "Add project",
            on_add_project,
            theme,
            layout
        ),
        header_action(ADD_HOST_ICON, "Add SSH host", on_add_host, theme, layout),
        header_action(
            SHARED_PROJECTS_ICON,
            "Shared projects",
            on_shared_projects,
            theme,
            layout,
        ),
    ]
    .spacing(layout.padding_xs())
    .into()
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn project_settings_view<'a, Message: Clone + 'a>(
    model: &'a ProjectTreeModel,
    search_visible: bool,
    search_query: &str,
    on_search_input: impl Fn(String) -> Message + 'a,
    on_toggle_group: impl Fn(ProjectGroupKey) -> Message + Clone + 'a,
    on_launch_project: impl Fn(String) -> Message + Clone + 'a,
    expanded_agent_project: Option<&str>,
    on_toggle_agents: impl Fn(String) -> Message + Clone + 'a,
    on_launch_agent: impl Fn(String, AgentTool) -> Message + Clone + 'a,
    on_history_project: impl Fn(String) -> Message + Clone + 'a,
    on_add_to_group: impl Fn(ProjectGroupKey) -> Message + Clone + 'a,
    on_edit_project: impl Fn(String) -> Message + Clone + 'a,
    on_edit_host: impl Fn(String) -> Message + Clone + 'a,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let mut content = column![].spacing(layout.padding_sm());
    if search_visible {
        content = content.push(
            container(
                text_input(tr("Search projects or hosts..."), search_query)
                    .on_input(on_search_input)
                    .size(layout.text_size_md())
                    .padding(layout.padding_xs()),
            )
            .padding(Padding::from([layout.padding_sm(), layout.padding_md()])),
        );
    }

    if !model.local.is_empty() {
        content = content.push(section_label("LOCAL", model.local.len(), theme, layout));
        for project in &model.local {
            content = content.push(project_row(
                project,
                on_launch_project.clone()(project.id.clone()),
                on_toggle_agents.clone()(project.id.clone()),
                on_history_project.clone()(project.id.clone()),
                on_edit_project.clone()(project.id.clone()),
                expanded_agent_project == Some(project.id.as_str()),
                theme,
                layout,
            ));
            if expanded_agent_project == Some(project.id.as_str()) {
                content = content.push(project_agent_row(
                    &project.id,
                    on_launch_agent.clone(),
                    theme,
                    layout,
                ));
            }
        }
    }

    if !model.wsl.is_empty() {
        content = content.push(section_label("WSL", model.wsl.len(), theme, layout));
        for group in &model.wsl {
            content = content.push(group_row(
                &group.distro,
                None,
                group.expanded,
                on_toggle_group.clone()(ProjectGroupKey::Wsl(group.distro.clone())),
                Some(on_add_to_group.clone()(ProjectGroupKey::Wsl(
                    group.distro.clone(),
                ))),
                None,
                theme,
                layout,
            ));
            if group.expanded {
                for project in &group.projects {
                    content = content.push(project_row(
                        project,
                        on_launch_project.clone()(project.id.clone()),
                        on_toggle_agents.clone()(project.id.clone()),
                        on_history_project.clone()(project.id.clone()),
                        on_edit_project.clone()(project.id.clone()),
                        expanded_agent_project == Some(project.id.as_str()),
                        theme,
                        layout,
                    ));
                    if expanded_agent_project == Some(project.id.as_str()) {
                        content = content.push(project_agent_row(
                            &project.id,
                            on_launch_agent.clone(),
                            theme,
                            layout,
                        ));
                    }
                }
            }
        }
    }

    if !model.ssh.is_empty() {
        content = content.push(section_label("SSH HOSTS", model.ssh.len(), theme, layout));
        for host in &model.ssh {
            content = content.push(group_row(
                &host.name,
                Some((&host.connection_label, host.status)),
                host.expanded,
                on_toggle_group.clone()(ProjectGroupKey::Ssh(host.host_id.clone())),
                Some(on_add_to_group.clone()(ProjectGroupKey::Ssh(
                    host.host_id.clone(),
                ))),
                Some(on_edit_host.clone()(host.host_id.clone())),
                theme,
                layout,
            ));
            if host.expanded {
                for project in &host.projects {
                    content = content.push(project_row(
                        project,
                        on_launch_project.clone()(project.id.clone()),
                        on_toggle_agents.clone()(project.id.clone()),
                        on_history_project.clone()(project.id.clone()),
                        on_edit_project.clone()(project.id.clone()),
                        expanded_agent_project == Some(project.id.as_str()),
                        theme,
                        layout,
                    ));
                    if expanded_agent_project == Some(project.id.as_str()) {
                        content = content.push(project_agent_row(
                            &project.id,
                            on_launch_agent.clone(),
                            theme,
                            layout,
                        ));
                    }
                }
            }
        }
    }

    for error in &model.errors {
        content = content.push(
            container(
                text(error)
                    .size(layout.text_size_sm())
                    .color(theme.error.to_iced()),
            )
            .padding(layout.padding_md()),
        );
    }
    if model.local.is_empty() && model.wsl.is_empty() && model.ssh.is_empty() {
        content = content.push(
            container(
                text(tr(if search_query.trim().is_empty() {
                    "No projects configured"
                } else {
                    "No matching projects"
                }))
                .size(layout.text_size_md())
                .color(theme.text_muted.to_iced()),
            )
            .padding(layout.padding_md()),
        );
    }

    // iced draws the vertical scrollbar over the scrollable's right edge. The
    // gutter matches the panel header's inset, so row actions line up with the
    // header actions, and stays wider than the thin scrollbar so the thumb
    // never covers an action button.
    let content = container(content).width(Length::Fill).padding(Padding {
        top: 0.0,
        right: layout.padding_md(),
        bottom: 0.0,
        left: layout.padding_sm(),
    });
    let scrollbar_width = layout.scale(TREE_SCROLLBAR_WIDTH);
    scrollable(content)
        .direction(scrollable::Direction::Vertical(
            scrollable::Scrollbar::new()
                .width(scrollbar_width)
                .scroller_width(scrollbar_width),
        ))
        .height(Length::Fill)
        .style(auto_hide_scrollable_style(theme))
        .into()
}

fn header_action<'a, Message: Clone + 'a>(
    icon: &'static [u8],
    tip: &'static str,
    on_press: Message,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    icon_action(
        icon,
        tip,
        on_press,
        tooltip::Position::Bottom,
        theme,
        layout,
    )
}

fn row_action<'a, Message: Clone + 'a>(
    icon: &'static [u8],
    tip: &'static str,
    on_press: Message,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    icon_action(icon, tip, on_press, tooltip::Position::Top, theme, layout)
}

/// Square icon button with a tooltip. The icon stays quiet at rest and takes
/// the primary text color under the pointer, like the button's text would.
fn icon_action<'a, Message: Clone + 'a>(
    icon: &'static [u8],
    tip: &'static str,
    on_press: Message,
    tip_position: tooltip::Position,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let size = layout.icon_button_size();
    let icon_size = layout.scale(ACTION_ICON_SIZE);
    let idle = theme.text_muted.to_iced();
    let hovered = theme.text_primary.to_iced();
    let glyph = svg(svg::Handle::from_memory(icon))
        .width(Length::Fixed(icon_size))
        .height(Length::Fixed(icon_size))
        .style(move |_theme, status| svg::Style {
            color: Some(if status == svg::Status::Hovered {
                hovered
            } else {
                idle
            }),
        });
    let action = button(
        container(glyph)
            .width(Length::Fill)
            .height(Length::Fill)
            .center_x(Length::Fill)
            .center_y(Length::Fill),
    )
    .width(Length::Fixed(size))
    .height(Length::Fixed(size))
    .padding(0)
    .style(icon_button_style(theme, false, layout))
    .on_press(on_press);
    let overlay_color = theme.bg_overlay.to_iced();
    let primary_text = theme.text_primary.to_iced();
    tooltip(
        action,
        container(
            text(tr(tip))
                .size(layout.text_size_sm())
                .color(primary_text),
        )
        .padding(Padding::from([layout.padding_xs(), layout.padding_sm()]))
        .style(move |_t| container::Style {
            background: Some(Background::Color(overlay_color)),
            border: Border {
                radius: layout.border_radius_sm().into(),
                ..Default::default()
            },
            ..Default::default()
        }),
        tip_position,
    )
    .into()
}

fn tinted_icon<'a, Message: 'a>(
    icon: &'static [u8],
    tint: Color,
    size: f32,
) -> Element<'a, Message> {
    svg(svg::Handle::from_memory(icon))
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .style(move |_theme, _status| svg::Style { color: Some(tint) })
        .into()
}

/// Width of the column before a row's labels. Host, group and project rows all
/// reserve it, so every name in the tree starts on the same edge.
fn tree_leading_width(layout: LayoutScale) -> f32 {
    layout.scale(TREE_CHEVRON_COLUMN) + layout.padding_sm() + layout.status_dot_size()
}

/// Offset from a row's left edge to its labels.
fn tree_label_inset(layout: LayoutScale) -> f32 {
    layout.padding_sm() + tree_leading_width(layout) + layout.padding_sm()
}

fn tree_row_style(
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + 'static {
    let hover = theme.hover.to_iced();
    let foreground = theme.text_primary.to_iced();
    let radius = layout.border_radius_sm();
    move |_theme, status| button::Style {
        background: matches!(status, button::Status::Hovered).then_some(Background::Color(hover)),
        text_color: foreground,
        border: Border {
            radius: radius.into(),
            ..Default::default()
        },
        ..Default::default()
    }
}

fn section_label<'a, Message: 'a>(
    label: &'static str,
    count: usize,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let label = text(tr(label))
        .size(layout.text_size_sm())
        .color(theme.text_secondary.to_iced());
    let count = container(
        text(count.to_string())
            .size(layout.text_size_xs())
            .color(theme.text_muted.to_iced()),
    )
    .padding(Padding::from([0.0, layout.padding_sm()]));
    container(row![label, count].align_y(Alignment::Center))
        .padding(Padding {
            top: layout.padding_lg(),
            right: layout.padding_md(),
            bottom: layout.padding_sm(),
            left: layout.padding_sm(),
        })
        .into()
}

#[allow(clippy::too_many_arguments)]
fn group_row<'a, Message: Clone + 'a>(
    name: &'a str,
    detail: Option<(&'a str, HostConnectionStatus)>,
    expanded: bool,
    on_press: Message,
    on_add: Option<Message>,
    on_edit: Option<Message>,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let chevron = if expanded {
        CHEVRON_DOWN_ICON
    } else {
        CHEVRON_RIGHT_ICON
    };
    let mut labels = column![text(name).size(layout.text_size_lg())].spacing(layout.padding_xs());
    let status_tone = detail.map(|(_, status)| match status {
        HostConnectionStatus::Unknown => SemanticTone::Muted,
        HostConnectionStatus::Testing | HostConnectionStatus::AuthRequired => SemanticTone::Waiting,
        HostConnectionStatus::Connected => SemanticTone::Running,
        HostConnectionStatus::Unreachable => SemanticTone::Error,
    });
    if let Some((connection, status)) = detail {
        let status_label = match status {
            HostConnectionStatus::Unknown => "",
            HostConnectionStatus::Testing => tr("Testing"),
            HostConnectionStatus::Connected => tr("Connected"),
            HostConnectionStatus::Unreachable => tr("Unreachable"),
            HostConnectionStatus::AuthRequired => tr("Auth required"),
        };
        labels = labels.push(
            text(if status_label.is_empty() {
                connection.to_string()
            } else {
                format!("{connection}  ·  {status_label}")
            })
            .size(layout.text_size_sm())
            .color(theme.text_muted.to_iced()),
        );
    }
    let chevron = container(tinted_icon(
        chevron,
        theme.text_muted.to_iced(),
        layout.scale(TREE_CHEVRON_SIZE),
    ))
    .width(Length::Fixed(layout.scale(TREE_CHEVRON_COLUMN)));
    let mut leading = row![chevron]
        .align_y(Alignment::Center)
        .spacing(layout.padding_sm());
    if let Some(tone) = status_tone {
        leading = leading.push(crate::badges::status_dot(tone, true, theme, layout));
    }
    let leading = container(leading).width(Length::Fixed(tree_leading_width(layout)));
    let body = button(
        row![leading, labels]
            .align_y(Alignment::Center)
            .spacing(layout.padding_sm()),
    )
    .width(Length::Fill)
    .padding(Padding::from([layout.padding_sm(), layout.padding_sm()]))
    .style(tree_row_style(theme, layout))
    .on_press(on_press);
    let mut result = row![body].align_y(Alignment::Center);
    if let Some(on_add) = on_add {
        result = result.push(row_action(ADD_ICON, "Add project", on_add, theme, layout));
    }
    result = match on_edit {
        Some(on_edit) => result.push(row_action(MORE_ICON, "Edit host", on_edit, theme, layout)),
        // Keep the add action in the same column as rows that can be edited.
        None => result.push(Space::new().width(Length::Fixed(layout.icon_button_size()))),
    };
    result.spacing(layout.padding_xs()).into()
}

#[allow(clippy::too_many_arguments)]
fn project_row<'a, Message: Clone + 'a>(
    project: &'a ProjectTreeProject,
    on_press: Message,
    on_agents: Message,
    on_history: Message,
    on_edit: Message,
    agents_expanded: bool,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let folder = container(tinted_icon(
        FOLDER_ICON,
        theme.text_muted.to_iced(),
        layout.scale(ACTION_ICON_SIZE),
    ))
    .width(Length::Fixed(tree_leading_width(layout)))
    .align_x(Horizontal::Right);
    let labels = column![
        text(&project.name).size(layout.text_size_lg()),
        text(&project.path)
            .size(layout.text_size_sm())
            .color(theme.text_muted.to_iced()),
    ]
    .spacing(layout.padding_xs());
    let body = button(
        row![folder, labels]
            .align_y(Alignment::Center)
            .spacing(layout.padding_sm()),
    )
    .width(Length::Fill)
    .padding(Padding::from([layout.padding_sm(), layout.padding_sm()]))
    .style(tree_row_style(theme, layout))
    .on_press(on_press);
    let agents_icon = if agents_expanded {
        CHEVRON_UP_ICON
    } else {
        CHEVRON_DOWN_ICON
    };
    row![
        body,
        row_action(HISTORY_ICON, "Session history", on_history, theme, layout),
        row_action(agents_icon, "Choose agent", on_agents, theme, layout),
        row_action(MORE_ICON, "Edit project", on_edit, theme, layout),
    ]
    .align_y(Alignment::Center)
    .spacing(layout.padding_xs())
    .into()
}

fn project_agent_row<'a, Message: Clone + 'a>(
    project_id: &str,
    on_launch: impl Fn(String, AgentTool) -> Message + Clone + 'a,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let action = |label: &'static str, agent: AgentTool| {
        let idle = theme.bg_elevated.to_iced();
        let hover = theme.hover.to_iced();
        let border = theme.border_subtle.to_iced();
        button(
            text(label)
                .size(layout.text_size_xs())
                .color(theme.text_secondary.to_iced()),
        )
        .padding(Padding::from([layout.padding_xs(), layout.padding_sm()]))
        .style(move |_t, status| button::Style {
            background: Some(Background::Color(
                if matches!(status, button::Status::Hovered | button::Status::Pressed) {
                    hover
                } else {
                    idle
                },
            )),
            border: Border {
                color: border,
                width: layout.border_thin(),
                radius: layout.border_radius_sm().into(),
            },
            ..Default::default()
        })
        .on_press(on_launch.clone()(project_id.to_string(), agent))
    };
    container(
        row![
            action("Claude", AgentTool::ClaudeCode),
            action("Codex", AgentTool::Codex),
            action("OpenCode", AgentTool::OpenCode),
        ]
        .spacing(layout.padding_xs()),
    )
    .padding(Padding {
        top: 0.0,
        right: layout.padding_md(),
        bottom: layout.padding_xs(),
        left: tree_label_inset(layout),
    })
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn panel_icons_are_valid_svg() {
        for icon in [
            SEARCH_ICON,
            FOLDER_ICON,
            ADD_PROJECT_ICON,
            ADD_HOST_ICON,
            SHARED_PROJECTS_ICON,
            HISTORY_ICON,
            MORE_ICON,
            ADD_ICON,
            CHEVRON_RIGHT_ICON,
            CHEVRON_DOWN_ICON,
            CHEVRON_UP_ICON,
        ] {
            let options = resvg::usvg::Options::default();
            let parsed = resvg::usvg::Tree::from_data(icon, &options);
            assert!(parsed.is_ok(), "panel icon failed to parse");
        }
    }

    #[test]
    fn scrollbar_fits_inside_the_action_gutter() {
        let layout = LayoutScale::identity();
        assert!(layout.scale(TREE_SCROLLBAR_WIDTH) < layout.padding_md());
    }

    #[test]
    fn empty_projects_view_builds() {
        let model = ProjectTreeModel {
            local: vec![],
            wsl: vec![],
            ssh: vec![],
            errors: vec![],
        };
        let theme = muxdock_theme::dark_plus();
        let _: Element<'_, ()> = project_settings_view(
            &model,
            true,
            "",
            |_| (),
            |_| (),
            |_| (),
            None,
            |_| (),
            |_, _| (),
            |_| (),
            |_| (),
            |_| (),
            |_| (),
            &theme,
            LayoutScale::identity(),
        );
    }
}
