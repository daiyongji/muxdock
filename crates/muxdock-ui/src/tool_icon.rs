//! Tool icon artwork — embedded SVGs for the agent tools, recoloured at
//! render time via iced's svg color filter. See spec
//! 2026-06-01-tool-icons-and-icon-tabs-design.

use std::sync::{PoisonError, RwLock};

use iced::widget::svg;
use iced::{Color, Element, Length};
use muxdock_core::tool::ToolKind;

use crate::icon_art::IconArt;

const APP_ICON: &[u8] = include_bytes!("../../../assets/app-icon.svg");
const CLAUDE_CODE: &[u8] = include_bytes!("../../../assets/icons/claude-code.svg");
const CODEX: &[u8] = include_bytes!("../../../assets/icons/codex.svg");
const OPENCODE: &[u8] = include_bytes!("../../../assets/icons/opencode.svg");
const TERMINAL: &[u8] = include_bytes!("../../../assets/icons/terminal.svg");
const GIT_BRANCH: &[u8] = include_bytes!("../../../assets/icons/git-branch.svg");
const WORKTREE: &[u8] = include_bytes!("../../../assets/icons/worktree.svg");
const ACTIVITY: &[u8] = include_bytes!("../../../assets/icons/activity.svg");
const STOPWATCH: &[u8] = include_bytes!("../../../assets/icons/stopwatch.svg");
const HOST: &[u8] = include_bytes!("../../../assets/icons/host.svg");
const SUBAGENT: &[u8] = include_bytes!("../../../assets/icons/subagent.svg");
const REDOCK: &[u8] = include_bytes!("../../../assets/icons/redock.svg");
const CHEVRON_DOWN: &[u8] = include_bytes!("../../../assets/icons/chevron-down.svg");
const CHEVRON_UP: &[u8] = include_bytes!("../../../assets/icons/chevron-up.svg");
const GEAR: &[u8] = include_bytes!("../../../assets/icons/gear.svg");
const OPEN_SESSION: &[u8] = include_bytes!("../../../assets/icons/open-session.svg");
const LIVE_SHARE: &[u8] = include_bytes!("../../../assets/icons/live-share.svg");
const HELP_CIRCLE: &[u8] = include_bytes!("../../../assets/icons/help-circle.svg");
const REGEX: &[u8] = include_bytes!("../../../assets/icons/regex.svg");
const TEXT_CASE: &[u8] = include_bytes!("../../../assets/icons/text-case.svg");

/// The full-colour MuxDock product mark used by the window chrome.
///
/// This is the same source artwork that the binary build turns into the
/// platform window icon, keeping the in-app brand mark and OS icon in sync.
#[must_use]
pub fn app_icon<'a, Message: 'a>(size: f32) -> Element<'a, Message> {
    let handle = svg::Handle::from_memory(APP_ICON);
    svg(handle)
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .into()
}

/// Raw SVG bytes for a tool. `Shell` uses the generic terminal mark.
#[must_use]
pub fn tool_icon_bytes(tool: ToolKind) -> &'static [u8] {
    match tool {
        ToolKind::ClaudeCode => CLAUDE_CODE,
        ToolKind::Codex => CODEX,
        ToolKind::OpenCode => OPENCODE,
        ToolKind::Shell => TERMINAL,
    }
}

/// Whether a tool's artwork carries intrinsic brand colours that must be
/// preserved (official logos), as opposed to a monochrome mark that is
/// meant to be tinted to the theme / a status tone.
///
/// Claude (coral) and OpenCode (white + grey) are official multi-/fixed-
/// colour logos — recolouring them would alter the brand mark. Codex
/// ships as a single-colour `currentColor` glyph, and the shell terminal
/// mark is our own monochrome icon; both are fine to tint.
#[must_use]
fn is_brand_coloured(tool: ToolKind) -> bool {
    matches!(tool, ToolKind::ClaudeCode | ToolKind::OpenCode)
}

/// The icons the user chose per tool in Settings (ADR-0294), drawn by
/// [`tool_icon`] in place of the built-in marks. Process-wide, like the UI
/// language (`i18n::set_language`), so every tab, card and picker that draws
/// a tool icon follows the choice without threading it through each view.
static OVERRIDES: RwLock<[Option<IconArt>; 4]> = RwLock::new([const { None }; 4]);

