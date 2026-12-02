//! Join Live Session modal with secure recent-room reconnects.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use iced::widget::text::Wrapping;
use iced::widget::{button, column, container, row, scrollable, text};
use iced::{Alignment, Background, Border, Element, Length};
use muxdock_theme::ThemeTokens;

use crate::badges::status_dot;
use crate::i18n::{tr, tr_owned};
use crate::icons::Icon;
use crate::layout::LayoutScale;
use crate::modal::{modal_card_style, modal_shell};
use crate::standard_text_edit::text_input;
use crate::style::{SemanticTone, danger_icon_button_style, tone_color, truncate_end, with_alpha};
use crate::theme_ext::ToIced;

pub const LIVE_SHARE_INVITE_INPUT_ID: &str = "muxdock-live-share-invite-input";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LiveShareRecentStatus {
    Checking,
    Available,
    Connected,
    Unavailable(String),
    Unknown(String),
    Connecting,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveShareRecentItem {
    pub room_id: String,
    pub title: String,
    pub tool: String,
    pub project_path: String,
    pub host_label: String,
    pub broker_host: String,
    pub connected_at_ms: i64,
    pub status: LiveShareRecentStatus,
}

pub struct LiveShareJoinMsgs<Message> {
    pub on_input: fn(String) -> Message,
    pub on_join: Message,
    pub on_recent: fn(String) -> Message,
    pub on_forget: fn(String) -> Message,
    /// Forget every recent session whose status says it can no longer be
    /// rejoined ([`LiveShareRecentStatus::Unavailable`]).
    pub on_forget_unavailable: Message,
    pub on_refresh: Message,
    pub on_cancel: Message,
}

pub fn live_share_join_dialog<'a, Message: Clone + 'a>(
    invite: &str,
    manual_connecting: bool,
    recent: &'a [LiveShareRecentItem],
    error: Option<&str>,
    msgs: LiveShareJoinMsgs<Message>,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let LiveShareJoinMsgs {
        on_input,
        on_join,
        on_recent,
        on_forget,
        on_forget_unavailable,
        on_refresh,
        on_cancel,
    } = msgs;
    let busy = manual_connecting
        || recent
            .iter()
            .any(|item| item.status == LiveShareRecentStatus::Connecting);
    let can_join = !busy && !invite.trim().is_empty();

    let mut invite_input = text_input("muxdock://join?...", invite)
        .id(LIVE_SHARE_INVITE_INPUT_ID)
        .secure(true)
        .padding(layout.padding_sm())
        .width(Length::Fill);
    if !busy {
        invite_input = invite_input.on_input(on_input);
        if can_join {
            invite_input = invite_input.on_submit(on_join.clone());
        }
    }

    let mut join_button = button(text(tr(if manual_connecting {
        "Connecting..."
    } else {
        "Join"
    })))
    .padding([layout.padding_sm(), layout.padding_md()])
    .style(primary_button_style(theme, layout));
    if can_join {
        join_button = join_button.on_press(on_join);
    }

    let invite_section = column![
        field_label("CONNECT WITH INVITE", theme, layout),
        row![invite_input, join_button]
            .spacing(layout.padding_sm())
            .align_y(Alignment::Center),
        text(tr(
            "Paste a complete invite. The access token and encryption key stay hidden."
        ))
        .size(layout.text_size_xs())
        .color(theme.text_muted.to_iced()),
    ]
    .spacing(layout.padding_xs());

    let recent_section = recent_section(
        recent,
        busy,
        RecentMsgs {
            reconnect: on_recent,
            forget: on_forget,
            forget_unavailable: on_forget_unavailable,
            refresh: on_refresh,
        },
        theme,
        layout,
    );

    let mut form = column![
        column![
            text(tr("Join live session"))
                .size(layout.text_size_xl())
                .color(theme.text_primary.to_iced()),
            text(tr(
                "Connect with a new invite or return to a session you joined before."
            ))
            .size(layout.text_size_sm())
            .color(theme.text_secondary.to_iced()),
        ]
        .spacing(layout.padding_xs()),
        invite_section,
        recent_section,
    ]
    .spacing(layout.padding_lg());

    if let Some(error) = error {
        form = form.push(feedback_panel(error, theme, layout));
    }

    form = form.push(
        row![
            text(tr(
                "Saved invites are protected by your operating-system credential store."
            ))
            .size(layout.text_size_xs())
            .color(theme.text_muted.to_iced())
            .width(Length::Fill),
            button(text(tr("Close")))
                .on_press(on_cancel.clone())
                .padding([layout.padding_sm(), layout.padding_md()])
                .style(secondary_button_style(theme, layout)),
        ]
        .spacing(layout.padding_md())
        .align_y(Alignment::Center),
    );

    let card = container(form.padding(layout.padding_xl()))
        .width(Length::Fixed(layout.scale(700.0)))
        .style(modal_card_style(theme, layout));
    modal_shell(card.into(), on_cancel, theme)
}

struct RecentMsgs<Message> {
    reconnect: fn(String) -> Message,
    forget: fn(String) -> Message,
    forget_unavailable: Message,
    refresh: Message,
}

/// Whether the recent list holds a session that can no longer be rejoined.
/// "Unknown" rows (server unreachable, check timed out) are not counted: the
/// room may still be alive, so only a row the user forgets by hand goes.
fn has_unavailable_recent(recent: &[LiveShareRecentItem]) -> bool {
    recent
        .iter()
        .any(|item| matches!(item.status, LiveShareRecentStatus::Unavailable(_)))
}

fn recent_section<'a, Message: Clone + 'a>(
    recent: &'a [LiveShareRecentItem],
    busy: bool,
    msgs: RecentMsgs<Message>,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let RecentMsgs {
        reconnect: on_recent,
        forget: on_forget,
        forget_unavailable: on_forget_unavailable,
        refresh: on_refresh,
    } = msgs;
    let mut refresh = button(
        text(format!("{} {}", Icon::Refresh.glyph(), tr("Refresh")))
            .size(layout.text_size_sm())
            .color(theme.text_secondary.to_iced()),
    )
    .padding([layout.padding_xs(), layout.padding_sm()])
    .style(quiet_button_style(theme, layout));
    if !busy && !recent.is_empty() {
        refresh = refresh.on_press(on_refresh);
    }

    let mut heading = row![field_label("RECENT SESSIONS", theme, layout).width(Length::Fill)]
        .spacing(layout.padding_xs())
        .align_y(Alignment::Center);
    // Shown only while there is something to clear, so the heading stays quiet
    // for a healthy list; it sits left of Refresh, which therefore never moves.
    if has_unavailable_recent(recent) {
        let mut clear = button(
            text(tr("Clear unavailable"))
                .size(layout.text_size_sm())
                .color(theme.text_secondary.to_iced()),
        )
        .padding([layout.padding_xs(), layout.padding_sm()])
        .style(quiet_button_style(theme, layout));
        if !busy {
            clear = clear.on_press(on_forget_unavailable);
        }
        heading = heading.push(clear);
    }
    let heading = heading.push(refresh);

    if recent.is_empty() {
        return column![
            heading,
            container(
                column![
                    text(tr("No recent live sessions"))
                        .size(layout.text_size_md())
                        .color(theme.text_secondary.to_iced()),
                    text(tr("Sessions appear here after a successful join."))
                        .size(layout.text_size_sm())
                        .color(theme.text_muted.to_iced()),
                ]
                .spacing(layout.padding_xs())
            )
            .padding(layout.padding_md())
            .width(Length::Fill)
            .style(empty_recent_style(theme, layout)),
        ]
        .spacing(layout.padding_xs())
        .into();
    }

    let mut rows = column![].spacing(layout.padding_xs());
    for item in recent {
        rows = rows.push(recent_row(item, busy, on_recent, on_forget, theme, layout));
    }
    // The list is as tall as its rows, up to the cap, so a short list leaves no
    // blank gap above the footer. Once it scrolls, the scrollbar sits in its own
    // gutter: iced's default scrollbar floats over the right edge of the rows,
    // which is where each row's Forget button is.
    let scrollbar_width = layout.scale(RECENT_SCROLLBAR_WIDTH);
    let list = scrollable(rows)
        .direction(scrollable::Direction::Vertical(
            scrollable::Scrollbar::new()
                .width(scrollbar_width)
                .scroller_width(scrollbar_width)
                .spacing(layout.padding_xs()),
        ))
        .width(Length::Fill)
        .height(Length::Shrink)
        .style(recent_scrollbar_style(theme));
    column![
        heading,
        container(list).max_height(layout.scale(RECENT_LIST_MAX_HEIGHT)),
    ]
    .spacing(layout.padding_xs())
    .into()
}

/// Tallest the recent list grows before it scrolls: about five and a half
/// rows, so a cut-off row shows there is more below.
const RECENT_LIST_MAX_HEIGHT: f32 = 300.0;
const RECENT_SCROLLBAR_WIDTH: f32 = 6.0;

fn recent_row<'a, Message: Clone + 'a>(
    item: &'a LiveShareRecentItem,
    busy: bool,
    on_recent: fn(String) -> Message,
    on_forget: fn(String) -> Message,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let (status_label, tone, action_label, actionable) = status_presentation(&item.status);
    let detail = [
        item.tool.as_str(),
        item.host_label.as_str(),
        item.project_path.as_str(),
    ]
    .into_iter()
    .filter(|value| !value.trim().is_empty())
    .collect::<Vec<_>>()
    .join(" · ");
    let last_connected = format_last_connected(item.connected_at_ms, SystemTime::now());
    let broker_line = if item.broker_host.trim().is_empty() {
        last_connected
    } else {
        format!(
            "{} · {}",
            truncate_end(&item.broker_host, 38),
            last_connected
        )
    };

    let identity = row![
        status_dot(tone, true, theme, layout),
        column![
            text(truncate_end(&item.title, 58))
                .size(layout.text_size_md())
                .color(theme.text_primary.to_iced())
                .width(Length::Fill)
                .wrapping(Wrapping::None),
            text(truncate_end(&detail, 86))
                .size(layout.text_size_sm())
                .color(theme.text_secondary.to_iced())
                .width(Length::Fill)
                .wrapping(Wrapping::None),
            text(broker_line)
                .size(layout.text_size_xs())
                .color(theme.text_muted.to_iced())
                .width(Length::Fill)
                .wrapping(Wrapping::None),
        ]
        .spacing(2)
        .width(Length::Fill),
    ]
    .spacing(layout.padding_sm())
    .align_y(Alignment::Center)
    .width(Length::Fill);

    let status_color = tone_color(theme, tone).to_iced();
    let status = text(truncate_end(&status_label, 36))
        .size(layout.text_size_xs())
        .color(status_color)
        .wrapping(Wrapping::None);
    let mut action = button(text(tr(action_label)).size(layout.text_size_sm()))
        .padding([layout.padding_xs(), layout.padding_sm()])
        .style(secondary_button_style(theme, layout));
    if actionable && !busy {
        action = action.on_press((on_recent)(item.room_id.clone()));
    }
    let mut forget = button(text(tr("Forget")).size(layout.text_size_sm()))
        .padding([layout.padding_xs(), layout.padding_sm()])
        .style(danger_icon_button_style(theme, layout));
    if !busy {
        forget = forget.on_press((on_forget)(item.room_id.clone()));
    }

    container(
        row![
            identity,
            column![
                status,
                row![action, forget]
                    .spacing(layout.padding_xs())
                    .align_y(Alignment::Center)
            ]
            .spacing(layout.padding_xs())
            .align_x(Alignment::End),
        ]
        .spacing(layout.padding_sm())
        .align_y(Alignment::Center),
    )
    .padding(layout.padding_sm())
    .width(Length::Fill)
    .style(recent_row_style(theme, layout))
    .into()
}

fn status_presentation(
    status: &LiveShareRecentStatus,
) -> (String, SemanticTone, &'static str, bool) {
    match status {
        LiveShareRecentStatus::Checking => (
            tr("Checking...").to_owned(),
            SemanticTone::Neutral,
            "Reconnect",
            false,
        ),
        LiveShareRecentStatus::Available => (
            tr("Available now").to_owned(),
            SemanticTone::Success,
            "Reconnect",
            true,
        ),
        LiveShareRecentStatus::Connected => (
            tr("Connected").to_owned(),
            SemanticTone::Running,
            "Open",
            true,
        ),
        LiveShareRecentStatus::Unavailable(reason) => (
            tr_owned(reason.clone()),
            SemanticTone::Error,
            "Reconnect",
            false,
        ),
        LiveShareRecentStatus::Unknown(reason) => (
            tr_owned(reason.clone()),
            SemanticTone::Warning,
            "Try anyway",
            true,
        ),
        LiveShareRecentStatus::Connecting => (
            tr("Connecting...").to_owned(),
            SemanticTone::Running,
            "Reconnect",
            false,
        ),
    }
}

fn format_age(epoch_ms: i64, now: SystemTime) -> Option<String> {
    let timestamp = u64::try_from(epoch_ms)
        .ok()
        .and_then(|millis| UNIX_EPOCH.checked_add(Duration::from_millis(millis)))
        .unwrap_or(UNIX_EPOCH);
    let seconds = now.duration_since(timestamp).unwrap_or_default().as_secs();
    if seconds < 60 {
        None
    } else if seconds < 3_600 {
        Some(format!("{}m", seconds / 60))
    } else if seconds < 86_400 {
        Some(format!("{}h", seconds / 3_600))
    } else {
        Some(format!("{}d", seconds / 86_400))
    }
}

fn format_last_connected(epoch_ms: i64, now: SystemTime) -> String {
    format_age(epoch_ms, now).map_or_else(
        || tr("Last connected just now").to_owned(),
        |age| tr_owned(format!("Last connected {age} ago")),
    )
}

fn field_label<'a>(
    label: &'static str,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> iced::widget::Text<'a> {
    text(tr(label))
        .size(layout.text_size_xs())
        .color(theme.text_muted.to_iced())
}

fn feedback_panel<'a, Message: 'a>(
    error: &str,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let background = with_alpha(theme.error, 0.10).to_iced();
    let border = with_alpha(theme.error, 0.55).to_iced();
    container(
        column![
            text(tr("COULDN'T JOIN SESSION"))
                .size(layout.text_size_xs())
                .color(theme.error.to_iced()),
            text(tr_owned(error.to_owned()))
                .size(layout.text_size_sm())
                .color(theme.text_primary.to_iced()),
        ]
        .spacing(layout.padding_xs()),
    )
    .padding(layout.padding_sm())
    .width(Length::Fill)
    .style(move |_theme| container::Style {
        background: Some(Background::Color(background)),
        border: Border {
            color: border,
            width: layout.border_thin(),
            radius: layout.border_radius_sm().into(),
        },
        ..Default::default()
    })
    .into()
}

fn recent_row_style(
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> impl Fn(&iced::Theme) -> container::Style + 'static {
    let background = theme.bg_input.to_iced();
    let border = theme.border_subtle.to_iced();
    move |_theme| container::Style {
        background: Some(Background::Color(background)),
        border: Border {
            color: border,
            width: layout.border_thin(),
            radius: layout.border_radius_sm().into(),
        },
        ..Default::default()
    }
}

/// A thin, always-visible thumb with no track: the gutter only appears when the
/// list overflows, so a visible thumb is how the user learns it scrolls.
fn recent_scrollbar_style(
    theme: &ThemeTokens,
) -> impl Fn(&iced::Theme, scrollable::Status) -> scrollable::Style + 'static {
    let rest = with_alpha(theme.text_muted, 0.45).to_iced();
    let active = with_alpha(theme.text_muted, 0.8).to_iced();
    move |iced_theme, status| {
        let mut style = scrollable::default(iced_theme, status);
        let engaged = matches!(
            status,
            scrollable::Status::Hovered {
                is_vertical_scrollbar_hovered: true,
                ..
            } | scrollable::Status::Dragged {
                is_vertical_scrollbar_dragged: true,
                ..
            }
        );
        let radius = 3.0.into();
        style.vertical_rail = scrollable::Rail {
            background: None,
            border: Border {
                radius,
                ..Border::default()
            },
            scroller: scrollable::Scroller {
                background: Background::Color(if engaged { active } else { rest }),
                border: Border {
                    radius,
                    ..Border::default()
                },
            },
        };
        style
    }
}

