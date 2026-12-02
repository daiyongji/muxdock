use iced::widget::{Space, button, column, container, row, scrollable, text};
use iced::{Alignment, Background, Border, Element, Length, Padding};
use muxdock_core::project_settings::project_dialog::{ProjectBrowseState, ProjectDialogState};
use muxdock_theme::ThemeTokens;

use crate::i18n::{tr, tr_owned};
use crate::layout::LayoutScale;
use crate::modal::{modal_card_style, modal_shell};
use crate::project_target_dialog::{PROJECT_DIALOG_WIDTH, dialog_header};
use crate::settings_controls::input_style_fn;
use crate::standard_text_edit::text_input;
use crate::style::{primary_button_style, secondary_button_style, with_alpha};
use crate::theme_ext::ToIced;

/// Vertical padding shared by the inputs and the buttons beside them, so a
/// field and its button line up at the same height.
const CONTROL_PAD_Y: f32 = 6.0;
const BROWSER_LIST_HEIGHT: f32 = 180.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectField {
    Name,
    Path,
}

/// The Add/Edit project form. `on_back` returns to the target step; it is
/// `None` when editing, where the target cannot change.
#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub fn project_dialog<'a, Message: Clone + 'a>(
    state: &'a ProjectDialogState,
    on_close: Message,
    on_back: Option<Message>,
    on_field: impl Fn(ProjectField, String) -> Message + Clone + 'a,
    on_browse: Message,
    on_browse_entry: impl Fn(String) -> Message + 'a,
    on_browse_parent: Message,
    on_save: Message,
    on_delete_request: Message,
    on_delete_confirm: Message,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let title = if state.is_editing() {
        "Edit project"
    } else {
        "Add project"
    };
    // Translate the target first: "Location: {label}" only translates its
    // prefix, which left "位置：Local".
    let location = tr_owned(format!(
        "Location: {}",
        tr_owned(state.target_label.clone())
    ));
    let header = dialog_header(
        tr(title).into(),
        location,
        on_back,
        on_close.clone(),
        theme,
        layout,
    );

    let control_pad = Padding::from([layout.scale(CONTROL_PAD_Y), layout.padding_md()]);
    let browse_label = if matches!(state.browser, ProjectBrowseState::Loading { .. }) {
        "Loading…"
    } else {
        "Browse…"
    };
    let path_field = on_field.clone();
    // The name follows the directory until it is edited, so the directory
    // comes first.
    let directory = field(
        "Project directory",
        row![
            text_input(tr("Type a path or browse"), &state.path)
                .on_input(move |value| path_field(ProjectField::Path, value))
                .size(layout.text_size_md())
                .padding(control_pad)
                .style(input_style_fn(theme, layout, false))
                .width(Length::Fill),
            button(text(tr(browse_label)).size(layout.text_size_md()))
                .padding(control_pad)
                .style(secondary_button_style(theme, layout))
                .on_press(on_browse),
        ]
        .spacing(layout.padding_sm())
        .align_y(Alignment::Center),
        theme,
        layout,
    );
    let name = field(
        "Project name",
        text_input(tr("Defaults to the folder name"), &state.name)
            .on_input(move |value| on_field(ProjectField::Name, value))
            .size(layout.text_size_md())
            .padding(control_pad)
            .style(input_style_fn(theme, layout, false))
            .width(Length::Fill),
        theme,
        layout,
    );

    let mut form = column![header, directory]
        .spacing(layout.padding_lg())
        .width(Length::Fill);
    if let Some(browser) = browser_panel(
        &state.browser,
        on_browse_entry,
        on_browse_parent,
        theme,
        layout,
    ) {
        form = form.push(browser);
    }
    form = form.push(name);

    if let Some(error) = &state.error {
        form = form.push(
            text(error)
                .size(layout.text_size_sm())
                .color(theme.error.to_iced()),
        );
    }
    if state.delete_confirmation {
        form = form.push(delete_confirmation(on_delete_confirm, theme, layout));
    }
    form = form.push(footer(
        state,
        on_close.clone(),
        on_save,
        on_delete_request,
        theme,
        layout,
    ));

    let card = container(form)
        .padding(layout.padding_xl())
        .width(Length::Fixed(layout.scale(PROJECT_DIALOG_WIDTH)))
        .style(modal_card_style(theme, layout));
    modal_shell(card.into(), on_close, theme)
}

