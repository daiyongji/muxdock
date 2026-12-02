//! `exit_footer` — status bar shown under a held (exited) agent pane.
//!
//! Tells the user the child ended and how to relaunch / close. Pure
//! chrome: the text comes from `muxdock_core::exit::footer_label`, the tone from
//! the exit reason.

use iced::widget::{container, text};
use iced::{Element, Length, Padding};
use muxdock_theme::ThemeTokens;

use crate::theme_ext::ToIced;
use muxdock_core::exit::{ExitReason, ExitState, footer_label};

/// Build the footer for a held session.
pub fn exit_footer<'a, Message: 'a>(
    state: &ExitState,
    theme: &ThemeTokens,
) -> Element<'a, Message> {
    let label = footer_label(state);
    // Tone: a failed relaunch is loud (error); a disconnect or non-zero exit is
    // a warning; a clean exit is quiet (secondary text).
    let tone = match (&state.reason, state.code) {
        (ExitReason::RelaunchFailed(_), _) => theme.error,
        (ExitReason::SshDisconnect, _) => theme.warning,
        (ExitReason::Exited, Some(code)) if code != 0 => theme.warning,
        (ExitReason::Exited, _) => theme.text_secondary,
    }
    .to_iced();
    footer_bar(label, tone, theme)
}

/// How loud a pane footer is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FooterTone {
    Quiet,
    Warning,
    Error,
}

/// A one-line notice under a pane, styled like the held-session footer.
pub fn notice_footer<'a, Message: 'a>(
    label: String,
    tone: FooterTone,
    theme: &ThemeTokens,
) -> Element<'a, Message> {
    let color = match tone {
        FooterTone::Quiet => theme.text_secondary,
        FooterTone::Warning => theme.warning,
        FooterTone::Error => theme.error,
    }
    .to_iced();
    footer_bar(label, color, theme)
}

fn footer_bar<'a, Message: 'a>(
    label: String,
    tone: iced::Color,
    theme: &ThemeTokens,
) -> Element<'a, Message> {
    let bg = theme.bg_elevated.to_iced();
    let border = theme.accent_muted.to_iced();

    container(text(label).size(13).color(tone))
        .width(Length::Fill)
        .padding(Padding {
            top: 4.0,
            right: 10.0,
            bottom: 4.0,
            left: 10.0,
        })
        .style(move |_t| iced::widget::container::Style {
            background: Some(iced::Background::Color(bg)),
            border: iced::Border {
                color: border,
                width: 1.0,
                radius: 0.0.into(),
            },
            ..Default::default()
        })
        .into()
}