fn empty_recent_style(
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> impl Fn(&iced::Theme) -> container::Style + 'static {
    let background = with_alpha(theme.bg_input, 0.55).to_iced();
    let border = theme.border_subtle.to_iced();
    move |_theme| container::Style {
        background: Some(Background::Color(background)),
        border: Border {
            color: border,
            width: layout.border_thin(),
            radius: layout.border_radius_sm().into(),
        },
        ..Default::default()
    }
}

fn primary_button_style(
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + 'static {
    let accent = theme.accent.to_iced();
    let hover = theme.accent_hover.to_iced();
    let disabled = theme.accent_muted.to_iced();
    let foreground = theme.selection_fg.to_iced();
    let disabled_foreground = theme.text_disabled.to_iced();
    move |_theme, status| {
        let (background, text_color) = match status {
            button::Status::Disabled => (disabled, disabled_foreground),
            button::Status::Hovered | button::Status::Pressed => (hover, foreground),
            button::Status::Active => (accent, foreground),
        };
        button::Style {
            background: Some(Background::Color(background)),
            text_color,
            border: Border {
                radius: layout.border_radius_sm().into(),
                ..Border::default()
            },
            ..Default::default()
        }
    }
}

fn secondary_button_style(
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + 'static {
    let normal = theme.bg_input.to_iced();
    let hover = theme.hover.to_iced();
    let pressed = theme.pressed.to_iced();
    let disabled = with_alpha(theme.bg_input, 0.45).to_iced();
    let foreground = theme.text_primary.to_iced();
    let disabled_foreground = theme.text_disabled.to_iced();
    let border = theme.border.to_iced();
    move |_theme, status| button::Style {
        background: Some(Background::Color(match status {
            button::Status::Hovered => hover,
            button::Status::Pressed => pressed,
            button::Status::Disabled => disabled,
            button::Status::Active => normal,
        })),
        text_color: if status == button::Status::Disabled {
            disabled_foreground
        } else {
            foreground
        },
        border: Border {
            color: border,
            width: layout.border_thin(),
            radius: layout.border_radius_sm().into(),
        },
        ..Default::default()
    }
}

