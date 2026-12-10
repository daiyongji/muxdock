//! The canonical settings value + typed field access.
//!
//! Defaults match the values the existing startup loaders fall back to
//! (`muxdock::config`, `muxdock::ui_config`), so an absent `config.toml` yields
//! identical behavior.

use serde::{Deserialize, Serialize};

use crate::tool::ToolKind;

pub const ZOOM_MIN: f32 = -8.0;
pub const ZOOM_MAX: f32 = 8.0;
pub const SCROLLBACK_MIN: usize = 1;
pub const SCROLLBACK_MAX: usize = 50_000;
pub const DEFAULT_SCROLLBACK_ROWS: usize = SCROLLBACK_MAX;
pub const REMOTE_STATUS_SECS_MIN: u64 = 2;
pub const REMOTE_STATUS_SECS_MAX: u64 = 120;
pub const PROBE_TIMEOUT_SECS_MIN: u64 = 5;
pub const PROBE_TIMEOUT_SECS_MAX: u64 = 120;
pub const FONT_SIZE_MIN: f32 = 4.0;
pub const FONT_SIZE_MAX: f32 = 96.0;
pub const SHUTDOWN_TIMEOUT_MS_MAX: u64 = 60_000;

/// Application chrome language. Terminal and agent-process output are never
/// translated; this setting only controls MuxDock-owned UI copy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum UiLanguage {
    #[default]
    #[serde(rename = "en")]
    English,
    #[serde(rename = "zh-CN")]
    SimplifiedChinese,
}

impl UiLanguage {
    pub const ALL: [Self; 2] = [Self::English, Self::SimplifiedChinese];

    #[must_use]
    pub const fn as_config_str(self) -> &'static str {
        match self {
            Self::English => "en",
            Self::SimplifiedChinese => "zh-CN",
        }
    }

    #[must_use]
    pub fn from_config_str(value: &str) -> Option<Self> {
        match value.trim() {
            "en" | "en-US" | "english" => Some(Self::English),
            "zh-CN" | "zh_CN" | "zh-Hans" | "chinese" => Some(Self::SimplifiedChinese),
            _ => None,
        }
    }
}

/// Valid `[ui] present_mode` strings (wgpu surface present modes).
pub const PRESENT_MODES: [&str; 6] = [
    "vsync",
    "no_vsync",
    "immediate",
    "fifo",
    "fifo_relaxed",
    "mailbox",
];

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LiveShareTransportPolicy {
    #[default]
    SecureOnly,
    AllowInsecureLoopback,
}

impl LiveShareTransportPolicy {
    #[must_use]
    pub const fn allows_insecure_loopback(self) -> bool {
        matches!(self, Self::AllowInsecureLoopback)
    }
}

impl From<bool> for LiveShareTransportPolicy {
    fn from(allow_insecure_loopback: bool) -> Self {
        if allow_insecure_loopback {
            Self::AllowInsecureLoopback
        } else {
            Self::SecureOnly
        }
    }
}

/// Canonical, in-memory settings value. Mirrors the user-tunable subset of
/// `config.toml`. Built by `FileSettings::load`; written back field-by-field.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[allow(clippy::struct_excessive_bools)] // Canonical flat mirror of independent TOML toggles.
pub struct Settings {
    pub language: UiLanguage,
    pub theme: String,
    pub zoom_level: f32,
    pub confirm_on_close: bool,
    /// Check for and prepare signed application updates in the background.
    /// Installation always remains an explicit user action.
    pub automatic_updates: bool,
    pub font_family: String,
    pub font_size: f32,
    pub font_fallback: Vec<String>,
    pub font_bold_family: Option<String>,
    pub font_italic_family: Option<String>,
    pub scrollback_rows: usize,
    pub keep_agent_pane_on_exit: bool,
    pub claude_fullscreen: bool,
    pub codex_fullscreen: bool,
    /// Automatically retry Codex's temporary model-capacity screen.
    pub codex_capacity_retry: bool,
    pub live_share_broker_url: Option<String>,
    pub live_share_transport_policy: LiveShareTransportPolicy,
    pub remote_status_secs: u64,
    pub remote_probe_timeout_secs: u64,
    pub shutdown_timeout_ms: u64,
    pub present_mode: Option<String>,
    /// The icon each Agent's sessions show on tabs and Agent Dock cards in
    /// place of the tool's own mark (ADR-0294): a built-in mark id or an
    /// image file path. `None` keeps the tool's mark.
    pub claude_code_icon: Option<String>,
    pub codex_icon: Option<String>,
    pub opencode_icon: Option<String>,
    pub shell_icon: Option<String>,
}

