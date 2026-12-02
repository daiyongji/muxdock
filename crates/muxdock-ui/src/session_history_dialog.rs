use std::collections::HashSet;

use iced::widget::{button, column, container, row, text};
use iced::{Element, Length};
use muxdock_core::project_view::{AgentTool, SessionEntry};
use muxdock_theme::ThemeTokens;

use crate::i18n::tr;
use crate::layout::LayoutScale;
use crate::modal::{modal_card_style, modal_shell};
use crate::session_view::{SessionViewState, session_view};
use crate::theme_ext::ToIced;

#[allow(clippy::too_many_arguments)]
pub fn session_history_dialog<'a, Message: Clone + 'a, S: std::hash::BuildHasher>(
    project: &'a SessionViewState,
    search_visible: bool,
    search_query: &str,
    open_session_ids: &'a HashSet<String, S>,
    focused_session_id: Option<&'a str>,
    on_close: Message,
    on_toggle_tool: impl Fn(AgentTool) -> Message + Clone + 'a,
    on_select: impl Fn(SessionEntry) -> Message + Clone + 'a,
    on_toggle_show_more: impl Fn(AgentTool) -> Message + Clone + 'a,
    on_toggle_search: Message,
    on_search_input: impl Fn(String) -> Message + 'a,
    spinner_frame: usize,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let header = row![
        column![
            text(tr("Session history"))
                .size(layout.text_size_xl())
                .color(theme.text_primary.to_iced()),
            text(&project.name)
                .size(layout.text_size_sm())
                .color(theme.text_muted.to_iced()),
        ]
        .width(Length::Fill),
        button(text(tr("Search"))).on_press(on_toggle_search),
        button(text(tr("Close"))).on_press(on_close.clone()),
    ]
    .spacing(layout.padding_sm());

    let history = session_view(
        project,
        search_visible,
        search_query,
        open_session_ids,
        focused_session_id,
        on_toggle_tool,
        on_select,
        on_toggle_show_more,
        on_search_input,
        spinner_frame,
        theme,
        layout,
    );
    let card = container(column![header, history].spacing(layout.padding_md()))
        .padding(layout.padding_xl())
        .width(Length::Fixed(layout.scale(680.0)))
        .height(Length::Fixed(layout.scale(700.0)))
        .style(modal_card_style(theme, layout));
    modal_shell(card.into(), on_close, theme)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_dialog_builds() {
        let project = SessionViewState {
            name: "muxdock".into(),
            expanded: true,
            tool_groups: vec![],
            loading: true,
            error: None,
        };
        let theme = muxdock_theme::dark_plus();
        let _: Element<'_, ()> = session_history_dialog(
            &project,
            false,
            "",
            &HashSet::new(),
            None,
            (),
            |_| (),
            |_| (),
            |_| (),
            (),
            |_| (),
            0,
            &theme,
            LayoutScale::identity(),
        );
    }
}
