//! Settings overlay (N20).
//!
//! A card floating over the dimmed workspace, below the window's title bar
//! (ADR-0222). Left rail = search + category nav; right pane = scrollable
//! content.
//! Scalar sections render generic rows from the catalog.
//! Providers render inline from the existing list view; Launch Presets keep the
//! existing "Open editor" fallback.
//! Shortcuts/About are static read-only sections.
//! See spec `2026-07-01-settings-ui-design`.

use iced::widget::{
    button, column, container, pick_list, progress_bar, row, scrollable, text, tooltip,
};
use iced::{Background, Border, Element, Length, Padding};
use muxdock_core::settings::{
    CategoryId, EmbeddedKind, Field, FieldId, FieldKind, FieldValue, Section, SectionBody,
    Settings, StaticKind,
};
use muxdock_platform::fonts::FontFamilyInfo;
use muxdock_theme::ThemeTokens;
use std::collections::{HashMap, HashSet};

use crate::i18n::{language, theme_display_name, tr, tr_owned, translate};
use crate::icon_art::{BUILTIN_ICONS, IconArt};
use crate::icons::Icon;
use crate::layout::LayoutScale;
use crate::provider_view::ProviderViewEntry;
use crate::standard_text_edit::text_input;
use crate::theme_ext::ToIced;
use crate::tool_icon::tool_icon;
use muxdock_core::tool::ToolKind;

// ---------------------------------------------------------------------------
// Pure helpers
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SettingsChromeAction {
    id: SettingsChromeActionId,
    icon: Icon,
    /// Shown next to the icon. A bare icon in the top-right corner read as
    /// the window's own close button (ADR-0222).
    label: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsChromeActionId {
    Close,
}

const SETTINGS_CHROME_ACTIONS: [SettingsChromeAction; 1] = [SettingsChromeAction {
    id: SettingsChromeActionId::Close,
    icon: Icon::Close,
    label: "Close settings",
}];

/// Widest the Settings card grows: the 220 px rail plus the 800 px page and
/// its padding, with room to spare.
const SETTINGS_CARD_MAX_WIDTH: f32 = 1180.0;
/// Dimmed workspace left visible around the card, vertical then horizontal.
const SETTINGS_CARD_INSET: (f32, f32) = (28.0, 48.0);

fn settings_chrome_actions() -> &'static [SettingsChromeAction] {
    &SETTINGS_CHROME_ACTIONS
}

/// Join a fallback list for display in a single-line text field.
#[must_use]
pub fn str_list_to_text(list: &[String]) -> String {
    list.join(", ")
}

fn localized_settings_search(
    catalog: &[muxdock_core::settings::Category],
    query: &str,
) -> Vec<FieldId> {
    localized_settings_search_for_language(catalog, query, language())
}

fn localized_settings_search_for_language(
    catalog: &[muxdock_core::settings::Category],
    query: &str,
    current_language: muxdock_core::settings::UiLanguage,
) -> Vec<FieldId> {
    let mut hits = muxdock_core::settings::search_catalog(catalog, query);
    let query = query.trim().to_lowercase();
    if query.is_empty() || current_language == muxdock_core::settings::UiLanguage::English {
        return hits;
    }

    for category in catalog {
        let category_hit = translate(current_language, category.label)
            .to_lowercase()
            .contains(&query);
        for section in &category.sections {
            let SectionBody::Fields(fields) = &section.body else {
                continue;
            };
            let section_hit = translate(current_language, section.label)
                .to_lowercase()
                .contains(&query);
            for field in fields {
                let localized_hit = category_hit
                    || section_hit
                    || translate(current_language, field.label)
                        .to_lowercase()
                        .contains(&query)
                    || translate(current_language, field.description)
                        .to_lowercase()
                        .contains(&query);
                if localized_hit && !hits.contains(&field.id) {
                    hits.push(field.id);
                }
            }
        }
    }
    hits
}

