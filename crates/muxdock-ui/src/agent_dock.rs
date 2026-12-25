//! Agent Dock sidebar widget — shows live status cards for running agents.

use std::fmt::Write as _;

use iced::widget::{
    Space, button, checkbox, column, container, mouse_area, row, rule, scrollable, stack, text,
    tooltip,
};
use iced::{Color, Element, Length, Padding};
use muxdock_core::agent_dock::launcher::{
    LauncherMenu, LauncherModel, LocationRow, ProjectRow, RecentRow,
};
use muxdock_core::agent_dock::session_actions::{
    MigrationChecklist, MigrationChecklistItem, SessionActionModel, session_prompt_display,
};
use muxdock_core::agent_dock::{
    AgentDockEntry, AgentStatus, ChildAgentInfo, ChildAgentStatus, ConnectionLine, GitInfo,
    LiveShareStatus, SessionUsage,
};
use muxdock_core::launch_preset::BindingScope;
use muxdock_core::project_view::{AgentTool, ProjectTarget};
use muxdock_core::scheduled_input::{ScheduledInput, ScheduledInputState};
use muxdock_core::settings::UiLanguage;
use muxdock_core::tool::ToolKind;
use muxdock_theme::ThemeTokens;

use crate::badges::status_dot;
use crate::i18n::{language, tr, tr_owned, translate};
use crate::layout::LayoutScale;
use crate::sparkle::running_sparkle;
use crate::style::{SemanticTone, agent_tone, icon_button_style, with_alpha};
use crate::theme_ext::ToIced;
use crate::tool_icon::{
    activity_icon, chevron_icon, gear_icon, git_branch_icon, host_icon, stopwatch_icon, tool_icon,
    worktree_icon,
};
// ── Public entry point ──────────────────────────────────────────────────────

#[allow(clippy::too_many_arguments)]
pub fn agent_dock_view<'a, Message: Clone + 'a, S: std::hash::BuildHasher>(
    entries: &'a [AgentDockEntry],
    scheduled_inputs: &'a [ScheduledInput],
    on_select: impl Fn(usize) -> Message + Clone + 'a,
    on_actions: impl Fn(usize) -> Message + Clone + 'a,
    on_toggle_children: impl Fn(usize) -> Message + Clone + 'a,
    on_connections: impl Fn(usize) -> Message + Clone + 'a,
    expanded_children: &std::collections::HashSet<usize, S>,
    selected_idx: Option<usize>,
    side_panel_width: f32,
    theme: &'a ThemeTokens,
    layout_scale: LayoutScale,
    anim_frame: u32,
) -> Element<'a, Message> {
    let mut cards = column![].spacing(layout_scale.padding_sm());

    if entries.is_empty() {
        let empty = container(
            text(tr("No active agents"))
                .size(layout_scale.text_size_sm())
                .color(theme.text_muted.to_iced()),
        )
        .padding(Padding {
            top: layout_scale.padding_xl(),
            right: layout_scale.padding_md(),
            bottom: layout_scale.padding_xl(),
            left: layout_scale.padding_md(),
        })
        .width(Length::Fill)
        .center_x(Length::Fill);
        cards = cards.push(empty);
    } else {
        for entry in entries {
            let on_click = on_select.clone()(entry.session_idx);
            let on_actions = on_actions.clone()(entry.session_idx);
            let on_toggle_children = on_toggle_children.clone()(entry.session_idx);
            let on_connections = on_connections.clone()(entry.session_idx);
            let selected = selected_idx == Some(entry.session_idx);
            cards = cards.push(agent_card(
                entry,
                on_click,
                on_actions,
                on_toggle_children,
                on_connections,
                expanded_children.contains(&entry.session_idx),
                selected,
                side_panel_width,
                theme,
                layout_scale,
                anim_frame,
                scheduled_inputs,
            ));
        }
    }

    let content = scrollable(
        container(cards)
            .padding(Padding {
                top: layout_scale.padding_sm(),
                // Iced draws the auto-hidden scrollbar inside the scrollable.
                // Keep a narrow lane outside the cards so its thumb never
                // covers the card border or newly expanded meter content.
                right: layout_scale.padding_md(),
                bottom: layout_scale.padding_md(),
                left: layout_scale.padding_xs(),
            })
            .width(Length::Fill),
    )
    .height(Length::Fill)
    .style(crate::style::auto_hide_scrollable_style(theme));

    content.into()
}

// ── Header actions ────────────────────────────────────────────────────────

/// Build the Agent Dock header actions (Recent ▾ / + New ▾) for `panel_chrome`.
pub fn dock_actions<'a, Message: Clone + 'a>(
    on_recent_pressed: Message,
    on_new_pressed: Message,
    scheduled_count: usize,
    on_scheduled_pressed: Message,
    theme: &'a ThemeTokens,
    layout_scale: LayoutScale,
) -> Element<'a, Message> {
    let recent_btn = button(
        text(tr("Recent ▾"))
            .size(layout_scale.text_size_sm())
            .color(theme.text_primary.to_iced()),
    )
    .padding(Padding::from([
        layout_scale.padding_xs(),
        layout_scale.padding_sm(),
    ]))
    .style(icon_button_style(theme, false, layout_scale))
    .on_press(on_recent_pressed);

    let new_btn = button(
        text(tr("+ New ▾"))
            .size(layout_scale.text_size_sm())
            .color(theme.text_primary.to_iced()),
    )
    .padding(Padding::from([
        layout_scale.padding_xs(),
        layout_scale.padding_sm(),
    ]))
    .style(icon_button_style(theme, false, layout_scale))
    .on_press(on_new_pressed);

    let mut actions = row![recent_btn, new_btn].spacing(layout_scale.padding_sm());
    if scheduled_count > 0 {
        let scheduled_btn = button(
            text(format!("⏱ {scheduled_count}"))
                .size(layout_scale.text_size_sm())
                .color(theme.text_primary.to_iced()),
        )
        .padding(Padding::from([
            layout_scale.padding_xs(),
            layout_scale.padding_sm(),
        ]))
        .style(icon_button_style(theme, false, layout_scale))
        .on_press(on_scheduled_pressed);
        actions = actions.push(scheduled_btn);
    }
    actions.into()
}

// ── Launcher popover ──────────────────────────────────────────────────────

/// Fixed width of the launcher card, in **view-space** logical px.
///
/// View-space is the units the whole `view` tree is authored in
/// (`LayoutScale::identity`; iced's program scale factor applies UI zoom on
/// top). The overlay scales this by the passed-in `LayoutScale` like every
/// other widget size.
pub const LAUNCHER_CARD_WIDTH: f32 = 260.0;

/// Where to place the launcher card, in window-local **view-space** logical px.
///
/// `top` is the inset from the window's top edge. `panel_right_edge` is the
/// x-coordinate of the side panel's right edge — the card right-aligns to it.
///
/// Both are in the view-space coordinate system the overlay is laid out in
/// (`physical / (os_dpi × zoom)`), so they must be derived only from
/// `LayoutScale`-scaled chrome sizes. Do **not** feed `window_size` into these:
/// iced reports window size in winit-logical px (`physical / os_dpi`, *not*
/// divided by the program zoom), so at any `zoom_level > 0` a window-width-based
/// inset overshoots the view-space window width and iced clamps the fixed-width
/// card to a sliver pinned at the left edge (the dual-monitor/zoom popover bug).
#[derive(Debug, Clone, Copy)]
pub struct LauncherAnchor {
    pub top: f32,
    pub panel_right_edge: f32,
}

/// X-coordinate (view-space logical px) of the launcher card's **left** edge.
///
/// Right-aligns the card to `panel_right_edge`. Clamped to `>= 0` so a side
/// panel narrower than the card still shows the card in full (pinned at the
/// left) rather than letting it run off-screen.
#[must_use]
pub fn launcher_card_left(panel_right_edge: f32, card_width: f32) -> f32 {
    (panel_right_edge - card_width).max(0.0)
}

pub const SESSION_ACTIONS_CARD_WIDTH: f32 = 280.0;

#[derive(Debug, Clone, Copy)]
pub struct SessionActionsAnchor {
    pub top: f32,
    pub left: f32,
}

#[must_use]
pub fn session_actions_card_left(anchor_left: f32, _card_width: f32) -> f32 {
    anchor_left.max(0.0)
}

/// A launcher dropdown rendered as a **window-root overlay**.
///
/// A transparent full-window dismiss scrim with the card positioned at
/// `anchor`. Stacking this at the window root (not inside the dock pane) is
/// what lets an outside-click anywhere in the window — terminal, activity bar,
/// another view — dismiss it; a pane-local scrim would only catch clicks
/// inside the dock. With `LauncherMenu::Recent` it lists resumable recent
/// sessions; with `LauncherMenu::New` it lists fresh-session targets plus the
/// entry point for joining an existing Live Share session.
#[allow(clippy::too_many_arguments)]
#[allow(clippy::too_many_lines)]
pub fn launcher_overlay<'a, Message: Clone + 'a>(
    model: &'a LauncherModel,
    menu: LauncherMenu,
    anchor: LauncherAnchor,
    on_dismiss: Message,
    on_resume_recent: impl Fn(usize) -> Message + Clone + 'a,
    on_launch_new: impl Fn(String, AgentTool) -> Message + Clone + 'a,
    on_toggle_agent_menu: impl Fn(String) -> Message + Clone + 'a,
    on_launch_location: impl Fn(ProjectTarget, String, AgentTool) -> Message + Clone + 'a,
    on_remove_location: impl Fn(ProjectTarget, String) -> Message + Clone + 'a,
    on_toggle_location_menu: impl Fn(String) -> Message + Clone + 'a,
    on_configure: impl Fn(BindingScope, AgentTool) -> Message + Clone + 'a,
    expanded_location: Option<&'a str>,
    on_open_local: Message,
    on_open_wsl: Message,
    on_open_ssh: Message,
    on_join_live_session: Message,
    // Open the desktop Agent Bridge setup dialog.
    on_agent_bridge: Message,
    show_wsl: bool,
    expanded_project: Option<&'a str>,
    theme: &'a ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    let muted = theme.text_muted.to_iced();
    let mut col = column![].spacing(scale.padding_xs());

    match menu {
        LauncherMenu::Recent => {
            if model.recent.is_empty() {
                col = col.push(
                    container(
                        text(tr("No recent sessions"))
                            .size(scale.text_size_sm())
                            .color(muted),
                    )
                    .padding(scale.padding_sm()),
                );
            } else {
                for (i, r) in model.recent.iter().enumerate() {
                    col = col.push(recent_row(i, r, on_resume_recent.clone(), theme, scale));
                }
            }
        }
        LauncherMenu::New => {
            if !model.locations.is_empty() {
                col = col.push(section_header("Recent locations", theme, scale));
                for l in &model.locations {
                    let is_expanded = expanded_location == Some(l.path.as_str());
                    col = col.push(location_row(
                        l,
                        is_expanded,
                        on_launch_location.clone(),
                        on_remove_location.clone(),
                        on_toggle_location_menu.clone(),
                        on_configure.clone(),
                        theme,
                        scale,
                    ));
                    if is_expanded && !l.is_missing {
                        for agent in &l.agents {
                            col = col.push(location_submenu_row(
                                l,
                                agent.clone(),
                                on_launch_location.clone(),
                                on_configure.clone(),
                                theme,
                                scale,
                            ));
                        }
                    }
                }
            }

            if !model.projects.is_empty() {
                if !model.locations.is_empty() {
                    col = col.push(menu_divider(theme, scale));
                }
                col = col.push(section_header("Projects", theme, scale));
                for p in &model.projects {
                    let is_expanded = expanded_project == Some(p.project_id.as_str());
                    col = col.push(project_row(
                        p,
                        is_expanded,
                        on_launch_new.clone(),
                        on_toggle_agent_menu.clone(),
                        on_configure.clone(),
                        theme,
                        scale,
                    ));
                    if is_expanded {
                        for agent in &p.agents {
                            col = col.push(agent_submenu_row(
                                p,
                                agent.clone(),
                                on_launch_new.clone(),
                                on_configure.clone(),
                                theme,
                                scale,
                            ));
                        }
                    }
                }
            }

            if !model.locations.is_empty() || !model.projects.is_empty() {
                col = col.push(menu_divider(theme, scale));
            }
            col = col.push(browse_entry(
                "\u{1F4C1}  Local folder\u{2026}",
                None,
                on_open_local,
                theme,
                scale,
            ));
            if show_wsl {
                col = col.push(browse_entry(
                    "\u{1F427}  WSL folder\u{2026}",
                    None,
                    on_open_wsl,
                    theme,
                    scale,
                ));
            }
            col = col.push(browse_entry(
                "SSH host\u{2026}",
                Some(crate::tool_icon::host_icon(
                    theme.accent.to_iced(),
                    scale.text_size_md(),
                )),
                on_open_ssh,
                theme,
                scale,
            ));
            col = col.push(browse_entry(
                "Join Live Session...",
                Some(crate::tool_icon::live_share_icon(
                    theme.accent.to_iced(),
                    scale.text_size_md(),
                )),
                on_join_live_session,
                theme,
                scale,
            ));
            col = col.push(browse_entry(
                "Agent Bridge…",
                Some(crate::tool_icon::host_icon(
                    theme.accent.to_iced(),
                    scale.text_size_md(),
                )),
                on_agent_bridge,
                theme,
                scale,
            ));
        }
    }

    let card_width = scale.scale(LAUNCHER_CARD_WIDTH);
    // iced paints the scrollbar inside the scrollable's bounds. Keep the
    // launch rows out of that overlay lane so their trailing configure,
    // expand, and remove actions remain visible and clickable while scrolling.
    let scroll_content = container(col)
        .padding(Padding {
            top: 0.0,
            right: scale.padding_sm(),
            bottom: 0.0,
            left: 0.0,
        })
        .width(Length::Fill);
    let card = container(
        scrollable(scroll_content)
            .height(Length::Fill)
            .style(crate::style::auto_hide_scrollable_style(theme)),
    )
    .padding(scale.padding_sm())
    .width(Length::Fixed(card_width))
    .height(Length::Fill)
    .max_height(scale.scale(560.0))
    .style(crate::modal::modal_card_style(theme, scale));

    // Transparent full-window dismiss catcher behind the card (same
    // `mouse_area().on_press` pattern as `modal::modal_shell`, but with no
    // scrim fill so the app content stays visible). Because this overlay is
    // stacked at the window root, `Fill` covers the whole window.
    let scrim = mouse_area(
        container(Space::new())
            .width(Length::Fill)
            .height(Length::Fill),
    )
    .on_press(on_dismiss);

    // Position the card by padding the top/left of a full-window container and
    // aligning top-left — places its left edge `left` px from the window's left
    // edge (so its right edge lands on `anchor.panel_right_edge`) and its top
    // `anchor.top` px from the top. Anchoring from the LEFT (using only the
    // view-space sidebar geometry) keeps the card independent of window width
    // and zoom; a right-inset derived from `window_size` would clamp the card to
    // a sliver at `zoom_level > 0` (see `LauncherAnchor`).
    let left = launcher_card_left(anchor.panel_right_edge, card_width);
    // `opaque` makes the card capture presses on its blank areas so they don't
    // fall through the stack to the scrim's `on_dismiss` (see `modal::modal_shell`).
    let anchored = container(iced::widget::opaque(card))
        .width(Length::Fill)
        .height(Length::Fill)
        .padding(Padding {
            top: anchor.top.max(0.0),
            right: 0.0,
            bottom: 0.0,
            left,
        })
        .align_x(iced::alignment::Horizontal::Left)
        .align_y(iced::alignment::Vertical::Top);

    stack![scrim, anchored].into()
}

