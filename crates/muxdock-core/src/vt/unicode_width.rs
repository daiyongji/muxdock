//! East Asian Width for the cell grid.
//!
//! Returns 2 for wide glyphs (CJK Unified Ideographs, Hangul, emoji),
//! 0 for zero-width combining marks (which don't advance the cursor),
//! and 1 for everything else. Tables follow `EastAsianWidth.txt` (UAX #11)
//! and are intentionally coarse — exhaustive per-version updates are
//! deferred to N7.

#[must_use]
pub const fn cell_width(cp: char) -> u8 {
    let cp = cp as u32;
    if is_zero_width(cp) {
        0
    } else if is_wide(cp) {
        2
    } else {
        1
    }
}

const fn is_zero_width(cp: u32) -> bool {
    matches!(
        cp,
        0x0300..=0x036F      // Combining Diacritical Marks
            | 0x200B..=0x200F    // ZWSP / joiners / LRM / RLM
            | 0xFE00..=0xFE0F    // Variation selectors
            | 0x2060             // Word joiner
            | 0xFEFF             // ZWNBSP / BOM
    )
}

const fn is_wide(cp: u32) -> bool {
    matches!(
        cp,
        // CJK Unified Ideographs (main block)
        0x4E00..=0x9FFF
            // Hangul syllables
            | 0xAC00..=0xD7A3
            // Fullwidth forms (FF01..FF60 are wide; FF61..FFDF are half-width)
            | 0xFF01..=0xFF60
            | 0xFFE0..=0xFFE6
            // CJK Symbols and Punctuation + Hiragana + Katakana + Bopomofo + more
            | 0x3000..=0x303E
            | 0x3041..=0x33FF
            // CJK Extension A
            | 0x3400..=0x4DBF
            // Yi syllables + ...
            | 0xA000..=0xA4CF
            // CJK Compatibility Ideographs
            | 0xF900..=0xFAFF
            // CJK Extensions B-H + more (SMP)
            | 0x20000..=0x3FFFD
            // Emoji core blocks
            | 0x1F300..=0x1F6FF    // Misc symbols / Transport
            | 0x1F900..=0x1F9FF    // Supplemental Symbols & Pictographs
            | 0x1FA70..=0x1FAFF    // Symbols and Pictographs Extended-A
            | 0x1F1E6..=0x1F1FF    // Regional indicators (flags)
            // Note: 0x2600..=0x26FF (Misc Symbols) and 0x2700..=0x27BF
            // (Dingbats) are NOT wide per UAX #11 / xterm / WezTerm /
            // Windows Terminal. The C++ v0 included them as "coarse wide"
            // but that breaks cursor tracking for TUIs like Claude Code
            // that use ❯ (U+276F, Dingbats) as a 1-cell-wide prompt
            // marker. Removed.
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_is_width_one() {
        assert_eq!(cell_width('a'), 1);
        assert_eq!(cell_width('Z'), 1);
        assert_eq!(cell_width('0'), 1);
        assert_eq!(cell_width(' '), 1);
    }

    #[test]
    fn cjk_unified_is_wide() {
        assert_eq!(cell_width('中'), 2);
        assert_eq!(cell_width('文'), 2);
        assert_eq!(cell_width('한'), 2);
    }

    #[test]
    fn emoji_is_wide() {
        assert_eq!(cell_width('🎉'), 2);
        assert_eq!(cell_width('🚀'), 2);
    }

    #[test]
    fn combining_marks_are_zero() {
        assert_eq!(cell_width('\u{0301}'), 0);
        assert_eq!(cell_width('\u{200B}'), 0);
        assert_eq!(cell_width('\u{FE0F}'), 0);
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn boundary_one_below_wide_is_narrow() {
        assert_eq!(cell_width(char::from_u32(0x4DFF).unwrap()), 1);
    }
}