/// Inverse of [`str_list_to_text`]: split on ',' and '\n', trim, drop empties.
/// Used only by the fallback-chips free-text degrade (font enumeration
/// returned an empty list, so there's no combo picker to add through).
fn text_to_str_list(s: &str) -> Vec<String> {
    s.split([',', '\n'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// Render a field's current value to the string a `Text`/`TextInput` shows.
#[must_use]
pub fn format_field_value(v: &FieldValue) -> String {
    match v {
        FieldValue::Bool(b) => b.to_string(),
        FieldValue::Int(n) => n.to_string(),
        FieldValue::Float(x) => {
            if x.fract().abs() < f64::EPSILON {
                format!("{x:.0}")
            } else {
                format!("{x}")
            }
        }
        FieldValue::Str(s) => s.clone(),
        FieldValue::OptStr(o) => o.clone().unwrap_or_default(),
        FieldValue::StrList(l) => str_list_to_text(l),
    }
}

// ---------------------------------------------------------------------------
// State
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct SettingsState {
    pub active: CategoryId,
    pub query: String,
    /// In-flight numeric edits: field → raw text. Committed on Enter or the
    /// next settings interaction; red-bordered while unparseable.
    pub drafts: std::collections::HashMap<FieldId, String>,
    /// Font pickers' monospace-only filter. `false` = monospace-first.
    pub show_all_fonts: bool,
    /// Enumerated installed families. `None` while the background scan is
    /// still in flight; `Some(vec![])` if enumeration failed/found nothing.
    pub fonts: Option<Vec<FontFamilyInfo>>,
    /// Per-field combo_box widget state, rebuilt whenever the option list
    /// changes (fonts load, filter flips, or a font field's current value
    /// changes — the current value is always injected into its options).
    pub font_combo: HashMap<FieldId, iced::widget::combo_box::State<String>>,
    /// Family currently hovered in an open picker menu (preview line).
    /// `None` when no menu is open / on menu close.
    pub preview_family: Option<String>,
    /// Theme preview-card data: `(name, resolved tokens)` for every theme
    /// `available_themes()` reports (built-ins + user `themes/*.toml`).
    /// Filled once when the overlay opens — never recomputed per frame.
    pub theme_previews: Vec<(String, ThemeTokens)>,
    /// Effective application shortcuts, keyed by the catalog's stable id.
    /// An empty value means the action is disabled.
    pub shortcut_values: HashMap<&'static str, String>,
    /// Action currently waiting for the user's next key combination.
    pub shortcut_capture: Option<&'static str>,
    /// Validation/conflict feedback for the most recent capture attempt.
    pub shortcut_error: Option<String>,
    /// The session-icon field whose picker is open (ADR-0294).
    pub icon_picker: Option<FieldId>,
}

impl Default for SettingsState {
    fn default() -> Self {
        Self {
            active: CategoryId::Appearance,
            query: String::new(),
            drafts: std::collections::HashMap::new(),
            show_all_fonts: false,
            fonts: None,
            font_combo: HashMap::new(),
            preview_family: None,
            theme_previews: Vec::new(),
            shortcut_values: HashMap::new(),
            shortcut_capture: None,
            shortcut_error: None,
            icon_picker: None,
        }
    }
}

impl SettingsState {
    /// (Re)build the four combo_box states from the enumerated families and
    /// current settings. Called when fonts load, the monospace filter flips,
    /// or a font field changes (options inject the current value).
    pub fn rebuild_font_combos(&mut self, settings: &Settings) {
        use crate::settings_controls::font_options;
        let Some(fonts) = &self.fonts else { return };
        let show_all = self.show_all_fonts;
        self.font_combo.clear();
        self.font_combo.insert(
            FieldId::FontFamily,
            iced::widget::combo_box::State::new(font_options(
                fonts,
                show_all,
                Some(&settings.font_family),
                false,
            )),
        );
        self.font_combo.insert(
            FieldId::FontBoldFamily,
            iced::widget::combo_box::State::new(font_options(
                fonts,
                show_all,
                settings.font_bold_family.as_deref(),
                true,
            )),
        );
        self.font_combo.insert(
            FieldId::FontItalicFamily,
            iced::widget::combo_box::State::new(font_options(
                fonts,
                show_all,
                settings.font_italic_family.as_deref(),
                true,
            )),
        );
        // Fallback "add" picker: full list (fallbacks are usually symbol/CJK
        // fonts, rarely monospace).
        self.font_combo.insert(
            FieldId::FontFallback,
            iced::widget::combo_box::State::new(font_options(fonts, true, None, false)),
        );
    }
}

// ---------------------------------------------------------------------------
// Message bundle
// ---------------------------------------------------------------------------

/// Message constructors the overlay needs from the bin. All are `fn` pointers
/// (the established muxdock pattern — see `command_palette`/`launch_config_dialog`).
pub struct SettingsMsgs<Message> {
    pub on_select_category: fn(CategoryId) -> Message,
    pub on_search: fn(String) -> Message,
    pub on_set_field: fn(FieldId, FieldValue) -> Message,
    /// Numeric draft edit (no persist).
    pub on_draft: fn(FieldId, String) -> Message,
    /// Commit a numeric draft (Enter).
    pub on_commit: fn(FieldId) -> Message,
    pub on_open_file: Message,
    /// Open (and create when needed) the user `themes/*.toml` directory.
    pub on_open_themes_folder: Message,
    pub on_close: Message,
    /// Provider-list row actions for the embedded Providers category.
    pub on_provider_refresh: fn(String) -> Message,
    pub on_provider_edit: fn(String) -> Message,
    pub on_provider_add: Message,
    /// Open the existing Launch Presets editor (replaces the embedded body).
    pub on_open_presets: Message,
    /// Toggle the font pickers' "Show all fonts" (monospace-only) filter.
    pub on_toggle_show_all_fonts: fn(bool) -> Message,
    /// A picker option is hovered (font preview); `None` on menu close.
    pub on_font_hover: fn(Option<String>) -> Message,
    /// Append a family to the fallback list.
    pub on_fallback_add: fn(String) -> Message,
    /// Remove the fallback at index.
    pub on_fallback_remove: fn(usize) -> Message,
    /// Start capturing the next key combination for one action.
    pub on_shortcut_capture: fn(&'static str) -> Message,
    /// Disable one action while keeping it visible in Settings.
    pub on_shortcut_disable: fn(&'static str) -> Message,
    /// Remove the override and restore the built-in binding.
    pub on_shortcut_reset: fn(&'static str) -> Message,
    /// Open a session-icon picker, or close it with `None` (ADR-0294).
    pub on_icon_picker: fn(Option<FieldId>) -> Message,
    /// Choose an image file for a session icon.
    pub on_icon_browse: fn(FieldId) -> Message,
    /// Check the configured release channel for a newer version.
    pub on_check_update: Message,
    /// Gracefully close live sessions, then install the reviewed version.
    pub on_install_update: Message,
}

// ---------------------------------------------------------------------------
// View entry-point
// ---------------------------------------------------------------------------

#[allow(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    clippy::implicit_hasher
)]
pub fn settings_overlay<'a, Message: Clone + 'a + 'static>(
    state: &'a SettingsState,
    settings: &Settings,
    providers: &'a [ProviderViewEntry],
    restart_dirty: &HashSet<FieldId>,
    update_state: &'a muxdock_core::update::UpdateState,
    msgs: SettingsMsgs<Message>,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
    interface_scale: f32,
) -> Element<'a, Message> {
    let cats = muxdock_core::settings::catalog();
    let visible = localized_settings_search(&cats, &state.query);

    // ── Left rail: search + nav ───────────────────────────────────────────────
    let bg_input = theme.bg_input.to_iced();
    let border_col = theme.border.to_iced();
    let border_focus = theme.border_focus.to_iced();
    let radius_sm = layout.border_radius_sm();
    let text_col = theme.text_primary.to_iced();
    let placeholder_col = theme.text_muted.to_iced();

    let search = text_input(tr("Search settings\u{2026}"), &state.query)
        .on_input(msgs.on_search)
        .padding(Padding::from(layout.padding_sm()))
        .size(layout.text_size_md())
        .style(move |_t, status| {
            let bc = match status {
                iced::widget::text_input::Status::Focused { .. } => border_focus,
                _ => border_col,
            };
            iced::widget::text_input::Style {
                background: Background::Color(bg_input),
                border: Border {
                    color: bc,
                    width: 1.0,
                    radius: radius_sm.into(),
                },
                icon: text_col,
                placeholder: placeholder_col,
                value: text_col,
                selection: theme.selection.to_iced(),
            }
        });

    let mut nav = column![search]
        .spacing(layout.padding_xs())
        .padding(Padding::from(layout.padding_sm()))
        .height(Length::Fill);

    for cat in &cats {
        let active = cat.id == state.active;
        let fg = if active {
            theme.text_primary.to_iced()
        } else {
            theme.text_muted.to_iced()
        };
        let on_sel = (msgs.on_select_category)(cat.id);
        nav = nav.push(
            button(text(tr(cat.label)).size(layout.text_size_md()).color(fg))
                .width(Length::Fill)
                .padding(Padding::from([layout.padding_xs(), layout.padding_sm()]))
                .on_press(on_sel)
                .style(nav_btn_style(theme, active, layout)),
        );
    }

    // ── Rail footer: "Open settings file" pinned to the bottom ─────────────────
    let muted = theme.text_muted.to_iced();
    let open_file_btn = button(
        text(tr("Open settings file"))
            .size(layout.text_size_sm())
            .color(muted),
    )
    .width(Length::Fill)
    .padding(Padding::from([layout.padding_xs(), layout.padding_sm()]))
    .on_press(msgs.on_open_file.clone())
    .style(nav_btn_style(theme, false, layout));

    nav = nav.push(iced::widget::Space::new().height(Length::Fill));
    nav = nav.push(open_file_btn);

    let panel_bg = theme.bg_elevated.to_iced();
    let panel_border = theme.border.to_iced();
    let left = container(nav)
        .width(Length::Fixed(220.0 * layout.ui_scale))
        .height(Length::Fill)
        .style(move |_t| container::Style {
            background: Some(Background::Color(panel_bg)),
            border: Border {
                color: panel_border,
                width: 1.0,
                radius: 0.0.into(),
            },
            ..Default::default()
        });

    // ── Right pane ────────────────────────────────────────────────────────────
    let Some(active_cat) = cats
        .iter()
        .find(|c| c.id == state.active)
        .or_else(|| cats.first())
    else {
        // No categories at all — return a bare close-able shell.
        return crate::modal::modal_shell(iced::widget::Space::new().into(), msgs.on_close, theme);
    };
    // "Settings › About": name the page as part of Settings, not a window.
    let title = row![
        text(tr("Settings"))
            .size(layout.text_size_header())
            .color(theme.text_muted.to_iced()),
        text("›")
            .size(layout.text_size_header())
            .color(theme.text_muted.to_iced()),
        text(tr(active_cat.label))
            .size(layout.text_size_header())
            .color(theme.text_primary.to_iced()),
    ]
    .spacing(layout.padding_sm())
    .align_y(iced::Alignment::Center);
    // Keep the title aligned with the centered, width-constrained page, but
    // position window-level actions against the full right pane. Putting the
    // close button inside the 800 px page leaves it stranded at the page edge
    // when the window is wider than the content column.
    let header_title = row![
        title,
        iced::widget::Space::new().width(Length::Fill),
        // Reserve the close button's width so it cannot overlap the title when
        // the right pane becomes narrower than the page maximum.
        iced::widget::Space::new().width(Length::Fixed(layout.scale(96.0)))
    ]
    .align_y(iced::Alignment::Center);

    let mut content = column![].spacing(layout.padding_md());

    for (i, sec) in active_cat.sections.iter().enumerate() {
        if i > 0 {
            content = content.push(crate::settings_controls::section_rule(theme));
        }
        content = content.push(section_view(
            state,
            sec,
            settings,
            providers,
            restart_dirty,
            update_state,
            &msgs,
            theme,
            layout,
            interface_scale,
            &visible,
            &state.query,
        ));
    }

    let header_padding = Padding {
        top: layout.padding_xl(),
        right: layout.padding_xl(),
        bottom: layout.padding_md(),
        left: layout.padding_xl(),
    };
    let header_page = container(header_title)
        .max_width(800.0 * layout.ui_scale)
        .width(Length::Fill)
        .padding(header_padding);
    let header_actions = container(settings_chrome_action_buttons(&msgs, theme, layout))
        .width(Length::Fill)
        .align_x(iced::Alignment::End)
        .padding(header_padding);
    let page = container(content)
        .max_width(800.0 * layout.ui_scale)
        .padding(Padding {
            top: layout.padding_sm(),
            right: layout.padding_xl(),
            bottom: layout.padding_xl(),
            left: layout.padding_xl(),
        });
    let right_body = column![
        iced::widget::stack![
            container(header_page)
                .width(Length::Fill)
                .align_x(iced::Alignment::Center),
            header_actions,
        ],
        scrollable(
            container(page)
                .width(Length::Fill)
                .align_x(iced::Alignment::Center)
        )
        .height(Length::Fill),
    ]
    .height(Length::Fill);
    let right = container(right_body)
        .width(Length::Fill)
        .height(Length::Fill);

    // ── Floating card below the title bar ─────────────────────────────────────
    // Covering the whole window hid the title bar and its window controls,
    // leaving the Settings close button where the window's close button
    // usually is (ADR-0222). The title bar stays uncovered and usable, and
    // the dimmed workspace shows around the card.
    let body = row![left, right].height(Length::Fill);
    let card = container(body)
        .width(Length::Fill)
        .height(Length::Fill)
        .max_width(layout.scale(SETTINGS_CARD_MAX_WIDTH))
        .style(floating_card_style(theme, layout));
    let (inset_y, inset_x) = SETTINGS_CARD_INSET;
    let shell = crate::modal::modal_shell_with_padding(
        card.into(),
        msgs.on_close,
        theme,
        Padding::from([layout.scale(inset_y), layout.scale(inset_x)]),
    );
    column![
        iced::widget::Space::new().height(Length::Fixed(layout.title_bar_height())),
        shell,
    ]
    .into()
}

/// The shared modal card plus a drop shadow, so the card reads as lifted
/// above the dimmed workspace.
fn floating_card_style(
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> impl Fn(&iced::Theme) -> container::Style + 'static {
    let card = crate::modal::modal_card_style(theme, layout);
    let blur = layout.scale(28.0);
    let drop = layout.scale(10.0);
    move |t| container::Style {
        shadow: iced::Shadow {
            color: iced::Color::from_rgba(0.0, 0.0, 0.0, 0.55),
            offset: iced::Vector::new(0.0, drop),
            blur_radius: blur,
        },
        ..card(t)
    }
}

fn settings_chrome_action_buttons<'a, Message: Clone + 'a + 'static>(
    msgs: &SettingsMsgs<Message>,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let mut actions = row![].spacing(layout.padding_xs());
    for action in settings_chrome_actions() {
        let msg = match action.id {
            SettingsChromeActionId::Close => msgs.on_close.clone(),
        };
        actions = actions.push(settings_chrome_button(*action, msg, theme, layout));
    }
    actions.into()
}

fn settings_chrome_button<'a, Message: Clone + 'a>(
    action: SettingsChromeAction,
    on_press: Message,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    button(
        row![
            text(action.icon.glyph()).size(layout.text_size_md()),
            text(tr(action.label)).size(layout.text_size_md()),
        ]
        .spacing(layout.padding_sm())
        .align_y(iced::Alignment::Center),
    )
    .padding(Padding::from([layout.padding_sm(), layout.padding_md()]))
    .style(crate::style::secondary_button_style(theme, layout))
    .on_press(on_press)
    .into()
}

// ---------------------------------------------------------------------------
// Section rendering
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments, clippy::implicit_hasher)]
fn section_view<'a, Message: Clone + 'a + 'static>(
    state: &'a SettingsState,
    sec: &Section,
    settings: &Settings,
    providers: &'a [ProviderViewEntry],
    restart_dirty: &HashSet<FieldId>,
    update_state: &'a muxdock_core::update::UpdateState,
    msgs: &SettingsMsgs<Message>,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
    interface_scale: f32,
    visible: &[FieldId],
    query: &str,
) -> Element<'a, Message> {
    let label_col = theme.text_secondary.to_iced();
    let sec_label = text(tr(sec.label))
        .size(layout.text_size_lg())
        .color(label_col);

    match &sec.body {
        SectionBody::Fields(fields) => {
            let mut col = column![sec_label].spacing(layout.padding_sm());
            for field in fields {
                // Filter: show all when query empty, else only visible fields.
                if !query.is_empty() && !visible.contains(&field.id) {
                    continue;
                }
                col = col.push(field_row(
                    state,
                    field,
                    settings,
                    restart_dirty,
                    msgs,
                    theme,
                    layout,
                    interface_scale,
                ));
            }
            container(col)
                .padding(Padding {
                    top: 0.0,
                    right: 0.0,
                    bottom: layout.padding_md(),
                    left: 0.0,
                })
                .into()
        }

        SectionBody::Embedded(kind) => {
            let muted = theme.text_muted.to_iced();
            let col = match kind {
                EmbeddedKind::Providers => column![
                    sec_label,
                    text(tr("Manage API providers and credentials."))
                        .size(layout.text_size_sm())
                        .color(muted),
                    crate::provider_view::provider_list_body(
                        providers,
                        msgs.on_provider_refresh,
                        msgs.on_provider_edit,
                        msgs.on_provider_add.clone(),
                        theme,
                        layout,
                    ),
                ]
                .spacing(layout.padding_sm()),
                EmbeddedKind::Presets => column![
                    sec_label,
                    text(tr(
                        "Manage named launch presets (model, permissions, effort)."
                    ))
                    .size(layout.text_size_sm())
                    .color(muted),
                    button(text(tr("Open editor")).size(layout.text_size_md()))
                        .on_press(msgs.on_open_presets.clone())
                        .style(nav_btn_style(theme, false, layout)),
                ]
                .spacing(layout.padding_sm()),
            };
            container(col)
                .padding(Padding {
                    top: 0.0,
                    right: 0.0,
                    bottom: layout.padding_md(),
                    left: 0.0,
                })
                .into()
        }

        SectionBody::Static(kind) => match kind {
            StaticKind::Shortcuts => shortcuts_view(state, msgs, theme, layout),
            StaticKind::About => about_view(update_state, msgs, theme, layout),
        },
    }
}

