use iced::widget::{button, column, container, row, scrollable, text};
use iced::{Alignment, Background, Border, Element, Length, Padding};
use muxdock_core::project_catalog::{ProjectTargetSpec, SshConnectionSpec, SshHostSpec};
use muxdock_theme::ThemeTokens;

use crate::i18n::tr;
use crate::layout::LayoutScale;
use crate::modal::{modal_card_style, modal_shell};
use crate::style::{icon_button_style, secondary_button_style};
use crate::theme_ext::ToIced;

/// Width shared by both Add-project steps, so moving from the target to the
/// form does not resize the card.
pub(crate) const PROJECT_DIALOG_WIDTH: f32 = 480.0;
/// The target list scrolls inside the card beyond this height.
const TARGET_DIALOG_MAX_HEIGHT: f32 = 520.0;
const BADGE_SIZE: f32 = 28.0;

#[allow(clippy::too_many_arguments)]
pub fn project_target_dialog<'a, Message: Clone + 'a>(
    distros: &'a [String],
    distros_loading: bool,
    hosts: &'a [SshHostSpec],
    on_close: Message,
    on_select: impl Fn(ProjectTargetSpec) -> Message + Clone + 'a,
    on_add_ssh_host: Message,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let header = dialog_header(
        tr("Add project").into(),
        tr("Choose where the project lives").into(),
        None,
        on_close.clone(),
        theme,
        layout,
    );

    let mut choices = column![target_button(
        "L",
        tr("Local").into(),
        tr("This computer").into(),
        on_select(ProjectTargetSpec::Local),
        theme,
        layout,
    )]
    .spacing(layout.padding_sm());

    choices = choices.push(section_label("WSL", theme, layout));
    if distros_loading {
        choices = choices.push(placeholder_row(
            "Discovering distributions…",
            None,
            theme,
            layout,
        ));
    } else if distros.is_empty() {
        choices = choices.push(placeholder_row(
            "No WSL distributions found",
            None,
            theme,
            layout,
        ));
    } else {
        for distro in distros {
            choices = choices.push(target_button(
                "W",
                distro.clone(),
                tr("WSL distribution").into(),
                on_select.clone()(ProjectTargetSpec::Wsl {
                    distro: distro.clone(),
                }),
                theme,
                layout,
            ));
        }
    }

    choices = choices.push(section_label("SSH HOSTS", theme, layout));
    if hosts.is_empty() {
        choices = choices.push(placeholder_row(
            "No SSH hosts yet",
            Some((tr("Add SSH host"), on_add_ssh_host)),
            theme,
            layout,
        ));
    } else {
        for host in hosts {
            choices = choices.push(target_button(
                "S",
                host.name.clone(),
                ssh_detail(host),
                on_select.clone()(ProjectTargetSpec::Ssh {
                    host_id: host.id.clone(),
                }),
                theme,
                layout,
            ));
        }
    }

    let body = scrollable(choices)
        .height(Length::Shrink)
        .style(crate::style::auto_hide_scrollable_style(theme));
    let card = container(column![header, body].spacing(layout.padding_lg()))
        .padding(layout.padding_xl())
        .width(Length::Fixed(layout.scale(PROJECT_DIALOG_WIDTH)))
        .max_height(layout.scale(TARGET_DIALOG_MAX_HEIGHT))
        .style(modal_card_style(theme, layout));
    modal_shell(card.into(), on_close, theme)
}

/// Title, subtitle, an optional back arrow and the close button, shared by
/// both Add-project steps.
pub(crate) fn dialog_header<'a, Message: Clone + 'a>(
    title: String,
    subtitle: String,
    on_back: Option<Message>,
    on_close: Message,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let labels = column![
        text(title)
            .size(layout.text_size_header())
            .color(theme.text_primary.to_iced()),
        text(subtitle)
            .size(layout.text_size_sm())
            .color(theme.text_secondary.to_iced()),
    ]
    .spacing(layout.padding_xs())
    .width(Length::Fill);
    let mut header = row![].spacing(layout.padding_sm());
    if let Some(on_back) = on_back {
        header = header.push(header_icon_button("‹", on_back, theme, layout));
    }
    header
        .push(labels)
        .push(header_icon_button("×", on_close, theme, layout))
        .align_y(Alignment::Center)
        .into()
}

fn header_icon_button<'a, Message: Clone + 'a>(
    glyph: &'static str,
    message: Message,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let size = layout.scale(BADGE_SIZE);
    button(
        container(text(glyph).size(layout.text_size_header()))
            .center_x(Length::Fixed(size))
            .center_y(Length::Fixed(size)),
    )
    .padding(0)
    .style(icon_button_style(theme, false, layout))
    .on_press(message)
    .into()
}

/// An alias whose name is the host itself says nothing new; name the kind.
fn ssh_detail(host: &SshHostSpec) -> String {
    let detail = connection_label(&host.connection);
    if detail == host.name {
        tr("SSH host").into()
    } else {
        detail
    }
}

fn connection_label(connection: &SshConnectionSpec) -> String {
    match connection {
        SshConnectionSpec::ConfigAlias { alias, port } => {
            port.map_or_else(|| alias.clone(), |port| format!("{alias}:{port}"))
        }
        SshConnectionSpec::Manual {
            hostname,
            user,
            port,
        } => {
            let destination = if user.is_empty() {
                hostname.clone()
            } else {
                format!("{user}@{hostname}")
            };
            port.map_or(destination.clone(), |port| format!("{destination}:{port}"))
        }
    }
}

