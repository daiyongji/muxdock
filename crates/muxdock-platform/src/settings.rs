//! File-backed unified settings store (N20). Loads `<config_dir>/muxdock/
//! config.toml` into a `muxdock_core::settings::Settings`, and writes one field
//! at a time via `toml_edit` (atomic `.tmp` → rename) so comments and sibling
//! keys survive. The existing per-setting startup loaders read the same file.

use std::collections::HashMap;
use std::path::PathBuf;

use muxdock_core::settings::{FieldId, FieldValue, LiveShareTransportPolicy, Settings, UiLanguage};
use toml_edit::{Array, DocumentMut, Item, value};

const FILE_NAME: &str = "config.toml";
const BUILTIN_THEME_NAMES: &[&str] = &[
    "slate",
    "paper",
    "dark_plus",
    "light_plus",
    "one_dark",
    "dracula",
    "nord",
    "solarized_dark",
    "solarized_light",
    "gruvbox_dark",
    "monokai",
];

pub struct FileSettings {
    /// `None` when `config_dir()` is unavailable — load returns defaults,
    /// writes are silent sinks.
    path: Option<PathBuf>,
}

impl FileSettings {
    #[must_use]
    pub fn new() -> Self {
        let path = super::paths::config_dir().map(|p| {
            let _ = std::fs::create_dir_all(&p);
            p.join(FILE_NAME)
        });
        Self { path }
    }

    /// Parse config.toml into a `Settings`, falling back to defaults per
    /// missing/invalid field. Reuses the existing loose-parse conventions.
    #[allow(clippy::too_many_lines)] // One ordered loader mirrors the unified Settings fields.
    #[must_use]
    pub fn load(&self) -> Settings {
        let mut s = Settings {
            font_family: crate::platform_ui_hints()
                .default_terminal_font_family
                .to_owned(),
            ..Settings::default()
        };
        let Some(path) = &self.path else { return s };
        let Ok(text) = std::fs::read_to_string(path) else {
            return s;
        };
        let Ok(doc) = text.parse::<DocumentMut>() else {
            return s;
        };

        let str_at = |path: &[&str]| -> Option<String> {
            walk(doc.as_item(), path)?.as_str().map(str::to_string)
        };
        let int_at = |path: &[&str]| -> Option<i64> { walk(doc.as_item(), path)?.as_integer() };
        let bool_at = |path: &[&str]| -> Option<bool> { walk(doc.as_item(), path)?.as_bool() };
        #[allow(clippy::cast_precision_loss)]
        let float_at = |path: &[&str]| -> Option<f64> {
            let item = walk(doc.as_item(), path)?;
            item.as_float()
                .or_else(|| item.as_integer().map(|n| n as f64))
        };

        if let Some(v) = str_at(&["theme"]) {
            s.theme = v;
        }
        if let Some(v) = str_at(&["ui", "language"]).and_then(|v| UiLanguage::from_config_str(&v)) {
            s.language = v;
        }
        if let Some(v) = float_at(&["ui", "zoom_level"]).filter(|v| v.is_finite()) {
            #[allow(clippy::cast_possible_truncation)]
            {
                s.zoom_level = v.clamp(-8.0, 8.0) as f32;
            }
        }
        if let Some(v) = bool_at(&["ui", "confirm_on_close"]) {
            s.confirm_on_close = v;
        }
        if let Some(v) = bool_at(&["update", "automatic"]) {
            s.automatic_updates = v;
        }
        if let Some(v) = str_at(&["font", "family"]) {
            s.font_family = v;
        }
        // `size` preferred, legacy `size_pt` accepted.
        if let Some(v) = float_at(&["font", "size"]).or_else(|| float_at(&["font", "size_pt"])) {
            #[allow(clippy::cast_possible_truncation)]
            {
                s.font_size = v as f32;
            }
        }
        if let Some(arr) = walk(doc.as_item(), &["font", "fallback"]).and_then(Item::as_array) {
            s.font_fallback = arr
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect();
        }
        s.font_bold_family = str_at(&["font", "bold_family"]);
        s.font_italic_family = str_at(&["font", "italic_family"]);
        if let Some(v) = int_at(&["terminal", "scrollback_rows"]) {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            {
                s.scrollback_rows = (v.max(0) as usize).clamp(1, 50_000);
            }
        }
        if let Some(v) = bool_at(&["ui", "keep_agent_pane_on_exit"]) {
            s.keep_agent_pane_on_exit = v;
        }
        if let Some(v) = bool_at(&["claude", "fullscreen"]) {
            s.claude_fullscreen = v;
        }
        if let Some(v) = bool_at(&["codex", "fullscreen"]) {
            s.codex_fullscreen = v;
        }
        if let Some(v) = bool_at(&["codex", "auto_retry_capacity"]) {
            s.codex_capacity_retry = v;
        }
        if let Some(v) = str_at(&["live_share", "broker_url"]) {
            s.live_share_broker_url = Some(v);
        }
        if let Some(v) = bool_at(&["live_share", "allow_insecure_loopback"]) {
            s.live_share_transport_policy = LiveShareTransportPolicy::from(v);
        }
        if let Some(v) = int_at(&["ui", "remote_status_secs"]) {
            #[allow(clippy::cast_sign_loss)]
            {
                s.remote_status_secs = (v.max(0) as u64).clamp(2, 120);
            }
        }
        if let Some(v) = int_at(&["remote", "probe_timeout_secs"]) {
            #[allow(clippy::cast_sign_loss)]
            {
                s.remote_probe_timeout_secs = (v.max(0) as u64).clamp(5, 120);
            }
        }
        if let Some(v) = int_at(&["shutdown", "timeout_ms"]) {
            #[allow(clippy::cast_sign_loss)]
            {
                s.shutdown_timeout_ms = v.max(0) as u64;
            }
        }
        s.present_mode = str_at(&["ui", "present_mode"]);
        for tool in muxdock_core::tool::ToolKind::ALL {
            let id = FieldId::session_icon(tool);
            if let Some(v) = str_at(field_toml_path(id)) {
                let _ = muxdock_core::settings::set_field(&mut s, id, FieldValue::Str(v));
            }
        }
        s
    }

