use serde::Deserialize;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    #[must_use]
    pub const fn rgb(r: f32, g: f32, b: f32) -> Self {
        Self { r, g, b, a: 1.0 }
    }

    #[must_use]
    pub const fn rgba(r: f32, g: f32, b: f32, a: f32) -> Self {
        Self { r, g, b, a }
    }

    /// Blend display-space channels while retaining the surface's opacity.
    #[must_use]
    pub fn mix(self, other: Self, amount: f32) -> Self {
        let amount = amount.clamp(0.0, 1.0);
        Self {
            r: (other.r - self.r).mul_add(amount, self.r),
            g: (other.g - self.g).mul_add(amount, self.g),
            b: (other.b - self.b).mul_add(amount, self.b),
            a: self.a,
        }
    }

    /// WCAG relative-luminance contrast for opaque interface colours.
    #[must_use]
    pub fn contrast_ratio(self, other: Self) -> f32 {
        let luminance = |color: Self| {
            let linear = |channel: f32| {
                let channel = channel.clamp(0.0, 1.0);
                if channel <= 0.04045 {
                    channel / 12.92
                } else {
                    ((channel + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126_f32.mul_add(
                linear(color.r),
                0.7152_f32.mul_add(linear(color.g), 0.0722 * linear(color.b)),
            )
        };
        let left = luminance(self);
        let right = luminance(other);
        (left.max(right) + 0.05) / (left.min(right) + 0.05)
    }

    /// Pick a readable label colour for a solid accent surface.
    #[must_use]
    pub fn readable_text(self) -> Self {
        let dark = Self::rgb(0.0, 0.0, 0.0);
        let light = Self::rgb(1.0, 1.0, 1.0);
        if self.contrast_ratio(dark) >= self.contrast_ratio(light) {
            dark
        } else {
            light
        }
    }

    /// Convert normalized theme channels into the 8-bit RGB form used by
    /// terminal colour-query replies. Theme files are expected to stay in
    /// range, but clamp here so a malformed custom value cannot wrap during
    /// the float-to-integer conversion.
    #[must_use]
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub fn to_rgb8(self) -> [u8; 3] {
        let channel = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
        [channel(self.r), channel(self.g), channel(self.b)]
    }

    #[must_use]
    #[allow(clippy::many_single_char_names)]
    pub fn from_hex(hex: &str) -> Option<Self> {
        let stripped = hex.strip_prefix('#')?;
        let (red, green, blue, alpha) = match stripped.len() {
            6 => {
                let red = u8::from_str_radix(&stripped[0..2], 16).ok()?;
                let green = u8::from_str_radix(&stripped[2..4], 16).ok()?;
                let blue = u8::from_str_radix(&stripped[4..6], 16).ok()?;
                (red, green, blue, 255u8)
            }
            8 => {
                let red = u8::from_str_radix(&stripped[0..2], 16).ok()?;
                let green = u8::from_str_radix(&stripped[2..4], 16).ok()?;
                let blue = u8::from_str_radix(&stripped[4..6], 16).ok()?;
                let alpha = u8::from_str_radix(&stripped[6..8], 16).ok()?;
                (red, green, blue, alpha)
            }
            _ => return None,
        };
        Some(Self {
            r: f32::from(red) / 255.0,
            g: f32::from(green) / 255.0,
            b: f32::from(blue) / 255.0,
            a: f32::from(alpha) / 255.0,
        })
    }
}

/// Serde-friendly color wrapper that deserializes from "#RRGGBB" or "#RRGGBBAA".
#[derive(Debug, Clone, Deserialize)]
#[serde(try_from = "String")]
pub struct HexColor(pub Color);

impl TryFrom<String> for HexColor {
    type Error = String;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        Color::from_hex(&s)
            .map(HexColor)
            .ok_or_else(|| format!("invalid hex color: {s}"))
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct AnsiPalette {
    pub black: Color,
    pub red: Color,
    pub green: Color,
    pub yellow: Color,
    pub blue: Color,
    pub magenta: Color,
    pub cyan: Color,
    pub white: Color,
    pub bright_black: Color,
    pub bright_red: Color,
    pub bright_green: Color,
    pub bright_yellow: Color,
    pub bright_blue: Color,
    pub bright_magenta: Color,
    pub bright_cyan: Color,
    pub bright_white: Color,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeAppearance {
    Light,
    Dark,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ThemeTokens {
    // Metadata
    pub appearance: ThemeAppearance,

    // Backgrounds
    pub bg_base: Color,
    pub bg_surface: Color,
    pub bg_elevated: Color,
    pub bg_overlay: Color,
    pub bg_input: Color,

    // Text
    pub text_primary: Color,
    pub text_secondary: Color,
    pub text_muted: Color,
    pub text_disabled: Color,

    // Accent
    pub accent: Color,
    pub accent_hover: Color,
    pub accent_muted: Color,

    // Semantic
    pub success: Color,
    pub warning: Color,
    pub error: Color,
    pub info: Color,

    // Borders
    pub border: Color,
    pub border_subtle: Color,
    pub border_focus: Color,
    /// Outer window frame. Internal workbench separators use `border_subtle`
    /// so Light themes can retain a visible desktop boundary without painting
    /// every panel edge with the same high-contrast colour.
    pub window_border: Color,

    // Interactive
    pub hover: Color,
    pub pressed: Color,
    pub selection: Color,
    pub selection_fg: Color,

    // Find / search highlights
    pub find_match_bg: Color,
    pub find_current_bg: Color,

    // Terminal
    pub ansi: AnsiPalette,
}

impl ThemeTokens {
    /// Same-family input surface derived from the actual terminal colours.
    /// Terminal cells, explicit SGR colours and colour-query replies are intact.
    #[must_use]
    pub fn terminal_input_surface(&self) -> Color {
        self.bg_base.mix(self.text_primary, 0.07)
    }

    #[must_use]
    pub fn terminal_input_border(&self) -> Color {
        self.bg_base.mix(self.text_primary, 0.22)
    }
}