#[allow(clippy::too_many_arguments)]
pub fn session_actions_overlay<'a, Message: Clone + 'a>(
    model: &'a SessionActionModel,
    anchor: SessionActionsAnchor,
    loading: bool,
    prompts_expanded: bool,
    on_dismiss: Message,
    on_prompt: impl Fn(usize) -> Message + Clone + 'a,
    on_more: Message,
    on_delete_prompt: impl Fn(usize) -> Message + Clone + 'a,
    on_connect: Message,
    // `Err` carries why this session cannot take scheduled input; the row
    // then stays visible but disabled, with that reason under its label.
    on_schedule: Result<Message, &'static str>,
    on_transfer: Message,
    theme: &'a ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    let mut col = column![].spacing(scale.padding_xs());

    col = col.push(session_connect_action_row(on_connect, theme, scale));
    col = col.push(menu_divider(theme, scale));
    col = col.push(session_schedule_action_row(on_schedule, theme, scale));
    col = col.push(menu_divider(theme, scale));

    if model.prompt_rows.is_empty() {
        if loading {
            col = col.push(muted_menu_row("Loading prompts…", theme, scale));
        } else {
            col = col.push(muted_menu_row("No common prompts", theme, scale));
        }
    } else {
        let display = session_prompt_display(&model.prompt_rows, prompts_expanded);
        for idx in display.row_indices {
            let row_model = &model.prompt_rows[idx];
            col = col.push(session_prompt_action_row(
                idx,
                row_model.label.as_str(),
                row_model.subtitle.as_str(),
                on_prompt.clone(),
                on_delete_prompt.clone(),
                theme,
                scale,
            ));
        }
        if display.show_more {
            col = col.push(session_more_action_row(
                display.hidden_count,
                on_more,
                theme,
                scale,
            ));
        }
        if loading {
            col = col.push(muted_menu_row("Loading prompts…", theme, scale));
        }
    }

    if model.can_transfer_claude_memory {
        col = col.push(menu_divider(theme, scale));
        col = col.push(session_transfer_action_row(on_transfer, theme, scale));
    }

    let card_width = scale.scale(SESSION_ACTIONS_CARD_WIDTH);
    let card = container(col)
        .padding(scale.padding_sm())
        .width(Length::Fixed(card_width))
        .style(crate::modal::modal_card_style(theme, scale));

    let scrim = mouse_area(
        container(Space::new())
            .width(Length::Fill)
            .height(Length::Fill),
    )
    .on_press(on_dismiss);

    let anchored = container(iced::widget::opaque(card))
        .width(Length::Fill)
        .height(Length::Fill)
        .padding(Padding {
            top: anchor.top.max(0.0),
            right: 0.0,
            bottom: 0.0,
            left: session_actions_card_left(anchor.left, card_width),
        })
        .align_x(iced::alignment::Horizontal::Left)
        .align_y(iced::alignment::Vertical::Top);

    stack![scrim, anchored].into()
}

fn session_connect_action_row<'a, Message: Clone + 'a>(
    on_press: Message,
    theme: &'a ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    button(
        row![
            text("⇄")
                .size(scale.text_size_md())
                .color(theme.accent.to_iced()),
            text(tr("Connect to session…"))
                .size(scale.text_size_sm())
                .color(theme.text_primary.to_iced()),
        ]
        .spacing(scale.padding_sm())
        .align_y(iced::Alignment::Center),
    )
    .width(Length::Fill)
    .padding(Padding::from([scale.padding_xs(), scale.padding_sm()]))
    .style(icon_button_style(theme, false, scale))
    .on_press(on_press)
    .into()
}

fn session_schedule_action_row<'a, Message: Clone + 'a>(
    on_press: Result<Message, &'static str>,
    theme: &'a ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    let on_press = match on_press {
        Ok(message) => message,
        Err(reason) => {
            let muted = theme.text_muted.to_iced();
            return container(
                row![
                    text("⏱").size(scale.text_size_md()).color(muted),
                    column![
                        text(tr("Schedule input…"))
                            .size(scale.text_size_sm())
                            .color(muted),
                        text(tr(reason)).size(scale.text_size_xs()).color(muted),
                    ]
                    .spacing(2.0),
                ]
                .spacing(scale.padding_sm())
                .align_y(iced::Alignment::Center),
            )
            .width(Length::Fill)
            .padding(Padding::from([scale.padding_xs(), scale.padding_sm()]))
            .into();
        }
    };
    let color = theme.text_primary.to_iced();
    button(
        row![
            text("⏱")
                .size(scale.text_size_md())
                .color(theme.accent.to_iced()),
            text(tr("Schedule input…"))
                .size(scale.text_size_sm())
                .color(color),
        ]
        .spacing(scale.padding_sm())
        .align_y(iced::Alignment::Center),
    )
    .width(Length::Fill)
    .padding(Padding::from([scale.padding_xs(), scale.padding_sm()]))
    .style(icon_button_style(theme, false, scale))
    .on_press(on_press)
    .into()
}

pub fn migration_checklist_panel<'a, Message: Clone + 'a>(
    checklist: MigrationChecklist,
    on_toggle: impl Fn(MigrationChecklistItem, bool) -> Message + Clone + 'a,
    on_insert: Message,
    on_cancel: Message,
    theme: &'a ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    let fg = theme.text_primary.to_iced();
    let muted = theme.text_muted.to_iced();
    let label_size = scale.text_size_sm();

    let item = |checked: bool, label: &'static str, field| -> Element<'a, Message> {
        let on_toggle = on_toggle.clone();
        checkbox(checked)
            .label(tr(label))
            .on_toggle(move |value| on_toggle(field, value))
            .size(scale.text_size_md())
            .text_size(label_size)
            .into()
    };

    let actions = row![
        button(text(tr("Cancel")).size(label_size).color(muted))
            .padding(Padding::from([scale.padding_xs(), scale.padding_md()]))
            .style(icon_button_style(theme, false, scale))
            .on_press(on_cancel.clone()),
        button(text(tr("Insert prompt")).size(label_size).color(fg))
            .padding(Padding::from([scale.padding_xs(), scale.padding_md()]))
            .style(icon_button_style(theme, false, scale))
            .on_press(on_insert),
    ]
    .spacing(scale.padding_sm())
    .align_y(iced::Alignment::Center);

    let body = column![
        text(tr("Incremental Claude migration"))
            .size(scale.text_size_md())
            .color(fg),
        text(tr("Codex will compare sources and report changes."))
            .size(label_size)
            .color(muted),
        item(
            checklist.agents_rules,
            "CLAUDE.md / AGENTS.md rules",
            MigrationChecklistItem::AgentsRules
        ),
        item(
            checklist.codex_memory_index,
            "docs/codex-memory/MEMORY.md",
            MigrationChecklistItem::CodexMemoryIndex
        ),
        item(
            checklist.project_memory,
            "Current Claude project memory",
            MigrationChecklistItem::ProjectMemory
        ),
        item(
            checklist.imported_claude_memory,
            "Imported Claude memory archive",
            MigrationChecklistItem::ImportedClaudeMemory
        ),
        item(
            checklist.workflows_to_skills,
            "Workflows -> Codex skills",
            MigrationChecklistItem::WorkflowsToSkills
        ),
        item(
            checklist.hooks_and_gates,
            "Hooks/gates -> Codex checks",
            MigrationChecklistItem::HooksAndGates
        ),
        item(
            checklist.session_prompt_history,
            "Prompt history/common prompts",
            MigrationChecklistItem::SessionPromptHistory
        ),
        item(
            checklist.dry_run_first,
            "Dry run first",
            MigrationChecklistItem::DryRunFirst
        ),
        container(actions)
            .width(Length::Fill)
            .align_x(iced::alignment::Horizontal::Right),
    ]
    .spacing(scale.padding_sm());

    let card = container(body)
        .padding(scale.padding_md())
        .width(Length::Fixed(scale.scale(360.0)))
        .style(crate::modal::modal_card_style(theme, scale));

    let scrim = mouse_area(
        container(Space::new())
            .width(Length::Fill)
            .height(Length::Fill),
    )
    .on_press(on_cancel);

    let centered = container(iced::widget::opaque(card))
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(iced::alignment::Horizontal::Center)
        .align_y(iced::alignment::Vertical::Center);

    stack![scrim, centered].into()
}

fn muted_menu_row<'a, Message: 'a>(
    label: &'static str,
    theme: &'a ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    container(
        text(tr(label))
            .size(scale.text_size_sm())
            .color(theme.text_muted.to_iced()),
    )
    .padding(scale.padding_sm())
    .into()
}

fn session_prompt_action_row<'a, Message: Clone + 'a>(
    idx: usize,
    label: &'a str,
    subtitle: &'a str,
    on_prompt: impl Fn(usize) -> Message + 'a,
    on_delete_prompt: impl Fn(usize) -> Message + 'a,
    theme: &'a ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    let primary = theme.text_primary.to_iced();
    let muted = theme.text_muted.to_iced();
    let mut content = column![
        text(label.to_string())
            .size(scale.text_size_sm())
            .color(primary)
    ]
    .spacing(2.0);
    if !subtitle.is_empty() {
        content = content.push(
            text(subtitle.to_string())
                .size(scale.text_size_xs())
                .color(muted),
        );
    }

    let body = session_plain_action_row(content.into(), on_prompt(idx), theme, scale);
    let delete = hover_tooltip(
        button(
            text("\u{00D7}")
                .size(scale.text_size_md())
                .color(theme.text_muted.to_iced()),
        )
        .padding(Padding::from([scale.padding_xs(), scale.padding_sm()]))
        .style(icon_button_style(theme, false, scale))
        .on_press(on_delete_prompt(idx)),
        tr("Hide this prompt").to_string(),
        theme,
        scale,
    );

    row![container(body).width(Length::Fill), delete]
        .align_y(iced::Alignment::Center)
        .into()
}

fn session_more_action_row<'a, Message: Clone + 'a>(
    hidden_count: usize,
    on_more: Message,
    theme: &'a ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    session_plain_action_row(
        text(tr_owned(format!("More ({hidden_count})")))
            .size(scale.text_size_sm())
            .color(theme.accent.to_iced())
            .into(),
        on_more,
        theme,
        scale,
    )
}

fn session_transfer_action_row<'a, Message: Clone + 'a>(
    on_transfer: Message,
    theme: &'a ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    session_plain_action_row(
        text(tr("Transfer Claude Code memory..."))
            .size(scale.text_size_sm())
            .color(theme.text_primary.to_iced())
            .into(),
        on_transfer,
        theme,
        scale,
    )
}

fn session_plain_action_row<'a, Message: Clone + 'a>(
    content: Element<'a, Message>,
    on_press: Message,
    theme: &'a ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    let hover_bg = theme.hover.to_iced();
    let pressed_bg = theme.pressed.to_iced();
    let text_color = theme.text_primary.to_iced();

    button(
        container(content)
            .width(Length::Fill)
            .padding(Padding::from([scale.padding_xs(), scale.padding_sm()])),
    )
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
            text_color,
            border: iced::Border {
                radius: scale.border_radius_sm().into(),
                ..Default::default()
            },
            ..Default::default()
        }
    })
    .on_press(on_press)
    .into()
}