impl Settings {
    /// The icon chosen for `tool`'s sessions, if any (ADR-0294).
    #[must_use]
    pub fn session_icon(&self, tool: ToolKind) -> Option<&str> {
        match tool {
            ToolKind::ClaudeCode => self.claude_code_icon.as_deref(),
            ToolKind::Codex => self.codex_icon.as_deref(),
            ToolKind::OpenCode => self.opencode_icon.as_deref(),
            ToolKind::Shell => self.shell_icon.as_deref(),
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            language: UiLanguage::English,
            theme: "dark_plus".to_string(),
            zoom_level: 0.0,
            confirm_on_close: false,
            automatic_updates: true,
            font_family: "JetBrains Mono".to_string(),
            font_size: 14.0,
            font_fallback: vec![
                "Symbols Nerd Font Mono".to_string(),
                "Microsoft YaHei".to_string(),
                "Segoe UI Symbol".to_string(),
                "Segoe UI Emoji".to_string(),
            ],
            font_bold_family: None,
            font_italic_family: None,
            scrollback_rows: DEFAULT_SCROLLBACK_ROWS,
            keep_agent_pane_on_exit: true,
            claude_fullscreen: false,
            codex_fullscreen: false,
            codex_capacity_retry: true,
            live_share_broker_url: Some("wss://share.muxdock.com/ws".to_string()),
            live_share_transport_policy: LiveShareTransportPolicy::SecureOnly,
            remote_status_secs: 4,
            remote_probe_timeout_secs: 20,
            shutdown_timeout_ms: 2_000,
            present_mode: None,
            claude_code_icon: None,
            codex_icon: None,
            opencode_icon: None,
            shell_icon: None,
        }
    }
}

/// Stable identifier for one scalar field.
///
/// Drives messages, write-back path routing (via the catalog), and the
/// restart-dirty set. List-editor sections (Providers, Presets) and static
/// sections (Shortcuts, About) are NOT `FieldId`s.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FieldId {
    Language,
    Theme,
    ZoomLevel,
    ConfirmOnClose,
    AutomaticUpdates,
    FontFamily,
    FontSize,
    FontFallback,
    FontBoldFamily,
    FontItalicFamily,
    ScrollbackRows,
    KeepAgentPaneOnExit,
    ClaudeFullscreen,
    CodexFullscreen,
    CodexCapacityRetry,
    LiveShareBrokerUrl,
    LiveShareAllowInsecureLoopback,
    RemoteStatusSecs,
    RemoteProbeTimeoutSecs,
    ShutdownTimeoutMs,
    PresentMode,
    ClaudeCodeIcon,
    CodexIcon,
    OpenCodeIcon,
    ShellIcon,
}

impl FieldId {
    /// Every scalar field, for completeness tests and catalog coverage.
    pub const ALL: [Self; 25] = [
        Self::Language,
        Self::Theme,
        Self::ZoomLevel,
        Self::ConfirmOnClose,
        Self::AutomaticUpdates,
        Self::FontFamily,
        Self::FontSize,
        Self::FontFallback,
        Self::FontBoldFamily,
        Self::FontItalicFamily,
        Self::ScrollbackRows,
        Self::KeepAgentPaneOnExit,
        Self::ClaudeFullscreen,
        Self::CodexFullscreen,
        Self::CodexCapacityRetry,
        Self::LiveShareBrokerUrl,
        Self::LiveShareAllowInsecureLoopback,
        Self::RemoteStatusSecs,
        Self::RemoteProbeTimeoutSecs,
        Self::ShutdownTimeoutMs,
        Self::PresentMode,
        Self::ClaudeCodeIcon,
        Self::CodexIcon,
        Self::OpenCodeIcon,
        Self::ShellIcon,
    ];

