//! Font assets bundled into the MuxDock executable.
//!
//! JetBrains Mono is the out-of-box terminal face. Symbols Nerd Font Mono is
//! deliberately separate: patching every text face with icons would duplicate
//! the same PUA glyphs across four much larger font files.

/// Bundled primary terminal family.
pub const PRIMARY_FAMILY: &str = "JetBrains Mono";

/// Bundled icon-only fallback family.
pub const SYMBOLS_FAMILY: &str = "Symbols Nerd Font Mono";

/// Style of a bundled terminal face.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BundledStyle {
    /// Regular weight and upright.
    Regular,
    /// Bold weight and upright.
    Bold,
    /// Regular weight and italic.
    Italic,
    /// Bold weight and italic.
    BoldItalic,
}

/// One immutable font asset compiled into the executable.
#[derive(Debug, Clone, Copy)]
pub struct BundledFont {
    /// Family name stored in the font's name table.
    pub family: &'static str,
    /// Stable extraction filename used by platform font APIs that require a file.
    pub filename: &'static str,
    /// Complete TTF bytes.
    pub bytes: &'static [u8],
}

/// Resolve a bundled family and style.
#[must_use]
pub fn find(family: &str, style: BundledStyle) -> Option<BundledFont> {
    if family.eq_ignore_ascii_case(PRIMARY_FAMILY) {
        let (filename, bytes) = match style {
            BundledStyle::Regular => (
                "JetBrainsMono-Regular.ttf",
                include_bytes!("../../../assets/fonts/JetBrainsMono-Regular.ttf").as_slice(),
            ),
            BundledStyle::Bold => (
                "JetBrainsMono-Bold.ttf",
                include_bytes!("../../../assets/fonts/JetBrainsMono-Bold.ttf").as_slice(),
            ),
            BundledStyle::Italic => (
                "JetBrainsMono-Italic.ttf",
                include_bytes!("../../../assets/fonts/JetBrainsMono-Italic.ttf").as_slice(),
            ),
            BundledStyle::BoldItalic => (
                "JetBrainsMono-BoldItalic.ttf",
                include_bytes!("../../../assets/fonts/JetBrainsMono-BoldItalic.ttf").as_slice(),
            ),
        };
        return Some(BundledFont {
            family: PRIMARY_FAMILY,
            filename,
            bytes,
        });
    }

    if family.eq_ignore_ascii_case(SYMBOLS_FAMILY) {
        return Some(BundledFont {
            family: SYMBOLS_FAMILY,
            filename: "SymbolsNerdFontMono-Regular.ttf",
            bytes: include_bytes!("../../../assets/fonts/SymbolsNerdFontMono-Regular.ttf"),
        });
    }

    None
}

/// Every distinct bundled font file, for registration with UI text renderers.
pub fn all() -> impl Iterator<Item = BundledFont> {
    [
        (PRIMARY_FAMILY, BundledStyle::Regular),
        (PRIMARY_FAMILY, BundledStyle::Bold),
        (PRIMARY_FAMILY, BundledStyle::Italic),
        (PRIMARY_FAMILY, BundledStyle::BoldItalic),
        (SYMBOLS_FAMILY, BundledStyle::Regular),
    ]
    .into_iter()
    .filter_map(|(family, style)| find(family, style))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn primary_has_all_four_real_styles() {
        for style in [
            BundledStyle::Regular,
            BundledStyle::Bold,
            BundledStyle::Italic,
            BundledStyle::BoldItalic,
        ] {
            let font = find(PRIMARY_FAMILY, style).unwrap();
            assert_eq!(font.family, PRIMARY_FAMILY);
            assert!(font.bytes.starts_with(&[0, 1, 0, 0]));
        }
    }

    #[test]
    fn symbols_face_is_available_for_any_requested_style() {
        let regular = find(SYMBOLS_FAMILY, BundledStyle::Regular).unwrap();
        let bold = find(SYMBOLS_FAMILY, BundledStyle::Bold).unwrap();
        assert_eq!(regular.filename, bold.filename);
        assert!(regular.bytes.starts_with(&[0, 1, 0, 0]));
    }

    #[test]
    fn all_contains_each_distinct_asset_once() {
        let assets: Vec<_> = all().collect();
        let names: std::collections::HashSet<_> = assets.iter().map(|font| font.filename).collect();
        assert_eq!(assets.len(), names.len());
    }
}