fn target_button<'a, Message: Clone + 'a>(
    badge: &'static str,
    title: String,
    detail: String,
    message: Message,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let badge_bg = theme.bg_overlay.to_iced();
    let border = theme.border.to_iced();
    let badge_text = theme.text_secondary.to_iced();
    // `center_x`/`center_y` also set the size: passing `Fill` here stretched
    // the badge across half the row.
    let badge = container(text(badge).size(layout.text_size_sm()).color(badge_text))
        .center_x(Length::Fixed(layout.scale(BADGE_SIZE)))
        .center_y(Length::Fixed(layout.scale(BADGE_SIZE)))
        .style(move |_theme| container::Style {
            background: Some(Background::Color(badge_bg)),
            border: Border {
                color: border,
                width: layout.border_thin(),
                radius: layout.border_radius_sm().into(),
            },
            ..Default::default()
        });
    button(
        row![
            badge,
            column![
                text(title)
                    .size(layout.text_size_md())
                    .color(theme.text_primary.to_iced()),
                text(detail)
                    .size(layout.text_size_sm())
                    .color(theme.text_muted.to_iced()),
            ]
            .spacing(1)
            .width(Length::Fill),
            text("›")
                .size(layout.text_size_header())
                .color(theme.text_muted.to_iced()),
        ]
        .spacing(layout.padding_md())
        .align_y(Alignment::Center),
    )
    .width(Length::Fill)
    .padding(Padding::from([layout.padding_md(), layout.padding_md()]))
    .style(target_button_style(theme, layout))
    .on_press(message)
    .into()
}

fn target_button_style(
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + 'static {
    let normal = theme.bg_elevated.to_iced();
    let hover = theme.hover.to_iced();
    let pressed = theme.pressed.to_iced();
    let border = theme.border.to_iced();
    let text = theme.text_primary.to_iced();
    move |_theme, status| button::Style {
        background: Some(Background::Color(match status {
            button::Status::Hovered => hover,
            button::Status::Pressed => pressed,
            _ => normal,
        })),
        text_color: text,
        border: Border {
            color: border,
            width: layout.border_thin(),
            radius: layout.border_radius_sm().into(),
        },
        ..Default::default()
    }
}

fn section_label<'a, Message: 'a>(
    label: &'static str,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    container(
        text(tr(label))
            .size(layout.text_size_xs())
            .color(theme.text_muted.to_iced()),
    )
    .padding(Padding {
        top: layout.padding_md(),
        right: 0.0,
        bottom: 0.0,
        left: layout.padding_xs(),
    })
    .into()
}

/// An empty or loading section: a framed row in the target rows' place, so
/// it reads as the section's content rather than another heading.
fn placeholder_row<'a, Message: Clone + 'a>(
    message: &'static str,
    action: Option<(&'static str, Message)>,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let mut content = row![
        text(tr(message))
            .size(layout.text_size_sm())
            .color(theme.text_muted.to_iced())
            .width(Length::Fill),
    ]
    .spacing(layout.padding_md())
    .align_y(Alignment::Center);
    if let Some((label, on_press)) = action {
        content = content.push(
            button(text(label).size(layout.text_size_sm()))
                .padding(Padding::from([layout.padding_xs(), layout.padding_md()]))
                .style(secondary_button_style(theme, layout))
                .on_press(on_press),
        );
    }
    let border = theme.border_subtle.to_iced();
    container(content)
        .width(Length::Fill)
        .height(Length::Fixed(
            layout.scale(BADGE_SIZE) + 2.0 * layout.padding_md(),
        ))
        .align_y(Alignment::Center)
        .padding(Padding::from([0.0, layout.padding_md()]))
        .style(move |_theme| container::Style {
            border: Border {
                color: border,
                width: layout.border_thin(),
                radius: layout.border_radius_sm().into(),
            },
            ..Default::default()
        })
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use muxdock_core::project_catalog::{SshConnectionSpec, SshHostSpec};

    #[test]
    fn target_dialog_builds_with_every_target_kind() {
        let distros = ["Ubuntu".to_string()];
        let hosts = [SshHostSpec {
            id: "host-nova".into(),
            name: "nova".into(),
            connection: SshConnectionSpec::ConfigAlias {
                alias: "nova".into(),
                port: None,
            },
        }];
        let theme = muxdock_theme::dark_plus();
        for (distros, hosts) in [(&distros[..], &hosts[..]), (&[][..], &[][..])] {
            let _: Element<'_, ()> = project_target_dialog(
                distros,
                false,
                hosts,
                (),
                |_| (),
                (),
                &theme,
                LayoutScale::identity(),
            );
        }
    }

    #[test]
    fn ssh_detail_names_the_kind_when_the_alias_is_the_name() {
        let alias = |alias: &str, port| SshHostSpec {
            id: "id".into(),
            name: "nova".into(),
            connection: SshConnectionSpec::ConfigAlias {
                alias: alias.into(),
                port,
            },
        };
        assert_eq!(ssh_detail(&alias("nova", None)), tr("SSH host"));
        assert_eq!(ssh_detail(&alias("nova", Some(2222))), "nova:2222");
        assert_eq!(ssh_detail(&alias("lab-nova", None)), "lab-nova");
    }
}
