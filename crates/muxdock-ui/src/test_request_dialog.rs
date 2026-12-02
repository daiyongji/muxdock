//! "Send to test agent" request-envelope modal. Mirrors the scrim +
//! center-card pattern shared by the catalog and provider dialogs.
//!
//! Prefilled requirement (from the selection) + an editable launch/access
//! hint + a target picker over eligible local sessions. State lives in
//! `muxdock_core::test_loop::TestRequestState`; this is the view only.

use iced::widget::{button, column, container, pick_list, row, text, text_editor};
use iced::{Element, Length, Padding};
use muxdock_core::test_loop::{TargetChoice, TestRequestState};
use muxdock_theme::ThemeTokens;

use crate::i18n::tr;
use crate::layout::LayoutScale;
use crate::modal::{modal_card_style, modal_shell};
use crate::standard_text_edit::{text_editor as standard_text_editor, text_input};
use crate::theme_ext::ToIced;

/// The request-envelope modal.
///
/// The requirement is a multi-line `text_editor` whose `Content` lives in the
/// app (iced-stateful), passed in here; edits flow out via `on_requirement_action`
/// and the app mirrors `content.text()` into `state.requirement`.
#[allow(clippy::too_many_arguments)]
pub fn test_request_dialog<'a, Message: Clone + 'a>(
    state: &'a TestRequestState,
    requirement: &'a text_editor::Content,
    on_requirement_action: impl Fn(text_editor::Action) -> Message + 'a,
    on_hint_changed: impl Fn(String) -> Message + 'a,
    on_target_selected: impl Fn(TargetChoice) -> Message + 'a,
    on_send: Message,
    on_cancel: Message,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let label = |s: &'static str| {
        text(tr(s))
            .size(layout.text_size_sm())
            .color(theme.text_secondary.to_iced())
    };

    let hint = text_input(
        "e.g. cargo run -p muxdock  or  http://localhost:3000",
        &state.launch_hint,
    )
    .on_input(on_hint_changed)
    .size(layout.text_size_md())
    .padding(layout.padding_xs());

    let requirement = standard_text_editor(requirement)
        .placeholder(tr("What should the test agent verify?"))
        .on_action(on_requirement_action)
        .height(Length::Fixed(120.0))
        .padding(layout.padding_xs());

    let picker: Element<'a, Message> = if state.targets.is_empty() {
        text(tr("No local session available to act as a test agent."))
            .size(layout.text_size_sm())
            .color(theme.error.to_iced())
            .into()
    } else {
        pick_list(
            state.targets.clone(),
            state.selected.clone(),
            on_target_selected,
        )
        .text_size(layout.text_size_md())
        .padding(layout.padding_xs())
        .width(Length::Fill)
        .into()
    };

    let cancel_btn = button(
        text(tr("Cancel"))
            .size(layout.text_size_sm())
            .color(theme.text_primary.to_iced()),
    )
    .padding(Padding::from([layout.padding_xs(), layout.padding_md()]))
    .on_press(on_cancel.clone());

    // Primary-styled Send: accent fill when enabled, muted when disabled (so a
    // not-yet-sendable request reads as clearly inactive). Label color is left
    // to the style's `text_color` so it dims with the button.
    let accent = theme.accent.to_iced();
    let muted_bg = theme.bg_elevated.to_iced();
    let fg_on = theme.text_primary.to_iced();
    let fg_off = theme.text_disabled.to_iced();
    let hover = theme.hover.to_iced();
    let border = theme.border.to_iced();
    let radius = layout.border_radius_sm();
    let mut send_btn = button(text(tr("Send")).size(layout.text_size_sm()))
        .padding(Padding::from([layout.padding_xs(), layout.padding_md()]))
        .style(move |_t, status| {
            let (bg, fg) = match status {
                button::Status::Disabled => (muted_bg, fg_off),
                button::Status::Hovered | button::Status::Pressed => (hover, fg_on),
                button::Status::Active => (accent, fg_on),
            };
            button::Style {
                background: Some(iced::Background::Color(bg)),
                text_color: fg,
                border: iced::Border {
                    radius: radius.into(),
                    width: 0.0,
                    color: border,
                },
                ..Default::default()
            }
        });
    if state.can_send() {
        send_btn = send_btn.on_press(on_send);
    }

    let action_row = row![
        container(text("")).width(Length::Fill),
        cancel_btn,
        send_btn,
    ]
    .spacing(layout.padding_sm());

    let form = column![
        text(tr("Send to test agent"))
            .size(layout.text_size_xl())
            .color(theme.text_primary.to_iced()),
        label("App under test (launch / URL):"),
        hint,
        label("Test requirement:"),
        requirement,
        label("Target test agent:"),
        picker,
        action_row,
    ]
    .spacing(layout.padding_md())
    .padding(layout.padding_xl());

    let card = container(form)
        .width(Length::Fixed(560.0))
        .style(modal_card_style(theme, layout));

    modal_shell(card.into(), on_cancel, theme)
}
