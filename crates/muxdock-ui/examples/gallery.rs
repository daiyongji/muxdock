//! Visual gallery of `muxdock-ui` foundation primitives.
//!
//! Renders the primary light and dark themes side by side at two UI zooms so
//! chrome can be eyeballed / captured without launching the full app.
//!
//! Run: `cargo run --example gallery -p muxdock-ui`

use iced::widget::{button, column, container, row, text};
use iced::{Background, Element, Length, Padding};
use muxdock_core::agent_dock::{AgentDockEntry, AgentStatus, HostInfo};
use muxdock_core::profile::{AgentKind, TargetKind};
use muxdock_core::tool::ToolKind;
use muxdock_platform::{MACOS_HINTS, WINDOWS_HINTS};
use muxdock_theme::{ThemeTokens, dark_plus, light_plus};
use muxdock_ui::layout::LayoutScale;
use muxdock_ui::style::{SemanticTone, agent_tone};
use muxdock_ui::{
    ContextMenuItem, FindBarMessages, FindState, Icon, StatusInput, TabInfo, agent_dock_view,
    badge, chip, context_menu, empty_pane_hint, empty_state, find_bar, list_row, panel_header,
    status_bar, status_dot, status_segments, tab_bar, title_bar,
};

#[derive(Debug, Clone, Copy)]
enum Message {
    Noop,
    SelectOverflowTab(usize),
    CloseOverflowTab(usize),
}

struct Gallery {
    light: ThemeTokens,
    dark: ThemeTokens,
    dock: Vec<AgentDockEntry>,
    overflow_tabs: Vec<String>,
    overflow_active: usize,
}

fn boot() -> (Gallery, iced::Task<Message>) {
    let mk = |idx: usize, status: AgentStatus| AgentDockEntry {
        session_idx: idx,
        agent_kind: AgentKind::ClaudeCode,
        tool: ToolKind::ClaudeCode,
        status,
        cwd: "D:\\git\\muxdock".into(),
        host: HostInfo {
            label: "localhost".into(),
            target_kind: TargetKind::Local,
        },
        provider: None,
        balance: None,
        started_at: std::time::SystemTime::UNIX_EPOCH,
        last_activity: std::time::SystemTime::UNIX_EPOCH,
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
    (
        Gallery {
            light: light_plus(),
            dark: dark_plus(),
            overflow_tabs: (1..=12)
                .map(|index| format!("session-{index:02} — muxdock"))
                .collect(),
            overflow_active: 11,
            dock: vec![
                mk(0, AgentStatus::Running),
                mk(1, AgentStatus::Idle),
                mk(2, AgentStatus::WaitingForInput),
                mk(3, AgentStatus::WaitingForShell),
                mk(4, AgentStatus::Completed),
                mk(
                    5,
                    AgentStatus::Error {
                        class: muxdock_core::agent_dock::ErrorClass::Overloaded,
                        code: Some(529),
                    },
                ),
            ],
        },
        iced::Task::none(),
    )
}

fn update(state: &mut Gallery, message: Message) {
    match message {
        Message::SelectOverflowTab(index) if index < state.overflow_tabs.len() => {
            state.overflow_active = index;
        }
        Message::CloseOverflowTab(index) if index < state.overflow_tabs.len() => {
            state.overflow_tabs.remove(index);
            if index < state.overflow_active {
                state.overflow_active -= 1;
            }
            state.overflow_active = state
                .overflow_active
                .min(state.overflow_tabs.len().saturating_sub(1));
        }
        _ => {}
    }
}

fn theme(_state: &Gallery) -> iced::Theme {
    iced::Theme::Dark
}

fn token_to_iced(c: muxdock_theme::Color) -> iced::Color {
    iced::Color::from_rgba(c.r, c.g, c.b, c.a)
}

fn chrome_section<'a>(tokens: &ThemeTokens, scale: LayoutScale) -> Element<'a, Message> {
    let win_title = title_bar(
        "MuxDock",
        Some("muxdock"),
        Some("local"),
        WINDOWS_HINTS,
        false,
        Message::Noop, // on_drag
        Message::Noop,
        Message::Noop, // on_toggle_fullscreen
        Message::Noop,
        Message::Noop,
        Some(Message::Noop), // show the detached-window re-dock control
        Message::Noop,       // on_search (click-to-search pill)
        tokens,
        scale,
    );
    let mac_title = title_bar(
        "MuxDock",
        Some("muxdock"),
        Some("local"),
        MACOS_HINTS,
        false,
        Message::Noop, // on_drag
        Message::Noop,
        Message::Noop, // on_toggle_fullscreen
        Message::Noop,
        Message::Noop,
        None,
        Message::Noop, // on_search (click-to-search pill)
        tokens,
        scale,
    );
    let sample = StatusInput {
        tab_count: 5,
        agent_counts: muxdock_ui::AgentStatusCounts {
            running: 2,
            idle: 2,
            error: 1,
        },
        transient: None,
        test_in_progress: None,
    };
    let bar = status_bar(
        &status_segments(&sample),
        muxdock_ui::InterfaceScaleActions {
            level: 1.0,
            on_decrease: Some(Message::Noop),
            on_reset: Some(Message::Noop),
            on_increase: Some(Message::Noop),
        },
        Some(muxdock_ui::StatusBarAction {
            label: "Restart to update 0.2.0".into(),
            tooltip: "Open update details".into(),
            tone: SemanticTone::Running,
            on_press: Some(Message::Noop),
        }),
        "v0.0.0 abc1234",
        Message::Noop,
        tokens,
        scale,
    );
    // Empty-pane hint, boxed to a fixed height so the centered letterpress
    // is visible in the gallery's vertical scroll.
    let empty_hint = container(empty_pane_hint::<Message>(WINDOWS_HINTS, tokens, scale))
        .width(Length::Fill)
        .height(Length::Fixed(scale.scale(140.0)));
    column![win_title, mac_title, bar, empty_hint]
        .spacing(scale.padding_sm())
        .into()
}

fn tabs_find_section(tokens: &ThemeTokens, scale: LayoutScale) -> Element<'_, Message> {
    let tabs = tab_bar(
        vec![
            TabInfo {
                label: "claude — muxdock".into(),
                active: true,
                index: 0,
                tool: Some(ToolKind::ClaudeCode),
                status: Some(SemanticTone::Running),
            },
            TabInfo {
                label: "build".into(),
                active: false,
                index: 1,
                tool: Some(ToolKind::Shell),
                status: None,
            },
        ],
        None,
        true,
        None,
        |_| Message::Noop,
        |_| Message::Noop,
        tokens,
        scale,
        0,
    );
    let find = find_bar(
        &FindState::default(),
        FindBarMessages {
            on_query_changed: Box::new(|_| Message::Noop),
            on_next: Message::Noop,
            on_prev: Message::Noop,
            on_toggle_case: Message::Noop,
            on_toggle_regex: Message::Noop,
            on_close: Message::Noop,
        },
        tokens,
        scale,
    );
    column![tabs, find].spacing(scale.padding_sm()).into()
}