// ---------------------------------------------------------------------------
// Field row
// ---------------------------------------------------------------------------

#[allow(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    clippy::implicit_hasher
)]
fn field_row<'a, Message: Clone + 'a + 'static>(
    state: &'a SettingsState,
    field: &Field,
    settings: &Settings,
    restart_dirty: &HashSet<FieldId>,
    msgs: &SettingsMsgs<Message>,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
    interface_scale: f32,
) -> Element<'a, Message> {
    let id = field.id;
    let on_set = msgs.on_set_field;
    let current_val = muxdock_core::settings::field_value(settings, id);

    // The scalable theme selector wants the full row width and renders its
    // own label + description, so this arm early-returns before the
    // generic `setting_row` label/control wrap below.
    if matches!(&field.kind, FieldKind::ThemeSelect) {
        let current = match &current_val {
            FieldValue::Str(s) => s.clone(),
            _ => String::new(),
        };
        return theme_selector(state, &current, field, msgs, theme, layout);
    }
    if let FieldKind::SessionIcon(tool) = field.kind {
        return session_icon_row(
            tool,
            field,
            &current_val,
            state,
            restart_dirty.contains(&id),
            msgs,
            theme,
            layout,
        );
    }

    let input_style = crate::settings_controls::input_style_fn(theme, layout, false);
    let control_width = Length::Fixed(280.0 * layout.ui_scale);

    let control: Element<'a, Message> = match &field.kind {
        FieldKind::Toggle => {
            let checked = matches!(current_val, FieldValue::Bool(true));
            iced::widget::toggler(checked)
                .on_toggle(move |b| on_set(id, FieldValue::Bool(b)))
                .size(layout.text_size_lg())
                .width(Length::Shrink)
                .style(crate::settings_controls::toggler_style(theme))
                .into()
        }

        FieldKind::Number {
            min,
            max,
            step,
            stepper,
        } => {
            let draft = state.drafts.get(&id);
            if *stepper {
                let stepper = crate::settings_controls::stepper_control(
                    id,
                    &current_val,
                    draft,
                    *min,
                    *max,
                    *step,
                    msgs.on_set_field,
                    msgs.on_draft,
                    msgs.on_commit,
                    theme,
                    layout,
                );
                if id == FieldId::FontSize {
                    // A bare point number says little; show the terminal font
                    // at its real rendered size in front of the stepper.
                    let size_pt = crate::settings_controls::font_size_sample_points(
                        settings.font_size,
                        draft,
                        *min,
                        *max,
                    );
                    row![
                        crate::settings_controls::font_size_sample(
                            &settings.font_family,
                            size_pt,
                            interface_scale,
                            theme,
                            layout,
                        ),
                        stepper,
                    ]
                    .spacing(layout.padding_sm())
                    .align_y(iced::Alignment::Center)
                    .into()
                } else {
                    stepper
                }
            } else {
                crate::settings_controls::commit_input(
                    id,
                    &current_val,
                    draft,
                    *min,
                    *max,
                    msgs.on_draft,
                    msgs.on_commit,
                    theme,
                    layout,
                    120.0,
                )
            }
        }

        FieldKind::Text => {
            let displayed = format_field_value(&current_val);
            text_input("", &displayed)
                .on_input(move |s| on_set(id, FieldValue::Str(s)))
                .padding(Padding::from(layout.padding_xs()))
                .size(layout.text_size_md())
                .width(control_width)
                .style(input_style)
                .into()
        }

        FieldKind::OptText => {
            let displayed = format_field_value(&current_val);
            text_input(tr("(unset)"), &displayed)
                .on_input(move |s| {
                    let v = if s.is_empty() { None } else { Some(s) };
                    on_set(id, FieldValue::OptStr(v))
                })
                .padding(Padding::from(layout.padding_xs()))
                .size(layout.text_size_md())
                .width(control_width)
                .style(input_style)
                .into()
        }

        FieldKind::Select(choices) => {
            // Fixed dropdown. Optional string fields map the empty value to
            // None; ordinary string fields (including UI language) persist
            // the selected value directly.
            let is_optional = matches!(&current_val, FieldValue::OptStr(_));
            let current_key = match &current_val {
                FieldValue::Str(value) | FieldValue::OptStr(Some(value)) => value.as_str(),
                _ => "",
            };
            let labels: Vec<String> = choices
                .iter()
                .map(|choice| tr_owned(choice.label.clone()))
                .collect();
            let selected_label = choices
                .iter()
                .find(|choice| choice.value == current_key)
                .map(|choice| tr_owned(choice.label.clone()));
            // Build a parallel value map to resolve label→value on selection.
            let value_map: Vec<(String, String)> = choices
                .iter()
                .map(|choice| (tr_owned(choice.label.clone()), choice.value.clone()))
                .collect();
            pick_list(labels, selected_label, move |label: String| {
                let val = value_map
                    .iter()
                    .find(|(l, _)| *l == label)
                    .map_or_default(|(_, v)| v.clone());
                if is_optional && val.is_empty() {
                    on_set(id, FieldValue::OptStr(None))
                } else if is_optional {
                    on_set(id, FieldValue::OptStr(Some(val)))
                } else {
                    on_set(id, FieldValue::Str(val))
                }
            })
            .text_size(layout.text_size_md())
            .into()
        }

        // ThemeSelect and SessionIcon are handled by the early returns above.
        FieldKind::ThemeSelect => unreachable!("ThemeSelect returns early above"),
        FieldKind::SessionIcon(_) => unreachable!("SessionIcon returns early above"),

        FieldKind::FontFamily { optional } => {
            font_picker(field, *optional, state, settings, msgs, theme, layout)
        }

        FieldKind::FontList => fallback_chips(state, settings, msgs, theme, layout),
    };

    crate::settings_controls::setting_row(
        field.label,
        field.description,
        control,
        restart_dirty.contains(&id),
        theme,
        layout,
    )
}

