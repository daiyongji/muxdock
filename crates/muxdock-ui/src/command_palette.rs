//! Command palette overlay (Ctrl+Shift+P). Pure view: takes the ranked items
//! and selection index and emits messages; no state, no I/O.

use iced::widget::{column, container, mouse_area, row, scrollable, text};
use iced::{Background, Border, Element, Length, Padding};
use muxdock_core::command_palette::{PaletteCategory, PaletteItem};
use muxdock_theme::ThemeTokens;

use crate::i18n::tr;
use crate::layout::LayoutScale;
use crate::modal::modal_card_style;
use crate::standard_text_edit::text_input;
use crate::style::with_alpha;
use crate::theme_ext::ToIced;

/// Stable widget Id for the palette input — used to focus it on open.
pub const PALETTE_INPUT_ID: &str = "muxdock-palette-input";

/// Translucent scrim alpha (matches `modal::SCRIM_ALPHA`).
const SCRIM_ALPHA: f32 = 0.72;

/// Top offset from the window edge where the palette card appears.
const CARD_TOP_OFFSET: f32 = 72.0;

/// Fixed width of the palette card.
const CARD_WIDTH: f32 = 640.0;

/// Fixed height of the scrollable result list.
const LIST_HEIGHT: f32 = 360.0;

pub struct PaletteMsgs<M> {
    pub on_input: fn(String) -> M,
    pub on_category: fn(Option<PaletteCategory>) -> M,
    /// Activate the item at this *visible list position* (0-based).
    pub on_activate_index: fn(usize) -> M,
    /// Trigger the secondary action (open session) of the item at this visible
    /// list position — emitted by the per-row open-session button.
    pub on_secondary_index: fn(usize) -> M,
    pub on_close: M,
}

fn category_tag(c: PaletteCategory) -> &'static str {
    match c {
        PaletteCategory::Content => "content",
        PaletteCategory::Session => "session",
        PaletteCategory::Launch => "launch",
        PaletteCategory::Prompt => "prompt",
    }
}

/// Build the chip row chip label for a given filter.
fn chip_label(cat: Option<PaletteCategory>) -> &'static str {
    match cat {
        None => "All",
        Some(PaletteCategory::Content) => "Content",
        Some(PaletteCategory::Session) => "Sessions",
        Some(PaletteCategory::Launch) => "Launch",
        Some(PaletteCategory::Prompt) => "Prompts",
    }
}

