//! Reusable Settings controls: pure edit/option logic + widget builders.
//!
//! Pure helpers (draft parsing, stepper arithmetic, font option assembly,
//! chip ops, font-name interning) are unit-tested here; the iced widget
//! builders are compile-checked and covered by manual acceptance.

use iced::widget::{column, container, row, text};
use iced::{Background, Border, Element, Length, Padding};
use muxdock_core::settings::{FieldId, FieldValue};
use muxdock_platform::fonts::FontFamilyInfo;
use muxdock_theme::ThemeTokens;

use crate::i18n::tr;
use crate::layout::LayoutScale;
use crate::style::with_alpha;
use crate::theme_ext::ToIced;

/// Sentinel option for optional font pickers; selecting it clears the field.
pub const DEFAULT_FONT_OPTION: &str = "Default (synthesized)";

/// Parse a numeric draft. `None` = invalid (unparseable, wrong numeric type,
/// or out of `min..=max`) — the caller reverts to canonical on commit and
/// shows a red border while typing.
#[must_use]
pub fn parse_number_draft(draft: &str, min: f64, max: f64, is_float: bool) -> Option<FieldValue> {
    let t = draft.trim();
    if is_float {
        let x: f64 = t.parse().ok()?;
        (min..=max).contains(&x).then_some(FieldValue::Float(x))
    } else {
        let n: i64 = t.parse().ok()?;
        #[allow(clippy::cast_precision_loss)]
        (min..=max)
            .contains(&(n as f64))
            .then_some(FieldValue::Int(n))
    }
}

/// Text of the font-size sample: Latin with an ascender and a descender, plus
/// CJK, the two cell widths a terminal grid mixes.
pub const FONT_SIZE_SAMPLE_TEXT: &str = "Ag 汉字";

/// Widest the font-size sample may grow, in unscaled layout units. Larger
/// sizes are clipped on the right so the row keeps room for its label.
const FONT_SIZE_SAMPLE_MAX_WIDTH: f32 = 240.0;

/// Overlay text size, in view units, that matches terminal glyphs of
/// `size_pt` (ADR-0214).
///
/// Terminal glyphs are rasterized at `size_pt × PX_PER_POINT` times the OS
/// DPI and do not follow the interface scale (ADR-0030). iced multiplies the
/// overlay's view units by the interface scale, so it is divided out here.
#[must_use]
pub fn terminal_font_sample_size(size_pt: f32, interface_scale: f32) -> f32 {
    size_pt * muxdock_render::font_config::PX_PER_POINT / interface_scale.max(f32::EPSILON)
}

/// Point size the font-size sample shows. A valid in-progress draft wins so
/// the sample follows typing; otherwise the saved size.
#[must_use]
#[allow(clippy::cast_possible_truncation)]
pub fn font_size_sample_points(saved_pt: f32, draft: Option<&String>, min: f64, max: f64) -> f32 {
    match draft.and_then(|d| parse_number_draft(d, min, max, true)) {
        Some(FieldValue::Float(x)) => x as f32,
        _ => saved_pt,
    }
}

/// One stepper increment. Returns the clamped next value; `None` for
/// non-numeric current values. Callers disable the button when the result
/// equals `current`.
#[must_use]
pub fn step_number(
    current: &FieldValue,
    min: f64,
    max: f64,
    step: f64,
    up: bool,
) -> Option<FieldValue> {
    let delta = if up { step } else { -step };
    match current {
        #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
        FieldValue::Int(n) => Some(FieldValue::Int(
            ((*n as f64 + delta).clamp(min, max)).round() as i64,
        )),
        FieldValue::Float(x) => Some(FieldValue::Float((x + delta).clamp(min, max))),
        _ => None,
    }
}