    /// Discover selectable theme names: built-ins + `<config_dir>/themes/*.toml`.
    #[must_use]
    pub fn available_themes(&self) -> Vec<String> {
        let mut names: Vec<String> = BUILTIN_THEME_NAMES
            .iter()
            .map(ToString::to_string)
            .collect();
        let Some(dir) = super::paths::config_dir().map(|p| p.join("themes")) else {
            return names;
        };
        let Ok(rd) = std::fs::read_dir(dir) else {
            return names;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            if p.extension().and_then(|e| e.to_str()) == Some("toml")
                && let Some(stem) = p.file_stem().and_then(|s| s.to_str())
                && !names.iter().any(|n| n == stem)
            {
                names.push(stem.to_string());
            }
        }
        names
    }

    /// Set exactly the one config path for `field` to `v` and atomically save.
    /// `OptStr(None)` removes the key. Comments/siblings are preserved.
    pub fn write_field(&self, field: FieldId, v: &FieldValue) -> std::io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let toml_path = field_toml_path(field);
        let existing = std::fs::read_to_string(path).unwrap_or_default();
        let mut doc = existing.parse::<DocumentMut>().unwrap_or_default();
        apply_value(&mut doc, toml_path, v);
        let body = doc.to_string();
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, body.as_bytes())?;
        std::fs::rename(&tmp, path)
    }

    /// Load user shortcut overrides from `[shortcuts]`. Missing keys inherit
    /// their built-in bindings; an explicitly empty value disables an action.
    #[must_use]
    pub fn load_shortcuts(&self) -> HashMap<String, String> {
        let Some(path) = &self.path else {
            return HashMap::new();
        };
        let Ok(text) = std::fs::read_to_string(path) else {
            return HashMap::new();
        };
        let Ok(doc) = text.parse::<DocumentMut>() else {
            return HashMap::new();
        };
        walk(doc.as_item(), &["shortcuts"])
            .and_then(Item::as_table)
            .map_or_default(|table| {
                table
                    .iter()
                    .filter_map(|(id, item)| {
                        item.as_str()
                            .map(|value| (id.to_string(), value.to_string()))
                    })
                    .collect()
            })
    }

    /// Persist one shortcut override. `Some("")` disables it; `None` removes
    /// the override and restores the built-in default.
    pub fn write_shortcut(&self, id: &str, value: Option<&str>) -> std::io::Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        let existing = std::fs::read_to_string(path).unwrap_or_default();
        let mut doc = existing.parse::<DocumentMut>().unwrap_or_default();
        let toml_path = ["shortcuts", id];
        if let Some(value) = value {
            apply_value(&mut doc, &toml_path, &FieldValue::Str(value.to_string()));
        } else {
            remove_path(&mut doc, &toml_path);
        }
        let body = doc.to_string();
        let tmp = path.with_extension("toml.tmp");
        std::fs::write(&tmp, body.as_bytes())?;
        std::fs::rename(&tmp, path)
    }
}