const fn override_slot(tool: ToolKind) -> usize {
    match tool {
        ToolKind::ClaudeCode => 0,
        ToolKind::Codex => 1,
        ToolKind::OpenCode => 2,
        ToolKind::Shell => 3,
    }
}

/// Draw `art` for every `tool` icon from now on; `None` restores the
/// built-in mark.
pub fn set_tool_icon_override(tool: ToolKind, art: Option<IconArt>) {
    let mut overrides = OVERRIDES.write().unwrap_or_else(PoisonError::into_inner);
    if let Some(slot) = overrides.get_mut(override_slot(tool)) {
        *slot = art;
    }
}

/// The icon the user chose for `tool`, if any.
#[must_use]
pub fn tool_icon_override(tool: ToolKind) -> Option<IconArt> {
    OVERRIDES
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .get(override_slot(tool))
        .cloned()
        .flatten()
}

/// A square `size`×`size` tool icon: the icon chosen for the tool in
/// Settings, else its built-in mark ([`default_tool_icon`]).
#[must_use]
pub fn tool_icon<'a, Message: 'a>(
    tool: ToolKind,
    tint: Option<Color>,
    size: f32,
) -> Element<'a, Message> {
    tool_icon_override(tool).map_or_else(
        || default_tool_icon(tool, tint, size),
        |art| art.view(tint, size),
    )
}

/// A square `size`×`size` built-in tool mark, ignoring any Settings choice.
///
/// `tint` is the colour the *caller* would like applied (theme foreground,
/// a status tone, etc.). It is honoured only for monochrome marks; official
/// brand logos ([`is_brand_coloured`]) always render in their own colours,
/// so `tint` is ignored for them — brand artwork must not be recoloured.
#[must_use]
pub fn default_tool_icon<'a, Message: 'a>(
    tool: ToolKind,
    tint: Option<Color>,
    size: f32,
) -> Element<'a, Message> {
    let color = if is_brand_coloured(tool) { None } else { tint };
    let handle = svg::Handle::from_memory(tool_icon_bytes(tool));
    svg(handle)
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .style(move |_theme, _status| svg::Style { color })
        .into()
}

/// A square `size`×`size` git-branch mark, tinted to `tint`.
///
/// Rendered as an embedded SVG (not a font glyph) because the iced UI uses
/// platform system fonts, which don't reliably carry a branch glyph — an SVG
/// renders identically on every platform.
#[must_use]
pub fn git_branch_icon<'a, Message: 'a>(tint: Color, size: f32) -> Element<'a, Message> {
    let handle = svg::Handle::from_memory(GIT_BRANCH);
    svg(handle)
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .style(move |_theme, _status| svg::Style { color: Some(tint) })
        .into()
}

/// A square `size`×`size` worktree mark, tinted to `tint`. Embedded SVG for
/// the same reason as [`git_branch_icon`] — system fonts have no such glyph.
#[must_use]
pub fn worktree_icon<'a, Message: 'a>(tint: Color, size: f32) -> Element<'a, Message> {
    let handle = svg::Handle::from_memory(WORKTREE);
    svg(handle)
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .style(move |_theme, _status| svg::Style { color: Some(tint) })
        .into()
}

/// A square `size`×`size` activity mark, tinted to `tint`.
///
/// Embedded SVG (the action row's leading glyph) for the same reason as
/// [`worktree_icon`] — system fonts have no such monochrome glyph (the
/// CLAUDE.md font-coverage gotcha).
#[must_use]
pub fn activity_icon<'a, Message: 'a>(tint: Color, size: f32) -> Element<'a, Message> {
    let handle = svg::Handle::from_memory(ACTIVITY);
    svg(handle)
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .style(move |_theme, _status| svg::Style { color: Some(tint) })
        .into()
}

/// A square `size`×`size` host/server mark, tinted to `tint` — the leading
/// glyph for an SSH card's hostname on the header row.
///
/// Embedded SVG (not a font glyph) for the same reason as [`worktree_icon`] —
/// system fonts have no reliable server glyph (the CLAUDE.md font-coverage
/// gotcha).
#[must_use]
pub fn host_icon<'a, Message: 'a>(tint: Color, size: f32) -> Element<'a, Message> {
    let handle = svg::Handle::from_memory(HOST);
    svg(handle)
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .style(move |_theme, _status| svg::Style { color: Some(tint) })
        .into()
}