/// Assemble a font picker's option list: monospace-first filter (unless
/// `show_all`), current value always selectable (injected first if not in
/// the filtered list), optional "Default" sentinel prepended.
#[must_use]
pub fn font_options(
    families: &[FontFamilyInfo],
    show_all: bool,
    current: Option<&str>,
    optional: bool,
) -> Vec<String> {
    let mut out = Vec::new();
    if optional {
        out.push(tr(DEFAULT_FONT_OPTION).to_string());
    }
    let cur = current
        .filter(|c| !c.is_empty() && *c != DEFAULT_FONT_OPTION && *c != tr(DEFAULT_FONT_OPTION));
    for f in families {
        if show_all || f.monospace || Some(f.name.as_str()) == cur {
            out.push(f.name.clone());
        }
    }
    if let Some(c) = cur
        && !out.iter().any(|n| n == c)
    {
        out.insert(usize::from(optional), c.to_string());
    }
    out
}

/// Map a picker selection back to the field's `FieldValue`.
#[must_use]
pub fn font_selection_to_value(selected: &str, optional: bool) -> FieldValue {
    if optional {
        if selected == DEFAULT_FONT_OPTION || selected == tr(DEFAULT_FONT_OPTION) {
            FieldValue::OptStr(None)
        } else {
            FieldValue::OptStr(Some(selected.to_string()))
        }
    } else {
        FieldValue::Str(selected.to_string())
    }
}

/// Whether `name` is among the enumerated families (drives the
/// "(not installed)" note next to the preview line).
#[must_use]
pub fn family_is_installed(families: &[FontFamilyInfo], name: &str) -> bool {
    families.iter().any(|f| f.name == name)
}

/// Append a fallback family (no duplicates).
#[must_use]
pub fn fallback_add(list: &[String], name: &str) -> Vec<String> {
    let mut out = list.to_vec();
    if !out.iter().any(|n| n == name) {
        out.push(name.to_string());
    }
    out
}

/// Remove the fallback at `idx` (out-of-range = no-op), preserving order.
#[must_use]
pub fn fallback_remove(list: &[String], idx: usize) -> Vec<String> {
    let mut out = list.to_vec();
    if idx < out.len() {
        out.remove(idx);
    }
    out
}

/// Intern a family name to `&'static str` for `iced::Font::with_name`.
/// Bounded intentional leak: at most one allocation per distinct installed
/// family ever previewed (see spec §6.2).
#[must_use]
pub fn static_family_name(name: &str) -> &'static str {
    use std::collections::HashSet;
    use std::sync::{Mutex, OnceLock};
    static INTERNED: OnceLock<Mutex<HashSet<&'static str>>> = OnceLock::new();
    let set = INTERNED.get_or_init(|| Mutex::new(HashSet::new()));
    let mut guard = set
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(s) = guard.get(name) {
        return s;
    }
    let leaked: &'static str = Box::leak(name.to_owned().into_boxed_str());
    guard.insert(leaked);
    leaked
}

// ---------------------------------------------------------------------------
// Widget builders (compile-checked; covered by manual acceptance)
// ---------------------------------------------------------------------------

/// Standard settings row: label + muted description on the left (fills),
/// optional "Restart to apply" pill and the control right-aligned.
pub fn setting_row<'a, M: Clone + 'a>(
    label: &'static str,
    description: &'static str,
    control: Element<'a, M>,
    restart_dirty: bool,
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, M> {
    let label_col = column![
        text(tr(label))
            .size(layout.text_size_md())
            .color(theme.text_primary.to_iced()),
        text(tr(description))
            .size(layout.text_size_xs())
            .color(theme.text_muted.to_iced()),
    ]
    .spacing(layout.padding_xs() / 2.0)
    .width(Length::Fill);

    let mut r = row![label_col]
        .spacing(layout.padding_md())
        .align_y(iced::Alignment::Center);
    if restart_dirty {
        r = r.push(restart_pill(theme, layout));
    }
    r = r.push(control);

    container(r)
        .padding(Padding {
            top: layout.padding_sm(),
            right: 0.0,
            bottom: layout.padding_sm(),
            left: 0.0,
        })
        .into()
}

/// Small warning-tinted "Restart to apply" pill.
fn restart_pill<'a, M: 'a>(theme: &ThemeTokens, layout: LayoutScale) -> Element<'a, M> {
    let warning = theme.warning.to_iced();
    let background = with_alpha(theme.warning, 0.10).to_iced();
    let border = with_alpha(theme.warning, 0.35).to_iced();
    container(
        text(tr("Restart to apply"))
            .size(layout.text_size_xs())
            .color(warning),
    )
    .padding(Padding::from([
        layout.padding_xs() / 2.0,
        layout.padding_sm(),
    ]))
    .style(move |_t| container::Style {
        background: Some(Background::Color(background)),
        border: Border {
            color: border,
            width: 1.0,
            radius: layout.badge_radius().into(),
        },
        ..Default::default()
    })
    .into()
}