fn primitives(tokens: &ThemeTokens, scale: LayoutScale) -> Element<'_, Message> {
    let dots = row![
        status_dot(SemanticTone::Running, true, tokens, scale),
        status_dot(SemanticTone::Waiting, true, tokens, scale),
        status_dot(SemanticTone::Success, true, tokens, scale),
        status_dot(SemanticTone::Error, true, tokens, scale),
        status_dot(SemanticTone::Muted, false, tokens, scale),
    ]
    .spacing(scale.padding_md());

    let statuses = [
        AgentStatus::Running,
        AgentStatus::Idle,
        AgentStatus::WaitingForInput,
        AgentStatus::WaitingForShell,
        AgentStatus::Completed,
        AgentStatus::Error {
            class: muxdock_core::agent_dock::ErrorClass::Quota,
            code: Some(429),
        },
        AgentStatus::Canceled,
    ];
    let mut badges = row![].spacing(scale.padding_sm());
    for s in statuses {
        badges = badges.push(badge(s.label(), agent_tone(s), tokens, scale));
    }

    let chips = row![
        chip("Anthropic", tokens, scale),
        chip("claude-sonnet-4-6", tokens, scale),
    ]
    .spacing(scale.padding_sm());

    let header = panel_header(
        "Sessions",
        vec![(Icon::Add, Message::Noop), (Icon::Search, Message::Noop)],
        tokens,
        scale,
    );

    let rows = column![
        list_row(
            Some(status_dot(SemanticTone::Running, true, tokens, scale)),
            text("muxdock \u{00B7} D:\\git\\muxdock")
                .size(scale.text_size_md())
                .color(token_to_iced(tokens.text_primary))
                .into(),
            Some(chip("2.1 KB", tokens, scale)),
            true,
            Message::Noop,
            tokens,
            scale,
        ),
        list_row(
            Some(status_dot(SemanticTone::Muted, false, tokens, scale)),
            text("older-session")
                .size(scale.text_size_md())
                .color(token_to_iced(tokens.text_secondary))
                .into(),
            None,
            false,
            Message::Noop,
            tokens,
            scale,
        ),
    ];

    let empty = empty_state(
        "No providers configured",
        Some(("Add provider", Message::Noop)),
        tokens,
        scale,
    );

    let chrome = chrome_section(tokens, scale);
    let tabs_find = tabs_find_section(tokens, scale);

    let body = column![chrome, tabs_find, dots, badges, chips, header, rows, empty]
        .spacing(scale.padding_md());

    let bg = token_to_iced(tokens.bg_base);
    container(body)
        .padding(scale.padding_xl())
        .width(Length::Fill)
        .style(move |_t| container::Style {
            background: Some(Background::Color(bg)),
            ..Default::default()
        })
        .into()
}