// ---------------------------------------------------------------------------
// Session icon (ADR-0294)
// ---------------------------------------------------------------------------

/// One Agent's icon: its current mark and choice, 更换… (opens the built-in
/// marks and 选择文件… below the row) and 恢复默认 once changed.
#[allow(clippy::too_many_arguments)]
fn session_icon_row<'a, Message: Clone + 'a + 'static>(
    tool: ToolKind,
    field: &Field,
    current: &FieldValue,
    state: &SettingsState,
    restart_dirty: bool,
    msgs: &SettingsMsgs<Message>,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let id = field.id;
    let on_set = msgs.on_set_field;
    let chosen = match current {
        FieldValue::OptStr(Some(value)) => Some(value.as_str()),
        _ => None,
    };
    let open = state.icon_picker == Some(id);
    let primary = theme.text_primary.to_iced();
    let muted = theme.text_muted.to_iced();
    let small_button = |label: &'static str, message: Message, active: bool| {
        button(text(tr(label)).size(layout.text_size_sm()))
            .padding(Padding::from([layout.padding_xs(), layout.padding_sm()]))
            .on_press(message)
            .style(nav_btn_style(theme, active, layout))
    };

    let mut control = row![
        tool_icon(tool, Some(primary), layout.text_size_xl()),
        text(session_icon_summary(chosen))
            .size(layout.text_size_sm())
            .color(muted),
        small_button(
            "Change…",
            (msgs.on_icon_picker)((!open).then_some(id)),
            open
        ),
    ]
    .spacing(layout.padding_sm())
    .align_y(iced::Alignment::Center);
    if chosen.is_some() {
        control = control.push(small_button(
            "Reset",
            on_set(id, FieldValue::OptStr(None)),
            false,
        ));
    }
    let setting = crate::settings_controls::setting_row(
        field.label,
        field.description,
        control.into(),
        restart_dirty,
        theme,
        layout,
    );
    if !open {
        return setting;
    }

    let picker = session_icon_picker(id, chosen, msgs, theme, layout);
    column![
        setting,
        container(picker).padding(Padding {
            top: 0.0,
            right: 0.0,
            bottom: layout.padding_sm(),
            left: layout.padding_md(),
        }),
    ]
    .into()
}

