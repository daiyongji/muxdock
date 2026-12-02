//! Internal icon vocabulary mapping each [`Icon`] to a conservative glyph
//! plus a text fallback.
//!
//! Glyphs are chosen for stable metrics across Windows and macOS bundled
//! fonts; the always-present 1–2 character fallback covers fonts that lack
//! the glyph. Because muxdock is a terminal tool, the text fallback is an
//! acceptable primary, not just a degraded mode — call sites pick which to
//! show, and button components reserve identical dimensions either way (see
//! spec §Fonts And Icons).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Sessions,
    Agent,
    Providers,
    Close,
    Search,
    Add,
    Refresh,
    Edit,
    ChevronRight,
    ChevronDown,
}

impl Icon {
    /// Conservative display glyph. ASCII-adjacent / basic-symbol codepoints
    /// only — nothing from emoji or known metric-drift ranges.
    #[must_use]
    pub fn glyph(self) -> &'static str {
        match self {
            Self::Sessions => "\u{2261}",  // ≡ IDENTICAL TO (stacked lines)
            Self::Agent => "\u{25CF}",     // ● BLACK CIRCLE (status pulse)
            Self::Providers => "\u{2217}", // ∗ ASTERISK OPERATOR (key/cloud stand-in)
            Self::Close => "\u{2715}",     // ✕ MULTIPLICATION X
            Self::Search => "\u{2315}",    // ⌕ TELEPHONE RECORDER (magnifier-like)
            Self::Add => "+",
            Self::Refresh => "\u{21BB}", // ↻ CLOCKWISE OPEN CIRCLE ARROW
            Self::Edit => "\u{270E}",    // ✎ LOWER RIGHT PENCIL
            Self::ChevronRight => "\u{203A}", // › SINGLE RIGHT ANGLE QUOTE
            Self::ChevronDown => "\u{2304}", // ⌄ DOWN ARROWHEAD
        }
    }

    /// Always-non-empty short text fallback for fonts that lack the glyph.
    #[must_use]
    pub fn fallback_label(self) -> &'static str {
        match self {
            Self::Sessions => "Se",
            Self::Agent => "Ag",
            Self::Providers => "Pr",
            Self::Close => "x",
            Self::Search => "Fn",
            Self::Add => "+",
            Self::Refresh => "R",
            Self::Edit => "Ed",
            Self::ChevronRight => ">",
            Self::ChevronDown => "v",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL: [Icon; 10] = [
        Icon::Sessions,
        Icon::Agent,
        Icon::Providers,
        Icon::Close,
        Icon::Search,
        Icon::Add,
        Icon::Refresh,
        Icon::Edit,
        Icon::ChevronRight,
        Icon::ChevronDown,
    ];

    #[test]
    fn every_icon_has_nonempty_glyph_and_fallback() {
        for icon in ALL {
            assert!(!icon.glyph().is_empty(), "{icon:?} glyph empty");
            assert!(!icon.fallback_label().is_empty(), "{icon:?} fallback empty");
        }
    }

    #[test]
    fn fallback_labels_are_short() {
        for icon in ALL {
            assert!(
                icon.fallback_label().chars().count() <= 2,
                "{icon:?} fallback too long"
            );
        }
    }

    #[test]
    fn glyphs_are_not_color_emoji_range() {
        // Reject anything in the common emoji planes (U+1F000+) and the
        // emoticon/symbol blocks that render with variable metrics.
        for icon in ALL {
            for ch in icon.glyph().chars() {
                let cp = ch as u32;
                assert!(
                    cp < 0x1F000,
                    "{icon:?} uses emoji-plane codepoint U+{cp:04X}"
                );
            }
        }
    }
}