fn theme_column<'a>(
    tokens: &'a ThemeTokens,
    label: &'static str,
    scale1: LayoutScale,
    scale2: LayoutScale,
) -> Element<'a, Message> {
    column![
        text(label).size(16),
        primitives(tokens, scale1),
        text("zoom 1.3").size(12),
        primitives(tokens, scale2),
    ]
    .spacing(8)
    .width(Length::Fill)
    .into()
}

fn dock_section<'a>(
    entries: &'a [AgentDockEntry],
    tokens: &'a ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    let expanded = std::collections::HashSet::new();
    container(agent_dock_view(
        entries,
        &[],
        |_| Message::Noop,
        |_| Message::Noop,
        |_| Message::Noop,
        |_| Message::Noop,
        &expanded,
        entries.first().map(|e| e.session_idx),
        300.0,
        tokens,
        scale,
        0,
    ))
    .height(Length::Fixed(scale.scale(220.0)))
    .into()
}

fn menu_section(tokens: &ThemeTokens, scale: LayoutScale) -> Element<'_, Message> {
    context_menu(
        vec![
            ContextMenuItem {
                label: "Copy".into(),
                shortcut: Some("Ctrl+C".into()),
                enabled: true,
                on_activate: Message::Noop,
                separator_after: false,
            },
            ContextMenuItem {
                label: "Paste".into(),
                shortcut: Some("Ctrl+V".into()),
                enabled: true,
                on_activate: Message::Noop,
                separator_after: false,
            },
            ContextMenuItem {
                label: "Select All".into(),
                shortcut: Some("Ctrl+Shift+A".into()),
                enabled: true,
                on_activate: Message::Noop,
                separator_after: true,
            },
            ContextMenuItem {
                label: "Clear scrollback".into(),
                shortcut: None,
                enabled: false,
                on_activate: Message::Noop,
                separator_after: false,
            },
            ContextMenuItem {
                label: "Find…".into(),
                shortcut: Some("Ctrl+F".into()),
                enabled: true,
                on_activate: Message::Noop,
                separator_after: false,
            },
        ],
        tokens,
        scale,
    )
}

fn view(state: &Gallery) -> Element<'_, Message> {
    let scale1 = LayoutScale::identity();
    let scale2 = LayoutScale::new(1.3);

    let columns = row![
        theme_column(&state.light, "light_plus", scale1, scale2),
        theme_column(&state.dark, "dark_plus", scale1, scale2),
    ]
    .spacing(16);

    let overflow_sample = |tokens, scale| {
        tab_bar(
            state
                .overflow_tabs
                .iter()
                .enumerate()
                .map(|(index, label)| TabInfo {
                    label: label.clone(),
                    active: index == state.overflow_active,
                    index,
                    tool: Some(ToolKind::Shell),
                    status: None,
                })
                .collect(),
            None,
            true,
            None,
            Message::SelectOverflowTab,
            Message::CloseOverflowTab,
            tokens,
            scale,
            0,
        )
    };
    let overflow = column![
        row![
            text("Tab overflow: wheel, scrollbar, select, close").size(14),
            button("First").on_press(Message::SelectOverflowTab(0)),
            button("Last").on_press(Message::SelectOverflowTab(
                state.overflow_tabs.len().saturating_sub(1)
            )),
        ]
        .spacing(8),
        row![
            overflow_sample(&state.light, scale1),
            overflow_sample(&state.dark, scale2)
        ]
        .spacing(16),
    ]
    .spacing(8);

    container(
        column![
            overflow,
            columns,
            text("Agent Dock (unified status colors)").size(14),
            dock_section(&state.dock, &state.light, scale1),
            text("Context menu").size(14),
            menu_section(&state.light, scale1),
        ]
        .spacing(16)
        .padding(Padding::from(16)),
    )
    .width(Length::Fill)
    .height(Length::Fill)
    .into()
}

fn main() -> iced::Result {
    iced::application(boot, update, view)
        .title("muxdock-ui gallery")
        .theme(theme)
        .run()
}
