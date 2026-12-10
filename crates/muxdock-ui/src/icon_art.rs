//! Icon artwork the user can give an Agent's sessions in place of the tool's
//! own mark (ADR-0294): built-in brand marks and image files.
//!
//! Every mark renders through iced's SVG pipeline. A raster file (PNG, JPEG,
//! GIF, WebP) is wrapped in a one-element SVG whose `<image>` carries it as a
//! `data:` URI, so no image pipeline is needed. A mark drawn in
//! `currentColor` takes the caller's tint, like the monochrome tool icons;
//! any other mark keeps its own colours.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::OnceLock;

use iced::widget::svg;
use iced::{Color, Element, Length};

/// The largest icon file MuxDock reads.
pub const MAX_ICON_FILE_BYTES: usize = 1024 * 1024;

/// File extensions the icon picker offers.
pub const ICON_FILE_EXTENSIONS: &[&str] = &["svg", "png", "jpg", "jpeg", "gif", "webp"];

/// A built-in mark: its config id, its name, and its SVG.
#[derive(Debug, Clone, Copy)]
pub struct BuiltinIcon {
    pub id: &'static str,
    pub label: &'static str,
    svg: &'static [u8],
}

/// The built-in marks, in picker order. Unmodified lobe-icons artwork (MIT);
/// see `assets/icons/ATTRIBUTION.md`.
pub const BUILTIN_ICONS: &[BuiltinIcon] = &[
    BuiltinIcon {
        id: "claude",
        label: "Claude",
        svg: include_bytes!("../../../assets/icons/brands/claude.svg"),
    },
    BuiltinIcon {
        id: "anthropic",
        label: "Anthropic",
        svg: include_bytes!("../../../assets/icons/brands/anthropic.svg"),
    },
    BuiltinIcon {
        id: "openai",
        label: "OpenAI",
        svg: include_bytes!("../../../assets/icons/brands/openai.svg"),
    },
    BuiltinIcon {
        id: "gemini",
        label: "Gemini",
        svg: include_bytes!("../../../assets/icons/brands/gemini.svg"),
    },
    BuiltinIcon {
        id: "deepseek",
        label: "DeepSeek",
        svg: include_bytes!("../../../assets/icons/brands/deepseek.svg"),
    },
    BuiltinIcon {
        id: "kimi",
        label: "Kimi",
        svg: include_bytes!("../../../assets/icons/brands/kimi.svg"),
    },
    BuiltinIcon {
        id: "zhipu",
        label: "Zhipu GLM",
        svg: include_bytes!("../../../assets/icons/brands/zhipu.svg"),
    },
    BuiltinIcon {
        id: "zai",
        label: "Z.ai",
        svg: include_bytes!("../../../assets/icons/brands/zai.svg"),
    },
    BuiltinIcon {
        id: "qwen",
        label: "Qwen",
        svg: include_bytes!("../../../assets/icons/brands/qwen.svg"),
    },
    BuiltinIcon {
        id: "minimax",
        label: "MiniMax",
        svg: include_bytes!("../../../assets/icons/brands/minimax.svg"),
    },
    BuiltinIcon {
        id: "doubao",
        label: "Doubao",
        svg: include_bytes!("../../../assets/icons/brands/doubao.svg"),
    },
    BuiltinIcon {
        id: "volcengine",
        label: "Volcengine",
        svg: include_bytes!("../../../assets/icons/brands/volcengine.svg"),
    },
    BuiltinIcon {
        id: "siliconflow",
        label: "SiliconFlow",
        svg: include_bytes!("../../../assets/icons/brands/siliconflow.svg"),
    },
    BuiltinIcon {
        id: "openrouter",
        label: "OpenRouter",
        svg: include_bytes!("../../../assets/icons/brands/openrouter.svg"),
    },
    BuiltinIcon {
        id: "github-copilot",
        label: "GitHub Copilot",
        svg: include_bytes!("../../../assets/icons/brands/github-copilot.svg"),
    },
    BuiltinIcon {
        id: "bedrock",
        label: "Amazon Bedrock",
        svg: include_bytes!("../../../assets/icons/brands/bedrock.svg"),
    },
    BuiltinIcon {
        id: "vertex-ai",
        label: "Vertex AI",
        svg: include_bytes!("../../../assets/icons/brands/vertex-ai.svg"),
    },
    BuiltinIcon {
        id: "xai",
        label: "xAI",
        svg: include_bytes!("../../../assets/icons/brands/xai.svg"),
    },
    BuiltinIcon {
        id: "mistral",
        label: "Mistral",
        svg: include_bytes!("../../../assets/icons/brands/mistral.svg"),
    },
    BuiltinIcon {
        id: "ollama",
        label: "Ollama",
        svg: include_bytes!("../../../assets/icons/brands/ollama.svg"),
    },
    BuiltinIcon {
        id: "stepfun",
        label: "StepFun",
        svg: include_bytes!("../../../assets/icons/brands/stepfun.svg"),
    },
    BuiltinIcon {
        id: "hunyuan",
        label: "Hunyuan",
        svg: include_bytes!("../../../assets/icons/brands/hunyuan.svg"),
    },
];