    /// The field holding `tool`'s session icon (ADR-0294).
    #[must_use]
    pub const fn session_icon(tool: ToolKind) -> Self {
        match tool {
            ToolKind::ClaudeCode => Self::ClaudeCodeIcon,
            ToolKind::Codex => Self::CodexIcon,
            ToolKind::OpenCode => Self::OpenCodeIcon,
            ToolKind::Shell => Self::ShellIcon,
        }
    }

    /// The tool whose session icon this field holds, if it is one.
    #[must_use]
    pub const fn session_icon_tool(self) -> Option<ToolKind> {
        Some(match self {
            Self::ClaudeCodeIcon => ToolKind::ClaudeCode,
            Self::CodexIcon => ToolKind::Codex,
            Self::OpenCodeIcon => ToolKind::OpenCode,
            Self::ShellIcon => ToolKind::Shell,
            _ => return None,
        })
    }
}

/// A typed field value passed between the UI, validation, and write-back.
///
/// `OptStr(None)` clears a key (e.g. an unset bold font, `present_mode` = auto).
#[derive(Debug, Clone, PartialEq)]
pub enum FieldValue {
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    OptStr(Option<String>),
    StrList(Vec<String>),
}

/// Error type for [`set_field`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SettingsError {
    TypeMismatch(FieldId),
    InvalidValue(FieldId),
}