/// A muted, small-caps-ish section label inside the launcher popover
/// (e.g. "Recent locations", "Projects").
fn section_header<'a, Message: 'a>(
    label: &'static str,
    theme: &'a ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    container(
        text(tr(label))
            .size(scale.text_size_xs())
            .color(theme.text_muted.to_iced()),
    )
    .padding(Padding {
        top: scale.padding_xs(),
        right: scale.padding_sm(),
        bottom: 0.0,
        left: scale.padding_sm(),
    })
    .into()
}

/// A thin full-width horizontal rule separating launcher sections.
fn menu_divider<'a, Message: 'a>(
    theme: &'a ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    let border_color = theme.border_subtle.to_iced();
    container(
        rule::horizontal(1).style(move |_t| iced::widget::rule::Style {
            color: border_color,
            radius: 0.0.into(),
            fill_mode: iced::widget::rule::FillMode::Full,
            snap: false,
        }),
    )
    .padding(Padding {
        top: scale.padding_xs(),
        right: 0.0,
        bottom: scale.padding_xs(),
        left: 0.0,
    })
    .into()
}

/// A Recent row: line 1 is identity — `<icon> <project> <badge> … <age>` —
/// and line 2 is the session's summary (its latest prompt), shown only when
/// present. The agent is conveyed by the icon and the `ssh · host` badge names
/// the remote, so neither line echoes the project name.
/// Clicking resumes the session at index `idx` in the model's recent list.
fn recent_row<'a, Message: Clone + 'a>(
    idx: usize,
    r: &'a RecentRow,
    on_resume: impl Fn(usize) -> Message + 'a,
    theme: &'a ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    let primary = theme.text_primary.to_iced();
    let muted = theme.text_muted.to_iced();
    let hover_bg = theme.hover.to_iced();
    let pressed_bg = theme.pressed.to_iced();
    // Reading content (kebab name, ai-title, prompt) uses the brighter
    // `secondary`; right-aligned metadata (badge/context/age) stays `muted`.
    let secondary = theme.text_secondary.to_iced();

    let mut top = row![
        tool_icon(
            ToolKind::from(r.agent.clone()),
            Some(primary),
            scale.text_size_md(),
        ),
        text(&r.project_name)
            .size(scale.text_size_md())
            .color(primary),
    ]
    .spacing(scale.padding_xs())
    .align_y(iced::Alignment::Center);
    if let Some(badge) = &r.target_badge {
        top = top.push(text(badge).size(scale.text_size_xs()).color(muted));
    } else if r.host_unknown {
        top = top.push(
            text(tr("Host unknown"))
                .size(scale.text_size_xs())
                .color(muted),
        );
    }
    if let Some(name) = &r.name {
        top = top.push(
            container(text(name).size(scale.text_size_xs()).color(secondary))
                .padding(Padding {
                    top: 1.0,
                    bottom: 1.0,
                    left: scale.padding_xs(),
                    right: scale.padding_xs(),
                })
                .style(move |_t| iced::widget::container::Style {
                    background: Some(iced::Background::Color(hover_bg)),
                    border: iced::Border {
                        radius: scale.border_radius_sm().into(),
                        ..Default::default()
                    },
                    ..Default::default()
                }),
        );
    }
    top = top.push(container(text("")).width(Length::Fill));
    if let Some(usage) = r.context {
        let label = muxdock_core::agent_dock::launcher::format_context(usage);
        top = top.push(text(label).size(scale.text_size_xs()).color(muted));
    }
    top = top.push(text(&r.age_label).size(scale.text_size_xs()).color(muted));

    let mut label = column![top].spacing(2.0).padding(Padding {
        top: scale.padding_xs(),
        right: scale.padding_sm(),
        bottom: scale.padding_xs(),
        left: scale.padding_sm(),
    });
    if let Some(ai_title) = &r.ai_title {
        label = label.push(text(ai_title).size(scale.text_size_xs()).color(secondary));
    }
    if let Some(summary) = &r.summary {
        label = label.push(text(summary).size(scale.text_size_xs()).color(secondary));
    }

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
                    radius: scale.border_radius_sm().into(),
                    ..Default::default()
                },
                ..Default::default()
            }
        })
        .on_press(on_resume(idx))
        .into()
}

/// A New-session row: `<default-agent icon> <project> <badge>` on the left,
/// a `▾` toggle on the right. Clicking the body launches the project's
/// default agent; the `▾` toggles the per-agent submenu.
fn project_row<'a, Message: Clone + 'a>(
    p: &'a ProjectRow,
    is_expanded: bool,
    on_launch_new: impl Fn(String, AgentTool) -> Message + Clone + 'a,
    on_toggle_agent_menu: impl Fn(String) -> Message + 'a,
    on_configure: impl Fn(BindingScope, AgentTool) -> Message + 'a,
    theme: &'a ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    let primary = theme.text_primary.to_iced();
    let muted = theme.text_muted.to_iced();
    let hover_bg = theme.hover.to_iced();
    let pressed_bg = theme.pressed.to_iced();

    let mut left = row![
        tool_icon(
            ToolKind::from(p.default_agent.clone()),
            Some(primary),
            scale.text_size_md(),
        ),
        text(&p.project_name)
            .size(scale.text_size_md())
            .color(primary),
    ]
    .spacing(scale.padding_xs())
    .align_y(iced::Alignment::Center);
    if let Some(badge) = &p.target_badge {
        left = left.push(text(badge).size(scale.text_size_xs()).color(muted));
    }

    let project_for_body = p.project_id.clone();
    let default_agent = p.default_agent.clone();
    let body = button(container(left).padding(Padding {
        top: scale.padding_xs(),
        right: scale.padding_sm(),
        bottom: scale.padding_xs(),
        left: scale.padding_sm(),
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
            text_color: primary,
            border: iced::Border {
                radius: scale.border_radius_sm().into(),
                ..Default::default()
            },
            ..Default::default()
        }
    })
    .on_press(on_launch_new(project_for_body, default_agent));

    let gear_agent = p.default_agent.clone();
    let gear_scope = BindingScope::Project {
        id: p.project_id.clone(),
        name: p.project_name.clone(),
    };
    let gear = button(
        container(gear_icon(muted, scale.scale(14.0))).padding(Padding {
            top: scale.padding_xs(),
            right: scale.padding_sm(),
            bottom: scale.padding_xs(),
            left: scale.padding_sm(),
        }),
    )
    .padding(0)
    .style(icon_button_style(theme, false, scale))
    .on_press(on_configure(gear_scope, gear_agent));

    let project_for_toggle = p.project_id.clone();
    let toggle = button(
        container(chevron_icon(is_expanded, muted, scale.scale(14.0))).padding(Padding {
            top: scale.padding_xs(),
            right: scale.padding_sm(),
            bottom: scale.padding_xs(),
            left: scale.padding_sm(),
        }),
    )
    .padding(0)
    .style(icon_button_style(theme, false, scale))
    .on_press(on_toggle_agent_menu(project_for_toggle));

    row![body, gear, toggle]
        .spacing(scale.padding_xs())
        .align_y(iced::Alignment::Center)
        .into()
}

/// An indented submenu row launching a specific agent in the project.
fn agent_submenu_row<'a, Message: Clone + 'a>(
    project: &ProjectRow,
    agent: AgentTool,
    on_launch_new: impl Fn(String, AgentTool) -> Message + 'a,
    on_configure: impl Fn(BindingScope, AgentTool) -> Message + 'a,
    theme: &'a ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    let primary = theme.text_primary.to_iced();
    let muted = theme.text_muted.to_iced();
    let hover_bg = theme.hover.to_iced();
    let pressed_bg = theme.pressed.to_iced();

    let label = row![
        tool_icon(
            ToolKind::from(agent.clone()),
            Some(primary),
            scale.text_size_sm(),
        ),
        text(agent.display_name())
            .size(scale.text_size_sm())
            .color(primary),
    ]
    .spacing(scale.padding_xs())
    .align_y(iced::Alignment::Center)
    .padding(Padding {
        top: scale.padding_xs(),
        right: scale.padding_sm(),
        bottom: scale.padding_xs(),
        left: scale.scale(28.0),
    });

    let project_id = project.project_id.clone();
    let launch_agent = agent.clone();
    let body = button(label)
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
                    radius: scale.border_radius_sm().into(),
                    ..Default::default()
                },
                ..Default::default()
            }
        })
        .on_press(on_launch_new(project_id, launch_agent));

    let gear_scope = BindingScope::Project {
        id: project.project_id.clone(),
        name: project.project_name.clone(),
    };
    let gear = button(
        container(gear_icon(muted, scale.scale(14.0))).padding(Padding {
            top: scale.padding_xs(),
            right: scale.padding_sm(),
            bottom: scale.padding_xs(),
            left: scale.padding_sm(),
        }),
    )
    .padding(0)
    .style(icon_button_style(theme, false, scale))
    .on_press(on_configure(gear_scope, agent));

    row![body, gear].align_y(iced::Alignment::Center).into()
}

/// A recent-location row: `<default-agent icon> <name> <badge>` body that
/// launches the location's last-used agent, a `⚙` configure entry, a `▾` toggle
/// revealing the per-agent submenu, and a trailing `×` that forgets the location.
/// A known-missing local directory instead shows a red `×`, muted name, and
/// red `missing` label; it stays removable but cannot launch or expand.
#[allow(clippy::too_many_arguments)]
fn location_row<'a, Message: Clone + 'a>(
    l: &'a LocationRow,
    is_expanded: bool,
    on_launch_location: impl Fn(ProjectTarget, String, AgentTool) -> Message + 'a,
    on_remove_location: impl Fn(ProjectTarget, String) -> Message + 'a,
    on_toggle_location_menu: impl Fn(String) -> Message + 'a,
    on_configure: impl Fn(BindingScope, AgentTool) -> Message + 'a,
    theme: &'a ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    let primary = theme.text_primary.to_iced();
    let muted = theme.text_muted.to_iced();
    let hover_bg = theme.hover.to_iced();
    let pressed_bg = theme.pressed.to_iced();
    let left = location_identity(l, theme, scale);

    let target_for_body = l.target.clone();
    let path_for_body = l.path.clone();
    let default_agent = l.default_agent.clone();
    let body = button(container(left).padding(Padding {
        top: scale.padding_xs(),
        right: scale.padding_sm(),
        bottom: scale.padding_xs(),
        left: scale.padding_sm(),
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
            text_color: primary,
            border: iced::Border {
                radius: scale.border_radius_sm().into(),
                ..Default::default()
            },
            ..Default::default()
        }
    });
    let body = if l.is_missing {
        body
    } else {
        body.on_press(on_launch_location(
            target_for_body,
            path_for_body,
            default_agent,
        ))
    };

    let gear_agent = l.default_agent.clone();
    let gear_scope = BindingScope::Location {
        target: l.target.clone(),
        path: l.path.clone(),
    };
    let gear = button(
        container(gear_icon(muted, scale.scale(14.0))).padding(Padding {
            top: scale.padding_xs(),
            right: scale.padding_sm(),
            bottom: scale.padding_xs(),
            left: scale.padding_sm(),
        }),
    )
    .padding(0)
    .style(icon_button_style(theme, false, scale))
    .on_press(on_configure(gear_scope, gear_agent));

    let path_for_toggle = l.path.clone();
    let toggle = button(
        container(chevron_icon(is_expanded, muted, scale.scale(14.0))).padding(Padding {
            top: scale.padding_xs(),
            right: scale.padding_sm(),
            bottom: scale.padding_xs(),
            left: scale.padding_sm(),
        }),
    )
    .padding(0)
    .style(icon_button_style(theme, false, scale))
    .on_press(on_toggle_location_menu(path_for_toggle));

    let target_for_remove = l.target.clone();
    let path_for_remove = l.path.clone();
    let remove = button(
        container(text("\u{00D7}").size(scale.text_size_md()).color(muted)).padding(Padding {
            top: scale.padding_xs(),
            right: scale.padding_sm(),
            bottom: scale.padding_xs(),
            left: scale.padding_sm(),
        }),
    )
    .padding(0)
    .style(icon_button_style(theme, false, scale))
    .on_press(on_remove_location(target_for_remove, path_for_remove));

    let mut actions = row![body].spacing(scale.padding_xs());
    if !l.is_missing {
        actions = actions.push(gear).push(toggle);
    }
    actions.push(remove).align_y(iced::Alignment::Center).into()
}

fn location_identity<'a, Message: 'a>(
    l: &'a LocationRow,
    theme: &ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    let primary = theme.text_primary.to_iced();
    let muted = theme.text_muted.to_iced();
    let error = theme.error.to_iced();
    let leading: Element<'a, Message> = if l.is_missing {
        text("\u{00D7}")
            .size(scale.text_size_md())
            .color(error)
            .into()
    } else {
        tool_icon(
            ToolKind::from(l.default_agent.clone()),
            Some(primary),
            scale.text_size_md(),
        )
    };
    let name_color = if l.is_missing { muted } else { primary };
    let mut identity = row![
        leading,
        text(&l.name).size(scale.text_size_md()).color(name_color),
    ]
    .spacing(scale.padding_xs())
    .align_y(iced::Alignment::Center);
    if let Some(badge) = &l.target_badge {
        identity = identity.push(text(badge).size(scale.text_size_xs()).color(muted));
    }
    if l.is_missing {
        identity = identity.push(text(tr("missing")).size(scale.text_size_xs()).color(error));
    }
    identity.into()
}