/// Shared text-input style; `invalid` switches the border to the error color
/// (used by draft inputs while their text doesn't parse).
pub fn input_style_fn(
    theme: &ThemeTokens,
    layout: LayoutScale,
    invalid: bool,
) -> impl Fn(&iced::Theme, iced::widget::text_input::Status) -> iced::widget::text_input::Style + 'static
{
    let bg = theme.bg_input.to_iced();
    let border = theme.border.to_iced();
    let border_focus = theme.border_focus.to_iced();
    let error = theme.error.to_iced();
    let text_col = theme.text_primary.to_iced();
    let placeholder = theme.text_muted.to_iced();
    let selection = theme.selection.to_iced();
    let radius = layout.border_radius_sm();
    move |_t, status| {
        let bc = if invalid {
            error
        } else {
            match status {
                iced::widget::text_input::Status::Focused { .. } => border_focus,
                _ => border,
            }
        };
        iced::widget::text_input::Style {
            background: Background::Color(bg),
            border: Border {
                color: bc,
                width: 1.0,
                radius: radius.into(),
            },
            icon: text_col,
            placeholder,
            value: text_col,
            selection,
        }
    }
}

/// 1px section separator in the subtle border color.
pub fn section_rule<'a, M: 'a>(theme: &ThemeTokens) -> Element<'a, M> {
    let color = theme.border_subtle.to_iced();
    iced::widget::rule::horizontal(1)
        .style(move |_t| iced::widget::rule::Style {
            color,
            radius: 0.0.into(),
            fill_mode: iced::widget::rule::FillMode::Full,
            snap: true,
        })
        .into()
}

/// Accent-track toggler style.
pub fn toggler_style(
    theme: &ThemeTokens,
) -> impl Fn(&iced::Theme, iced::widget::toggler::Status) -> iced::widget::toggler::Style + 'static
{
    let accent = theme.accent.to_iced();
    let track_off = theme.bg_input.to_iced();
    let border = theme.border.to_iced();
    let thumb_on = if matches!(theme.appearance, muxdock_theme::ThemeAppearance::Light) {
        theme.bg_base.to_iced()
    } else {
        theme.text_primary.to_iced()
    };
    let thumb_off = theme.text_secondary.to_iced();
    move |_t, status| {
        use iced::widget::toggler::Status;
        let on = matches!(
            status,
            Status::Active { is_toggled: true } | Status::Hovered { is_toggled: true }
        );
        iced::widget::toggler::Style {
            background: Background::Color(if on { accent } else { track_off }),
            background_border_width: 1.0,
            background_border_color: border,
            foreground: Background::Color(if on { thumb_on } else { thumb_off }),
            foreground_border_width: 0.0,
            foreground_border_color: iced::Color::TRANSPARENT,
            text_color: None,
            border_radius: None,
            padding_ratio: 0.1,
        }
    }
}

/// Draft-buffered numeric input.
///
/// Renders the draft when present (canonical value otherwise), red border
/// while the draft is invalid, commits on Enter. Blur is approximated by
/// commit-on-next-interaction in the bin.
#[allow(clippy::too_many_arguments)]
pub fn commit_input<'a, M: Clone + 'a>(
    id: FieldId,
    current: &FieldValue,
    draft: Option<&String>,
    min: f64,
    max: f64,
    on_draft: fn(FieldId, String) -> M,
    on_commit: fn(FieldId) -> M,
    theme: &ThemeTokens,
    layout: LayoutScale,
    width_px: f32,
) -> Element<'a, M> {
    let is_float = matches!(current, FieldValue::Float(_));
    let shown = draft
        .cloned()
        .unwrap_or_else(|| crate::settings_overlay::format_field_value(current));
    let invalid = draft.is_some_and(|d| parse_number_draft(d, min, max, is_float).is_none());
    crate::standard_text_edit::text_input("", &shown)
        .on_input(move |s| on_draft(id, s))
        .on_submit(on_commit(id))
        .padding(Padding::from(layout.padding_xs()))
        .size(layout.text_size_md())
        .width(Length::Fixed(width_px * layout.ui_scale))
        .style(input_style_fn(theme, layout, invalid))
        .into()
}

