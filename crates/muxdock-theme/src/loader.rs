use crate::tokens::{Color, HexColor, ThemeAppearance, ThemeTokens};
use serde::Deserialize;
use std::path::{Path, PathBuf};

#[derive(Debug, Deserialize, Default)]
struct PartialAnsi {
    black: Option<HexColor>,
    red: Option<HexColor>,
    green: Option<HexColor>,
    yellow: Option<HexColor>,
    blue: Option<HexColor>,
    magenta: Option<HexColor>,
    cyan: Option<HexColor>,
    white: Option<HexColor>,
    bright_black: Option<HexColor>,
    bright_red: Option<HexColor>,
    bright_green: Option<HexColor>,
    bright_yellow: Option<HexColor>,
    bright_blue: Option<HexColor>,
    bright_magenta: Option<HexColor>,
    bright_cyan: Option<HexColor>,
    bright_white: Option<HexColor>,
}

#[derive(Debug, Deserialize, Default)]
struct PartialTheme {
    bg_base: Option<HexColor>,
    bg_surface: Option<HexColor>,
    bg_elevated: Option<HexColor>,
    bg_overlay: Option<HexColor>,
    bg_input: Option<HexColor>,
    text_primary: Option<HexColor>,
    text_secondary: Option<HexColor>,
    text_muted: Option<HexColor>,
    text_disabled: Option<HexColor>,
    accent: Option<HexColor>,
    accent_hover: Option<HexColor>,
    accent_muted: Option<HexColor>,
    success: Option<HexColor>,
    warning: Option<HexColor>,
    error: Option<HexColor>,
    info: Option<HexColor>,
    border: Option<HexColor>,
    border_subtle: Option<HexColor>,
    border_focus: Option<HexColor>,
    window_border: Option<HexColor>,
    hover: Option<HexColor>,
    pressed: Option<HexColor>,
    selection: Option<HexColor>,
    #[serde(default)]
    ansi: PartialAnsi,
}

#[derive(Debug, Deserialize)]
struct ThemeFile {
    appearance: Option<ThemeAppearance>,
    #[serde(default)]
    colors: PartialTheme,
}

fn merge_color(base: Color, over: Option<HexColor>) -> Color {
    over.map_or(base, |h| h.0)
}

fn themes_dir() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("muxdock").join("themes"))
}

/// Load a user theme by name, merging over `base`. Returns `base` unchanged
/// if the file doesn't exist or fails to parse.
#[must_use]
pub fn load_user_theme(base: ThemeTokens, name: &str) -> ThemeTokens {
    let Some(dir) = themes_dir() else {
        return base;
    };
    load_user_theme_from_dir(base, name, &dir)
}

/// Load only a named theme from the supplied directory. There is no implicit
/// user-directory fallback. Names identify one file, never a filesystem path.
#[must_use]
pub fn load_user_theme_from_dir(base: ThemeTokens, name: &str, directory: &Path) -> ThemeTokens {
    load_theme_with(base, name, directory, |path| {
        if !std::fs::metadata(path).ok()?.is_file() {
            return None;
        }
        std::fs::read_to_string(path).ok()
    })
}

fn load_theme_with(
    base: ThemeTokens,
    name: &str,
    directory: &Path,
    read: impl FnOnce(&Path) -> Option<String>,
) -> ThemeTokens {
    if !valid_theme_name(name) {
        return base;
    }
    let path = directory.join(format!("{name}.toml"));
    let Some(content) = read(&path) else {
        return base;
    };
    let Ok(file) = toml::from_str::<ThemeFile>(&content) else {
        return base;
    };
    apply_theme_file(base, file)
}