/// An icon ready to draw. Cloning shares the parsed handle, so iced
/// rasterises each mark once per size.
#[derive(Clone, Debug)]
pub struct IconArt {
    handle: svg::Handle,
    tinted: bool,
}

impl IconArt {
    /// The built-in mark with this id.
    #[must_use]
    pub fn builtin(id: &str) -> Option<Self> {
        static ART: OnceLock<HashMap<&'static str, IconArt>> = OnceLock::new();
        ART.get_or_init(|| {
            BUILTIN_ICONS
                .iter()
                .map(|icon| (icon.id, Self::from_svg(Cow::Borrowed(icon.svg))))
                .collect()
        })
        .get(id)
        .cloned()
    }

    /// Artwork from an image file's bytes, typed by its extension. `None`
    /// when the extension is not an image type MuxDock draws, the file is
    /// larger than [`MAX_ICON_FILE_BYTES`], or its content is not that type.
    #[must_use]
    pub fn from_image_file(bytes: &[u8], extension: &str) -> Option<Self> {
        if bytes.len() > MAX_ICON_FILE_BYTES {
            return None;
        }
        let extension = extension.to_ascii_lowercase();
        if extension == "svg" {
            return looks_like_svg(bytes).then(|| Self::from_svg(Cow::Owned(bytes.to_vec())));
        }
        let mime = raster_mime(&extension)?;
        if !raster_magic_matches(mime, bytes) {
            return None;
        }
        Some(Self {
            handle: svg::Handle::from_memory(raster_wrapper_svg(mime, bytes).into_bytes()),
            tinted: false,
        })
    }

    fn from_svg(bytes: Cow<'static, [u8]>) -> Self {
        let tinted = contains(&bytes, b"currentColor");
        Self {
            handle: svg::Handle::from_memory(bytes),
            tinted,
        }
    }

    /// Whether the mark is drawn in `currentColor` and so takes a tint.
    #[must_use]
    pub fn is_tinted(&self) -> bool {
        self.tinted
    }

    /// A square `size`×`size` icon. `tint` colours a `currentColor` mark;
    /// a coloured mark keeps its own colours.
    #[must_use]
    pub fn view<'a, Message: 'a>(&self, tint: Option<Color>, size: f32) -> Element<'a, Message> {
        let color = tint.filter(|_| self.tinted);
        svg(self.handle.clone())
            .width(Length::Fixed(size))
            .height(Length::Fixed(size))
            .style(move |_theme, _status| svg::Style { color })
            .into()
    }
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

/// A cheap check that `bytes` is SVG. The caller that reads a user's file
/// parses it in full first (the app's resvg), so a broken file is refused
/// rather than drawn as an empty square.
fn looks_like_svg(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(4096)];
    contains(head, b"<svg")
}