/// The open picker: one tile per built-in mark (its name on hover), then
/// 选择文件….
fn session_icon_picker<'a, Message: Clone + 'a + 'static>(
    id: FieldId,
    chosen: Option<&str>,
    msgs: &SettingsMsgs<Message>,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let on_set = msgs.on_set_field;
    let primary = theme.text_primary.to_iced();
    let tile_size = layout.text_size_lg();
    let accent = theme.accent.to_iced();
    let accent_soft = crate::style::with_alpha(theme.accent, 0.18).to_iced();
    let hover = theme.hover.to_iced();
    let border = theme.border_subtle.to_iced();
    let tooltip_background = theme.bg_overlay.to_iced();
    let mut tiles: Vec<Element<'a, Message>> = Vec::with_capacity(BUILTIN_ICONS.len() + 1);
    for icon in BUILTIN_ICONS {
        let Some(art) = IconArt::builtin(icon.id) else {
            continue;
        };
        let selected = chosen == Some(icon.id);
        let tile = button(
            container(art.view(Some(primary), tile_size))
                .center_x(Length::Fixed(tile_size))
                .center_y(Length::Fixed(tile_size)),
        )
        .padding(layout.padding_xs())
        .style(move |_theme, status| button::Style {
            background: Some(Background::Color(if selected {
                accent_soft
            } else if matches!(status, button::Status::Hovered | button::Status::Pressed) {
                hover
            } else {
                iced::Color::TRANSPARENT
            })),
            text_color: primary,
            border: Border {
                radius: layout.border_radius_sm().into(),
                color: if selected { accent } else { border },
                width: layout.border_thin(),
            },
            ..Default::default()
        })
        .on_press(on_set(id, FieldValue::OptStr(Some(icon.id.to_owned()))));
        tiles.push(
            tooltip(
                tile,
                container(text(icon.label).size(layout.text_size_sm()).color(primary))
                    .padding(Padding::from([layout.padding_xs(), layout.padding_sm()]))
                    .style(move |_theme| container::Style {
                        background: Some(Background::Color(tooltip_background)),
                        border: Border {
                            radius: layout.border_radius_sm().into(),
                            ..Default::default()
                        },
                        ..Default::default()
                    }),
                tooltip::Position::Top,
            )
            .into(),
        );
    }
    tiles.push(
        button(text(tr("Choose file…")).size(layout.text_size_sm()))
            .padding(Padding::from([layout.padding_xs(), layout.padding_sm()]))
            .on_press((msgs.on_icon_browse)(id))
            .style(nav_btn_style(theme, false, layout))
            .into(),
    );
    iced::widget::Row::with_children(tiles)
        .spacing(layout.padding_xs())
        .align_y(iced::Alignment::Center)
        .wrap()
        .vertical_spacing(layout.padding_xs())
        .into()
}

/// What a session-icon field is set to, in words: 默认, a built-in mark's
/// name, or the image file's name.
fn session_icon_summary(chosen: Option<&str>) -> String {
    let Some(chosen) = chosen else {
        return tr("Default").to_owned();
    };
    BUILTIN_ICONS
        .iter()
        .find(|icon| icon.id == chosen)
        .map_or_else(
            || {
                std::path::Path::new(chosen).file_name().map_or_else(
                    || chosen.to_owned(),
                    |name| name.to_string_lossy().into_owned(),
                )
            },
            |icon| icon.label.to_owned(),
        )
}

// ---------------------------------------------------------------------------
// Theme selector + selected preview
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
struct ThemeChoice {
    id: String,
    label: String,
}

impl std::fmt::Display for ThemeChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.label)
    }
}

/// A bounded dropdown for every built-in and user theme, followed by one
/// selected-theme preview. This stays compact even with hundreds of user
/// `themes/*.toml` files.
fn theme_selector<'a, Message: Clone + 'a>(
    state: &'a SettingsState,
    current: &str,
    field: &Field,
    msgs: &SettingsMsgs<Message>,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let id = field.id;
    let on_set = msgs.on_set_field;
    let options: Vec<ThemeChoice> = state
        .theme_previews
        .iter()
        .map(|(name, _)| ThemeChoice {
            id: name.clone(),
            label: theme_display_name(name),
        })
        .collect();
    let selected = options.iter().find(|choice| choice.id == current).cloned();
    let picker = pick_list(options, selected, move |choice: ThemeChoice| {
        on_set(id, FieldValue::Str(choice.id))
    })
    .text_size(layout.text_size_md())
    .width(Length::Fixed(280.0 * layout.ui_scale));
    let open_folder = button(
        text(tr("Open themes folder"))
            .size(layout.text_size_sm())
            .color(theme.text_secondary.to_iced()),
    )
    .padding(Padding::from([layout.padding_xs(), layout.padding_sm()]))
    .on_press(msgs.on_open_themes_folder.clone())
    .style(nav_btn_style(theme, false, layout));
    let controls = row![picker, open_folder]
        .spacing(layout.padding_sm())
        .align_y(iced::Alignment::Center);

    // The enclosing section already carries the visible "Theme" heading.
    // Repeating the field label immediately below it made the page read as
    // "Theme / Theme" in both English and Chinese.
    let mut col = column![
        text(tr(field.description))
            .size(layout.text_size_xs())
            .color(theme.text_muted.to_iced()),
        controls,
    ]
    .spacing(layout.padding_sm());

    if let Some((name, tokens)) = state
        .theme_previews
        .iter()
        .find(|(name, _)| name == current)
    {
        col = col.push(theme_preview(name, tokens, theme, layout));
    }
    col.into()
}