/// An indented submenu row launching a specific agent in the location.
fn location_submenu_row<'a, Message: Clone + 'a>(
    l: &'a LocationRow,
    agent: AgentTool,
    on_launch_location: impl Fn(ProjectTarget, String, AgentTool) -> Message + 'a,
    on_configure: impl Fn(BindingScope, AgentTool) -> Message + 'a,
    theme: &'a ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    let primary = theme.text_primary.to_iced();
    let muted = theme.text_muted.to_iced();
    let hover_bg = theme.hover.to_iced();
    let pressed_bg = theme.pressed.to_iced();

    let label = row![
        tool_icon(
            ToolKind::from(agent.clone()),
            Some(primary),
            scale.text_size_sm(),
        ),
        text(agent.display_name())
            .size(scale.text_size_sm())
            .color(primary),
    ]
    .spacing(scale.padding_xs())
    .align_y(iced::Alignment::Center)
    .padding(Padding {
        top: scale.padding_xs(),
        right: scale.padding_sm(),
        bottom: scale.padding_xs(),
        left: scale.scale(28.0),
    });

    let target = l.target.clone();
    let path = l.path.clone();
    let launch_agent = agent.clone();
    let body = button(label)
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
                    radius: scale.border_radius_sm().into(),
                    ..Default::default()
                },
                ..Default::default()
            }
        })
        .on_press(on_launch_location(target, path, launch_agent));

    let gear_scope = BindingScope::Location {
        target: l.target.clone(),
        path: l.path.clone(),
    };
    let gear = button(
        container(gear_icon(muted, scale.scale(14.0))).padding(Padding {
            top: scale.padding_xs(),
            right: scale.padding_sm(),
            bottom: scale.padding_xs(),
            left: scale.padding_sm(),
        }),
    )
    .padding(0)
    .style(icon_button_style(theme, false, scale))
    .on_press(on_configure(gear_scope, agent));

    row![body, gear].align_y(iced::Alignment::Center).into()
}

/// A full-width "open a fresh picker" row (Local folder / WSL folder / SSH
/// host), label in the accent color.
fn browse_entry<'a, Message: Clone + 'a>(
    label: &'static str,
    leading: Option<Element<'a, Message>>,
    on_press: Message,
    theme: &'a ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    let accent = theme.accent.to_iced();
    let hover_bg = theme.hover.to_iced();
    let pressed_bg = theme.pressed.to_iced();
    let mut content = row![].spacing(scale.padding_sm());
    if let Some(icon) = leading {
        content = content.push(icon);
    }
    content = content.push(text(tr(label)).size(scale.text_size_md()).color(accent));

    button(
        container(content.align_y(iced::Alignment::Center)).padding(Padding {
            top: scale.padding_xs(),
            right: scale.padding_sm(),
            bottom: scale.padding_xs(),
            left: scale.padding_sm(),
        }),
    )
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
            text_color: accent,
            border: iced::Border {
                radius: scale.border_radius_sm().into(),
                ..Default::default()
            },
            ..Default::default()
        }
    })
    .on_press(on_press)
    .into()
}

// ── Agent card (C3 layout) ────────────────────────────────────────────────

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
fn agent_card<'a, Message: Clone + 'a>(
    entry: &'a AgentDockEntry,
    on_click: Message,
    on_actions: Message,
    on_toggle_children: Message,
    on_connections: Message,
    children_expanded: bool,
    selected: bool,
    side_panel_width: f32,
    theme: &'a ThemeTokens,
    layout_scale: LayoutScale,
    anim_frame: u32,
    scheduled_inputs: &'a [ScheduledInput],
) -> Element<'a, Message> {
    let action_size = layout_scale.scale(26.0);
    let action_icon_size = layout_scale.scale(14.0);
    let body_right_padding = layout_scale.padding_sm();
    let action_button_right_padding = body_right_padding;
    let header_action_reserve = action_size + layout_scale.padding_sm();

    // Header: status dot + tool icon + project name · uptime.
    // For a linked-worktree session the project name is the main repo leaf
    // (git.worktree.repo) so multiple worktrees of one repo read as that repo;
    // otherwise it's the cwd's last path segment (the resolved project path for
    // SSH, the local cwd otherwise). The full cwd (+ model) shows on hover.
    let icon_color = theme.text_primary.to_iced();
    let project_name = entry
        .git
        .as_ref()
        .and_then(|g| g.worktree.as_ref())
        .map_or_else(
            || muxdock_core::project_view::last_path_segment(&entry.cwd).to_string(),
            |wt| wt.repo.clone(),
        );
    let uptime = format_uptime(entry.last_activity, std::time::SystemTime::now());
    // Uptime label, prefixed with a stopwatch glyph (embedded SVG — system
    // fonts carry no reliable stopwatch). Icon + text use the same md size as
    // the tool icon and project name, so the whole header row is one size and
    // centers cleanly on a single line; the muted tone keeps the time
    // secondary to the project name.
    let uptime_muted = theme.text_muted.to_iced();
    let uptime_size = layout_scale.text_size_md();
    let uptime_label = row![
        stopwatch_icon(uptime_muted, uptime_size),
        text(uptime).size(uptime_size).color(uptime_muted),
    ]
    .spacing(layout_scale.padding_xs())
    .align_y(iced::Alignment::Center);
    let status_el = if entry.status == AgentStatus::Running {
        running_sparkle(anim_frame, SemanticTone::Running, theme, layout_scale)
    } else {
        status_dot(agent_tone(entry.status), true, theme, layout_scale)
    };
    // Header: status · tool icon · project name · (SSH host) · uptime. For an
    // SSH target the host (server icon + hostname, `user@` prefix stripped) is
    // shown right after the project name, so a remote card reads e.g.
    // "mytrade [host] homebox" at a glance. Local cards show no host.
    let mut header_row = row![
        status_el,
        tool_icon(entry.tool, Some(icon_color), layout_scale.text_size_md()),
        text(project_name)
            .size(layout_scale.text_size_md())
            .color(theme.text_primary.to_iced()),
    ]
    .spacing(layout_scale.padding_sm())
    .align_y(iced::Alignment::Center);
    if matches!(
        entry.host.target_kind,
        muxdock_core::profile::TargetKind::Ssh
    ) {
        let host = ssh_display_host(&entry.host.label);
        if !host.is_empty() {
            let muted = theme.text_muted.to_iced();
            let md = layout_scale.text_size_md();
            header_row = header_row.push(
                row![host_icon(muted, md), text(host).size(md).color(muted)]
                    .spacing(layout_scale.padding_xs())
                    .align_y(iced::Alignment::Center),
            );
        }
    }
    header_row = header_row
        .push(container(text("")).width(Length::Fill))
        .push(uptime_label);

    // Tooltip target: the full cwd, plus model when present. For SSH, prefix the
    // `user@host:` (the full host_arg, e.g. "carol@nova:/home/carol/git/sl") so
    // the hint reads like the scp/ssh address, not just the bare remote path.
    let mut full_path = if matches!(
        entry.host.target_kind,
        muxdock_core::profile::TargetKind::Ssh
    ) {
        format!("{}:{}", entry.host.label, entry.cwd)
    } else {
        entry.cwd.clone()
    };
    if let Some(ref prov) = entry.provider {
        full_path.push_str(" \u{00B7} ");
        full_path.push_str(&prov.model);
    }
    // The action chevron is overlaid inside the identity row. Reserve its
    // footprint on that row only so it cannot cover the uptime; lower rows use
    // the card's normal right padding and reclaim the space beneath it.
    let header = hover_tooltip(
        container(header_row).width(Length::Fill).padding(Padding {
            top: 0.0,
            right: header_action_reserve,
            bottom: 0.0,
            left: 0.0,
        }),
        full_path,
        theme,
        layout_scale,
    );

    let mut card_col = column![header].spacing(layout_scale.padding_xs());

    if let Some(ref status) = entry.live_share {
        card_col = card_col.push(live_share_line(status, theme, layout_scale));
    }

    // Model + context-window + effort line for every model-backed agent.
    if let Some(line) = model_effort_line(entry, theme, layout_scale) {
        card_col = card_col.push(line);
    }

    // Git line: branch-icon + "main +42 −10 ↑3" with green insertions / red deletions.
    // Worktree name is appended inline when the cwd is a linked worktree.
    if let Some(ref git) = entry.git {
        card_col = card_col.push(git_line(git, theme, layout_scale));
    }

    // Prefer Codex's live footer after an in-TUI session switch. Otherwise use
    // the rollout's baseline-adjusted formula and exact token-count tooltip.
    if let Some((pct, tooltip)) =
        context_meter_display(entry.tool, entry.usage, entry.context_used_percent)
    {
        let meter = meter_row("context", pct, 6.0, None, theme, layout_scale);
        card_col = card_col.push(hover_tooltip(meter, tooltip, theme, layout_scale));
    }

    // Subscription quota (5h / week), width-responsive: wide → both meter bars
    // on one row (each half the width); narrow → the compact text line, unless
    // only one window is known, which gets a full-width bar. Countdown is live
    // against the wall clock (the card rebuilds frequently).
    if let Some(sub) = entry.subscription {
        let now_secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs())
            .cast_signed();
        let windows =
            usize::from(sub.five_hour_pct.is_some()) + usize::from(sub.week_pct.is_some());
        if quota_show_bars(side_panel_width, windows) {
            let suffix = |resets: Option<i64>| {
                resets
                    .and_then(|t| format_reset_in(t, now_secs))
                    .map(|r| format!("({r})"))
            };
            let five = sub.five_hour_pct.map(|p| {
                meter_row(
                    "5h",
                    p,
                    6.0,
                    suffix(sub.five_hour_resets_at),
                    theme,
                    layout_scale,
                )
            });
            let week = sub.week_pct.map(|p| {
                meter_row(
                    "week",
                    p,
                    6.0,
                    suffix(sub.week_resets_at),
                    theme,
                    layout_scale,
                )
            });
            // Both bars on one row, each taking half the width.
            let mut bar_row = row![].spacing(layout_scale.padding_md());
            let mut pushed = false;
            for m in [five, week].into_iter().flatten() {
                bar_row = bar_row.push(container(m).width(Length::FillPortion(1)));
                pushed = true;
            }
            if pushed {
                card_col = card_col.push(bar_row);
            }
        } else if let Some(line) = quota_line(&sub, now_secs, theme, layout_scale) {
            card_col = card_col.push(line);
        }
    }

    if let Some(schedule) = scheduled_inputs.iter().find(|schedule| {
        schedule.session_idx == entry.session_idx
            && schedule.repeat_origin.is_none()
            && (schedule.state.is_active()
                || (schedule.repeat.is_some() && schedule.state == ScheduledInputState::Paused))
    }) {
        card_col = card_col.push(scheduled_input_line(schedule, theme, layout_scale));
    }

    // Session Connect peers (ADR-0267); the line opens the connect dialog.
    if let Some(ref connections) = entry.connections {
        card_col = card_col.push(connection_line(
            connections,
            on_connections,
            theme,
            layout_scale,
        ));
    }

    // Balance fallback row (when present).
    if let Some(ref bal) = entry.balance {
        let balance_text = format_balance(bal);
        if !balance_text.is_empty() {
            card_col = card_col.push(
                text(balance_text)
                    .size(layout_scale.text_size_sm())
                    .color(theme.text_muted.to_iced()),
            );
        }
    }

    // Footer: session summary + task subject + live activity (the "what is it
    // doing" block). Provider session/thread names and task are shown whenever
    // present; the action line is shown only while the session
    // is working, so a quiet/loaded session never shows a stale "Edit · X"
    // implying it's busy.
    if let Some(ref act) = entry.activity {
        if let Some(ref summary) = act.summary {
            // Secondary grey, not the tool brand color: Claude's brand is a
            // coral/red (#D97757) that reads as an error on a plain name line.
            // The header sparkle icon already carries the tool's brand identity.
            card_col = card_col.push(summary_line(
                summary,
                theme.text_secondary.to_iced(),
                layout_scale,
            ));
        }
        if let Some(ref task) = act.task {
            // The user prompt is quiet context — muted, not brand. Only the
            // live working line keeps the accent/spinner colour.
            card_col = card_col.push(task_line(task, theme.text_muted.to_iced(), layout_scale));
        }
        let is_working = matches!(
            entry.status,
            AgentStatus::Running | AgentStatus::WaitingForInput | AgentStatus::WaitingForShell
        );
        let children = running_children(&act.child_agents);
        let running = children.clone().count();
        let has_detailed_children = is_working && running > 0;
        if has_detailed_children {
            card_col = card_col.push(child_agents_summary(
                running,
                children_expanded,
                on_toggle_children,
                theme,
                layout_scale,
            ));
            if children_expanded {
                card_col = card_col.push(child_agent_details(children, theme, layout_scale));
            }
        }
        if is_working {
            // Prefer the in-flight subagent line over the generic `Task · …`
            // action line: while a subagent runs it *is* the latest tool_use, so
            // showing both would duplicate it. The subagent line is two-tone
            // (type accent, description secondary); the plain action line is
            // secondary, one step up from the muted task line.
            if has_detailed_children {
                // The disclosure summary replaces the redundant parent spawn
                // action while detailed child records are available.
            } else if let Some(ref sa) = act.subagent {
                card_col = card_col.push(subagent_line(sa, theme, layout_scale));
            } else if let Some(ref action) = act.action {
                card_col = card_col.push(activity_line(
                    action,
                    theme.text_secondary.to_iced(),
                    layout_scale,
                ));
            }
        }
        // Claude's live status line ("Photosynthesizing… (3m 13s · ↓ 10.1k
        // tokens)"), bottom-most. Only while working — it's a present-tense
        // scrape that vanishes the instant the turn ends.
        if is_working && let Some(ref w) = act.working {
            card_col = card_col.push(working_line(w, act.working_color, theme, layout_scale));
        }
    }

    if let Some(count) = entry.background_terminals {
        let noun = if count == 1 { "terminal" } else { "terminals" };
        let size = layout_scale.text_size_sm();
        card_col = card_col
            .push(
                text(format!("{count} background {noun} running"))
                    .size(size)
                    .color(theme.accent.to_iced()),
            )
            .push(
                text("/ps to view · /stop to close")
                    .size(size)
                    .color(theme.text_secondary.to_iced()),
            );
    }

    // Selection drives the card's fill + border (matching the reference):
    // selected → accent-tinted fill with an accent border wrapping the card;
    // unselected → flat on the panel, a subtle hover fill on pointer-over.
    let accent = theme.accent.to_iced();
    let selected_bg = with_alpha(theme.accent, 0.14).to_iced();
    let hover_bg = theme.hover.to_iced();
    let radius = layout_scale.border_radius_sm();
    let border_w = layout_scale.border_thin();

    let body = container(card_col).padding(Padding {
        top: layout_scale.padding_md(),
        right: body_right_padding,
        bottom: layout_scale.padding_md(),
        left: layout_scale.padding_sm(),
    });

    let select_button = button(body)
        .width(Length::Fill)
        .padding(0)
        .style(move |_t, status| {
            let (bg, border_color) = if selected {
                (selected_bg, accent)
            } else {
                match status {
                    button::Status::Hovered | button::Status::Pressed => {
                        (hover_bg, Color::TRANSPARENT)
                    }
                    _ => (Color::TRANSPARENT, Color::TRANSPARENT),
                }
            };
            button::Style {
                background: Some(iced::Background::Color(bg)),
                border: iced::Border {
                    color: border_color,
                    width: border_w,
                    radius: radius.into(),
                },
                ..Default::default()
            }
        })
        .on_press(on_click);

    let action_icon = chevron_icon(false, theme.text_muted.to_iced(), action_icon_size);
    let action_button = button(
        container(action_icon)
            .width(Length::Fixed(action_size))
            .height(Length::Fixed(action_size))
            .center_x(Length::Fixed(action_size))
            .center_y(Length::Fixed(action_size)),
    )
    .width(Length::Fixed(action_size))
    .height(Length::Fixed(action_size))
    .padding(0)
    .style(icon_button_style(theme, false, layout_scale))
    .on_press(on_actions);
    let action_button = hover_tooltip(
        action_button,
        tr("Session actions").to_string(),
        theme,
        layout_scale,
    );

    let action_layer = container(action_button)
        .width(Length::Fill)
        .padding(Padding {
            top: layout_scale.padding_sm(),
            right: action_button_right_padding,
            bottom: 0.0,
            left: 0.0,
        })
        .align_x(iced::alignment::Horizontal::Right)
        .align_y(iced::alignment::Vertical::Top);

    stack![select_button, action_layer].into()
}