fn field<'a, Message: 'a>(
    label: &'static str,
    control: impl Into<Element<'a, Message>>,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    column![
        text(tr(label))
            .size(layout.text_size_sm())
            .color(theme.text_secondary.to_iced()),
        control.into(),
    ]
    .spacing(layout.padding_sm())
    .into()
}

/// The folder browser opened by Browse…: an Up button and hint above a
/// framed, scrolling list of subfolders.
fn browser_panel<'a, Message: Clone + 'a>(
    browser: &'a ProjectBrowseState,
    on_browse_entry: impl Fn(String) -> Message + 'a,
    on_browse_parent: Message,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Option<Element<'a, Message>> {
    let up = button(text(format!("‹ {}", tr("Up"))).size(layout.text_size_sm()))
        .padding(Padding::from([layout.padding_xs(), layout.padding_md()]))
        .style(secondary_button_style(theme, layout))
        .on_press(on_browse_parent);
    let (hint, hint_color, list): (&str, _, Option<Element<'a, Message>>) = match browser {
        ProjectBrowseState::Closed | ProjectBrowseState::Loading { .. } => return None,
        ProjectBrowseState::Error { message, .. } => (message, theme.error.to_iced(), None),
        ProjectBrowseState::Ready { entries, .. } => {
            let mut rows = column![].spacing(1);
            if entries.is_empty() {
                rows = rows.push(
                    container(
                        text(tr("No subfolders"))
                            .size(layout.text_size_sm())
                            .color(theme.text_muted.to_iced()),
                    )
                    .padding(Padding::from([layout.padding_sm(), layout.padding_md()])),
                );
            } else {
                for entry in entries {
                    rows = rows.push(
                        button(
                            row![
                                text("▸")
                                    .size(layout.text_size_sm())
                                    .color(theme.text_muted.to_iced()),
                                text(entry.as_str())
                                    .size(layout.text_size_md())
                                    .color(theme.text_primary.to_iced()),
                            ]
                            .spacing(layout.padding_sm())
                            .align_y(Alignment::Center),
                        )
                        .width(Length::Fill)
                        .padding(Padding::from([layout.padding_sm(), layout.padding_md()]))
                        .style(list_row_style(theme, layout))
                        .on_press(on_browse_entry(entry.clone())),
                    );
                }
            }
            let list = scrollable(rows)
                .height(Length::Fixed(layout.scale(BROWSER_LIST_HEIGHT)))
                .style(crate::style::auto_hide_scrollable_style(theme));
            (
                tr("Choose this directory or open a subfolder"),
                theme.text_muted.to_iced(),
                Some(list.into()),
            )
        }
    };
    let mut panel = column![
        row![
            up,
            text(hint)
                .size(layout.text_size_sm())
                .color(hint_color)
                .width(Length::Fill),
        ]
        .spacing(layout.padding_md())
        .align_y(Alignment::Center)
        .padding(layout.padding_sm()),
    ];
    if let Some(list) = list {
        let rule = theme.border_subtle.to_iced();
        panel = panel.push(
            container(Space::new().width(Length::Fill).height(1.0)).style(move |_theme| {
                container::Style {
                    background: Some(Background::Color(rule)),
                    ..Default::default()
                }
            }),
        );
        panel = panel.push(container(list).padding(layout.padding_xs()));
    }
    let bg = theme.bg_input.to_iced();
    let border = theme.border_subtle.to_iced();
    Some(
        container(panel)
            .width(Length::Fill)
            .style(move |_theme| container::Style {
                background: Some(Background::Color(bg)),
                border: Border {
                    color: border,
                    width: layout.border_thin(),
                    radius: layout.border_radius_sm().into(),
                },
                ..Default::default()
            })
            .into(),
    )
}

fn list_row_style(
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + 'static {
    let hover = theme.hover.to_iced();
    let pressed = theme.pressed.to_iced();
    let foreground = theme.text_primary.to_iced();
    move |_theme, status| button::Style {
        background: match status {
            button::Status::Hovered => Some(Background::Color(hover)),
            button::Status::Pressed => Some(Background::Color(pressed)),
            _ => None,
        },
        text_color: foreground,
        border: Border {
            radius: layout.border_radius_sm().into(),
            ..Border::default()
        },
        ..Default::default()
    }
}