/// Read the current value of a field as a [`FieldValue`].
#[must_use]
pub fn field_value(s: &Settings, id: FieldId) -> FieldValue {
    match id {
        FieldId::Language => FieldValue::Str(s.language.as_config_str().to_string()),
        FieldId::Theme => FieldValue::Str(s.theme.clone()),
        FieldId::ZoomLevel => FieldValue::Float(f64::from(s.zoom_level)),
        FieldId::ConfirmOnClose => FieldValue::Bool(s.confirm_on_close),
        FieldId::AutomaticUpdates => FieldValue::Bool(s.automatic_updates),
        FieldId::FontFamily => FieldValue::Str(s.font_family.clone()),
        FieldId::FontSize => FieldValue::Float(f64::from(s.font_size)),
        FieldId::FontFallback => FieldValue::StrList(s.font_fallback.clone()),
        FieldId::FontBoldFamily => FieldValue::OptStr(s.font_bold_family.clone()),
        FieldId::FontItalicFamily => FieldValue::OptStr(s.font_italic_family.clone()),
        #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
        FieldId::ScrollbackRows => FieldValue::Int(s.scrollback_rows as i64),
        FieldId::KeepAgentPaneOnExit => FieldValue::Bool(s.keep_agent_pane_on_exit),
        FieldId::ClaudeFullscreen => FieldValue::Bool(s.claude_fullscreen),
        FieldId::CodexFullscreen => FieldValue::Bool(s.codex_fullscreen),
        FieldId::CodexCapacityRetry => FieldValue::Bool(s.codex_capacity_retry),
        FieldId::LiveShareBrokerUrl => FieldValue::OptStr(s.live_share_broker_url.clone()),
        FieldId::LiveShareAllowInsecureLoopback => {
            FieldValue::Bool(s.live_share_transport_policy.allows_insecure_loopback())
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
        FieldId::RemoteStatusSecs => FieldValue::Int(s.remote_status_secs as i64),
        #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
        FieldId::RemoteProbeTimeoutSecs => FieldValue::Int(s.remote_probe_timeout_secs as i64),
        #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
        FieldId::ShutdownTimeoutMs => FieldValue::Int(s.shutdown_timeout_ms as i64),
        FieldId::PresentMode => FieldValue::OptStr(s.present_mode.clone()),
        FieldId::ClaudeCodeIcon
        | FieldId::CodexIcon
        | FieldId::OpenCodeIcon
        | FieldId::ShellIcon => FieldValue::OptStr(
            id.session_icon_tool()
                .and_then(|tool| s.session_icon(tool))
                .map(str::to_owned),
        ),
    }
}

/// Validate, clamp, and apply a field edit to the in-memory [`Settings`].
///
/// Pure: the caller persists via `FileSettings::write_field` separately.
///
/// # Errors
///
/// Returns [`SettingsError::TypeMismatch`] when `v` is the wrong variant for
/// `id`, and [`SettingsError::InvalidValue`] when the value is out of the
/// allowed set (e.g. an unrecognized `present_mode` string).
pub fn set_field(s: &mut Settings, id: FieldId, v: FieldValue) -> Result<(), SettingsError> {
    use FieldId as F;
    use FieldValue as V;
    match (id, v) {
        (F::Language, V::Str(x)) => {
            s.language =
                UiLanguage::from_config_str(&x).ok_or(SettingsError::InvalidValue(F::Language))?;
        }
        (F::Theme, V::Str(x)) => s.theme = x,
        (F::ZoomLevel, V::Float(n)) if n.is_finite() => {
            #[allow(clippy::cast_possible_truncation)]
            {
                s.zoom_level = n.clamp(f64::from(ZOOM_MIN), f64::from(ZOOM_MAX)) as f32;
            }
        }
        (F::ZoomLevel, V::Float(_)) => return Err(SettingsError::InvalidValue(F::ZoomLevel)),
        // Older callers/config migrations may still publish an integer level.
        (F::ZoomLevel, V::Int(n)) => {
            #[allow(clippy::cast_precision_loss)]
            {
                s.zoom_level = (n as f32).clamp(ZOOM_MIN, ZOOM_MAX);
            }
        }
        (F::ConfirmOnClose, V::Bool(b)) => s.confirm_on_close = b,
        (F::AutomaticUpdates, V::Bool(b)) => s.automatic_updates = b,
        (F::FontFamily, V::Str(x)) => s.font_family = x,
        (F::FontSize, V::Float(x)) => {
            #[allow(clippy::cast_possible_truncation)]
            {
                s.font_size = x.clamp(f64::from(FONT_SIZE_MIN), f64::from(FONT_SIZE_MAX)) as f32;
            }
        }
        (F::FontFallback, V::StrList(x)) => s.font_fallback = x,
        (F::FontBoldFamily, V::OptStr(x)) => s.font_bold_family = x.filter(|t| !t.is_empty()),
        (F::FontItalicFamily, V::OptStr(x)) => s.font_italic_family = x.filter(|t| !t.is_empty()),
        (F::ScrollbackRows, V::Int(n)) => {
            #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
            {
                s.scrollback_rows = (n.max(0) as usize).clamp(SCROLLBACK_MIN, SCROLLBACK_MAX);
            }
        }
        (F::KeepAgentPaneOnExit, V::Bool(b)) => s.keep_agent_pane_on_exit = b,
        (F::ClaudeFullscreen, V::Bool(b)) => s.claude_fullscreen = b,
        (F::CodexFullscreen, V::Bool(b)) => s.codex_fullscreen = b,
        (F::CodexCapacityRetry, V::Bool(b)) => s.codex_capacity_retry = b,
        (F::LiveShareBrokerUrl, V::OptStr(x)) => {
            s.live_share_broker_url =
                canonical_broker_url(x.as_deref()).map_err(|_| SettingsError::InvalidValue(id))?;
        }
        (F::LiveShareBrokerUrl, V::Str(x)) => {
            s.live_share_broker_url =
                canonical_broker_url(Some(&x)).map_err(|_| SettingsError::InvalidValue(id))?;
        }
        (F::LiveShareAllowInsecureLoopback, V::Bool(b)) => {
            s.live_share_transport_policy = LiveShareTransportPolicy::from(b);
        }
        (F::RemoteStatusSecs, V::Int(n)) => {
            #[allow(clippy::cast_sign_loss)]
            {
                s.remote_status_secs =
                    (n.max(0) as u64).clamp(REMOTE_STATUS_SECS_MIN, REMOTE_STATUS_SECS_MAX);
            }
        }
        (F::RemoteProbeTimeoutSecs, V::Int(n)) => {
            #[allow(clippy::cast_sign_loss)]
            {
                s.remote_probe_timeout_secs =
                    (n.max(0) as u64).clamp(PROBE_TIMEOUT_SECS_MIN, PROBE_TIMEOUT_SECS_MAX);
            }
        }
        (F::ShutdownTimeoutMs, V::Int(n)) => {
            #[allow(clippy::cast_sign_loss)]
            {
                s.shutdown_timeout_ms = (n.max(0) as u64).min(SHUTDOWN_TIMEOUT_MS_MAX);
            }
        }
        (F::PresentMode, V::OptStr(x)) => match x {
            None => s.present_mode = None,
            Some(m) if PRESENT_MODES.contains(&m.as_str()) => s.present_mode = Some(m),
            Some(_) => return Err(SettingsError::InvalidValue(id)),
        },
        (F::PresentMode, V::Str(m)) => {
            if PRESENT_MODES.contains(&m.as_str()) {
                s.present_mode = Some(m);
            } else {
                return Err(SettingsError::InvalidValue(id));
            }
        }
        (F::ClaudeCodeIcon | F::CodexIcon | F::OpenCodeIcon | F::ShellIcon, V::OptStr(x)) => {
            *session_icon_slot(s, id) = x.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
        }
        (F::ClaudeCodeIcon | F::CodexIcon | F::OpenCodeIcon | F::ShellIcon, V::Str(x)) => {
            *session_icon_slot(s, id) = Some(x.trim().to_owned()).filter(|v| !v.is_empty());
        }
        (id, _) => return Err(SettingsError::TypeMismatch(id)),
    }
    Ok(())
}

fn session_icon_slot(s: &mut Settings, id: FieldId) -> &mut Option<String> {
    match id {
        FieldId::CodexIcon => &mut s.codex_icon,
        FieldId::OpenCodeIcon => &mut s.opencode_icon,
        FieldId::ShellIcon => &mut s.shell_icon,
        _ => &mut s.claude_code_icon,
    }
}

fn canonical_broker_url(
    value: Option<&str>,
) -> Result<Option<String>, muxdock_share_proto::invite::ParseError> {
    let Some(value) = value else {
        return Ok(None);
    };
    let value = value.trim();
    if value.is_empty() {
        return Ok(None);
    }
    muxdock_share_proto::invite::parse_broker_url(
        value,
        muxdock_share_proto::invite::BrokerUrlPolicy::LoopbackDevelopment,
    )
    .map(|url| Some(url.to_string()))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_startup() {
        let s = Settings::default();
        assert_eq!(s.language, UiLanguage::English);
        assert_eq!(s.theme, "dark_plus");
        assert!(s.zoom_level.abs() < f32::EPSILON);
        assert!(!s.confirm_on_close);
        assert!(s.automatic_updates);
        assert_eq!(s.font_family, "JetBrains Mono");
        assert_eq!(s.scrollback_rows, DEFAULT_SCROLLBACK_ROWS);
        assert!(s.keep_agent_pane_on_exit);
        assert!(!s.claude_fullscreen);
        assert!(!s.codex_fullscreen);
        assert!(s.codex_capacity_retry);
        assert_eq!(
            s.live_share_broker_url.as_deref(),
            Some("wss://share.muxdock.com/ws")
        );
        assert!(!s.live_share_transport_policy.allows_insecure_loopback());
        assert_eq!(s.remote_status_secs, 4);
        assert_eq!(s.remote_probe_timeout_secs, 20);
        assert_eq!(s.shutdown_timeout_ms, 2_000);
        for tool in ToolKind::ALL {
            assert_eq!(s.session_icon(tool), None);
        }
    }

    #[test]
    fn session_icon_fields_round_trip_and_clear() {
        let mut s = Settings::default();
        for tool in ToolKind::ALL {
            let id = FieldId::session_icon(tool);
            assert_eq!(id.session_icon_tool(), Some(tool));
            set_field(&mut s, id, FieldValue::OptStr(Some(" openai ".into()))).unwrap();
            assert_eq!(s.session_icon(tool), Some("openai"));
            assert_eq!(
                field_value(&s, id),
                FieldValue::OptStr(Some("openai".into()))
            );
            set_field(&mut s, id, FieldValue::Str("C:/icons/a.png".into())).unwrap();
            assert_eq!(s.session_icon(tool), Some("C:/icons/a.png"));
            set_field(&mut s, id, FieldValue::OptStr(Some("  ".into()))).unwrap();
            assert_eq!(s.session_icon(tool), None);
        }
        assert_eq!(FieldId::Theme.session_icon_tool(), None);
    }

    #[test]
    fn set_field_clamps_zoom() {
        let mut s = Settings::default();
        set_field(&mut s, FieldId::ZoomLevel, FieldValue::Float(99.0)).unwrap();
        assert!((s.zoom_level - ZOOM_MAX).abs() < f32::EPSILON);
        set_field(&mut s, FieldId::ZoomLevel, FieldValue::Float(-99.0)).unwrap();
        assert!((s.zoom_level - ZOOM_MIN).abs() < f32::EPSILON);
        set_field(&mut s, FieldId::ZoomLevel, FieldValue::Float(1.5)).unwrap();
        assert!((s.zoom_level - 1.5).abs() < f32::EPSILON);
        assert_eq!(
            set_field(&mut s, FieldId::ZoomLevel, FieldValue::Float(f64::NAN)),
            Err(SettingsError::InvalidValue(FieldId::ZoomLevel))
        );
    }

    #[test]
    fn set_field_clamps_scrollback() {
        let mut s = Settings::default();
        set_field(&mut s, FieldId::ScrollbackRows, FieldValue::Int(0)).unwrap();
        assert_eq!(s.scrollback_rows, SCROLLBACK_MIN);
        set_field(&mut s, FieldId::ScrollbackRows, FieldValue::Int(9_999_999)).unwrap();
        assert_eq!(s.scrollback_rows, SCROLLBACK_MAX);
    }

    #[test]
    fn set_field_rejects_unknown_present_mode() {
        let mut s = Settings::default();
        assert!(set_field(&mut s, FieldId::PresentMode, FieldValue::Str("nope".into())).is_err());
        assert!(
            set_field(
                &mut s,
                FieldId::PresentMode,
                FieldValue::Str("vsync".into())
            )
            .is_ok()
        );
        assert_eq!(s.present_mode.as_deref(), Some("vsync"));
    }

    #[test]
    fn set_field_type_mismatch_is_err() {
        let mut s = Settings::default();
        assert!(set_field(&mut s, FieldId::ClaudeFullscreen, FieldValue::Int(1)).is_err());
        assert!(set_field(&mut s, FieldId::CodexFullscreen, FieldValue::Int(1)).is_err());
        assert!(set_field(&mut s, FieldId::CodexCapacityRetry, FieldValue::Int(1)).is_err());
    }

    #[test]
    fn language_accepts_supported_values_and_rejects_unknown_values() {
        let mut s = Settings::default();
        set_field(&mut s, FieldId::Language, FieldValue::Str("zh-CN".into())).unwrap();
        assert_eq!(s.language, UiLanguage::SimplifiedChinese);
        assert!(set_field(&mut s, FieldId::Language, FieldValue::Str("fr".into())).is_err());
    }

    #[test]
    fn set_field_validates_and_canonicalizes_live_share_broker() {
        let mut s = Settings::default();
        set_field(
            &mut s,
            FieldId::LiveShareBrokerUrl,
            FieldValue::Str("  wss://broker.example.com/ws  ".into()),
        )
        .unwrap();
        assert_eq!(
            s.live_share_broker_url.as_deref(),
            Some("wss://broker.example.com/ws")
        );
        assert!(
            set_field(
                &mut s,
                FieldId::LiveShareBrokerUrl,
                FieldValue::Str("ws://broker.example.com/ws".into())
            )
            .is_err()
        );
        set_field(
            &mut s,
            FieldId::LiveShareBrokerUrl,
            FieldValue::OptStr(None),
        )
        .unwrap();
        assert_eq!(s.live_share_broker_url, None);
    }

    #[test]
    fn set_field_clamps_shutdown_timeout() {
        let mut s = Settings::default();
        set_field(
            &mut s,
            FieldId::ShutdownTimeoutMs,
            FieldValue::Int(i64::MAX),
        )
        .unwrap();
        assert_eq!(s.shutdown_timeout_ms, SHUTDOWN_TIMEOUT_MS_MAX);
        set_field(&mut s, FieldId::ShutdownTimeoutMs, FieldValue::Int(3000)).unwrap();
        assert_eq!(s.shutdown_timeout_ms, 3000);
    }

    #[test]
    fn get_then_set_roundtrips_every_field() {
        let mut s = Settings::default();
        for id in FieldId::ALL {
            let v = field_value(&s, id);
            set_field(&mut s, id, v.clone()).unwrap_or_else(|e| panic!("{id:?}: {e:?}"));
            assert_eq!(field_value(&s, id), v, "{id:?} did not round-trip");
        }
    }
}