/// The card's Session Connect line (ADR-0267), e.g. "⇄ vega, kestrel (paused)
/// · 2 waiting" in English and "⇄ vega、kestrel（已暂停） · 2 条等待中" in
/// Simplified Chinese, in the current UI language.
#[must_use]
pub fn connection_line_text(line: &ConnectionLine) -> String {
    connection_line_text_in(language(), line)
}

fn connection_line_text_in(lang: UiLanguage, line: &ConnectionLine) -> String {
    let separator = match lang {
        UiLanguage::English => ", ",
        UiLanguage::SimplifiedChinese => "、",
    };
    let peers = line
        .peers
        .iter()
        .map(|name| {
            if line.paused.contains(name) {
                translate(lang, "{peer} (paused)").replace("{peer}", name)
            } else {
                name.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(separator);
    let mut label = format!("⇄ {peers}");
    if line.waiting > 0 {
        let waiting = translate(lang, "{n} waiting").replace("{n}", &line.waiting.to_string());
        let _ = write!(label, " · {waiting}");
    }
    label.trim_end().to_string()
}

/// Muted, clickable Session Connect line. Its own button captures the press,
/// so clicking it opens the connect dialog without selecting the card.
fn connection_line<'a, Message: Clone + 'a>(
    line: &ConnectionLine,
    on_press: Message,
    theme: &ThemeTokens,
    layout_scale: LayoutScale,
) -> Element<'a, Message> {
    let hover = theme.hover.to_iced();
    let radius = layout_scale.border_radius_sm();
    button(
        text(connection_line_text(line))
            .size(layout_scale.text_size_sm())
            .color(theme.text_muted.to_iced()),
    )
    .width(Length::Fill)
    .padding(Padding {
        top: layout_scale.padding_xs(),
        right: layout_scale.padding_xs(),
        bottom: layout_scale.padding_xs(),
        left: 0.0,
    })
    .style(move |_theme, status| button::Style {
        background: matches!(status, button::Status::Hovered | button::Status::Pressed)
            .then_some(iced::Background::Color(hover)),
        border: iced::Border {
            radius: radius.into(),
            ..Default::default()
        },
        ..Default::default()
    })
    .on_press(on_press)
    .into()
}

fn scheduled_input_line<'a, Message: 'a>(
    schedule: &ScheduledInput,
    theme: &ThemeTokens,
    layout_scale: LayoutScale,
) -> Element<'a, Message> {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| {
            i64::try_from(duration.as_millis().min(i64::MAX as u128)).unwrap_or(i64::MAX)
        });
    let delta = schedule.due_at_ms.saturating_sub(now_ms);
    let due = if schedule.state == ScheduledInputState::Paused {
        tr("Paused").to_string()
    } else if delta <= 0 {
        tr("Due now").to_string()
    } else {
        let minutes = (delta / 60_000).max(1);
        if minutes < 60 {
            format!("in {minutes} min")
        } else {
            format!("in {} h {} min", minutes / 60, minutes % 60)
        }
    };
    let state = match schedule.state {
        ScheduledInputState::WaitingForAgent => " · waiting",
        ScheduledInputState::Sending => " · sending",
        _ => "",
    };
    let repeat = schedule.repeat.as_ref().map_or_else(String::new, |repeat| {
        let progress = if repeat.max_sends.is_some() {
            format!(
                " · {}",
                crate::scheduled_input::repeat_sent_progress(repeat)
            )
        } else {
            String::new()
        };
        format!(
            "{}{progress} · ",
            crate::scheduled_input::repeat_interval_label(repeat.interval_ms)
        )
    });
    row![
        text(format!("⏱ {repeat}{due}{state}"))
            .size(layout_scale.text_size_xs())
            .color(theme.accent.to_iced()),
        text(format!(" · {}", schedule.preview(44)))
            .size(layout_scale.text_size_xs())
            .color(theme.text_muted.to_iced()),
    ]
    .spacing(layout_scale.padding_xs())
    .align_y(iced::Alignment::Center)
    .into()
}

/// Purple of a joined (client) Live Share line. Themes carry no purple token,
/// and their ANSI magenta is pink in Dracula and Solarized, so the hue is fixed
/// and only its lightness follows the theme's appearance.
fn live_share_client_color(theme: &ThemeTokens) -> muxdock_theme::Color {
    const fn rgb8(r: u8, g: u8, b: u8) -> muxdock_theme::Color {
        muxdock_theme::Color::rgb(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0)
    }
    match theme.appearance {
        muxdock_theme::ThemeAppearance::Dark => rgb8(0xB3, 0x92, 0xF0),
        muxdock_theme::ThemeAppearance::Light => rgb8(0x82, 0x50, 0xDF),
    }
}

/// Label and colour of a card's Live Share line. The host side (this machine
/// shares the session) is green and the client side (a tab joined through the
/// relay) is purple, so the two roles read apart at a glance.
fn live_share_label_and_color(
    status: &LiveShareStatus,
    theme: &ThemeTokens,
) -> (String, muxdock_theme::Color) {
    match status {
        LiveShareStatus::Connecting => ("Live Share · connecting…".to_owned(), theme.accent),
        LiveShareStatus::Sharing {
            connected_viewers,
            active_viewers,
        } => {
            let presence = match (*active_viewers, *connected_viewers) {
                (0, 0) => "waiting for viewers".to_owned(),
                (active, connected) if active == connected => {
                    let noun = if connected == 1 { "viewer" } else { "viewers" };
                    format!("{connected} active {noun}")
                }
                (active, connected) => format!("{active} active / {connected} connected"),
            };
            (format!("Live Share · shared · {presence}"), theme.success)
        }
        LiveShareStatus::SharingEnded => ("Live Share · sharing ended".to_owned(), theme.warning),
        LiveShareStatus::RelayConnected => (
            "Live Share · relay connected".to_owned(),
            live_share_client_color(theme),
        ),
        LiveShareStatus::RelayEnded => ("Live Share · relay ended".to_owned(), theme.warning),
    }
}

fn live_share_line<'a, Message: 'a>(
    status: &LiveShareStatus,
    theme: &ThemeTokens,
    layout_scale: LayoutScale,
) -> Element<'a, Message> {
    let (label, color) = live_share_label_and_color(status, theme);
    let color = color.to_iced();
    row![
        crate::tool_icon::live_share_icon(color, layout_scale.text_size_sm()),
        text(tr_owned(label))
            .size(layout_scale.text_size_sm())
            .color(color),
    ]
    .spacing(layout_scale.padding_xs())
    .align_y(iced::Alignment::Center)
    .into()
}

// ── Card sub-widgets ──────────────────────────────────────────────────────

/// The git status line as colored segments: branch + ahead/behind in the
/// secondary text color, `+ins` in success green, `−del` in error red.
/// Counts are appended only when nonzero.
fn git_line<'a, Message: 'a>(
    git: &GitInfo,
    theme: &ThemeTokens,
    layout_scale: LayoutScale,
) -> Element<'a, Message> {
    let size = layout_scale.text_size_sm();
    let secondary = theme.text_secondary.to_iced();
    let mut segs = row![
        git_branch_icon(secondary, size),
        text(git.branch.clone()).size(size).color(secondary),
    ]
    .spacing(layout_scale.padding_xs())
    .align_y(iced::Alignment::Center);
    if git.insertions > 0 {
        segs = segs.push(
            text(format!("+{}", git.insertions))
                .size(size)
                .color(theme.success.to_iced()),
        );
    }
    if git.deletions > 0 {
        segs = segs.push(
            text(format!("\u{2212}{}", git.deletions))
                .size(size)
                .color(theme.error.to_iced()),
        );
    }
    if git.ahead > 0 {
        segs = segs.push(
            text(format!("\u{2191}{}", git.ahead))
                .size(size)
                .color(secondary),
        );
    }
    if git.behind > 0 {
        segs = segs.push(
            text(format!("\u{2193}{}", git.behind))
                .size(size)
                .color(secondary),
        );
    }
    if let Some(ref wt) = git.worktree {
        segs = segs.push(text(" \u{00B7} ").size(size).color(secondary));
        segs = segs.push(worktree_icon(secondary, size));
        segs = segs.push(text(wt.name.clone()).size(size).color(secondary));
    }
    segs.into()
}

/// Trim + clip a card string to `max` chars on a char boundary, appending `…`
/// when cut. Card rows are ~30 cols; this keeps the footer to a single line.
fn clip_card_text(s: &str, max: usize) -> String {
    let s = s.trim();
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max).collect();
    out.push('…');
    out
}

/// The provider's current session/thread name, one line, unquoted, painted in
/// secondary text (a neutral label rather than a tool brand color).
fn summary_line<'a, Message: 'a>(
    summary: &str,
    color: Color,
    layout_scale: LayoutScale,
) -> Element<'a, Message> {
    text(clip_card_text(summary, 42))
        .size(layout_scale.text_size_sm())
        .color(color)
        .into()
}

/// The task subject row: the latest user prompt, unquoted, painted in muted
/// text (quiet context — only the live working line keeps the accent colour).
fn task_line<'a, Message: 'a>(
    task: &str,
    color: Color,
    layout_scale: LayoutScale,
) -> Element<'a, Message> {
    text(clip_card_text(task, 42))
        .size(layout_scale.text_size_sm())
        .color(color)
        .into()
}

/// The live-activity row: activity icon + the raw `"<Tool> · <input>"` string,
/// painted in secondary text. Rendered only while the session is working.
fn activity_line<'a, Message: 'a>(
    action: &str,
    color: Color,
    layout_scale: LayoutScale,
) -> Element<'a, Message> {
    let size = layout_scale.text_size_sm();
    row![
        activity_icon(color, size),
        text(clip_card_text(action, 40)).size(size).color(color),
    ]
    .spacing(layout_scale.padding_xs())
    .align_y(iced::Alignment::Center)
    .into()
}

/// The in-flight subagent row: a ↳ icon + the subagent type(s), painted
/// two-tone. A single subagent shows `<Type> · <description>` (type in accent,
/// description in secondary); a parallel dispatch shows the comma-joined type
/// list in accent (no descriptions). Rendered only while the session is working,
/// in place of the generic `Task · …` action line.
fn subagent_line<'a, Message: 'a>(
    sa: &muxdock_core::agent_dock::SubagentActivity,
    theme: &ThemeTokens,
    layout_scale: LayoutScale,
) -> Element<'a, Message> {
    let size = layout_scale.text_size_sm();
    let accent = theme.accent.to_iced();
    let secondary = theme.text_secondary.to_iced();
    let mut segs = row![crate::tool_icon::subagent_icon(accent, size)]
        .spacing(layout_scale.padding_xs())
        .align_y(iced::Alignment::Center);
    if sa.kinds.len() == 1 {
        // Single subagent: type (accent) · description (secondary).
        segs = segs.push(text(sa.kinds[0].clone()).size(size).color(accent));
        if let Some(ref desc) = sa.description {
            segs = segs.push(
                text(format!(" · {}", clip_card_text(desc, 32)))
                    .size(size)
                    .color(secondary),
            );
        }
    } else {
        // Parallel dispatch: comma-joined type list, all accent.
        segs = segs.push(
            text(clip_card_text(&sa.kinds.join(", "), 40))
                .size(size)
                .color(accent),
        );
    }
    segs.into()
}

