use iced::widget::{button, column, container, pick_list, row, text};
use iced::{Element, Length, Padding};
use muxdock_core::project_settings::{HostConnectionMode, SshHostDialogState};
use muxdock_theme::ThemeTokens;

use crate::i18n::{tr, tr_owned};
use crate::layout::LayoutScale;
use crate::modal::{modal_card_style, modal_shell};
use crate::standard_text_edit::text_input;
use crate::theme_ext::ToIced;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SshHostField {
    Name,
    Hostname,
    User,
    Port,
}

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn ssh_host_dialog<'a, Message: Clone + 'a>(
    state: &'a SshHostDialogState,
    on_close: Message,
    on_mode: impl Fn(HostConnectionMode) -> Message + Clone + 'a,
    on_alias: impl Fn(String) -> Message + 'a,
    on_field: impl Fn(SshHostField, String) -> Message + Clone + 'a,
    on_test: Message,
    on_save: Message,
    on_delete_request: Message,
    on_delete_confirm: Message,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let title = if state.host_id.is_some() {
        "Edit SSH host"
    } else {
        "Add SSH host"
    };
    let field = on_field.clone();
    let name = text_input(tr("Display name"), &state.name)
        .on_input(move |value| field(SshHostField::Name, value))
        .padding(layout.padding_sm());

    let tabs = row![
        mode_button(
            "SSH config",
            state.mode == HostConnectionMode::ConfigAlias,
            on_mode.clone()(HostConnectionMode::ConfigAlias),
            layout,
        ),
        mode_button(
            "Manual",
            state.mode == HostConnectionMode::Manual,
            on_mode(HostConnectionMode::Manual),
            layout,
        ),
    ]
    .spacing(layout.padding_sm());

    let connection: Element<'a, Message> = match state.mode {
        HostConnectionMode::ConfigAlias => {
            let aliases: Vec<String> = state
                .aliases
                .iter()
                .map(|host| host.alias.clone())
                .collect();
            column![
                text(tr("SSH config alias")).size(layout.text_size_sm()),
                pick_list(aliases, state.selected_alias.clone(), on_alias)
                    .placeholder(tr("Select an alias"))
                    .width(Length::Fill),
                labeled_input(
                    "Port override (optional)",
                    &state.port_draft,
                    SshHostField::Port,
                    on_field,
                    layout,
                ),
            ]
            .spacing(layout.padding_sm())
            .into()
        }
        HostConnectionMode::Manual => column![
            labeled_input(
                "Hostname",
                &state.hostname,
                SshHostField::Hostname,
                on_field.clone(),
                layout,
            ),
            labeled_input(
                "User",
                &state.user,
                SshHostField::User,
                on_field.clone(),
                layout,
            ),
            labeled_input(
                "Port (optional)",
                &state.port_draft,
                SshHostField::Port,
                on_field,
                layout,
            ),
        ]
        .spacing(layout.padding_sm())
        .into(),
    };

    let mut form = column![
        text(tr(title))
            .size(layout.text_size_xl())
            .color(theme.text_primary.to_iced()),
        text(tr(
            "Open sessions keep their existing connection when a host is edited."
        ))
        .size(layout.text_size_sm())
        .color(theme.text_muted.to_iced()),
        text(tr("Name")).size(layout.text_size_sm()),
        name,
        tabs,
        connection,
    ]
    .spacing(layout.padding_md());

    if let Some(message) = &state.test_message {
        form = form.push(
            text(message)
                .size(layout.text_size_sm())
                .color(theme.text_secondary.to_iced()),
        );
    }
    if let Some(error) = &state.error {
        form = form.push(
            text(error)
                .size(layout.text_size_sm())
                .color(theme.error.to_iced()),
        );
    }
    if let Some(count) = state.delete_confirmation {
        form = form.push(
            container(
                column![
                    text(tr_owned(format!(
                        "Delete this host and its {count} configured project(s)?"
                    )))
                    .color(theme.error.to_iced()),
                    button(text(tr("Confirm delete"))).on_press(on_delete_confirm),
                ]
                .spacing(layout.padding_sm()),
            )
            .padding(layout.padding_sm()),
        );
    }

    let mut test = button(text(tr(if state.testing {
        "Testing..."
    } else {
        "Test connection"
    })));
    if !state.testing && state.to_host_spec().is_ok() {
        test = test.on_press(on_test);
    }
    let mut save = button(text(tr(if state.saving { "Saving..." } else { "Save" })));
    if state.can_save() {
        save = save.on_press(on_save);
    }
    let delete: Element<'a, Message> = if state.host_id.is_some() {
        button(text(tr("Delete")))
            .on_press(on_delete_request)
            .into()
    } else {
        container(text("")).into()
    };
    let actions = row![
        delete,
        container(text("")).width(Length::Fill),
        test,
        button(text(tr("Cancel"))).on_press(on_close.clone()),
        save,
    ]
    .spacing(layout.padding_sm());
    form = form.push(actions);

    let card = container(form.padding(layout.padding_xl()))
        .width(Length::Fixed(layout.scale(520.0)))
        .style(modal_card_style(theme, layout));
    modal_shell(card.into(), on_close, theme)
}

fn labeled_input<'a, Message: Clone + 'a>(
    label: &'static str,
    value: &str,
    field: SshHostField,
    on_field: impl Fn(SshHostField, String) -> Message + 'a,
    layout: LayoutScale,
) -> Element<'a, Message> {
    column![
        text(tr(label)).size(layout.text_size_sm()),
        text_input(tr(label), value)
            .on_input(move |value| on_field(field, value))
            .padding(layout.padding_sm()),
    ]
    .spacing(layout.padding_xs())
    .into()
}

fn mode_button<'a, Message: Clone + 'a>(
    label: &'static str,
    selected: bool,
    on_press: Message,
    layout: LayoutScale,
) -> Element<'a, Message> {
    button(text(if selected {
        format!("● {}", tr(label))
    } else {
        tr(label).to_string()
    }))
    .padding(Padding::from([layout.padding_xs(), layout.padding_md()]))
    .on_press(on_press)
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_dialog_builds() {
        let state = SshHostDialogState::new(Vec::new());
        let theme = muxdock_theme::dark_plus();
        let _: Element<'_, ()> = ssh_host_dialog(
            &state,
            (),
            |_| (),
            |_| (),
            |_, _| (),
            (),
            (),
            (),
            (),
            &theme,
            LayoutScale::identity(),
        );
    }
}