fn raster_mime(extension: &str) -> Option<&'static str> {
    Some(match extension {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        _ => return None,
    })
}

fn raster_magic_matches(mime: &str, bytes: &[u8]) -> bool {
    match mime {
        "image/png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "image/jpeg" => bytes.starts_with(&[0xFF, 0xD8, 0xFF]),
        "image/gif" => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
        "image/webp" => bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP",
        _ => false,
    }
}

/// A square SVG whose one `<image>` shows the raster centred and uncropped.
fn raster_wrapper_svg(mime: &str, bytes: &[u8]) -> String {
    format!(
        concat!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" xmlns:xlink="http://www.w3.org/1999/xlink" "#,
            r#"width="64" height="64" viewBox="0 0 64 64">"#,
            r#"<image width="64" height="64" preserveAspectRatio="xMidYMid meet" "#,
            r#"xlink:href="data:{};base64,{}"/></svg>"#
        ),
        mime,
        base64(bytes)
    )
}

fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for (i, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            if i <= chunk.len() {
                out.push(char::from(ALPHABET[((n >> shift) & 0x3F) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 1×1 transparent PNG.
    const PNG_1X1: &[u8] = &[
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];

    #[test]
    fn every_builtin_mark_parses_and_ids_are_unique() {
        let mut ids = std::collections::HashSet::new();
        for icon in BUILTIN_ICONS {
            assert!(ids.insert(icon.id), "duplicate id {}", icon.id);
            assert!(
                IconArt::builtin(icon.id).is_some(),
                "{} has no artwork",
                icon.id
            );
            let parsed = resvg::usvg::Tree::from_data(icon.svg, &resvg::usvg::Options::default());
            assert!(
                parsed.is_ok(),
                "{} failed to parse: {:?}",
                icon.id,
                parsed.err()
            );
        }
        assert!(IconArt::builtin("no-such-mark").is_none());
    }

    #[test]
    fn monochrome_marks_tint_and_coloured_marks_keep_their_colours() {
        let tinted = |id| IconArt::builtin(id).is_some_and(|art| art.is_tinted());
        assert!(tinted("openai"));
        assert!(tinted("kimi"));
        assert!(!tinted("deepseek"));
        assert!(!tinted("claude"));
    }

    #[test]
    fn a_png_file_becomes_an_svg_image_that_parses() {
        let art = IconArt::from_image_file(PNG_1X1, "PNG");
        assert!(art.is_some_and(|art| !art.is_tinted()));
        let wrapped = raster_wrapper_svg("image/png", PNG_1X1);
        let tree =
            resvg::usvg::Tree::from_data(wrapped.as_bytes(), &resvg::usvg::Options::default());
        assert!(tree.is_ok_and(|tree| tree.root().has_children()));
    }

    #[test]
    fn files_that_are_not_what_their_extension_says_are_refused() {
        assert!(IconArt::from_image_file(b"not an image", "png").is_none());
        assert!(IconArt::from_image_file(PNG_1X1, "jpg").is_none());
        assert!(IconArt::from_image_file(b"plain text", "svg").is_none());
        assert!(IconArt::from_image_file(PNG_1X1, "bmp").is_none());
        let huge = vec![0u8; MAX_ICON_FILE_BYTES + 1];
        assert!(IconArt::from_image_file(&huge, "png").is_none());
    }

    #[test]
    fn an_svg_file_drawn_in_current_color_takes_the_tint() {
        let mono = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 4 4"><rect width="4" height="4" fill="currentColor"/></svg>"#;
        let coloured = br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 4 4"><rect width="4" height="4" fill="#ff0000"/></svg>"##;
        assert!(IconArt::from_image_file(mono, "svg").is_some_and(|a| a.is_tinted()));
        assert!(IconArt::from_image_file(coloured, "svg").is_some_and(|a| !a.is_tinted()));
    }

    #[test]
    fn base64_matches_the_standard_alphabet_and_padding() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }
}