// Codex reports children across the entire parent thread, including past turns.
fn running_children(children: &[ChildAgentInfo]) -> impl Iterator<Item = &ChildAgentInfo> + Clone {
    children
        .iter()
        .filter(|child| child.status == ChildAgentStatus::Running)
}

fn child_agents_summary<'a, Message: Clone + 'a>(
    running: usize,
    expanded: bool,
    on_toggle: Message,
    theme: &ThemeTokens,
    layout_scale: LayoutScale,
) -> Element<'a, Message> {
    let noun = if running == 1 { "agent" } else { "agents" };
    let label = format!("{running} {noun} running");
    let size = layout_scale.text_size_sm();
    let accent = theme.accent.to_iced();
    let muted = theme.text_muted.to_iced();
    let hover = theme.hover.to_iced();
    let content = row![
        crate::tool_icon::subagent_icon(accent, size),
        text(tr_owned(label))
            .size(size)
            .color(theme.text_secondary.to_iced()),
        Space::new().width(Length::Fill),
        chevron_icon(expanded, muted, size),
    ]
    .spacing(layout_scale.padding_xs())
    .align_y(iced::Alignment::Center);
    button(content)
        .width(Length::Fill)
        .padding(Padding {
            top: layout_scale.padding_xs(),
            right: layout_scale.padding_xs(),
            bottom: layout_scale.padding_xs(),
            left: 0.0,
        })
        .style(move |_theme, status| button::Style {
            background: matches!(status, button::Status::Hovered | button::Status::Pressed)
                .then_some(iced::Background::Color(hover)),
            border: iced::Border {
                radius: layout_scale.border_radius_sm().into(),
                ..Default::default()
            },
            ..Default::default()
        })
        .on_press(on_toggle)
        .into()
}

fn child_agent_details<'a, 'b, Message: 'a>(
    children: impl Iterator<Item = &'b ChildAgentInfo>,
    theme: &ThemeTokens,
    layout_scale: LayoutScale,
) -> Element<'a, Message> {
    let size = layout_scale.text_size_sm();
    let mut rows = column![].spacing(layout_scale.padding_xs());
    for child in children {
        let mut identity = row![
            Space::new().width(Length::Fixed(layout_scale.padding_md())),
            text(clip_card_text(&child.name, 18))
                .size(size)
                .color(theme.text_primary.to_iced()),
        ]
        .spacing(layout_scale.padding_xs())
        .align_y(iced::Alignment::Center);
        if let Some(role) = child.role.as_deref().filter(|role| *role != child.name) {
            identity = identity.push(
                text(format!("· {}", clip_card_text(role, 14)))
                    .size(size)
                    .color(theme.text_muted.to_iced()),
            );
        }
        identity = identity
            .push(Space::new().width(Length::Fill))
            .push(text(tr("running")).size(size).color(theme.accent.to_iced()));
        rows = rows.push(identity);
        for detail in [
            child.task.as_deref(),
            child
                .action
                .as_deref()
                .filter(|action| Some(*action) != child.task.as_deref()),
        ]
        .into_iter()
        .flatten()
        {
            rows = rows.push(
                row![
                    Space::new().width(Length::Fixed(layout_scale.padding_xl())),
                    text(clip_card_text(detail, 42))
                        .size(size)
                        .color(theme.text_muted.to_iced()),
                ]
                .align_y(iced::Alignment::Center),
            );
        }
    }
    rows.into()
}

/// The live working row: Claude Code's scraped status line, kept **verbatim**
/// including its leading spinner glyph (`"✳ Photosynthesizing… (3m 13s · ↓ 10.1k
/// tokens)"`), painted in the **same colour the grid renders the spinner** so it
/// mirrors the CLI exactly. `color` is the foreground of that line's leading
/// glyph scraped off the grid (`None`, or a `Default` colour, falls back to the
/// theme accent). Rendered only while the session is working.
///
/// Claude cycles the spinner glyph frame to frame (`✶ → ✳ → ✻ …`); those glyphs
/// have **different widths in the proportional UI font**, so rendering the whole
/// line as one text shifts everything after the glyph left/right each frame. The
/// CLI doesn't wobble because its grid is monospace. We reproduce that by pinning
/// the leading glyph in a **fixed-width slot** and laying the rest of the line
/// after it, so the text always starts at the same x.
fn working_line<'a, Message: 'a>(
    working: &str,
    color: Option<muxdock_core::vt::Color>,
    theme: &ThemeTokens,
    layout_scale: LayoutScale,
) -> Element<'a, Message> {
    let size = layout_scale.text_size_sm();
    let fg = match color {
        Some(term) if term != muxdock_core::vt::Color::Default => {
            let rgba = crate::quad_builder::resolve_color(theme, term, true);
            iced::Color::from_rgba(rgba[0], rgba[1], rgba[2], rgba[3])
        }
        _ => theme.accent.to_iced(),
    };
    let mut chars = working.chars();
    let lead = chars.next();
    // Treat a non-alphanumeric, non-space leading char as the spinner glyph.
    if let Some(glyph) = lead.filter(|c| !c.is_alphanumeric() && !c.is_whitespace()) {
        let rest = chars.as_str().trim_start();
        let slot = container(text(glyph.to_string()).size(size).color(fg))
            .center_x(Length::Fixed((size * 1.1).ceil()));
        return row![slot, text(clip_card_text(rest, 40)).size(size).color(fg)]
            .spacing(layout_scale.padding_xs())
            .align_y(iced::Alignment::Center)
            .into();
    }
    // No spinner glyph (unexpected) — render the line as-is.
    text(clip_card_text(working, 42))
        .size(size)
        .color(fg)
        .into()
}

/// A labeled horizontal meter: "<label> [====    ] <pct>% used". `pct` is
/// clamped to 0..=100; fill color follows [`meter_fill_color`]. `height`
/// is the track height in logical pixels (callers emphasize a meter by
/// passing a taller value).
fn meter_row<'a, Message: 'a>(
    label: &'static str,
    pct: f32,
    height: f32,
    suffix: Option<String>,
    theme: &ThemeTokens,
    layout_scale: LayoutScale,
) -> Element<'a, Message> {
    let pct = pct.clamp(0.0, 100.0);
    let fill = meter_fill_color(pct, theme);
    let track_bg = theme.border_subtle.to_iced();
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let filled = pct.round() as u16;
    let empty = 100u16.saturating_sub(filled);
    let bar = container(
        row![
            container(text(""))
                .width(Length::FillPortion(filled.max(1)))
                .height(Length::Fill)
                .style(move |_t| iced::widget::container::Style {
                    background: Some(iced::Background::Color(fill)),
                    border: iced::Border {
                        radius: 3.0.into(),
                        ..Default::default()
                    },
                    ..Default::default()
                }),
            container(text(""))
                .width(Length::FillPortion(empty.max(1)))
                .height(Length::Fill),
        ]
        .spacing(0),
    )
    .height(Length::Fixed(height))
    .style(move |_t| iced::widget::container::Style {
        background: Some(iced::Background::Color(track_bg)),
        border: iced::Border {
            radius: 3.0.into(),
            ..Default::default()
        },
        ..Default::default()
    });
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let pct_label = format!("{}%", pct.round() as u32);
    // Label hugs its text so the bar sits right after it — just the row's
    // standard spacing, not a wide fixed column. (context / 5h / week no longer
    // share a left edge: context is a full-width row, 5h/week split a one-line
    // row, so the old alignment column only left a big gap after short labels.)
    let mut row = row![
        text(tr(label))
            .size(layout_scale.text_size_xs())
            .color(theme.text_muted.to_iced()),
        container(bar).width(Length::Fill),
        text(pct_label)
            .size(layout_scale.text_size_xs())
            .color(theme.text_secondary.to_iced()),
    ]
    .spacing(layout_scale.padding_xs())
    .align_y(iced::Alignment::Center);
    if let Some(s) = suffix {
        row = row.push(
            text(s)
                .size(layout_scale.text_size_xs())
                .color(theme.text_muted.to_iced()),
        );
    }
    row.into()
}

/// Wrap `content` in a tooltip that reveals `tip` (e.g. the full cwd or an
/// exact token count) on pointer-over, styled to match the activity-bar tips.
fn hover_tooltip<'a, Message: 'a>(
    content: impl Into<Element<'a, Message>>,
    tip: String,
    theme: &ThemeTokens,
    layout_scale: LayoutScale,
) -> Element<'a, Message> {
    let bg = theme.bg_overlay.to_iced();
    let fg = theme.text_primary.to_iced();
    tooltip(
        content,
        container(text(tip).size(layout_scale.text_size_sm()).color(fg))
            .padding(Padding::from([
                layout_scale.padding_xs(),
                layout_scale.padding_sm(),
            ]))
            .style(move |_t| iced::widget::container::Style {
                background: Some(iced::Background::Color(bg)),
                border: iced::Border {
                    radius: layout_scale.border_radius_sm().into(),
                    ..Default::default()
                },
                ..Default::default()
            }),
        tooltip::Position::Top,
    )
    .into()
}

// ── Helpers ─────────────────────────────────────────────────────────────────

fn format_balance(bal: &muxdock_core::provider::BalanceInfo) -> String {
    match (bal.remaining, bal.total) {
        (Some(rem), Some(tot)) => format!("{}{:.2} / {}{:.2}", bal.unit, rem, bal.unit, tot),
        (Some(rem), None) => format!("{}{:.2}", bal.unit, rem),
        _ => String::new(),
    }
}

/// Fill color for a meter at `pct` (0..=100): text_muted normally, warning
/// at ≥80%, error at ≥95%. Returned as an `iced::Color` ready for use.
fn meter_fill_color(pct: f32, theme: &ThemeTokens) -> Color {
    if pct >= 95.0 {
        theme.error.to_iced()
    } else if pct >= 80.0 {
        theme.warning.to_iced()
    } else {
        theme.text_muted.to_iced()
    }
}

/// Human uptime since `start`, measured against `now`. "45s", "23m",
/// "1h04m", "2d". Returns "0s" if `start` is in the future.
fn format_uptime(start: std::time::SystemTime, now: std::time::SystemTime) -> String {
    let secs = now.duration_since(start).map_or(0, |d| d.as_secs());
    if secs < 60 {
        format!("{secs}s")
    } else if secs < 3_600 {
        format!("{}m", secs / 60)
    } else if secs < 86_400 {
        format!("{}h{:02}m", secs / 3_600, (secs % 3_600) / 60)
    } else {
        format!("{}d", secs / 86_400)
    }
}

/// Format token usage as e.g. "45.2k / 200k tokens · 23%", or
/// "12.3k tokens" when no limit is known. Whole-thousands drop the
/// decimal (200_000 → "200k"); millions abbreviate to "M".
///
/// The raw `used` / `limit` counts are shown verbatim, but the percentage
/// uses the tool's baseline-adjusted formula (via `baseline`) so it matches
/// the meter and the figure the tool prints itself.
fn format_tokens(usage: SessionUsage, baseline: u64) -> String {
    if usage.limit_tokens > 0 {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let pct = usage.context_used_percent(baseline) as u32;
        format!(
            "{} / {} tokens \u{00B7} {}%",
            humanise_tokens(usage.used_tokens),
            humanise_tokens(usage.limit_tokens),
            pct
        )
    } else {
        format!("{} tokens", humanise_tokens(usage.used_tokens))
    }
}

fn context_meter_display(
    tool: ToolKind,
    usage: Option<SessionUsage>,
    reported_percent: Option<u8>,
) -> Option<(f32, String)> {
    if tool == ToolKind::Codex
        && let Some(percent) = reported_percent.filter(|percent| *percent <= 100)
    {
        return Some((
            f32::from(percent),
            format!("{percent}% context used · Codex"),
        ));
    }
    let usage = usage.filter(|usage| usage.limit_tokens > 0)?;
    let baseline = tool.context_baseline_tokens();
    Some((
        usage.context_used_percent(baseline),
        format_tokens(usage, baseline),
    ))
}

/// Abbreviate a token count: 950 → "950", 45_200 → "45.2k",
/// 200_000 → "200k", 1_200_000 → "1.2M". Whole units drop the decimal.
fn humanise_tokens(n: u64) -> String {
    if n < 1_000 {
        return n.to_string();
    }
    if n < 1_000_000 {
        if n.is_multiple_of(1_000) {
            return format!("{}k", n / 1_000);
        }
        #[allow(clippy::cast_precision_loss)]
        let k = n as f64 / 1_000.0;
        return format!("{k:.1}k");
    }
    if n.is_multiple_of(1_000_000) {
        return format!("{}M", n / 1_000_000);
    }
    #[allow(clippy::cast_precision_loss)]
    let m = n as f64 / 1_000_000.0;
    format!("{m:.1}M")
}