/// Mini faux-terminal for only the selected theme.
fn theme_preview<'a, Message: 'a>(
    name: &str,
    t: &ThemeTokens,
    ui: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let bg = t.bg_base.to_iced();
    let accent = t.accent.to_iced();
    let fg = t.text_primary.to_iced();
    let ansi = [
        t.ansi.red.to_iced(),
        t.ansi.green.to_iced(),
        t.ansi.yellow.to_iced(),
        t.ansi.blue.to_iced(),
        t.ansi.magenta.to_iced(),
        t.ansi.cyan.to_iced(),
    ];
    let chip = |c: iced::Color| {
        container(
            iced::widget::Space::new()
                .width(12.0 * layout.ui_scale)
                .height(12.0 * layout.ui_scale),
        )
        .style(move |_t| container::Style {
            background: Some(Background::Color(c)),
            border: Border {
                radius: 2.0.into(),
                ..Default::default()
            },
            ..Default::default()
        })
    };
    let mut chips = row![].spacing(layout.padding_xs() / 2.0);
    for c in ansi {
        chips = chips.push(chip(c));
    }
    let preview = container(
        column![
            row![
                text("❯").size(layout.text_size_sm()).color(accent),
                text(" ls").size(layout.text_size_sm()).color(fg),
            ],
            chips,
            container(
                iced::widget::Space::new()
                    .width(8.0 * layout.ui_scale)
                    .height(14.0 * layout.ui_scale)
            )
            .style(move |_t| container::Style {
                background: Some(Background::Color(accent)),
                ..Default::default()
            }),
        ]
        .spacing(layout.padding_xs())
        .padding(Padding::from(layout.padding_sm())),
    )
    .width(Length::Fixed(170.0 * layout.ui_scale))
    .height(Length::Fixed(90.0 * layout.ui_scale))
    .style(move |_t| container::Style {
        background: Some(Background::Color(bg)),
        border: Border {
            color: iced::Color::TRANSPARENT,
            width: 0.0,
            radius: layout.border_radius_sm().into(),
        },
        ..Default::default()
    });

    let border = ui.border.to_iced();
    let name_col = ui.text_secondary.to_iced();
    container(
        column![
            preview,
            text(theme_display_name(name))
                .size(layout.text_size_sm())
                .color(name_col),
        ]
        .spacing(layout.padding_xs() / 2.0)
        .align_x(iced::Alignment::Center),
    )
    .padding(Padding::from(layout.padding_xs()))
    .style(move |_t| container::Style {
        background: None,
        border: Border {
            color: border,
            width: 1.0,
            radius: layout.border_radius_sm().into(),
        },
        ..Default::default()
    })
    .into()
}

// ---------------------------------------------------------------------------
// Font pickers
// ---------------------------------------------------------------------------

/// `menu::Style` matching muxdock's `ThemeTokens` (the combo_box dropdown
/// otherwise falls back to the built-in `iced::Theme` palette).
fn font_menu_style(
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> impl Fn(&iced::Theme) -> iced::overlay::menu::Style + 'static {
    let background = theme.bg_elevated.to_iced();
    let text_color = theme.text_primary.to_iced();
    let selected_background = theme.accent_muted.to_iced();
    let selected_text_color = theme.text_primary.to_iced();
    let border_color = theme.border.to_iced();
    let radius = layout.border_radius_sm();
    move |_t| iced::overlay::menu::Style {
        background: Background::Color(background),
        border: Border {
            color: border_color,
            width: 1.0,
            radius: radius.into(),
        },
        text_color,
        selected_text_color,
        selected_background: Background::Color(selected_background),
        shadow: iced::Shadow::default(),
    }
}

/// Installed-font combo picker. The primary (non-optional) picker also
/// carries the preview line and the "Show all fonts" filter toggle.
fn font_picker<'a, Message: Clone + 'a + 'static>(
    field: &Field,
    optional: bool,
    state: &'a SettingsState,
    settings: &Settings,
    msgs: &SettingsMsgs<Message>,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    use crate::settings_controls as ctl;
    let id = field.id;
    let on_set = msgs.on_set_field;
    let muted = theme.text_muted.to_iced();

    let (Some(fonts), Some(combo_state)) = (&state.fonts, state.font_combo.get(&id)) else {
        return text(tr("Loading fonts…"))
            .size(layout.text_size_md())
            .color(muted)
            .into();
    };
    if fonts.is_empty() {
        // Enumeration failed — degrade to the old free-text input.
        let displayed = format_field_value(&muxdock_core::settings::field_value(settings, id));
        let arm_optional = optional;
        return text_input(tr("(type a family name)"), &displayed)
            .on_input(move |s| {
                if arm_optional {
                    on_set(id, FieldValue::OptStr((!s.is_empty()).then_some(s)))
                } else {
                    on_set(id, FieldValue::Str(s))
                }
            })
            .size(layout.text_size_md())
            .width(Length::Fixed(280.0 * layout.ui_scale))
            .style(crate::settings_controls::input_style_fn(
                theme, layout, false,
            ))
            .into();
    }

    let current: Option<String> = match muxdock_core::settings::field_value(settings, id) {
        FieldValue::Str(s) => Some(s),
        FieldValue::OptStr(o) => o.or_else(|| Some(tr(ctl::DEFAULT_FONT_OPTION).to_string())),
        _ => None,
    };
    let on_hover = msgs.on_font_hover;
    let combo = iced::widget::combo_box(
        combo_state,
        tr("Select font…"),
        current.as_ref(),
        move |s: String| on_set(id, ctl::font_selection_to_value(&s, optional)),
    )
    .size(layout.text_size_md())
    .width(Length::Fixed(280.0 * layout.ui_scale))
    .input_style(ctl::input_style_fn(theme, layout, false))
    .menu_style(font_menu_style(theme, layout));

    if optional {
        // Bold/Italic pickers: no preview line exists for them, so hover
        // must not write the shared `state.preview_family` (that would
        // corrupt the primary picker's preview under the Family field).
        return combo.into();
    }

    let combo = combo
        .on_option_hovered(move |s: String| on_hover(Some(s)))
        .on_close((msgs.on_font_hover)(None));

    // Primary picker: stack preview line + filter toggle beneath.
    let preview_name = state
        .preview_family
        .clone()
        .or_else(|| current.clone())
        .unwrap_or_default();
    let mut extras = column![].spacing(layout.padding_xs());
    if !preview_name.is_empty() {
        let mut preview_row = row![
            text("Ag 0O 1lI {} -> != 汉字 ❯")
                .font(iced::Font::with_name(ctl::static_family_name(
                    &preview_name
                )))
                .size(layout.text_size_md() * 1.3)
                .color(theme.text_primary.to_iced()),
        ]
        .spacing(layout.padding_sm())
        .align_y(iced::Alignment::Center);
        if !ctl::family_is_installed(fonts, &preview_name) {
            preview_row = preview_row.push(
                text(tr("(not installed)"))
                    .size(layout.text_size_xs())
                    .color(muted),
            );
        }
        extras = extras.push(preview_row);
    }
    let on_show_all = msgs.on_toggle_show_all_fonts;
    extras = extras.push(
        row![
            iced::widget::toggler(state.show_all_fonts)
                .on_toggle(on_show_all)
                .size(layout.text_size_md())
                .width(Length::Shrink)
                .style(crate::settings_controls::toggler_style(theme)),
            text(tr("Show all fonts (not just monospace)"))
                .size(layout.text_size_xs())
                .color(muted),
        ]
        .spacing(layout.padding_xs())
        .align_y(iced::Alignment::Center),
    );
    column![combo, extras].spacing(layout.padding_sm()).into()
}

