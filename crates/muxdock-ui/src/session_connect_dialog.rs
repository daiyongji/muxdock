//! Session Connect dialog (ADR-0267): choose which other Agent sessions a
//! session is connected to.
//!
//! View-only over a plain model the app builds. Every string in the model
//! (session names, Agent and host labels, live status, disabled reasons, the
//! sender note) arrives already localized; this view translates only its own
//! chrome.

use iced::widget::text::Wrapping;
use iced::widget::{Space, button, checkbox, column, container, row, scrollable, text};
use iced::{Alignment, Background, Border, Color, Element, Length, Padding};
use muxdock_core::settings::UiLanguage;
use muxdock_theme::ThemeTokens;

use crate::i18n::{language, tr, translate};
use crate::layout::LayoutScale;
use crate::modal::{modal_card_style, modal_shell};
use crate::style::{
    auto_hide_scrollable_style, icon_button_style, primary_button_style, secondary_button_style,
    truncate_end,
};
use crate::theme_ext::ToIced;

/// One other session the dialog offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionConnectRow {
    /// The app's session index; `on_toggle` receives it.
    pub session_idx: usize,
    pub name: String,
    pub agent: String,
    pub location: String,
    pub status: String,
    pub checked: bool,
    /// `false` greys the row out and ignores clicks; `reason` says why.
    pub enabled: bool,
    pub reason: Option<String>,
}

/// What the dialog shows for the session being connected.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionConnectDialogModel {
    pub session_name: String,
    /// A note about the session itself (for example why it can't send yet).
    pub sender_note: Option<String>,
    pub rows: Vec<SessionConnectRow>,
    pub can_resend_intro: bool,
}

/// Logical width of the dialog card.
const CARD_WIDTH: f32 = 520.0;
/// Tallest the session list grows before it scrolls.
const LIST_MAX_HEIGHT: f32 = 360.0;
/// Character caps for the single-line name and detail of a row.
const NAME_MAX_CHARS: usize = 56;
const DETAIL_MAX_CHARS: usize = 72;

/// The Session Connect dialog. `on_toggle` gets a row's `session_idx`;
/// `on_cancel` also fires when the scrim is clicked.
pub fn session_connect_dialog<'a, Message: Clone + 'a>(
    model: &'a SessionConnectDialogModel,
    on_toggle: impl Fn(usize) -> Message + 'a,
    on_ok: Message,
    on_cancel: Message,
    on_resend_intro: Message,
    theme: &'a ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    let mut header = column![
        text(dialog_title(language(), &model.session_name))
            .size(scale.text_size_xl())
            .color(theme.text_primary.to_iced()),
    ]
    .spacing(scale.padding_xs());
    if let Some(note) = model.sender_note.as_deref() {
        header = header.push(
            text(note)
                .size(scale.text_size_sm())
                .color(theme.text_muted.to_iced()),
        );
    }

    let list: Element<'a, Message> = if model.rows.is_empty() {
        container(
            text(tr("No other Agent sessions"))
                .size(scale.text_size_md())
                .color(theme.text_muted.to_iced()),
        )
        .padding(scale.padding_md())
        .width(Length::Fill)
        .into()
    } else {
        let mut rows = column![].spacing(scale.padding_xs()).padding(Padding {
            top: 0.0,
            // Keep a lane for the auto-hidden scrollbar so its thumb never
            // covers a row's text.
            right: scale.padding_md(),
            bottom: 0.0,
            left: 0.0,
        });
        for item in &model.rows {
            rows = rows.push(session_row(item, on_toggle(item.session_idx), theme, scale));
        }
        container(
            scrollable(rows)
                .width(Length::Fill)
                .height(Length::Shrink)
                .style(auto_hide_scrollable_style(theme)),
        )
        .max_height(scale.scale(LIST_MAX_HEIGHT))
        .into()
    };

    let button_padding = Padding::from([scale.padding_xs(), scale.padding_md()]);
    let mut footer = row![]
        .spacing(scale.padding_sm())
        .align_y(Alignment::Center);
    if model.can_resend_intro {
        footer = footer.push(
            button(text(tr("Re-send introduction")).size(scale.text_size_sm()))
                .padding(Padding::from([scale.padding_xs(), scale.padding_sm()]))
                .style(icon_button_style(theme, false, scale))
                .on_press(on_resend_intro),
        );
    }
    footer = footer
        .push(Space::new().width(Length::Fill))
        .push(
            button(text(tr("Cancel")).size(scale.text_size_sm()))
                .padding(button_padding)
                .style(secondary_button_style(theme, scale))
                .on_press(on_cancel.clone()),
        )
        .push(
            button(text(tr("OK")).size(scale.text_size_sm()))
                .padding(button_padding)
                .style(primary_button_style(theme, scale))
                .on_press(on_ok),
        );

    let card = container(
        column![header, list, footer]
            .spacing(scale.padding_md())
            .padding(scale.padding_xl()),
    )
    .width(Length::Fixed(scale.scale(CARD_WIDTH)))
    .style(modal_card_style(theme, scale));

    modal_shell(card.into(), on_cancel, theme)
}

/// "Connect “A” to other sessions" in `lang`. The session name is user data,
/// so it fills the translated template instead of going through translation.
fn dialog_title(lang: UiLanguage, session_name: &str) -> String {
    translate(lang, "Connect “{name}” to other sessions").replace("{name}", session_name)
}

