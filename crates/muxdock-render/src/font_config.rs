//! Font configuration: TOML parsing + defaults for the terminal font stack.

use serde::Deserialize;

/// Pixels per point at a DPI scale of 1.0 (96 px per inch, 72 pt per inch).
/// Terminal glyphs are rasterized at `size_pt × PX_PER_POINT × dpi_scale`.
pub const PX_PER_POINT: f32 = 96.0 / 72.0;

/// Terminal font configuration loaded from the `[font]` section of `config.toml`.
#[derive(Debug, Clone, PartialEq)]
pub struct FontConfig {
    pub family: String,
    pub size_pt: f32,
    pub fallback: Vec<String>,
    pub bold_family: Option<String>,
    pub italic_family: Option<String>,
}

/// Serde helper — all fields optional so missing keys fall back to defaults.
#[derive(Deserialize)]
struct FontSection {
    family: Option<String>,
    size: Option<f32>,
    size_pt: Option<f32>,
    fallback: Option<Vec<String>>,
    bold_family: Option<String>,
    italic_family: Option<String>,
}

/// Top-level TOML wrapper so we can target `[font]` specifically.
#[derive(Deserialize)]
struct ConfigFile {
    font: Option<FontSection>,
}

impl Default for FontConfig {
    fn default() -> Self {
        Self {
            family: crate::bundled_font::PRIMARY_FAMILY.to_owned(),
            size_pt: 14.0,
            // The icon-only bundled face covers Nerd Font PUA codepoints
            // without duplicating them into every primary style.
            // "Microsoft YaHei" covers CJK; "Segoe UI Symbol" covers the
            // monochrome symbol ranges TUIs lean on — Misc Symbols (U+26xx:
            // ⛁⛀ draughts grid, ⛶), Dingbats (U+276F ❯ prompt marker), Misc
            // Technical (U+23xx: ⏵⎿) — which JetBrains Mono lacks; "Segoe UI Emoji"
            // is the last-resort color-emoji face. Symbol precedes Emoji so
            // these glyphs render monochrome, not as color emoji.
            fallback: vec![
                crate::bundled_font::SYMBOLS_FAMILY.to_owned(),
                "Microsoft YaHei".to_owned(),
                "Segoe UI Symbol".to_owned(),
                "Segoe UI Emoji".to_owned(),
            ],
            bold_family: None,
            italic_family: None,
        }
    }
}

impl FontConfig {
    /// Whether the primary family uses the legacy Japanese yen-sign drawing
    /// for ASCII U+005C. Terminal paths must keep a visible backslash even
    /// though the underlying character is unchanged.
    #[must_use]
    pub fn needs_ascii_backslash_override(&self) -> bool {
        self.family.trim().eq_ignore_ascii_case("MS Gothic")
    }

    /// Parse a `[font]` section from TOML text, merging with defaults.
    ///
    /// Returns defaults if the input is invalid TOML or the `[font]` section
    /// is missing.
    #[must_use]
    pub fn load_from_str(toml_text: &str) -> Self {
        Self::load_from_str_with_defaults(toml_text, Self::default())
    }

    /// Parse a `[font]` section using caller-provided defaults.
    ///
    /// The application supplies its platform default family here while this
    /// render crate remains platform-neutral. Explicit TOML values always win.
    #[must_use]
    pub fn load_from_str_with_defaults(toml_text: &str, defaults: Self) -> Self {
        let Ok(config_file) = toml::from_str::<ConfigFile>(toml_text) else {
            return defaults;
        };

        let Some(section) = config_file.font else {
            return defaults;
        };

        Self {
            family: section.family.unwrap_or(defaults.family),
            size_pt: section.size.or(section.size_pt).unwrap_or(defaults.size_pt),
            fallback: section.fallback.unwrap_or(defaults.fallback),
            bold_family: section.bold_family,
            italic_family: section.italic_family,
        }
    }

    /// Convert point size to pixels given a DPI scale factor.
    #[must_use]
    pub fn size_px(&self, dpi_scale: f32) -> f32 {
        self.size_pt * PX_PER_POINT * dpi_scale
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_has_bundled_jetbrains_mono_and_symbols() {
        let cfg = FontConfig::default();
        assert_eq!(cfg.family, "JetBrains Mono");
        assert!((cfg.size_pt - 14.0).abs() < f32::EPSILON);
        assert_eq!(
            cfg.fallback,
            vec![
                "Symbols Nerd Font Mono",
                "Microsoft YaHei",
                "Segoe UI Symbol",
                "Segoe UI Emoji"
            ]
        );
        assert_eq!(cfg.bold_family, None);
        assert_eq!(cfg.italic_family, None);
    }

    #[test]
    fn parse_full_section() {
        let toml_text = r#"
[font]
family = "JetBrains Mono"
 size = 16.0
fallback = ["Noto Sans CJK", "Segoe UI Symbol"]
bold_family = "JetBrains Mono Bold"
italic_family = "JetBrains Mono Italic"
"#;
        let cfg = FontConfig::load_from_str(toml_text);
        assert_eq!(cfg.family, "JetBrains Mono");
        assert!((cfg.size_pt - 16.0).abs() < f32::EPSILON);
        assert_eq!(cfg.fallback, vec!["Noto Sans CJK", "Segoe UI Symbol"]);
        assert_eq!(cfg.bold_family.as_deref(), Some("JetBrains Mono Bold"));
        assert_eq!(cfg.italic_family.as_deref(), Some("JetBrains Mono Italic"));
    }

    #[test]
    fn parse_legacy_size_pt_still_works() {
        let toml_text = r"
[font]
size_pt = 18.0
";
        let cfg = FontConfig::load_from_str(toml_text);
        assert!((cfg.size_pt - 18.0).abs() < f32::EPSILON);
    }

    #[test]
    fn parse_size_precedes_legacy_size_pt() {
        let toml_text = r"
[font]
size = 17.0
size_pt = 18.0
";
        let cfg = FontConfig::load_from_str(toml_text);
        assert!((cfg.size_pt - 17.0).abs() < f32::EPSILON);
    }

    #[test]
    fn parse_empty_returns_defaults() {
        let cfg = FontConfig::load_from_str("");
        assert_eq!(cfg, FontConfig::default());
    }

    #[test]
    fn caller_default_family_applies_only_when_family_is_absent() {
        let defaults = FontConfig {
            family: "Consolas".to_owned(),
            ..FontConfig::default()
        };

        let absent =
            FontConfig::load_from_str_with_defaults("[font]\nsize = 15.0", defaults.clone());
        assert_eq!(absent.family, "Consolas");
        assert!((absent.size_pt - 15.0).abs() < f32::EPSILON);

        let explicit =
            FontConfig::load_from_str_with_defaults("[font]\nfamily = \"Iosevka\"", defaults);
        assert_eq!(explicit.family, "Iosevka");
    }

    #[test]
    fn parse_invalid_toml_returns_defaults() {
        let cfg = FontConfig::load_from_str("{{{{not valid toml at all!!!}}}}");
        assert_eq!(cfg, FontConfig::default());
    }

    #[test]
    fn size_px_applies_dpi() {
        let cfg = FontConfig::default();
        let px = cfg.size_px(1.5);
        assert!((px - 28.0).abs() < 0.01);
    }

    #[test]
    fn ms_gothic_needs_an_ascii_backslash_override() {
        let mut cfg = FontConfig {
            family: " ms gothic ".to_owned(),
            ..FontConfig::default()
        };
        assert!(cfg.needs_ascii_backslash_override());

        cfg.family = "Consolas".to_owned();
        assert!(!cfg.needs_ascii_backslash_override());
    }
}