/// A square `size`×`size` stopwatch mark, tinted to `tint` — the leading glyph
/// for the card's uptime label.
///
/// Embedded SVG (not a font glyph) for the same reason as [`worktree_icon`] —
/// system fonts have no reliable stopwatch glyph (the CLAUDE.md font-coverage
/// gotcha).
#[must_use]
pub fn stopwatch_icon<'a, Message: 'a>(tint: Color, size: f32) -> Element<'a, Message> {
    let handle = svg::Handle::from_memory(STOPWATCH);
    svg(handle)
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .style(move |_theme, _status| svg::Style { color: Some(tint) })
        .into()
}

/// A square `size`×`size` subagent mark (a ↳ corner-arrow), tinted to `tint` —
/// the leading glyph for the dock card's in-flight subagent line.
///
/// Embedded SVG (not a font glyph) for the same reason as [`worktree_icon`] —
/// system fonts have no reliable corner-arrow glyph (the CLAUDE.md font-coverage
/// gotcha).
#[must_use]
pub fn subagent_icon<'a, Message: 'a>(tint: Color, size: f32) -> Element<'a, Message> {
    let handle = svg::Handle::from_memory(SUBAGENT);
    svg(handle)
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .style(move |_theme, _status| svg::Style { color: Some(tint) })
        .into()
}

/// A square `size`×`size` open-session mark (an arrow leaving a box), tinted to
/// `tint` — the command palette's per-prompt "open the session this came from"
/// affordance.
///
/// Embedded SVG (not a font glyph) for the same reason as [`worktree_icon`] —
/// system fonts have no reliable external-link glyph (the CLAUDE.md
/// font-coverage gotcha).
#[must_use]
pub fn open_session_icon<'a, Message: 'a>(tint: Color, size: f32) -> Element<'a, Message> {
    let handle = svg::Handle::from_memory(OPEN_SESSION);
    svg(handle)
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .style(move |_theme, _status| svg::Style { color: Some(tint) })
        .into()
}

/// A square `size`×`size` connected-nodes mark, tinted to `tint`.
///
/// This is the leading glyph for Live Share entry points and connection
/// status. It stays visually distinct from [`host_icon`], which is reserved
/// for SSH hosts.
#[must_use]
pub fn live_share_icon<'a, Message: 'a>(tint: Color, size: f32) -> Element<'a, Message> {
    let handle = svg::Handle::from_memory(LIVE_SHARE);
    svg(handle)
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .style(move |_theme, _status| svg::Style { color: Some(tint) })
        .into()
}

/// A square `size`×`size` re-dock mark (an arrow entering a window), tinted to
/// `tint` — the detached-window title bar's "return to main window" control.
///
/// Embedded SVG (not a font glyph) for the same reason as [`worktree_icon`] —
/// system fonts have no reliable such glyph (the CLAUDE.md font-coverage
/// gotcha; the earlier ⤵ font glyph could render blank).
#[must_use]
pub fn redock_icon<'a, Message: 'a>(tint: Color, size: f32) -> Element<'a, Message> {
    let handle = svg::Handle::from_memory(REDOCK);
    svg(handle)
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .style(move |_theme, _status| svg::Style { color: Some(tint) })
        .into()
}

/// A square `size`×`size` disclosure chevron, tinted to `tint`. `expanded`
/// picks the up-pointing variant (submenu open) over the down-pointing one
/// (collapsed).
///
/// Embedded SVG (not a font triangle glyph) so the disclosure affordance
/// renders crisply at any size — the small-triangle font glyph (▾) drew faint
/// and tiny with metric drift (the CLAUDE.md font-coverage gotcha).
#[must_use]
pub fn chevron_icon<'a, Message: 'a>(
    expanded: bool,
    tint: Color,
    size: f32,
) -> Element<'a, Message> {
    let handle = svg::Handle::from_memory(if expanded { CHEVRON_UP } else { CHEVRON_DOWN });
    svg(handle)
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .style(move |_theme, _status| svg::Style { color: Some(tint) })
        .into()
}

/// A square `size`×`size` gear/settings mark, tinted to `tint` — the
/// per-row launch-config (⚙) entry on a launcher row (N19).
///
/// Embedded SVG (not a font glyph) for the same reason as [`worktree_icon`] —
/// system fonts have no reliable gear glyph (the CLAUDE.md font-coverage
/// gotcha).
#[must_use]
pub fn gear_icon<'a, Message: 'a>(tint: Color, size: f32) -> Element<'a, Message> {
    let handle = svg::Handle::from_memory(GEAR);
    svg(handle)
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .style(move |_theme, _status| svg::Style { color: Some(tint) })
        .into()
}