/// The model + effort line (card tier 2): "<model> · <ctx-window> · <effort>",
/// e.g. "Opus 4.8 · 1M · xhigh". The context-window marker comes from the
/// already-known usage limit. Returns `None` when no model is known.
fn model_effort_line<'a, Message: 'a>(
    entry: &AgentDockEntry,
    theme: &ThemeTokens,
    layout_scale: LayoutScale,
) -> Option<Element<'a, Message>> {
    if !matches!(
        entry.tool,
        ToolKind::ClaudeCode | ToolKind::Codex | ToolKind::OpenCode
    ) {
        return None;
    }
    let model = entry.model.as_deref().filter(|m| !m.is_empty())?;
    let mut parts = vec![humanize_model(model)];
    if let Some(u) = entry.usage
        && u.limit_tokens > 0
    {
        parts.push(humanise_tokens(u.limit_tokens));
    }
    if let Some(e) = entry.effort.as_deref().filter(|e| !e.is_empty()) {
        parts.push(e.to_lowercase());
    }
    Some(
        text(parts.join(" \u{00B7} "))
            .size(layout_scale.text_size_xs())
            .color(theme.text_muted.to_iced())
            .into(),
    )
}

/// Humanize a Claude model id for the card line: strip `claude-`, the `[1m]`
/// marker, and a trailing `-YYYYMMDD` date; Title-case the family and dot the
/// version. `claude-opus-4-8` → "Opus 4.8". Unknown shapes fall back to the
/// id minus `claude-`.
fn humanize_model(id: &str) -> String {
    let id = id.trim();
    let id = id.split('[').next().unwrap_or(id); // drop "[1m]"
    // Claude settings aliases, shown before a session's first prompt (ADR-0285).
    match id.to_ascii_lowercase().as_str() {
        "opus" => return "Opus".to_owned(),
        "sonnet" => return "Sonnet".to_owned(),
        "haiku" => return "Haiku".to_owned(),
        "fable" => return "Fable".to_owned(),
        "mythos" => return "Mythos".to_owned(),
        "opusplan" => return "Opus Plan".to_owned(),
        _ => {}
    }
    let is_claude = id.starts_with("claude-");
    let body = id.strip_prefix("claude-").unwrap_or(id);
    let mut parts = body.split('-');
    let Some(family) = parts.next() else {
        return body.to_string();
    };
    // Capitalize the family (opus → Opus).
    let mut fam = String::new();
    let mut chars = family.chars();
    if let Some(c) = chars.next() {
        fam.extend(c.to_uppercase());
        fam.push_str(chars.as_str());
    }
    // Remaining numeric parts form the version; drop a trailing 8-digit date.
    let nums: Vec<&str> = parts
        .filter(|p| !(p.len() == 8 && p.chars().all(|c| c.is_ascii_digit())))
        .collect();
    if nums.is_empty() || !nums.iter().all(|p| p.chars().all(|c| c.is_ascii_digit())) {
        // Not the known "family-N-N" shape: return id minus claude-.
        return body.to_string();
    }
    // Only format as "Family N.N" for known Claude models; otherwise return unchanged.
    if !is_claude {
        return id.to_string();
    }
    format!("{fam} {}", nums.join("."))
}

/// Compact remaining-time label for a quota reset: "44m", "3h44m", "6d15h".
/// Both args are UTC epoch seconds. `None` when the reset is at/before `now`.
fn format_reset_in(resets_at_secs: i64, now_secs: i64) -> Option<String> {
    let rem = resets_at_secs - now_secs;
    if rem <= 0 {
        return None;
    }
    let mins = rem / 60;
    Some(if mins < 60 {
        format!("{mins}m")
    } else if mins < 1440 {
        format!("{}h{:02}m", mins / 60, mins % 60)
    } else {
        format!("{}d{}h", mins / 1440, (mins % 1440) / 60)
    })
}

/// Compact one-line subscription quota: "5h 23% (3h44m)  ·  week 25% (6d15h)".
/// Each segment appears only when its percent is present; the parenthetical only
/// when a future reset is known. `None` when neither percent is present.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn format_quota(
    five: Option<f32>,
    week: Option<f32>,
    five_resets_at: Option<i64>,
    week_resets_at: Option<i64>,
    now_secs: i64,
) -> Option<String> {
    let seg = |label: &str, pct: f32, resets_at: Option<i64>| {
        use std::fmt::Write as _;
        let mut s = format!("{label} {}%", pct.round() as i64);
        if let Some(r) = resets_at.and_then(|t| format_reset_in(t, now_secs)) {
            let _ = write!(s, " ({r})");
        }
        s
    };
    let mut parts: Vec<String> = Vec::new();
    if let Some(p) = five {
        parts.push(seg("5h", p, five_resets_at));
    }
    if let Some(p) = week {
        parts.push(seg(tr("week"), p, week_resets_at));
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("  \u{00B7}  "))
    }
}

/// Render the compact subscription quota line as a text element.
fn quota_line<'a, Message: 'a>(
    sub: &muxdock_core::agent_dock::SubscriptionUsage,
    now_secs: i64,
    theme: &ThemeTokens,
    layout_scale: LayoutScale,
) -> Option<Element<'a, Message>> {
    format_quota(
        sub.five_hour_pct,
        sub.week_pct,
        sub.five_hour_resets_at,
        sub.week_resets_at,
        now_secs,
    )
    .map(|s| {
        text(s)
            .size(layout_scale.text_size_xs())
            .color(theme.text_muted.to_iced())
            .into()
    })
}

/// Whether to render the quota windows as their own meter bars (vs. the compact
/// one-line text). Two windows split one row in half, which only fits a wide
/// sidebar; a single window (e.g. week only) takes the full row like the
/// context meter, so it is a bar at any width. `side_panel_width_px` is the
/// logical (pre-ui-scale) sidebar width the user controls.
fn quota_show_bars(side_panel_width_px: f32, windows: usize) -> bool {
    windows == 1 || side_panel_width_px >= 260.0
}