/// Ordered fallback list: removable chips flow left-to-right and wrap as needed.
fn fallback_chips<'a, Message: Clone + 'a + 'static>(
    state: &'a SettingsState,
    settings: &Settings,
    msgs: &SettingsMsgs<Message>,
    theme: &'a ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let on_remove = msgs.on_fallback_remove;
    let mut chips = row![]
        .spacing(layout.padding_xs())
        .align_y(iced::Alignment::Center);
    for (i, name) in settings.font_fallback.iter().enumerate() {
        let chip_bg = theme.bg_input.to_iced();
        chips = chips.push(
            container(
                row![
                    text(name.clone())
                        .size(layout.text_size_md())
                        .color(theme.text_primary.to_iced()),
                    button(
                        text("×")
                            .size(layout.text_size_md())
                            .color(theme.text_muted.to_iced())
                    )
                    .padding(Padding::from([0.0, layout.padding_xs()]))
                    .on_press(on_remove(i))
                    .style(nav_btn_style(theme, false, layout)),
                ]
                .spacing(layout.padding_sm())
                .align_y(iced::Alignment::Center),
            )
            .padding(Padding::from([layout.padding_xs(), layout.padding_sm()]))
            .style(move |_t| container::Style {
                background: Some(Background::Color(chip_bg)),
                border: Border {
                    color: iced::Color::TRANSPARENT,
                    width: 0.0,
                    radius: layout.badge_radius().into(),
                },
                ..Default::default()
            }),
        );
    }
    let mut col =
        column![chips.wrap().vertical_spacing(layout.padding_xs())].spacing(layout.padding_xs());
    if state.fonts.as_ref().is_some_and(Vec::is_empty) {
        // Degrade path for empty font enumeration only: mirrors the
        // free-text fallback in `font_picker` since there's no combo list
        // to add through.
        let on_set = msgs.on_set_field;
        col = col.push(
            text_input(
                tr("Add fallback (type a family name)…"),
                &str_list_to_text(&settings.font_fallback),
            )
            .on_input(move |s| {
                on_set(
                    FieldId::FontFallback,
                    FieldValue::StrList(text_to_str_list(&s)),
                )
            })
            .size(layout.text_size_md())
            .width(Length::Fixed(280.0 * layout.ui_scale))
            .style(crate::settings_controls::input_style_fn(
                theme, layout, false,
            )),
        );
    } else if let Some(combo_state) = state.font_combo.get(&FieldId::FontFallback) {
        let on_add = msgs.on_fallback_add;
        col = col.push(
            iced::widget::combo_box(
                combo_state,
                tr("Add fallback…"),
                None,
                move |s: String| on_add(s),
            )
            .size(layout.text_size_md())
            .width(Length::Fixed(280.0 * layout.ui_scale))
            .input_style(crate::settings_controls::input_style_fn(
                theme, layout, false,
            ))
            .menu_style(font_menu_style(theme, layout)),
        );
    }
    col.into()
}

// ---------------------------------------------------------------------------
// Static section views
// ---------------------------------------------------------------------------

fn shortcuts_view<'a, Message: Clone + 'a>(
    state: &'a SettingsState,
    msgs: &SettingsMsgs<Message>,
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let shortcuts = muxdock_core::settings::shortcut_catalog();
    let label_col = theme.text_primary.to_iced();
    let muted = theme.text_muted.to_iced();

    let mut col = column![].spacing(layout.padding_sm());
    if let Some(error) = &state.shortcut_error {
        col = col.push(
            text(error.as_str())
                .size(layout.text_size_sm())
                .color(theme.error.to_iced()),
        );
    }
    for s in shortcuts {
        let capturing = state.shortcut_capture == Some(s.id);
        let value = state
            .shortcut_values
            .get(s.id)
            .map_or(s.keys, String::as_str);
        let key_label = if capturing {
            tr("Press shortcut…")
        } else if value.is_empty() {
            tr("Disabled")
        } else {
            value
        };
        let key_button = button(
            text(key_label)
                .size(layout.text_size_sm())
                .color(if capturing {
                    theme.accent.to_iced()
                } else {
                    label_col
                }),
        )
        .width(Length::Fixed(150.0 * layout.ui_scale))
        .padding(Padding::from([layout.padding_xs(), layout.padding_sm()]))
        .on_press((msgs.on_shortcut_capture)(s.id))
        .style(nav_btn_style(theme, capturing, layout));
        let disable = button(text(tr("Disable")).size(layout.text_size_xs()).color(muted))
            .padding(Padding::from([layout.padding_xs(), layout.padding_sm()]))
            .on_press((msgs.on_shortcut_disable)(s.id))
            .style(nav_btn_style(theme, false, layout));
        let reset = button(text(tr("Reset")).size(layout.text_size_xs()).color(muted))
            .padding(Padding::from([layout.padding_xs(), layout.padding_sm()]))
            .on_press((msgs.on_shortcut_reset)(s.id))
            .style(nav_btn_style(theme, false, layout));
        let r = row![
            text(tr(s.description))
                .size(layout.text_size_md())
                .color(label_col)
                .width(Length::Fill),
            key_button,
            disable,
            reset,
        ]
        .spacing(layout.padding_sm())
        .align_y(iced::Alignment::Center);
        col = col.push(r);
    }
    col.into()
}

#[allow(clippy::too_many_lines)]
fn about_view<'a, Message: Clone + 'a>(
    update_state: &'a muxdock_core::update::UpdateState,
    msgs: &SettingsMsgs<Message>,
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    use muxdock_core::update::UpdateState;

    let primary = theme.text_primary.to_iced();
    let muted = theme.text_muted.to_iced();
    let mut content = column![
        text("MuxDock")
            .size(layout.text_size_header())
            .color(primary),
        text(concat!("Version ", env!("CARGO_PKG_VERSION")))
            .size(layout.text_size_md())
            .color(muted),
        text(tr(
            "Agent-native terminal for Claude Code, Codex, and OpenCode."
        ))
        .size(layout.text_size_md())
        .color(muted),
    ]
    .spacing(layout.padding_sm());

    content = content.push(iced::widget::Space::new().height(layout.padding_md()));
    content = content.push(
        text(tr("Online updates"))
            .size(layout.text_size_lg())
            .color(primary),
    );

    match update_state {
        UpdateState::Unavailable => {
            content = content.push(
                text(tr("Online updates are unavailable in this build."))
                    .size(layout.text_size_md())
                    .color(muted),
            );
        }
        UpdateState::MicrosoftStoreManaged => {
            content = content.push(
                text(tr(
                    "Microsoft Store manages installation and updates for this build.",
                ))
                .size(layout.text_size_md())
                .color(muted),
            );
        }
        UpdateState::Idle => {
            content = content.push(update_action_button(
                "Check for updates",
                msgs.on_check_update.clone(),
                theme,
                layout,
            ));
        }
        UpdateState::Checking => {
            content = content.push(
                text(tr("Checking for updates…"))
                    .size(layout.text_size_md())
                    .color(muted),
            );
        }
        UpdateState::UpToDate => {
            content = content
                .push(
                    text(tr("MuxDock is up to date."))
                        .size(layout.text_size_md())
                        .color(muted),
                )
                .push(update_action_button(
                    "Check again",
                    msgs.on_check_update.clone(),
                    theme,
                    layout,
                ));
        }
        UpdateState::Available(info) => {
            content = content.push(
                text(tr_owned(format!("Version {} is available.", info.version)))
                    .size(layout.text_size_md())
                    .color(primary),
            );
            if let Some(date) = &info.published_at {
                content = content.push(
                    text(tr_owned(format!("Published {date}")))
                        .size(layout.text_size_sm())
                        .color(muted),
                );
            }
            if let Some(notes) = &info.notes {
                content = content.push(text(notes).size(layout.text_size_md()).color(muted));
            }
            content = content.push(update_action_button(
                "Download update",
                msgs.on_install_update.clone(),
                theme,
                layout,
            ));
        }
        UpdateState::Downloading(info, progress) => {
            content = content
                .push(
                    text(tr_owned(format!(
                        "Downloading and verifying version {}…",
                        info.version
                    )))
                    .size(layout.text_size_md())
                    .color(muted),
                )
                .push(update_download_progress(*progress, theme, layout))
                .push(
                    text(tr(
                        "Your sessions will stay open until the signed update is ready.",
                    ))
                    .size(layout.text_size_sm())
                    .color(muted),
                );
        }
        UpdateState::Ready(info) => {
            content = content
                .push(
                    text(tr_owned(format!(
                        "Version {} is ready to install.",
                        info.version
                    )))
                    .size(layout.text_size_md())
                    .color(primary),
                )
                .push(
                    text(tr("The update is ready. Restart when convenient."))
                        .size(layout.text_size_sm())
                        .color(muted),
                )
                .push(update_action_button(
                    "Restart and update",
                    msgs.on_install_update.clone(),
                    theme,
                    layout,
                ));
        }
        UpdateState::Verifying(info) => {
            content = content.push(
                text(tr_owned(format!(
                    "Confirming version {} is still current…",
                    info.version
                )))
                .size(layout.text_size_md())
                .color(muted),
            );
        }
        UpdateState::Installing(info) => {
            content = content.push(
                text(tr_owned(format!("Installing version {}…", info.version)))
                    .size(layout.text_size_md())
                    .color(muted),
            );
        }
        UpdateState::Failed(error) => {
            content = content
                .push(
                    text(error)
                        .size(layout.text_size_md())
                        .color(theme.error.to_iced()),
                )
                .push(update_action_button(
                    "Retry",
                    msgs.on_check_update.clone(),
                    theme,
                    layout,
                ));
        }
    }

    content.into()
}