impl Default for FileSettings {
    fn default() -> Self {
        Self::new()
    }
}

/// Look up `field`'s dotted config path from the core catalog (single source
/// of truth shared with the UI).
fn field_toml_path(field: FieldId) -> &'static [&'static str] {
    muxdock_core::settings::catalog::all_fields()
        .into_iter()
        .find(|f| f.id == field)
        .map_or(&[], |f| f.toml_path)
}

/// Walk a dotted path of tables to the leaf item (read side).
fn walk<'a>(mut item: &'a Item, path: &[&str]) -> Option<&'a Item> {
    for key in path {
        item = item.get(key)?;
    }
    Some(item)
}

/// Set or remove the leaf at `path`, creating intermediate tables as needed.
fn apply_value(doc: &mut DocumentMut, path: &[&str], v: &FieldValue) {
    if path.is_empty() {
        return;
    }
    // Removal case for OptStr(None).
    if matches!(v, FieldValue::OptStr(None)) {
        remove_path(doc, path);
        return;
    }
    let Some((leaf_key, parent_path)) = path.split_last() else {
        return;
    };

    // Navigate (or create) each intermediate table.
    let mut tbl: &mut toml_edit::Table = doc.as_table_mut();
    for key in parent_path {
        let entry = tbl
            .entry(key)
            .or_insert_with(|| Item::Table(toml_edit::Table::new()));
        // If it exists but isn't a table, replace it with a fresh table.
        if !entry.is_table() {
            *entry = Item::Table(toml_edit::Table::new());
        }
        let Some(next) = entry.as_table_mut() else {
            return;
        };
        tbl = next;
    }
    tbl[leaf_key] = to_item(v);
}

fn remove_path(doc: &mut DocumentMut, path: &[&str]) {
    let Some((leaf_key, parent_path)) = path.split_last() else {
        return;
    };
    let mut tbl: &mut toml_edit::Table = doc.as_table_mut();
    for key in parent_path {
        let entry = match tbl.get_mut(key) {
            Some(e) if e.is_table() => e,
            _ => return,
        };
        let Some(next) = entry.as_table_mut() else {
            return;
        };
        tbl = next;
    }
    tbl.remove(leaf_key);
}