/// A square `size`×`size` help mark (question in a circle), tinted to `tint`.
#[must_use]
pub fn help_icon<'a, Message: 'a>(tint: Color, size: f32) -> Element<'a, Message> {
    let handle = svg::Handle::from_memory(HELP_CIRCLE);
    svg(handle)
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .style(move |_theme, _status| svg::Style { color: Some(tint) })
        .into()
}

/// A square `size`×`size` match-case mark, tinted to `tint`.
#[must_use]
pub fn text_case_icon<'a, Message: 'a>(tint: Color, size: f32) -> Element<'a, Message> {
    let handle = svg::Handle::from_memory(TEXT_CASE);
    svg(handle)
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .style(move |_theme, _status| svg::Style { color: Some(tint) })
        .into()
}

/// A square `size`×`size` regex/pattern mark, tinted to `tint`.
#[must_use]
pub fn regex_icon<'a, Message: 'a>(tint: Color, size: f32) -> Element<'a, Message> {
    let handle = svg::Handle::from_memory(REGEX);
    svg(handle)
        .width(Length::Fixed(size))
        .height(Length::Fixed(size))
        .style(move |_theme, _status| svg::Style { color: Some(tint) })
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_icon_svg_parses_and_is_nonempty() {
        assert!(!APP_ICON.is_empty(), "app icon SVG empty");
        let opt = resvg::usvg::Options::default();
        let parsed = resvg::usvg::Tree::from_data(APP_ICON, &opt);
        assert!(
            parsed.is_ok(),
            "app icon SVG failed to parse: {:?}",
            parsed.err()
        );
    }

    #[test]
    fn every_tool_has_nonempty_bytes() {
        for t in [
            ToolKind::ClaudeCode,
            ToolKind::Codex,
            ToolKind::OpenCode,
            ToolKind::Shell,
        ] {
            assert!(!tool_icon_bytes(t).is_empty(), "{t:?} svg empty");
        }
    }

    #[test]
    fn every_tool_svg_parses() {
        // resvg is iced's SVG backend; parsing here fails CI on a malformed
        // asset rather than silently rendering nothing on the GPU.
        for t in [
            ToolKind::ClaudeCode,
            ToolKind::Codex,
            ToolKind::OpenCode,
            ToolKind::Shell,
        ] {
            let opt = resvg::usvg::Options::default();
            let parsed = resvg::usvg::Tree::from_data(tool_icon_bytes(t), &opt);
            assert!(
                parsed.is_ok(),
                "{t:?} svg failed to parse: {:?}",
                parsed.err()
            );
        }
    }

    #[test]
    fn git_branch_svg_parses_and_nonempty() {
        assert!(!GIT_BRANCH.is_empty(), "git-branch svg empty");
        let opt = resvg::usvg::Options::default();
        let parsed = resvg::usvg::Tree::from_data(GIT_BRANCH, &opt);
        assert!(
            parsed.is_ok(),
            "git-branch svg failed to parse: {:?}",
            parsed.err()
        );
    }

    #[test]
    fn worktree_svg_parses_and_nonempty() {
        assert!(!WORKTREE.is_empty(), "worktree svg empty");
        let opt = resvg::usvg::Options::default();
        let parsed = resvg::usvg::Tree::from_data(WORKTREE, &opt);
        assert!(
            parsed.is_ok(),
            "worktree svg failed to parse: {:?}",
            parsed.err()
        );
    }

    #[test]
    fn aux_ui_svgs_parse_and_nonempty() {
        for (name, bytes) in [
            ("help-circle", HELP_CIRCLE),
            ("regex", REGEX),
            ("text-case", TEXT_CASE),
        ] {
            assert!(!bytes.is_empty(), "{name} svg empty");
            let opt = resvg::usvg::Options::default();
            let parsed = resvg::usvg::Tree::from_data(bytes, &opt);
            assert!(
                parsed.is_ok(),
                "{name} svg failed to parse: {:?}",
                parsed.err()
            );
        }
    }

    #[test]
    fn activity_svg_parses_and_nonempty() {
        assert!(!ACTIVITY.is_empty(), "activity svg empty");
        let opt = resvg::usvg::Options::default();
        let parsed = resvg::usvg::Tree::from_data(ACTIVITY, &opt);
        assert!(
            parsed.is_ok(),
            "activity svg failed to parse: {:?}",
            parsed.err()
        );
    }

    #[test]
    fn stopwatch_svg_parses_and_nonempty() {
        assert!(!STOPWATCH.is_empty(), "stopwatch svg empty");
        let opt = resvg::usvg::Options::default();
        let parsed = resvg::usvg::Tree::from_data(STOPWATCH, &opt);
        assert!(
            parsed.is_ok(),
            "stopwatch svg failed to parse: {:?}",
            parsed.err()
        );
    }

    #[test]
    fn subagent_svg_parses_and_nonempty() {
        assert!(!SUBAGENT.is_empty(), "subagent svg empty");
        let opt = resvg::usvg::Options::default();
        let parsed = resvg::usvg::Tree::from_data(SUBAGENT, &opt);
        assert!(
            parsed.is_ok(),
            "subagent svg failed to parse: {:?}",
            parsed.err()
        );
    }

    #[test]
    fn redock_svg_parses_and_nonempty() {
        assert!(!REDOCK.is_empty(), "redock svg empty");
        let opt = resvg::usvg::Options::default();
        let parsed = resvg::usvg::Tree::from_data(REDOCK, &opt);
        assert!(
            parsed.is_ok(),
            "redock svg failed to parse: {:?}",
            parsed.err()
        );
    }

    #[test]
    fn chevron_svgs_parse_and_nonempty() {
        for (label, bytes) in [("chevron-down", CHEVRON_DOWN), ("chevron-up", CHEVRON_UP)] {
            assert!(!bytes.is_empty(), "{label} svg empty");
            let opt = resvg::usvg::Options::default();
            let parsed = resvg::usvg::Tree::from_data(bytes, &opt);
            assert!(
                parsed.is_ok(),
                "{label} svg failed to parse: {:?}",
                parsed.err()
            );
        }
    }

    #[test]
    fn gear_svg_parses_and_nonempty() {
        assert!(!GEAR.is_empty(), "gear svg empty");
        let opt = resvg::usvg::Options::default();
        let parsed = resvg::usvg::Tree::from_data(GEAR, &opt);
        assert!(
            parsed.is_ok(),
            "gear svg failed to parse: {:?}",
            parsed.err()
        );
    }

    #[test]
    fn open_session_svg_parses_and_nonempty() {
        assert!(!OPEN_SESSION.is_empty(), "open-session svg empty");
        let opt = resvg::usvg::Options::default();
        let parsed = resvg::usvg::Tree::from_data(OPEN_SESSION, &opt);
        assert!(
            parsed.is_ok(),
            "open-session svg failed to parse: {:?}",
            parsed.err()
        );
    }

    #[test]
    fn live_share_svg_parses_and_differs_from_ssh_host() {
        assert!(!LIVE_SHARE.is_empty(), "live-share svg empty");
        assert_ne!(LIVE_SHARE, HOST, "Live Share must not reuse the SSH icon");
        let opt = resvg::usvg::Options::default();
        let parsed = resvg::usvg::Tree::from_data(LIVE_SHARE, &opt);
        assert!(
            parsed.is_ok(),
            "live-share svg failed to parse: {:?}",
            parsed.err()
        );
    }

    #[test]
    fn brand_logos_are_not_recoloured() {
        // Official brand logos keep their own colours; monochrome marks are
        // tintable. Locks the policy so a refactor can't silently recolour a
        // brand mark.
        assert!(is_brand_coloured(ToolKind::ClaudeCode));
        assert!(is_brand_coloured(ToolKind::OpenCode));
        assert!(!is_brand_coloured(ToolKind::Codex));
        assert!(!is_brand_coloured(ToolKind::Shell));
    }

    #[test]
    fn a_settings_icon_replaces_only_its_own_tool() {
        // Shell only: other tests may draw tool icons in parallel, and none
        // of them depends on the shell's artwork.
        assert!(tool_icon_override(ToolKind::Shell).is_none());
        set_tool_icon_override(ToolKind::Shell, IconArt::builtin("openai"));
        assert!(tool_icon_override(ToolKind::Shell).is_some_and(|art| art.is_tinted()));
        assert!(tool_icon_override(ToolKind::Codex).is_none());
        set_tool_icon_override(ToolKind::Shell, None);
        assert!(tool_icon_override(ToolKind::Shell).is_none());
    }
}