/// Download meter for Settings → About. The bar is hidden only while bytes
/// arrive without a known size; the text then shows the running total.
fn update_download_progress<'a, Message: 'a>(
    progress: muxdock_core::update::DownloadProgress,
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    let muted = theme.text_muted.to_iced();
    let track = crate::style::with_alpha(theme.text_muted, 0.24).to_iced();
    let fill = theme.accent.to_iced();
    let radius = layout.border_radius_sm();
    let mut meter = column![]
        .spacing(layout.padding_xs())
        .max_width(420.0 * layout.ui_scale);
    if progress.total.is_some() || progress.received == 0 {
        let basis_points =
            crate::upload_overlay::progress_basis_points(progress.received, progress.total);
        meter = meter.push(
            progress_bar(0.0..=1.0, f32::from(basis_points) / 10_000.0)
                .girth(Length::Fixed(6.0 * layout.ui_scale))
                .style(move |_theme| iced::widget::progress_bar::Style {
                    background: Background::Color(track),
                    bar: Background::Color(fill),
                    border: Border {
                        radius: radius.into(),
                        ..Default::default()
                    },
                }),
        );
    }
    meter
        .push(
            text(update_download_detail(progress))
                .size(layout.text_size_sm())
                .color(muted),
        )
        .into()
}

fn update_download_detail(progress: muxdock_core::update::DownloadProgress) -> String {
    use crate::upload_overlay::format_bytes;

    match progress.total {
        Some(total) if progress.received >= total => tr("Verifying signature…").to_owned(),
        Some(total) => format!(
            "{} / {} · {}%",
            format_bytes(progress.received),
            format_bytes(total),
            progress.report_step()
        ),
        None if progress.received == 0 => tr("Connecting…").to_owned(),
        None => format_bytes(progress.received),
    }
}

fn update_action_button<'a, Message: Clone + 'a>(
    label: &'static str,
    on_press: Message,
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, Message> {
    button(text(tr(label)).size(layout.text_size_md()))
        .on_press(on_press)
        .style(nav_btn_style(theme, true, layout))
        .into()
}

// ---------------------------------------------------------------------------
// Button style helpers
// ---------------------------------------------------------------------------

fn nav_btn_style(
    theme: &ThemeTokens,
    active: bool,
    layout: LayoutScale,
) -> impl Fn(&iced::Theme, button::Status) -> button::Style + 'static {
    let fg = if active {
        theme.text_primary.to_iced()
    } else {
        theme.text_muted.to_iced()
    };
    let hover_bg = theme.hover.to_iced();
    let accent_bg = theme.accent_muted.to_iced();
    let radius = layout.border_radius_sm();

    move |_t, status| {
        let bg = if active {
            Some(Background::Color(accent_bg))
        } else {
            match status {
                button::Status::Hovered | button::Status::Pressed => {
                    Some(Background::Color(hover_bg))
                }
                _ => None,
            }
        };
        button::Style {
            background: bg,
            text_color: fg,
            border: Border {
                radius: radius.into(),
                width: 0.0,
                color: iced::Color::TRANSPARENT,
            },
            ..Default::default()
        }
    }
}

// ---------------------------------------------------------------------------
// Tests for the pure helpers
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_icon_summary_names_the_choice() {
        assert_eq!(session_icon_summary(None), tr("Default"));
        assert_eq!(session_icon_summary(Some("openai")), "OpenAI");
        assert_eq!(
            session_icon_summary(Some("C:/Users/carol/icons/robot.png")),
            "robot.png"
        );
    }

    #[test]
    fn str_list_to_text_joins_with_comma_space() {
        assert_eq!(
            str_list_to_text(&["Microsoft YaHei".to_string(), "Segoe UI Emoji".to_string()]),
            "Microsoft YaHei, Segoe UI Emoji"
        );
    }

    #[test]
    fn text_to_str_list_splits_trims_and_drops_empties() {
        assert_eq!(
            text_to_str_list("Microsoft YaHei,  Segoe UI Emoji\n, ,DejaVu Sans"),
            vec!["Microsoft YaHei", "Segoe UI Emoji", "DejaVu Sans"]
        );
        assert_eq!(text_to_str_list(""), Vec::<String>::new());
    }

    #[test]
    fn simplified_chinese_search_matches_localized_catalog_copy() {
        let catalog = muxdock_core::settings::catalog();
        let hits = localized_settings_search_for_language(
            &catalog,
            "界面语言",
            muxdock_core::settings::UiLanguage::SimplifiedChinese,
        );
        assert!(hits.contains(&FieldId::Language));
    }

    #[test]
    fn format_float_drops_trailing_zero() {
        assert_eq!(format_field_value(&FieldValue::Float(14.0)), "14");
        assert_eq!(format_field_value(&FieldValue::Float(13.5)), "13.5");
    }

    #[test]
    fn format_opt_str_none_is_empty() {
        assert_eq!(format_field_value(&FieldValue::OptStr(None)), "");
    }

    #[test]
    fn settings_chrome_actions_include_a_mouse_close_affordance() {
        let mut saw_close = false;
        for action in settings_chrome_actions() {
            if action.id == SettingsChromeActionId::Close {
                saw_close = true;
                assert_eq!(action.icon, crate::icons::Icon::Close);
                assert_eq!(action.label, "Close settings");
            }
        }

        assert!(
            saw_close,
            "settings overlay needs an explicit mouse close affordance"
        );
    }
}