fn to_item(v: &FieldValue) -> Item {
    match v {
        FieldValue::Bool(b) => value(*b),
        FieldValue::Int(n) => value(*n),
        FieldValue::Float(x) => value(*x),
        FieldValue::Str(s) | FieldValue::OptStr(Some(s)) => value(s.clone()),
        FieldValue::OptStr(None) => Item::None,
        FieldValue::StrList(list) => {
            let mut arr = Array::new();
            for s in list {
                arr.push(s.clone());
            }
            value(arr)
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use muxdock_core::settings::{FieldId, UiLanguage};

    fn isolated(tag: &str) -> FileSettings {
        let tmp =
            std::env::temp_dir().join(format!("muxdock-settings-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        FileSettings {
            path: Some(tmp.join("config.toml")),
        }
    }

    #[test]
    fn load_missing_file_and_fields_use_defaults() {
        let store = isolated("missing");
        let expected = Settings {
            font_family: crate::platform_ui_hints()
                .default_terminal_font_family
                .to_owned(),
            ..Settings::default()
        };
        assert_eq!(store.load(), expected);
        for text in [
            "",
            "[ui]\nzoom_level = 0\n",
            "[live_share]\nallow_insecure_loopback = false\n",
        ] {
            std::fs::write(store.path.as_ref().unwrap(), text).unwrap();
            assert_eq!(store.load(), expected);
        }
    }

    #[test]
    fn built_in_themes_cover_light_dark_and_popular_palettes() {
        assert_eq!(
            BUILTIN_THEME_NAMES,
            &[
                "slate",
                "paper",
                "dark_plus",
                "light_plus",
                "one_dark",
                "dracula",
                "nord",
                "solarized_dark",
                "solarized_light",
                "gruvbox_dark",
                "monokai",
            ]
        );
    }

    #[test]
    fn write_then_load_roundtrips() {
        let s = isolated("rt");
        s.write_field(FieldId::ZoomLevel, &FieldValue::Float(1.5))
            .unwrap();
        s.write_field(FieldId::ConfirmOnClose, &FieldValue::Bool(true))
            .unwrap();
        s.write_field(FieldId::AutomaticUpdates, &FieldValue::Bool(false))
            .unwrap();
        s.write_field(FieldId::ScrollbackRows, &FieldValue::Int(5000))
            .unwrap();
        s.write_field(FieldId::ClaudeFullscreen, &FieldValue::Bool(true))
            .unwrap();
        s.write_field(FieldId::CodexFullscreen, &FieldValue::Bool(true))
            .unwrap();
        s.write_field(FieldId::CodexCapacityRetry, &FieldValue::Bool(false))
            .unwrap();
        s.write_field(FieldId::Theme, &FieldValue::Str("one_dark".into()))
            .unwrap();
        s.write_field(FieldId::Language, &FieldValue::Str("zh-CN".into()))
            .unwrap();
        s.write_field(
            FieldId::LiveShareBrokerUrl,
            &FieldValue::OptStr(Some("wss://broker.example.com/ws".into())),
        )
        .unwrap();
        s.write_field(
            FieldId::LiveShareAllowInsecureLoopback,
            &FieldValue::Bool(true),
        )
        .unwrap();
        let got = s.load();
        assert!((got.zoom_level - 1.5).abs() < f32::EPSILON);
        assert!(got.confirm_on_close);
        assert!(!got.automatic_updates);
        assert_eq!(got.scrollback_rows, 5000);
        assert!(got.claude_fullscreen);
        assert!(got.codex_fullscreen);
        assert!(!got.codex_capacity_retry);
        assert_eq!(got.theme, "one_dark");
        assert_eq!(got.language, UiLanguage::SimplifiedChinese);
        assert_eq!(
            got.live_share_broker_url.as_deref(),
            Some("wss://broker.example.com/ws")
        );
        assert!(got.live_share_transport_policy.allows_insecure_loopback());
    }

    #[test]
    fn load_accepts_legacy_integer_and_new_half_level_zoom() {
        let legacy = isolated("zoom-int");
        std::fs::write(legacy.path.as_ref().unwrap(), "[ui]\nzoom_level = 2\n").unwrap();
        assert!((legacy.load().zoom_level - 2.0).abs() < f32::EPSILON);

        let half = isolated("zoom-half");
        std::fs::write(half.path.as_ref().unwrap(), "[ui]\nzoom_level = 1.5\n").unwrap();
        assert!((half.load().zoom_level - 1.5).abs() < f32::EPSILON);
    }

    #[test]
    fn latest_status_bar_zoom_write_is_restored_on_restart() {
        let first_process = isolated("zoom-restart");
        let path = first_process.path.clone();
        first_process
            .write_field(FieldId::ZoomLevel, &FieldValue::Float(1.0))
            .unwrap();
        first_process
            .write_field(FieldId::ZoomLevel, &FieldValue::Float(2.5))
            .unwrap();
        drop(first_process);

        let restarted_process = FileSettings { path };
        assert!((restarted_process.load().zoom_level - 2.5).abs() < f32::EPSILON);
    }

    #[test]
    fn write_preserves_comments_and_siblings() {
        let s = isolated("preserve");
        let path = s.path.as_ref().unwrap();
        std::fs::write(
            path,
            "# my config\n[font]\nfamily = \"Cascadia Code\" # nice\nsize = 13\n",
        )
        .unwrap();
        s.write_field(FieldId::ZoomLevel, &FieldValue::Float(2.0))
            .unwrap();
        let text = std::fs::read_to_string(path).unwrap();
        assert!(text.contains("# my config"), "top comment lost");
        assert!(text.contains("# nice"), "inline comment lost");
        assert!(text.contains("Cascadia Code"), "sibling key lost");
        assert!(text.contains("zoom_level = 2.0"));
        // and the font family still loads as written
        assert_eq!(s.load().font_family, "Cascadia Code");
    }

    #[test]
    fn write_opt_str_none_clears_key() {
        let s = isolated("clear");
        s.write_field(
            FieldId::PresentMode,
            &FieldValue::OptStr(Some("vsync".into())),
        )
        .unwrap();
        assert_eq!(s.load().present_mode.as_deref(), Some("vsync"));
        s.write_field(FieldId::PresentMode, &FieldValue::OptStr(None))
            .unwrap();
        assert_eq!(s.load().present_mode, None);
    }

    #[test]
    fn session_icons_live_under_ui_icons() {
        let s = isolated("icons");
        s.write_field(
            FieldId::CodexIcon,
            &FieldValue::OptStr(Some("openai".into())),
        )
        .unwrap();
        s.write_field(
            FieldId::ClaudeCodeIcon,
            &FieldValue::OptStr(Some(r"C:\icons\claude.png".into())),
        )
        .unwrap();
        let text = std::fs::read_to_string(s.path.as_ref().unwrap()).unwrap();
        assert!(text.contains("[ui.icons]"), "{text}");
        assert!(text.contains("codex = \"openai\""), "{text}");
        let loaded = s.load();
        assert_eq!(loaded.codex_icon.as_deref(), Some("openai"));
        assert_eq!(
            loaded.claude_code_icon.as_deref(),
            Some(r"C:\icons\claude.png")
        );
        assert_eq!(loaded.opencode_icon, None);
        s.write_field(FieldId::CodexIcon, &FieldValue::OptStr(None))
            .unwrap();
        assert_eq!(s.load().codex_icon, None);
        std::fs::write(s.path.as_ref().unwrap(), "[ui.icons]\nshell = \"  \"\n").unwrap();
        assert_eq!(s.load().shell_icon, None);
    }

    #[test]
    fn write_str_list_roundtrips() {
        let s = isolated("list");
        s.write_field(
            FieldId::FontFallback,
            &FieldValue::StrList(vec!["A".into(), "B".into()]),
        )
        .unwrap();
        assert_eq!(
            s.load().font_fallback,
            vec!["A".to_string(), "B".to_string()]
        );
    }

    #[test]
    fn shortcut_overrides_roundtrip_disable_and_reset() {
        let s = isolated("shortcuts");
        s.write_shortcut("open_settings", Some("Alt+F12")).unwrap();
        s.write_shortcut("focus_left", Some("")).unwrap();
        let loaded = s.load_shortcuts();
        assert_eq!(
            loaded.get("open_settings").map(String::as_str),
            Some("Alt+F12")
        );
        assert_eq!(loaded.get("focus_left").map(String::as_str), Some(""));

        s.write_shortcut("open_settings", None).unwrap();
        let loaded = s.load_shortcuts();
        assert!(!loaded.contains_key("open_settings"));
        assert_eq!(loaded.get("focus_left").map(String::as_str), Some(""));
    }

    #[test]
    fn shortcut_write_preserves_other_config_and_comments() {
        let s = isolated("shortcut-preserve");
        let path = s.path.as_ref().unwrap();
        std::fs::write(path, "# keep me\ntheme = \"one_dark\"\n").unwrap();
        s.write_shortcut("new_tab", Some("Alt+T")).unwrap();
        let text = std::fs::read_to_string(path).unwrap();
        assert!(text.contains("# keep me"));
        assert!(text.contains("theme = \"one_dark\""));
        assert!(text.contains("new_tab = \"Alt+T\""));
    }
}