/// The muted second line of a row: "agent · location · status", skipping
/// empty parts.
fn row_detail(item: &SessionConnectRow) -> String {
    [
        item.agent.as_str(),
        item.location.as_str(),
        item.status.as_str(),
    ]
    .into_iter()
    .map(str::trim)
    .filter(|part| !part.is_empty())
    .collect::<Vec<_>>()
    .join(" · ")
}

/// One selectable session. The whole row toggles, not just the box; a
/// disabled row ignores clicks and shows its reason.
fn session_row<'a, Message: Clone + 'a>(
    item: &'a SessionConnectRow,
    on_toggle: Message,
    theme: &'a ThemeTokens,
    scale: LayoutScale,
) -> Element<'a, Message> {
    let (name_color, detail_color) = if item.enabled {
        (theme.text_primary.to_iced(), theme.text_muted.to_iced())
    } else {
        (theme.text_disabled.to_iced(), theme.text_disabled.to_iced())
    };

    let mut lines = column![
        text(truncate_end(&item.name, NAME_MAX_CHARS))
            .size(scale.text_size_md())
            .color(name_color)
            .width(Length::Fill)
            .wrapping(Wrapping::None),
    ]
    .spacing(2)
    .width(Length::Fill);
    let detail = row_detail(item);
    if !detail.is_empty() {
        lines = lines.push(
            text(truncate_end(&detail, DETAIL_MAX_CHARS))
                .size(scale.text_size_sm())
                .color(detail_color)
                .width(Length::Fill)
                .wrapping(Wrapping::None),
        );
    }
    if !item.enabled
        && let Some(reason) = item.reason.as_deref()
    {
        lines = lines.push(
            text(reason)
                .size(scale.text_size_xs())
                .color(theme.text_muted.to_iced()),
        );
    }

    let mut check = checkbox(item.checked).size(scale.text_size_md());
    if item.enabled {
        let message = on_toggle.clone();
        check = check.on_toggle(move |_| message.clone());
    }

    let mut row_button = button(
        row![check, lines]
            .spacing(scale.padding_md())
            .align_y(Alignment::Center),
    )
    .width(Length::Fill)
    .padding(Padding::from([scale.padding_sm(), scale.padding_md()]))
    .style(row_style(theme, scale));
    if item.enabled {
        row_button = row_button.on_press(on_toggle);
    }
    row_button.into()
}

/// Flat row with a hover fill; a disabled row stays flat.
fn row_style(
    theme: &ThemeTokens,
    scale: LayoutScale,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + 'static {
    let hover = theme.hover.to_iced();
    let radius = scale.border_radius_sm();
    move |_t, status| button::Style {
        background: Some(Background::Color(match status {
            button::Status::Hovered | button::Status::Pressed => hover,
            button::Status::Active | button::Status::Disabled => Color::TRANSPARENT,
        })),
        border: Border {
            radius: radius.into(),
            ..Border::default()
        },
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row_for(session_idx: usize, name: &str) -> SessionConnectRow {
        SessionConnectRow {
            session_idx,
            name: name.into(),
            agent: "Claude Code".into(),
            location: "orchard · homebox".into(),
            status: "Idle".into(),
            checked: false,
            enabled: true,
            reason: None,
        }
    }

    #[test]
    fn session_connect_dialog_builds_for_empty_and_mixed_models() {
        let theme = muxdock_theme::dark_plus();
        let ls = LayoutScale::identity();

        let empty = SessionConnectDialogModel {
            session_name: "sparrow".into(),
            ..SessionConnectDialogModel::default()
        };
        let _: Element<'_, ()> = session_connect_dialog(&empty, |_| (), (), (), (), &theme, ls);

        let mixed = SessionConnectDialogModel {
            session_name: "sparrow".into(),
            sender_note: Some(
                "This session can't send: MuxDock has not found its transcript yet".into(),
            ),
            rows: vec![
                SessionConnectRow {
                    checked: true,
                    ..row_for(1, "kestrel")
                },
                row_for(2, "vega"),
                SessionConnectRow {
                    enabled: false,
                    reason: Some("WSL sessions can't be connected yet".into()),
                    ..row_for(3, "nova")
                },
                SessionConnectRow {
                    enabled: false,
                    checked: true,
                    reason: None,
                    ..row_for(4, "mytrade")
                },
            ],
            can_resend_intro: true,
        };
        let _: Element<'_, usize> = session_connect_dialog(
            &mixed,
            |idx| idx,
            100,
            101,
            102,
            &theme,
            LayoutScale::new(1.5),
        );
    }

    #[test]
    fn title_puts_the_session_name_into_each_language() {
        assert_eq!(
            dialog_title(UiLanguage::English, "sparrow"),
            "Connect “sparrow” to other sessions"
        );
        assert_eq!(
            dialog_title(UiLanguage::SimplifiedChinese, "sparrow"),
            "连接「sparrow」到其他会话"
        );
    }

    #[test]
    fn row_detail_skips_empty_parts() {
        assert_eq!(
            row_detail(&row_for(0, "vega")),
            "Claude Code · orchard · homebox · Idle"
        );
        let sparse = SessionConnectRow {
            location: "  ".into(),
            status: String::new(),
            ..row_for(0, "vega")
        };
        assert_eq!(row_detail(&sparse), "Claude Code");
    }
}