/// The host to show on an SSH card header: the host part of the ssh `host_arg`,
/// with any `user@` prefix and surrounding whitespace dropped. `"carol@homebox"`
/// → `"homebox"`, `"homebox"` → `"homebox"`, `"u@1.2.3.4"` → `"1.2.3.4"`. Splits on
/// the last `@` so an `@` inside a username can't truncate the host.
fn ssh_display_host(host_arg: &str) -> &str {
    let h = host_arg.trim();
    h.rsplit_once('@').map_or(h, |(_, host)| host)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use muxdock_core::agent_dock::SessionUsage;
    use muxdock_theme::dark_plus;

    #[test]
    fn format_uptime_units() {
        use std::time::{Duration, SystemTime};
        let now = SystemTime::now();
        let t = |secs| now - Duration::from_secs(secs);
        assert_eq!(format_uptime(t(45), now), "45s");
        assert_eq!(format_uptime(t(23 * 60), now), "23m");
        assert_eq!(format_uptime(t(64 * 60), now), "1h04m");
        assert_eq!(format_uptime(t(50 * 3600), now), "2d");
    }

    #[test]
    fn live_share_host_and_client_lines_use_different_colours() {
        let themes = [
            muxdock_theme::dark_plus(),
            muxdock_theme::light_plus(),
            muxdock_theme::one_dark(),
            muxdock_theme::dracula(),
            muxdock_theme::gruvbox_dark(),
            muxdock_theme::monokai(),
            muxdock_theme::nord(),
            muxdock_theme::solarized_dark(),
            muxdock_theme::solarized_light(),
            muxdock_theme::presets::slate(),
            muxdock_theme::presets::paper(),
        ];
        let host = LiveShareStatus::Sharing {
            connected_viewers: 1,
            active_viewers: 1,
        };
        for theme in &themes {
            let (_, host_color) = live_share_label_and_color(&host, theme);
            let (_, client_color) =
                live_share_label_and_color(&LiveShareStatus::RelayConnected, theme);
            assert_eq!(host_color, theme.success);
            assert_eq!(client_color, live_share_client_color(theme));
            assert_ne!(host_color, client_color);
            for background in [theme.bg_base, theme.bg_surface, theme.bg_elevated] {
                let ratio = client_color.contrast_ratio(background);
                assert!(
                    ratio >= 3.0,
                    "client purple contrast {ratio} on {background:?}"
                );
            }
        }
    }

    #[test]
    fn launcher_card_left_right_aligns_to_panel_edge() {
        // Card's right edge sits at the panel edge; left = edge - width.
        assert!((launcher_card_left(330.0, LAUNCHER_CARD_WIDTH) - 70.0).abs() < f32::EPSILON);
    }

    #[test]
    fn launcher_card_left_clamps_when_panel_narrower_than_card() {
        // A panel narrower than the card pins the card at x=0 (never negative,
        // never off-screen left).
        assert!(launcher_card_left(200.0, LAUNCHER_CARD_WIDTH).abs() < f32::EPSILON);
    }

    #[test]
    fn session_actions_card_left_clamps_to_window_left() {
        assert!(
            (session_actions_card_left(-12.0, SESSION_ACTIONS_CARD_WIDTH) - 0.0).abs()
                < f32::EPSILON
        );
        assert!(
            (session_actions_card_left(48.0, SESSION_ACTIONS_CARD_WIDTH) - 48.0).abs()
                < f32::EPSILON
        );
    }

    #[test]
    fn session_actions_overlay_builds_for_codex_model() {
        use muxdock_core::agent_dock::session_actions::{SessionActionModel, SessionPromptRow};
        use muxdock_core::tool::ToolKind;

        let theme = dark_plus();
        let ls = LayoutScale::identity();
        let model = SessionActionModel {
            session_idx: 2,
            tool: ToolKind::Codex,
            prompt_rows: vec![SessionPromptRow {
                label: "Fix agent dock action menu".into(),
                text: "Fix agent dock action menu".into(),
                subtitle: "muxdock".into(),
                session_id: "sid-2".into(),
            }],
            can_transfer_claude_memory: true,
        };

        for schedule in [
            Ok(()),
            Err("Shared-project tabs can't take scheduled input yet"),
        ] {
            let _: iced::Element<'_, ()> = session_actions_overlay(
                &model,
                SessionActionsAnchor {
                    top: 80.0,
                    left: 260.0,
                },
                false,
                false,
                (),
                |_| (),
                (),
                |_| (),
                (),
                schedule,
                (),
                &theme,
                ls,
            );
        }
    }

    #[test]
    fn migration_checklist_panel_builds() {
        use muxdock_core::agent_dock::session_actions::default_migration_checklist;

        let theme = dark_plus();
        let ls = LayoutScale::identity();
        let _: iced::Element<'_, ()> = migration_checklist_panel(
            default_migration_checklist(),
            |item, checked| {
                let _ = (item, checked);
            },
            (),
            (),
            &theme,
            ls,
        );
    }

    #[test]
    fn format_uptime_future_start_is_zero() {
        use std::time::{Duration, SystemTime};
        let now = SystemTime::now();
        assert_eq!(format_uptime(now + Duration::from_secs(10), now), "0s");
    }

    #[test]
    fn meter_fill_color_thresholds() {
        let theme = dark_plus();
        assert_eq!(meter_fill_color(50.0, &theme), theme.text_muted.to_iced());
        assert_eq!(meter_fill_color(80.0, &theme), theme.warning.to_iced());
        assert_eq!(meter_fill_color(85.0, &theme), theme.warning.to_iced());
        assert_eq!(meter_fill_color(95.0, &theme), theme.error.to_iced());
        assert_eq!(meter_fill_color(97.0, &theme), theme.error.to_iced());
    }

    #[test]
    fn humanise_tokens_cases() {
        assert_eq!(humanise_tokens(950), "950");
        assert_eq!(humanise_tokens(45_200), "45.2k");
        assert_eq!(humanise_tokens(200_000), "200k");
        assert_eq!(humanise_tokens(1_200_000), "1.2M");
    }

    #[test]
    fn format_tokens_with_limit_has_percent() {
        let u = SessionUsage {
            used_tokens: 45_200,
            limit_tokens: 200_000,
        };
        // No baseline (Claude/OpenCode): raw used/limit ratio.
        assert_eq!(format_tokens(u, 0), "45.2k / 200k tokens \u{00B7} 22%");
    }

    #[test]
    fn format_tokens_codex_baseline_matches_codex_status_line() {
        // Codex carves out its 12k baseline from both used and window, so the
        // dock percentage matches the figure Codex prints. Raw counts are
        // still shown verbatim. effective = 258400-12000 = 246400;
        // used = 30000-12000 = 18000; 18000/246400 ≈ 7%.
        let u = SessionUsage {
            used_tokens: 30_000,
            limit_tokens: 258_400,
        };
        assert_eq!(format_tokens(u, 12_000), "30k / 258.4k tokens \u{00B7} 7%");
    }

    #[test]
    fn format_tokens_no_limit() {
        let u = SessionUsage {
            used_tokens: 500,
            limit_tokens: 0,
        };
        assert_eq!(format_tokens(u, 0), "500 tokens");
    }

    #[test]
    fn format_tokens_clamps_to_100() {
        let u = SessionUsage {
            used_tokens: 250_000,
            limit_tokens: 200_000,
        };
        assert_eq!(format_tokens(u, 0), "250k / 200k tokens \u{00B7} 100%");
    }

    #[test]
    fn clip_card_text_truncates_on_char_boundary() {
        assert_eq!(clip_card_text("short", 10), "short");
        assert_eq!(clip_card_text("0123456789abc", 10), "0123456789…");
        // Multi-byte chars must not panic and must count by char, not byte.
        assert_eq!(
            clip_card_text("添加一个说明行到卡片上面来显示", 4),
            "添加一个…"
        );
    }

    #[test]
    fn humanize_model_cases() {
        assert_eq!(humanize_model("claude-opus-4-8"), "Opus 4.8");
        assert_eq!(humanize_model("claude-sonnet-4-6"), "Sonnet 4.6");
        assert_eq!(humanize_model("claude-haiku-4-5-20251001"), "Haiku 4.5");
        assert_eq!(humanize_model("claude-fable-5"), "Fable 5");
        assert_eq!(humanize_model("claude-opus-4-8[1m]"), "Opus 4.8");
        // Unknown shape: strip the claude- prefix, otherwise pass through.
        assert_eq!(humanize_model("gpt-5"), "gpt-5");
        // Settings aliases (ADR-0285).
        assert_eq!(humanize_model("opus"), "Opus");
        assert_eq!(humanize_model("sonnet[1m]"), "Sonnet");
        assert_eq!(humanize_model("opusplan"), "Opus Plan");
        assert_eq!(humanize_model("codex"), "codex");
    }

    #[test]
    fn format_reset_in_units() {
        let now = 1_000_000i64;
        assert_eq!(format_reset_in(now + 44 * 60, now).as_deref(), Some("44m"));
        assert_eq!(
            format_reset_in(now + 3 * 3600 + 44 * 60, now).as_deref(),
            Some("3h44m")
        );
        assert_eq!(
            format_reset_in(now + 6 * 86_400 + 15 * 3600, now).as_deref(),
            Some("6d15h")
        );
        assert_eq!(format_reset_in(now + 3600, now).as_deref(), Some("1h00m"));
        assert_eq!(format_reset_in(now + 86_400, now).as_deref(), Some("1d0h"));
        assert_eq!(format_reset_in(now, now), None);
        assert_eq!(format_reset_in(now - 10, now), None);
    }

    #[test]
    fn format_quota_cases() {
        assert_eq!(
            format_quota(Some(23.0), Some(25.0), None, None, 0).as_deref(),
            Some("5h 23%  \u{00B7}  week 25%")
        );
        assert_eq!(
            format_quota(Some(23.4), None, None, None, 0).as_deref(),
            Some("5h 23%")
        );
        assert_eq!(
            format_quota(None, Some(25.0), None, None, 0).as_deref(),
            Some("week 25%")
        );
        assert_eq!(format_quota(None, None, None, None, 0), None);
        let now = 1_000_000i64;
        assert_eq!(
            format_quota(
                Some(13.0),
                Some(5.0),
                Some(now + 3 * 3600 + 44 * 60),
                Some(now + 6 * 86_400 + 15 * 3600),
                now
            )
            .as_deref(),
            Some("5h 13% (3h44m)  \u{00B7}  week 5% (6d15h)")
        );
        assert_eq!(
            format_quota(Some(13.0), None, Some(now - 5), None, now).as_deref(),
            Some("5h 13%")
        );
    }

    #[test]
    fn quota_show_bars_threshold() {
        assert!(!quota_show_bars(259.0, 2));
        assert!(quota_show_bars(260.0, 2));
        assert!(quota_show_bars(360.0, 2));
    }

    #[test]
    fn single_quota_window_is_a_bar_at_any_width() {
        // Week-only (or 5h-only) takes the full row like the context meter.
        assert!(quota_show_bars(180.0, 1));
        assert!(quota_show_bars(259.0, 1));
    }

    #[test]
    fn ssh_display_host_strips_user_prefix() {
        assert_eq!(ssh_display_host("carol@homebox"), "homebox");
        assert_eq!(ssh_display_host("homebox"), "homebox");
        assert_eq!(ssh_display_host("u@1.2.3.4"), "1.2.3.4");
        assert_eq!(ssh_display_host("  carol@homebox  "), "homebox");
        // Last '@' wins (defensive — usernames don't contain '@', but be safe).
        assert_eq!(ssh_display_host("a@b@host"), "host");
    }

    #[test]
    fn codex_context_meter_prefers_resumed_footer_over_fresh_rollout() {
        let stale = SessionUsage {
            used_tokens: 0,
            limit_tokens: 828_400,
        };
        let (percent, tooltip) =
            context_meter_display(ToolKind::Codex, Some(stale), Some(38)).unwrap();
        assert!((percent - 38.0).abs() < f32::EPSILON);
        assert_eq!(tooltip, "38% context used · Codex");
        assert!(!tooltip.contains("tokens"));
        assert!(context_meter_display(ToolKind::Codex, None, Some(38)).is_some());
        let (percent, tooltip) = context_meter_display(ToolKind::Codex, Some(stale), None).unwrap();
        assert!(percent.abs() < f32::EPSILON);
        assert!(tooltip.contains("tokens"));
        let (percent, _) =
            context_meter_display(ToolKind::ClaudeCode, Some(stale), Some(38)).unwrap();
        assert!(percent.abs() < f32::EPSILON);
    }

    #[test]
    fn agent_card_builds_for_representative_entries() {
        use muxdock_core::agent_dock::{AgentDockEntry, AgentStatus, HostInfo};
        use muxdock_core::profile::{AgentKind, TargetKind};
        use muxdock_core::tool::ToolKind;
        let theme = dark_plus();
        let ls = LayoutScale::identity();
        let base = AgentDockEntry {
            session_idx: 0,
            agent_kind: AgentKind::ClaudeCode,
            tool: ToolKind::ClaudeCode,
            status: AgentStatus::Running,
            cwd: "d:/git/muxdock".into(),
            host: HostInfo {
                label: "localhost".into(),
                target_kind: TargetKind::Local,
            },
            provider: None,
            balance: None,
            started_at: std::time::SystemTime::now(),
            last_activity: std::time::SystemTime::now(),
            git: None,
            usage: None,
            context_used_percent: None,
            background_terminals: None,
            subscription: None,
            activity: None,
            model: None,
            effort: None,
            live_share: None,
            connections: None,
        };
        // Builds without panic (layout/paint needs a GPU; not exercised here).
        let _: iced::Element<'_, ()> = agent_card(
            &base,
            (),
            (),
            (),
            (),
            false,
            false,
            300.0,
            &theme,
            ls,
            0,
            &[],
        );
        let sharing = AgentDockEntry {
            live_share: Some(LiveShareStatus::Sharing {
                connected_viewers: 2,
                active_viewers: 1,
            }),
            ..base.clone()
        };
        let _: iced::Element<'_, ()> = agent_card(
            &sharing,
            (),
            (),
            (),
            (),
            false,
            false,
            300.0,
            &theme,
            ls,
            0,
            &[],
        );
        let idle = AgentDockEntry {
            status: AgentStatus::Idle,
            ..base
        };
        let _: iced::Element<'_, ()> = agent_card(
            &idle,
            (),
            (),
            (),
            (),
            false,
            true,
            300.0,
            &theme,
            ls,
            0,
            &[],
        );
    }

    #[test]
    fn agent_card_builds_with_subagent_activity() {
        use muxdock_core::agent_dock::{
            AgentActivity, AgentDockEntry, AgentStatus, HostInfo, SubagentActivity,
        };
        use muxdock_core::profile::{AgentKind, TargetKind};
        use muxdock_core::tool::ToolKind;
        let theme = dark_plus();
        let ls = LayoutScale::identity();
        let mk = |sa: SubagentActivity| AgentDockEntry {
            session_idx: 0,
            agent_kind: AgentKind::ClaudeCode,
            tool: ToolKind::ClaudeCode,
            status: AgentStatus::Running,
            cwd: "d:/git/muxdock".into(),
            host: HostInfo {
                label: "localhost".into(),
                target_kind: TargetKind::Local,
            },
            provider: None,
            balance: None,
            started_at: std::time::SystemTime::now(),
            last_activity: std::time::SystemTime::now(),
            git: None,
            usage: None,
            context_used_percent: None,
            background_terminals: None,
            subscription: None,
            activity: Some(AgentActivity {
                summary: None,
                task: None,
                action: Some("Task · map UI".into()),
                subagent: Some(sa),
                child_agents: Vec::new(),
                working: None,
                working_color: None,
            }),
            model: None,
            effort: None,
            live_share: None,
            connections: None,
        };
        let single = mk(SubagentActivity {
            kinds: vec!["Explore".into()],
            description: Some("map UI".into()),
        });
        let _: iced::Element<'_, ()> = agent_card(
            &single,
            (),
            (),
            (),
            (),
            false,
            false,
            300.0,
            &theme,
            ls,
            0,
            &[],
        );
        let parallel = mk(SubagentActivity {
            kinds: vec!["Explore".into(), "Plan".into()],
            description: None,
        });
        let _: iced::Element<'_, ()> = agent_card(
            &parallel,
            (),
            (),
            (),
            (),
            false,
            false,
            300.0,
            &theme,
            ls,
            0,
            &[],
        );
    }

    #[test]
    fn agent_card_builds_with_collapsed_and_expanded_child_details() {
        use muxdock_core::agent_dock::{
            AgentActivity, AgentDockEntry, AgentStatus, ChildAgentInfo, ChildAgentStatus, HostInfo,
        };
        use muxdock_core::profile::{AgentKind, TargetKind};
        use muxdock_core::tool::ToolKind;

        let theme = dark_plus();
        let ls = LayoutScale::identity();
        let entry = AgentDockEntry {
            session_idx: 7,
            agent_kind: AgentKind::ClaudeCode,
            tool: ToolKind::Codex,
            status: AgentStatus::Running,
            cwd: "d:/git/muxdock".into(),
            host: HostInfo {
                label: "localhost".into(),
                target_kind: TargetKind::Local,
            },
            provider: None,
            balance: None,
            started_at: std::time::SystemTime::now(),
            last_activity: std::time::SystemTime::now(),
            git: None,
            usage: None,
            context_used_percent: None,
            background_terminals: None,
            subscription: None,
            activity: Some(AgentActivity {
                summary: None,
                task: Some("implement child rows".into()),
                action: Some("spawn_agent".into()),
                subagent: None,
                child_agents: vec![
                    ChildAgentInfo {
                        id: "a".into(),
                        name: "Lagrange".into(),
                        role: Some("explorer".into()),
                        task: Some("map status pipeline".into()),
                        action: None,
                        status: ChildAgentStatus::Running,
                        depth: 1,
                        started_at_ms: None,
                        updated_at_ms: None,
                    },
                    ChildAgentInfo {
                        id: "b".into(),
                        name: "Huygens".into(),
                        role: Some("worker".into()),
                        task: Some("run tests".into()),
                        action: None,
                        status: ChildAgentStatus::Completed,
                        depth: 1,
                        started_at_ms: None,
                        updated_at_ms: None,
                    },
                ],
                working: None,
                working_color: None,
            }),
            model: None,
            effort: None,
            live_share: None,
            connections: None,
        };
        let mut history = entry.activity.as_ref().unwrap().child_agents.clone();
        history.extend(vec![history[1].clone(); 6]);
        assert!(running_children(&history).map(|c| c.id.as_str()).eq(["a"]));
        history[0].status = ChildAgentStatus::Interrupted;
        assert_eq!(running_children(&history).count(), 0);
        let _: iced::Element<'_, ()> = agent_card(
            &entry,
            (),
            (),
            (),
            (),
            false,
            false,
            300.0,
            &theme,
            ls,
            0,
            &[],
        );
        let _: iced::Element<'_, ()> = agent_card(
            &entry,
            (),
            (),
            (),
            (),
            true,
            false,
            300.0,
            &theme,
            ls,
            0,
            &[],
        );
    }

    #[test]
    fn connection_line_text_lists_peers_waiting_and_paused_in_each_language() {
        let line = ConnectionLine {
            peers: vec!["vega".into(), "kestrel".into()],
            waiting: 0,
            paused: Vec::new(),
        };
        assert_eq!(
            connection_line_text_in(UiLanguage::English, &line),
            "⇄ vega, kestrel"
        );
        assert_eq!(
            connection_line_text_in(UiLanguage::SimplifiedChinese, &line),
            "⇄ vega、kestrel"
        );

        let busy = ConnectionLine {
            waiting: 2,
            paused: vec!["kestrel".into()],
            ..line
        };
        assert_eq!(
            connection_line_text_in(UiLanguage::English, &busy),
            "⇄ vega, kestrel (paused) · 2 waiting"
        );
        assert_eq!(
            connection_line_text_in(UiLanguage::SimplifiedChinese, &busy),
            "⇄ vega、kestrel（已暂停） · 2 条等待中"
        );
    }

    #[test]
    fn agent_card_builds_with_connection_line() {
        use muxdock_core::agent_dock::{AgentDockEntry, AgentStatus, HostInfo};
        use muxdock_core::profile::{AgentKind, TargetKind};
        use muxdock_core::tool::ToolKind;
        let theme = dark_plus();
        let entry = AgentDockEntry {
            session_idx: 3,
            agent_kind: AgentKind::ClaudeCode,
            tool: ToolKind::ClaudeCode,
            status: AgentStatus::Idle,
            cwd: "d:/git/orchard".into(),
            host: HostInfo {
                label: "localhost".into(),
                target_kind: TargetKind::Local,
            },
            provider: None,
            balance: None,
            started_at: std::time::SystemTime::now(),
            last_activity: std::time::SystemTime::now(),
            git: None,
            usage: None,
            context_used_percent: None,
            background_terminals: None,
            subscription: None,
            activity: None,
            model: None,
            effort: None,
            live_share: None,
            connections: Some(ConnectionLine {
                peers: vec!["vega".into(), "kestrel".into()],
                waiting: 1,
                paused: vec!["vega".into()],
            }),
        };
        let _: iced::Element<'_, u8> = agent_card(
            &entry,
            0,
            1,
            2,
            3,
            false,
            false,
            300.0,
            &theme,
            LayoutScale::identity(),
            0,
            &[],
        );
    }
}