/// Command palette overlay widget.
///
/// Renders a search input, category chip row, and scrollable ranked result list
/// over a translucent dismiss scrim. The card is top-anchored (not centered) to
/// keep it close to where the eyes already are.
#[allow(clippy::too_many_arguments)]
#[allow(clippy::too_many_lines)]
pub fn command_palette<'a, M: Clone + 'a>(
    query: &str,
    active: Option<PaletteCategory>,
    items: &'a [PaletteItem],
    selection: usize,
    history_loading: bool,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
    msgs: PaletteMsgs<M>,
) -> Element<'a, M> {
    // ── Input field ──────────────────────────────────────────────────────────
    let bg_input = theme.bg_input.to_iced();
    let border_col = theme.border.to_iced();
    let text_col = theme.text_primary.to_iced();
    let placeholder_col = theme.text_muted.to_iced();
    let border_focus = theme.border_focus.to_iced();
    let radius_sm = layout.border_radius_sm();

    let input = text_input(tr("Search sessions, launches, prompts, content…"), query)
        .id(PALETTE_INPUT_ID)
        .on_input(msgs.on_input)
        .width(Length::Fill)
        .size(layout.text_size_md())
        .padding(Padding::from(layout.padding_sm()))
        .style(move |_t, status| {
            let border_color = match status {
                iced::widget::text_input::Status::Focused { .. } => border_focus,
                _ => border_col,
            };
            iced::widget::text_input::Style {
                background: Background::Color(bg_input),
                border: Border {
                    color: border_color,
                    width: 1.0,
                    radius: radius_sm.into(),
                },
                icon: text_col,
                placeholder: placeholder_col,
                value: text_col,
                selection: theme.selection.to_iced(),
            }
        });

    // ── Chip row ─────────────────────────────────────────────────────────────
    let chips_iter: [Option<PaletteCategory>; 5] = [
        None,
        Some(PaletteCategory::Content),
        Some(PaletteCategory::Session),
        Some(PaletteCategory::Launch),
        Some(PaletteCategory::Prompt),
    ];

    let chip_active_bg = theme.accent_muted.to_iced();
    let chip_active_color = theme.accent.to_iced();
    let surface_bg = theme.bg_elevated.to_iced();
    let muted_fg = theme.text_muted.to_iced();
    let hover_bg = theme.hover.to_iced();

    let mut chips_row = row![].spacing(layout.padding_xs());
    for cat in chips_iter {
        let selected = active == cat;
        let label = chip_label(cat);
        let on_press = (msgs.on_category)(cat);
        let chip = mouse_area(
            container(
                text(tr(label))
                    .size(layout.text_size_sm())
                    .color(if selected {
                        chip_active_color
                    } else {
                        muted_fg
                    }),
            )
            .padding(Padding::from([layout.padding_xs(), layout.padding_sm()]))
            .style(move |_t| {
                let bg = if selected { chip_active_bg } else { hover_bg };
                container::Style {
                    background: Some(Background::Color(bg)),
                    border: Border {
                        color: if selected {
                            chip_active_color
                        } else {
                            surface_bg
                        },
                        width: 1.0,
                        radius: radius_sm.into(),
                    },
                    ..Default::default()
                }
            }),
        )
        .on_press(on_press);
        chips_row = chips_row.push(chip);
    }

    // ── Result list ───────────────────────────────────────────────────────────
    let sel_bg = theme.selection.to_iced();
    let sel_text = theme.selection_fg.to_iced();
    let secondary_fg = theme.text_secondary.to_iced();

    let mut list = column![].spacing(1);
    for (pos, it) in items.iter().enumerate() {
        let highlighted = pos == selection;

        let label_color = if highlighted { sel_text } else { text_col };
        let sub_color = if highlighted { sel_text } else { secondary_fg };
        let tag_color = if highlighted { sel_text } else { muted_fg };

        let tag = text(tr(category_tag(it.category)))
            .size(layout.text_size_xs())
            .color(tag_color);

        let mut label_col = column![
            text(it.label.as_str())
                .size(layout.text_size_md())
                .color(label_color)
        ]
        .spacing(2);

        if let Some(sub) = &it.subtitle {
            label_col = label_col.push(
                text(sub.as_str())
                    .size(layout.text_size_sm())
                    .color(sub_color),
            );
        }

        let mut item_row = row![label_col.width(Length::Fill)]
            .spacing(layout.padding_sm())
            .align_y(iced::Alignment::Center);

        // Open-session affordance: a small clickable icon for rows whose prompt
        // resolves to a session. Its mouse_area press is captured before the
        // row's activate press, so clicking it opens the session (not inject).
        if it.secondary.is_some() {
            let icon_size = layout.text_size_md();
            let open_btn = mouse_area(
                container(crate::tool_icon::open_session_icon(sub_color, icon_size))
                    .padding(Padding::from([layout.padding_xs(), layout.padding_xs()])),
            )
            .on_press((msgs.on_secondary_index)(pos));
            item_row = item_row.push(open_btn);
        }
        item_row = item_row.push(tag);

        let on_press = (msgs.on_activate_index)(pos);
        let row_bg = if highlighted { sel_bg } else { surface_bg };
        let row_widget = mouse_area(
            container(item_row)
                .width(Length::Fill)
                .padding(Padding::from([layout.padding_xs(), layout.padding_sm()]))
                .style(move |_t| container::Style {
                    background: Some(Background::Color(row_bg)),
                    border: Border {
                        color: iced::Color::TRANSPARENT,
                        width: 0.0,
                        radius: radius_sm.into(),
                    },
                    ..Default::default()
                }),
        )
        .on_press(on_press);
        list = list.push(row_widget);
    }

    if history_loading {
        list = list.push(
            container(
                text(tr("Loading session and prompt history…"))
                    .size(layout.text_size_sm())
                    .color(muted_fg),
            )
            .padding(Padding::from([layout.padding_xs(), layout.padding_sm()])),
        );
    }

    // ── Card ─────────────────────────────────────────────────────────────────
    let card_content = column![
        input,
        chips_row,
        // `spacing` embeds the scrollbar instead of floating it over the
        // right-aligned category tag / open-session action.
        scrollable(list)
            .height(Length::Fixed(LIST_HEIGHT))
            .spacing(layout.padding_xs()),
    ]
    .spacing(layout.padding_sm());

    let card = container(card_content)
        .width(Length::Fixed(CARD_WIDTH))
        .padding(Padding::from(layout.padding_md()))
        .style(modal_card_style(theme, layout));

    // ── Scrim + top-anchored layout ───────────────────────────────────────────
    // The scrim uses a translucent fill (like modal_shell) so content dims.
    let scrim_color = with_alpha(theme.bg_overlay, SCRIM_ALPHA).to_iced();
    let scrim = mouse_area(
        container(iced::widget::Space::new())
            .width(Length::Fill)
            .height(Length::Fill)
            .style(move |_t| container::Style {
                background: Some(Background::Color(scrim_color)),
                ..Default::default()
            }),
    )
    .on_press(msgs.on_close);

    // Center the card horizontally, anchored near the top of the window.
    // `opaque` makes the card capture presses on its blank areas so they don't
    // fall through the stack to the scrim's `on_close` (see `modal::modal_shell`).
    let anchored = container(iced::widget::opaque(card))
        .width(Length::Fill)
        .height(Length::Fill)
        .padding(Padding {
            top: CARD_TOP_OFFSET,
            right: 0.0,
            bottom: 0.0,
            left: 0.0,
        })
        .align_x(iced::alignment::Horizontal::Center)
        .align_y(iced::alignment::Vertical::Top);

    iced::widget::stack![scrim, anchored].into()
}
