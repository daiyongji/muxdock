//! The icon each Agent's sessions show (ADR-0294): resolving the Settings
//! value (`[ui.icons]` in `config.toml`) to artwork, and copying a chosen
//! image file into the configuration folder.

use std::path::{Path, PathBuf};

use muxdock_core::settings::Settings;
use muxdock_core::tool::ToolKind;
use muxdock_platform::paths::config_dir;
use muxdock_ui::{ICON_FILE_EXTENSIONS, IconArt, MAX_ICON_FILE_BYTES};

/// Where chosen image files are copied, under the configuration folder.
const ICON_DIR: &str = "icons";

/// The refusal shown for a file MuxDock cannot draw.
pub const UNSUPPORTED_ICON_FILE: &str = "Choose an SVG, PNG, JPEG, GIF or WebP image up to 1 MB.";

/// Draw every tool's icon as `settings` chooses from now on.
pub fn apply_all(settings: &Settings) {
    for tool in ToolKind::ALL {
        apply(tool, settings.session_icon(tool));
    }
}

/// Draw `tool`'s icon as `value` chooses: a built-in mark id, an image file
/// path, or `None` for the tool's own mark. A file that cannot be read any
/// more falls back to the tool's own mark.
pub fn apply(tool: ToolKind, value: Option<&str>) {
    muxdock_ui::set_tool_icon_override(tool, value.and_then(|value| resolve(tool, value)));
}

fn resolve(tool: ToolKind, value: &str) -> Option<IconArt> {
    if let Some(art) = IconArt::builtin(value) {
        return Some(art);
    }
    match read_icon_file(Path::new(value)) {
        Ok(art) => Some(art),
        Err(error) => {
            eprintln!(
                "[muxdock] {} icon {value} not drawn: {error}",
                tool.display_name()
            );
            None
        }
    }
}

fn read_icon_file(path: &Path) -> Result<IconArt, String> {
    let size = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if size > MAX_ICON_FILE_BYTES as u64 {
        return Err(UNSUPPORTED_ICON_FILE.to_owned());
    }
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    icon_art_from_bytes(&bytes, &icon_file_extension(path))
}

/// Artwork from a file's bytes. An SVG is parsed in full first, so a file
/// iced could not draw is refused instead of showing as an empty square.
fn icon_art_from_bytes(bytes: &[u8], extension: &str) -> Result<IconArt, String> {
    if extension == "svg"
        && resvg::usvg::Tree::from_data(bytes, &resvg::usvg::Options::default()).is_err()
    {
        return Err(UNSUPPORTED_ICON_FILE.to_owned());
    }
    IconArt::from_image_file(bytes, extension).ok_or_else(|| UNSUPPORTED_ICON_FILE.to_owned())
}

fn icon_file_extension(path: &Path) -> String {
    path.extension()
        .map_or_default(|ext| ext.to_string_lossy().to_ascii_lowercase())
}

/// Check a chosen image file and copy it into `<config>/icons/`, so the icon
/// survives the original being moved or deleted. The copy is named
/// `<original name>-<content hash>`: readable in Settings, and a different
/// image with the same name gets its own file. Returns the copy's path.
pub fn import_icon_file(source: &Path) -> Result<PathBuf, String> {
    let extension = icon_file_extension(source);
    if !ICON_FILE_EXTENSIONS.contains(&extension.as_str()) {
        return Err(UNSUPPORTED_ICON_FILE.to_owned());
    }
    let size = std::fs::metadata(source).map_err(|e| e.to_string())?.len();
    if size > MAX_ICON_FILE_BYTES as u64 {
        return Err(UNSUPPORTED_ICON_FILE.to_owned());
    }
    let bytes = std::fs::read(source).map_err(|e| e.to_string())?;
    icon_art_from_bytes(&bytes, &extension)?;
    let dir = config_dir()
        .ok_or_else(|| "no configuration folder".to_owned())?
        .join(ICON_DIR);
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let target = dir.join(imported_icon_file_name(source, &bytes, &extension));
    if !target.exists() {
        let partial = target.with_extension(format!("{extension}.part"));
        std::fs::write(&partial, &bytes).map_err(|e| e.to_string())?;
        std::fs::rename(&partial, &target).map_err(|e| e.to_string())?;
    }
    // An isolated or canonicalised configuration folder is a `\\?\` path; the
    // plain form names the same file and reads better in `config.toml`.
    Ok(muxdock_platform::package_appdata::plain_path(&target))
}

fn imported_icon_file_name(source: &Path, bytes: &[u8], extension: &str) -> String {
    let stem: String = source
        .file_stem()
        .map_or_default(|stem| stem.to_string_lossy())
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(40)
        .collect();
    let stem = if stem.is_empty() {
        "icon"
    } else {
        stem.as_str()
    };
    format!("{stem}-{:08x}.{extension}", fnv1a64(bytes) >> 32)
}

/// FNV-1a: a stable content hash for imported icon file names.
fn fnv1a64(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imported_icon_names_keep_the_original_name_and_a_content_hash() {
        assert_eq!(fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a64(b"a"), 0xaf63_dc4c_8601_ec8c);
        let name =
            |path: &str, bytes: &[u8]| imported_icon_file_name(Path::new(path), bytes, "png");
        assert_eq!(name("C:/icons/relay.png", b"a"), "relay-af63dc4c.png");
        assert_eq!(
            name("/home/carol/my logo.v2.png", b"a"),
            "my_logo_v2-af63dc4c.png"
        );
        assert_eq!(name("", b"a"), "icon-af63dc4c.png");
        assert_ne!(name("relay.png", b"one"), name("relay.png", b"two"));
    }

    #[test]
    fn a_broken_svg_is_refused_and_a_valid_one_accepted() {
        assert_eq!(
            icon_art_from_bytes(b"<svg broken", "svg").err(),
            Some(UNSUPPORTED_ICON_FILE.to_owned())
        );
        let valid = br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 4 4"><rect width="4" height="4" fill="currentColor"/></svg>"#;
        assert!(icon_art_from_bytes(valid, "svg").is_ok_and(|art| art.is_tinted()));
    }

    #[test]
    fn a_builtin_id_resolves_without_touching_the_disk() {
        assert!(resolve(ToolKind::Codex, "openai").is_some());
    }

    #[test]
    fn an_unreadable_icon_file_falls_back_to_the_tool_mark() {
        let missing =
            std::env::temp_dir().join(format!("muxdock-missing-icon-{}.png", std::process::id()));
        assert!(resolve(ToolKind::Codex, &missing.to_string_lossy()).is_none());
    }

    #[test]
    fn files_muxdock_cannot_draw_are_refused_before_copying() {
        let dir = std::env::temp_dir().join(format!("muxdock-icon-import-{}", std::process::id()));
        std::fs::create_dir_all(&dir).ok();
        let text = dir.join("notes.txt");
        std::fs::write(&text, b"hello").ok();
        assert_eq!(
            import_icon_file(&text),
            Err(UNSUPPORTED_ICON_FILE.to_owned())
        );
        let fake = dir.join("fake.png");
        std::fs::write(&fake, b"not a png").ok();
        assert_eq!(
            import_icon_file(&fake),
            Err(UNSUPPORTED_ICON_FILE.to_owned())
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