/// `[−] [value] [+]` stepper for dense numeric ranges. The center is a
/// `commit_input`; +/- apply immediately through `on_set` and disable at
/// the range edges.
#[allow(clippy::too_many_arguments)]
pub fn stepper_control<'a, M: Clone + 'a>(
    id: FieldId,
    current: &FieldValue,
    draft: Option<&String>,
    min: f64,
    max: f64,
    step: f64,
    on_set: fn(FieldId, FieldValue) -> M,
    on_draft: fn(FieldId, String) -> M,
    on_commit: fn(FieldId) -> M,
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, M> {
    let dec = step_number(current, min, max, step, false).filter(|v| v != current);
    let inc = step_number(current, min, max, step, true).filter(|v| v != current);
    let btn = |glyph: &'static str, msg: Option<M>| {
        // No .color() on the text: button::Style.text_color colors it,
        // including the disabled state.
        iced::widget::button(text(glyph).size(layout.text_size_md()))
            .padding(Padding::from([layout.padding_xs(), layout.padding_sm()]))
            .on_press_maybe(msg)
            .style(stepper_btn_style(theme, layout))
    };
    row![
        btn("−", dec.map(|v| on_set(id, v))),
        commit_input(
            id, current, draft, min, max, on_draft, on_commit, theme, layout, 64.0
        ),
        btn("+", inc.map(|v| on_set(id, v))),
    ]
    .spacing(layout.padding_xs())
    .align_y(iced::Alignment::Center)
    .into()
}

/// Font-size sample shown in front of the font-size stepper (ADR-0214).
///
/// Draws the terminal font at the size the terminal actually renders, in the
/// terminal's colors (`bg_base` / `text_primary`). The height follows the
/// font; the width is capped at [`FONT_SIZE_SAMPLE_MAX_WIDTH`] and clipped.
pub fn font_size_sample<'a, M: 'a>(
    family: &str,
    size_pt: f32,
    interface_scale: f32,
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> Element<'a, M> {
    let background = theme.bg_base.to_iced();
    let border = theme.border.to_iced();
    let radius = layout.border_radius_sm();
    container(
        text(FONT_SIZE_SAMPLE_TEXT)
            .font(iced::Font::with_name(static_family_name(family)))
            .size(terminal_font_sample_size(size_pt, interface_scale))
            .wrapping(iced::widget::text::Wrapping::None)
            .color(theme.text_primary.to_iced()),
    )
    .padding(Padding::from([layout.padding_xs(), layout.padding_sm()]))
    .max_width(FONT_SIZE_SAMPLE_MAX_WIDTH * layout.ui_scale)
    .clip(true)
    .style(move |_t| iced::widget::container::Style {
        background: Some(Background::Color(background)),
        border: Border {
            color: border,
            width: 1.0,
            radius: radius.into(),
        },
        ..Default::default()
    })
    .into()
}