fn valid_theme_name(name: &str) -> bool {
    if name.trim().is_empty()
        || matches!(name, "." | "..")
        || name.chars().any(|ch| {
            matches!(
                ch,
                '/' | '\\' | ':' | '\0' | '<' | '>' | '"' | '|' | '?' | '*'
            )
        })
    {
        return false;
    }
    // Windows device names can select a device instead of the requested file,
    // even with an extension. Reject the same names on every supported host.
    let stem = name.split('.').next().unwrap_or_default();
    ![
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
        "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ]
    .iter()
    .any(|reserved| stem.eq_ignore_ascii_case(reserved))
}

fn apply_theme_file(mut base: ThemeTokens, file: ThemeFile) -> ThemeTokens {
    if let Some(appearance) = file.appearance {
        base.appearance = appearance;
    }
    apply_partial(base, file.colors)
}

fn apply_partial(mut t: ThemeTokens, p: PartialTheme) -> ThemeTokens {
    t.bg_base = merge_color(t.bg_base, p.bg_base);
    t.bg_surface = merge_color(t.bg_surface, p.bg_surface);
    t.bg_elevated = merge_color(t.bg_elevated, p.bg_elevated);
    t.bg_overlay = merge_color(t.bg_overlay, p.bg_overlay);
    t.bg_input = merge_color(t.bg_input, p.bg_input);
    t.text_primary = merge_color(t.text_primary, p.text_primary);
    t.text_secondary = merge_color(t.text_secondary, p.text_secondary);
    t.text_muted = merge_color(t.text_muted, p.text_muted);
    t.text_disabled = merge_color(t.text_disabled, p.text_disabled);
    t.accent = merge_color(t.accent, p.accent);
    t.accent_hover = merge_color(t.accent_hover, p.accent_hover);
    t.accent_muted = merge_color(t.accent_muted, p.accent_muted);
    t.success = merge_color(t.success, p.success);
    t.warning = merge_color(t.warning, p.warning);
    t.error = merge_color(t.error, p.error);
    t.info = merge_color(t.info, p.info);
    t.border = merge_color(t.border, p.border);
    t.border_subtle = merge_color(t.border_subtle, p.border_subtle);
    t.border_focus = merge_color(t.border_focus, p.border_focus);
    t.window_border = merge_color(t.window_border, p.window_border);
    t.hover = merge_color(t.hover, p.hover);
    t.pressed = merge_color(t.pressed, p.pressed);
    t.selection = merge_color(t.selection, p.selection);
    t.ansi.black = merge_color(t.ansi.black, p.ansi.black);
    t.ansi.red = merge_color(t.ansi.red, p.ansi.red);
    t.ansi.green = merge_color(t.ansi.green, p.ansi.green);
    t.ansi.yellow = merge_color(t.ansi.yellow, p.ansi.yellow);
    t.ansi.blue = merge_color(t.ansi.blue, p.ansi.blue);
    t.ansi.magenta = merge_color(t.ansi.magenta, p.ansi.magenta);
    t.ansi.cyan = merge_color(t.ansi.cyan, p.ansi.cyan);
    t.ansi.white = merge_color(t.ansi.white, p.ansi.white);
    t.ansi.bright_black = merge_color(t.ansi.bright_black, p.ansi.bright_black);
    t.ansi.bright_red = merge_color(t.ansi.bright_red, p.ansi.bright_red);
    t.ansi.bright_green = merge_color(t.ansi.bright_green, p.ansi.bright_green);
    t.ansi.bright_yellow = merge_color(t.ansi.bright_yellow, p.ansi.bright_yellow);
    t.ansi.bright_blue = merge_color(t.ansi.bright_blue, p.ansi.bright_blue);
    t.ansi.bright_magenta = merge_color(t.ansi.bright_magenta, p.ansi.bright_magenta);
    t.ansi.bright_cyan = merge_color(t.ansi.bright_cyan, p.ansi.bright_cyan);
    t.ansi.bright_white = merge_color(t.ansi.bright_white, p.ansi.bright_white);
    t
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]
    use super::*;
    use crate::one_dark;

    #[test]
    fn partial_override_changes_only_specified_fields() {
        let base = one_dark();
        let toml_str = "
[colors]
accent = \"#ff0000\"
";
        let file: ThemeFile = toml::from_str(toml_str).expect("valid toml");
        let result = apply_partial(base, file.colors);
        assert!((result.accent.r - 1.0).abs() < 0.01);
        assert!((result.accent.g - 0.0).abs() < 0.01);
        assert!((result.bg_base.r - 0.157).abs() < 0.01);
    }

    #[test]
    fn empty_toml_returns_base_unchanged() {
        let base = one_dark();
        let base_accent_r = base.accent.r;
        let toml_str = "[colors]\n";
        let file: ThemeFile = toml::from_str(toml_str).expect("valid toml");
        let result = apply_partial(base, file.colors);
        assert!((result.accent.r - base_accent_r).abs() < 0.001);
    }

    #[test]
    fn appearance_is_explicit_theme_metadata() {
        let file: ThemeFile = toml::from_str("appearance = \"light\"\n").expect("valid toml");
        let result = apply_theme_file(one_dark(), file);
        assert_eq!(result.appearance, ThemeAppearance::Light);
    }
}

#[cfg(test)]
mod scoped_tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn isolated_theme_named_file_uses_explicit_directory_without_default_lookup() {
        let directory = Path::new("fixture-only-config").join("themes");
        let calls = Cell::new(0);
        for name in ["one_dark", "custom.dark", "夜色", "My Theme", " My Theme "] {
            let base = crate::one_dark();
            let theme = load_theme_with(base, name, &directory, |path| {
                assert_eq!(path, directory.join(format!("{name}.toml")));
                calls.set(calls.get() + 1);
                Some("appearance='light'\n[colors]\naccent='#ff0000'\n".into())
            });
            assert_eq!(theme.appearance, ThemeAppearance::Light);
            assert!((theme.accent.r - 1.0).abs() < f32::EPSILON);
        }
        assert_eq!(calls.get(), 5);
    }

    #[test]
    fn isolated_theme_invalid_path_or_device_name_never_calls_reader() {
        for name in [
            "",
            ".",
            "..",
            "../outside",
            r"..\outside",
            "/absolute",
            r"D:\absolute",
            r"\\server\share",
            "a/b",
            r"a\b",
            "file:stream",
            "bad\0name",
            "NUL",
            "con",
            "COM1",
            "AUX.theme",
        ] {
            let base = crate::one_dark();
            let calls = Cell::new(0);
            let result =
                load_theme_with(base.clone(), name, Path::new("fixture-only-themes"), |_| {
                    calls.set(calls.get() + 1);
                    None
                });
            assert_eq!(calls.get(), 0, "{name:?} must not call the reader");
            assert_eq!(result, base, "{name:?}");
        }
    }

    #[test]
    fn isolated_theme_missing_or_malformed_content_preserves_builtin() {
        let base = crate::one_dark();
        let directory = Path::new("fixture-only-themes");
        assert_eq!(
            load_theme_with(base.clone(), "one_dark", directory, |_| None),
            base
        );
        assert_eq!(
            load_theme_with(base.clone(), "one_dark", directory, |_| Some(
                "not valid toml".into()
            )),
            base
        );
    }
}