fn delete_confirmation<'a, Message: Clone + 'a>(
    on_confirm: Message,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let error = theme.error.to_iced();
    let tint = with_alpha(theme.error, 0.10).to_iced();
    container(
        row![
            text(tr(
                "Remove this configured project? Running sessions stay open."
            ))
            .size(layout.text_size_sm())
            .color(error)
            .width(Length::Fill),
            button(text(tr("Confirm remove")).size(layout.text_size_sm()))
                .padding(Padding::from([layout.padding_xs(), layout.padding_md()]))
                .style(danger_button_style(theme, layout))
                .on_press(on_confirm),
        ]
        .spacing(layout.padding_md())
        .align_y(Alignment::Center),
    )
    .padding(Padding::from([layout.padding_sm(), layout.padding_md()]))
    .style(move |_theme| container::Style {
        background: Some(Background::Color(tint)),
        border: Border {
            color: error,
            width: layout.border_thin(),
            radius: layout.border_radius_sm().into(),
        },
        ..Default::default()
    })
    .into()
}

/// Remove (editing only) on the left; Cancel and the primary Save on the right.
fn footer<'a, Message: Clone + 'a>(
    state: &ProjectDialogState,
    on_close: Message,
    on_save: Message,
    on_delete_request: Message,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let pad = Padding::from([layout.scale(CONTROL_PAD_Y), layout.padding_lg()]);
    let mut actions = row![]
        .spacing(layout.padding_sm())
        .align_y(Alignment::Center);
    if state.is_editing() {
        actions = actions.push(
            button(text(tr("Remove")).size(layout.text_size_md()))
                .padding(pad)
                .style(danger_button_style(theme, layout))
                .on_press(on_delete_request),
        );
    }
    let mut save = button(
        text(tr(if state.saving { "Saving..." } else { "Save" })).size(layout.text_size_md()),
    )
    .padding(pad)
    .style(primary_button_style(theme, layout));
    if state.can_save() {
        save = save.on_press(on_save);
    }
    actions
        .push(Space::new().width(Length::Fill))
        .push(
            button(text(tr("Cancel")).size(layout.text_size_md()))
                .padding(pad)
                .style(secondary_button_style(theme, layout))
                .on_press(on_close),
        )
        .push(save)
        .padding(Padding {
            top: layout.padding_sm(),
            ..Padding::ZERO
        })
        .into()
}

/// Bordered destructive action: error-coloured text, tinted on hover.
fn danger_button_style(
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + 'static {
    let error = theme.error.to_iced();
    let hover = with_alpha(theme.error, 0.16).to_iced();
    let border = with_alpha(theme.error, 0.55).to_iced();
    move |_theme, status| button::Style {
        background: match status {
            button::Status::Hovered | button::Status::Pressed => Some(Background::Color(hover)),
            _ => None,
        },
        text_color: error,
        border: Border {
            color: border,
            width: layout.border_thin(),
            radius: layout.border_radius_sm().into(),
        },
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use muxdock_core::project_catalog::ProjectTargetSpec;

    fn build(state: &ProjectDialogState, on_back: Option<()>) {
        let theme = muxdock_theme::dark_plus();
        let _: Element<'_, ()> = project_dialog(
            state,
            (),
            on_back,
            |_, _| (),
            (),
            |_| (),
            (),
            (),
            (),
            (),
            &theme,
            LayoutScale::identity(),
        );
    }

    #[test]
    fn add_dialog_builds() {
        let state = ProjectDialogState::new(ProjectTargetSpec::Local, "Local");
        build(&state, Some(()));
    }

    #[test]
    fn dialog_builds_with_browser_error_and_delete_confirmation() {
        let mut state = ProjectDialogState::new(ProjectTargetSpec::Local, "Local");
        for browser in [
            ProjectBrowseState::Loading { request_id: 1 },
            ProjectBrowseState::Ready {
                request_id: 1,
                entries: Vec::new(),
            },
            ProjectBrowseState::Ready {
                request_id: 1,
                entries: vec!["crates".into()],
            },
            ProjectBrowseState::Error {
                request_id: 1,
                message: "denied".into(),
            },
        ] {
            state.browser = browser;
            state.error = Some("bad path".into());
            state.delete_confirmation = true;
            build(&state, None);
        }
    }
}