fn stepper_btn_style(
    theme: &ThemeTokens,
    layout: LayoutScale,
) -> impl Fn(&iced::Theme, iced::widget::button::Status) -> iced::widget::button::Style + 'static {
    let fg = theme.text_primary.to_iced();
    let fg_disabled = theme.text_disabled.to_iced();
    let bg = theme.bg_input.to_iced();
    let hover = theme.hover.to_iced();
    let border = theme.border.to_iced();
    let radius = layout.border_radius_sm();
    move |_t, status| {
        use iced::widget::button::Status;
        let (background, text_color) = match status {
            Status::Disabled => (bg, fg_disabled),
            Status::Hovered | Status::Pressed => (hover, fg),
            Status::Active => (bg, fg),
        };
        iced::widget::button::Style {
            background: Some(Background::Color(background)),
            text_color,
            border: Border {
                color: border,
                width: 1.0,
                radius: radius.into(),
            },
            ..Default::default()
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use muxdock_core::settings::FieldValue;
    use muxdock_platform::fonts::FontFamilyInfo;

    fn fams() -> Vec<FontFamilyInfo> {
        vec![
            FontFamilyInfo {
                name: "Arial".into(),
                monospace: false,
            },
            FontFamilyInfo {
                name: "Consolas".into(),
                monospace: true,
            },
            FontFamilyInfo {
                name: "Iosevka".into(),
                monospace: true,
            },
        ]
    }

    // ── draft parsing ────────────────────────────────────────────────────
    #[test]
    fn draft_parses_int_in_range() {
        assert_eq!(
            parse_number_draft("2500", 1.0, 50_000.0, false),
            Some(FieldValue::Int(2500))
        );
    }
    #[test]
    fn draft_parses_float_and_trims() {
        assert_eq!(
            parse_number_draft(" 13.5 ", 4.0, 96.0, true),
            Some(FieldValue::Float(13.5))
        );
    }
    #[test]
    fn draft_rejects_out_of_range_garbage_and_empty() {
        assert_eq!(parse_number_draft("0", 1.0, 50_000.0, false), None);
        assert_eq!(parse_number_draft("99999999", 1.0, 50_000.0, false), None);
        assert_eq!(parse_number_draft("12abc", 1.0, 50_000.0, false), None);
        assert_eq!(parse_number_draft("", 1.0, 50_000.0, false), None);
        assert_eq!(parse_number_draft("3.5", 1.0, 50_000.0, false), None); // float text for int field
    }

    // ── stepper ──────────────────────────────────────────────────────────
    #[test]
    fn step_int_up_and_down() {
        assert_eq!(
            step_number(&FieldValue::Int(0), -8.0, 8.0, 1.0, true),
            Some(FieldValue::Int(1))
        );
        assert_eq!(
            step_number(&FieldValue::Int(0), -8.0, 8.0, 1.0, false),
            Some(FieldValue::Int(-1))
        );
    }
    #[test]
    fn step_clamps_at_edges() {
        assert_eq!(
            step_number(&FieldValue::Int(8), -8.0, 8.0, 1.0, true),
            Some(FieldValue::Int(8))
        );
        assert_eq!(
            step_number(&FieldValue::Float(4.0), 4.0, 96.0, 0.5, false),
            Some(FieldValue::Float(4.0))
        );
    }
    #[test]
    fn step_float_half_steps() {
        assert_eq!(
            step_number(&FieldValue::Float(14.0), 4.0, 96.0, 0.5, true),
            Some(FieldValue::Float(14.5))
        );
    }
    #[test]
    fn step_non_numeric_is_none() {
        assert_eq!(
            step_number(&FieldValue::Str("x".into()), 0.0, 1.0, 1.0, true),
            None
        );
    }

    // ── font options ─────────────────────────────────────────────────────
    #[test]
    fn options_default_to_monospace_only() {
        assert_eq!(
            font_options(&fams(), false, Some("Consolas"), false),
            vec!["Consolas", "Iosevka"]
        );
    }
    #[test]
    fn options_show_all_includes_proportional() {
        assert_eq!(
            font_options(&fams(), true, None, false),
            vec!["Arial", "Consolas", "Iosevka"]
        );
    }
    #[test]
    fn options_inject_uninstalled_current() {
        let out = font_options(&fams(), false, Some("Fira Code"), false);
        assert_eq!(out[0], "Fira Code"); // injected first so it's visible
        assert!(out.contains(&"Consolas".to_string()));
    }
    #[test]
    fn options_keep_installed_nonmono_current_visible() {
        // Current family that IS installed but not monospace must stay selectable.
        let out = font_options(&fams(), false, Some("Arial"), false);
        assert!(out.contains(&"Arial".to_string()));
    }
    #[test]
    fn optional_prepends_default_entry() {
        let out = font_options(&fams(), false, None, true);
        assert_eq!(out[0], DEFAULT_FONT_OPTION);
    }
    #[test]
    fn optional_injects_uninstalled_current_after_default() {
        let out = font_options(&fams(), false, Some("Fira Code"), true);
        assert_eq!(out[0], DEFAULT_FONT_OPTION);
        assert_eq!(out[1], "Fira Code");
    }
    #[test]
    fn selection_maps_default_to_none() {
        assert_eq!(
            font_selection_to_value(DEFAULT_FONT_OPTION, true),
            FieldValue::OptStr(None)
        );
        assert_eq!(
            font_selection_to_value("Iosevka", true),
            FieldValue::OptStr(Some("Iosevka".into()))
        );
        assert_eq!(
            font_selection_to_value("Iosevka", false),
            FieldValue::Str("Iosevka".into())
        );
    }
    #[test]
    fn installed_check() {
        assert!(family_is_installed(&fams(), "Consolas"));
        assert!(!family_is_installed(&fams(), "Fira Code"));
    }

    // ── fallback chips ───────────────────────────────────────────────────
    #[test]
    fn fallback_add_appends_and_dedupes() {
        let l = vec!["A".to_string()];
        assert_eq!(fallback_add(&l, "B"), vec!["A", "B"]);
        assert_eq!(fallback_add(&l, "A"), vec!["A"]); // no dup
    }
    #[test]
    fn fallback_remove_by_index_preserves_order() {
        let l = vec!["A".to_string(), "B".into(), "C".into()];
        assert_eq!(fallback_remove(&l, 1), vec!["A", "C"]);
        assert_eq!(fallback_remove(&l, 9), vec!["A", "B", "C"]); // out of range = no-op
    }

    // ── interning ────────────────────────────────────────────────────────
    #[test]
    fn interning_is_stable_across_calls() {
        let a = static_family_name("Test Family For Interning");
        let b = static_family_name("Test Family For Interning");
        assert!(
            std::ptr::eq(a, b),
            "same name must intern to the same &'static str"
        );
    }

    // ── font-size sample ─────────────────────────────────────────────────
    #[test]
    fn font_size_sample_matches_terminal_glyphs_at_every_interface_scale() {
        // iced draws the sample at `view units × interface scale` per DPI
        // unit; the terminal draws `size_pt × 96/72` per DPI unit. 1.2 and
        // 1.44 are interface-scale levels 0 and 1.
        for interface_scale in [1.2_f32, 1.44, 0.5, 2.0] {
            let drawn = terminal_font_sample_size(14.0, interface_scale) * interface_scale;
            assert!(
                (drawn - 14.0 * 96.0 / 72.0).abs() < 1e-4,
                "scale {interface_scale}: sample drawn at {drawn}px, terminal at 18.67px"
            );
        }
    }

    #[test]
    fn font_size_sample_grows_with_the_point_size() {
        let small = terminal_font_sample_size(10.0, 1.44);
        let large = terminal_font_sample_size(20.0, 1.44);
        assert!((large - 2.0 * small).abs() < 1e-4);
    }

    #[test]
    fn font_size_sample_survives_a_degenerate_interface_scale() {
        assert!(terminal_font_sample_size(14.0, 0.0).is_finite());
    }

    #[test]
    fn font_size_sample_follows_a_valid_draft_only() {
        let draft = |s: &str| Some(s.to_string());
        assert!((font_size_sample_points(14.0, None, 4.0, 96.0) - 14.0).abs() < f32::EPSILON);
        assert!(
            (font_size_sample_points(14.0, draft("18.5").as_ref(), 4.0, 96.0) - 18.5).abs()
                < f32::EPSILON
        );
        // Unparseable or out-of-range drafts keep the saved size.
        for bad in ["", "abc", "200", "1"] {
            assert!(
                (font_size_sample_points(14.0, draft(bad).as_ref(), 4.0, 96.0) - 14.0).abs()
                    < f32::EPSILON,
                "draft {bad:?}"
            );
        }
    }

    #[test]
    fn light_theme_on_toggle_uses_a_light_thumb() {
        let theme = muxdock_theme::light_plus();
        let style = toggler_style(&theme)(
            &iced::Theme::Dark,
            iced::widget::toggler::Status::Active { is_toggled: true },
        );
        assert!(matches!(
            style.foreground,
            Background::Color(color) if color == theme.bg_base.to_iced()
        ));
    }
}