fn quiet_button_style(
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + 'static {
    let hover = theme.hover.to_iced();
    let foreground = theme.text_secondary.to_iced();
    let disabled = theme.text_disabled.to_iced();
    move |_theme, status| button::Style {
        background: match status {
            button::Status::Hovered | button::Status::Pressed => Some(Background::Color(hover)),
            _ => None,
        },
        text_color: if status == button::Status::Disabled {
            disabled
        } else {
            foreground
        },
        border: Border {
            radius: layout.border_radius_sm().into(),
            ..Border::default()
        },
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn messages() -> LiveShareJoinMsgs<()> {
        LiveShareJoinMsgs {
            on_input: |_| (),
            on_join: (),
            on_recent: |_| (),
            on_forget: |_| (),
            on_forget_unavailable: (),
            on_refresh: (),
            on_cancel: (),
        }
    }

    fn recent(status: LiveShareRecentStatus) -> LiveShareRecentItem {
        LiveShareRecentItem {
            room_id: "room".to_owned(),
            title: "Claude Code · muxdock".to_owned(),
            tool: "Claude Code".to_owned(),
            project_path: "/git/muxdock".to_owned(),
            host_label: "developer@nova".to_owned(),
            broker_host: "broker.example.com".to_owned(),
            connected_at_ms: 1,
            status,
        }
    }

    #[test]
    fn dialog_builds_empty_manual_and_every_recent_state() {
        let theme = muxdock_theme::dark_plus();
        let _: Element<'_, ()> = live_share_join_dialog(
            "",
            false,
            &[],
            None,
            messages(),
            &theme,
            LayoutScale::identity(),
        );
        let recent = [
            recent(LiveShareRecentStatus::Checking),
            recent(LiveShareRecentStatus::Available),
            recent(LiveShareRecentStatus::Connected),
            recent(LiveShareRecentStatus::Unavailable(
                "Room is no longer active".to_owned(),
            )),
            recent(LiveShareRecentStatus::Unknown(
                "Server could not be reached".to_owned(),
            )),
            recent(LiveShareRecentStatus::Connecting),
        ];
        let _: Element<'_, ()> = live_share_join_dialog(
            "muxdock://join?...",
            false,
            &recent,
            Some("broker unavailable"),
            messages(),
            &theme,
            LayoutScale::identity(),
        );
        let _: Element<'_, ()> = live_share_join_dialog(
            "muxdock://join?...",
            true,
            &recent[..1],
            None,
            messages(),
            &theme,
            LayoutScale::identity(),
        );
    }

    #[test]
    fn age_format_is_compact_and_future_safe() {
        let now = UNIX_EPOCH + Duration::from_secs(10_000);
        assert_eq!(format_age(10_000_000, now), None);
        assert_eq!(format_age(9_880_000, now).as_deref(), Some("2m"));
        assert_eq!(format_age(2_800_000, now).as_deref(), Some("2h"));
        assert_eq!(format_age(20_000_000, now), None);
    }

    #[test]
    fn only_unavailable_rows_count_as_clearable() {
        assert!(!has_unavailable_recent(&[]));
        assert!(!has_unavailable_recent(&[
            recent(LiveShareRecentStatus::Checking),
            recent(LiveShareRecentStatus::Available),
            recent(LiveShareRecentStatus::Connected),
            recent(LiveShareRecentStatus::Unknown("x".into())),
            recent(LiveShareRecentStatus::Connecting),
        ]));
        assert!(has_unavailable_recent(&[
            recent(LiveShareRecentStatus::Available),
            recent(LiveShareRecentStatus::Unavailable("x".into())),
        ]));
    }

    #[test]
    fn unknown_remains_actionable_but_unavailable_does_not() {
        assert!(status_presentation(&LiveShareRecentStatus::Unknown("x".into())).3);
        assert!(!status_presentation(&LiveShareRecentStatus::Unavailable("x".into())).3);
    }
}
