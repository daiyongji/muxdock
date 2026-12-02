//! `muxdock-core::session` — agent session metadata + parse/serialize helpers.
//!
//! Pure logic only. No filesystem access — that lives in `muxdock-platform`
//! once it lands (N2). The `SessionStore` trait is the integration point;
//! adapters call `store.load(profile_id)` and `store.save(profile_id, meta)`.
//!
//! Wire format (matches the C++ `save_session_meta` in `0ae5368`):
//!
//! ```text
//! id=<uuid>
//! cwd=<absolute path>
//! ```
//!
//! Lines without `=` are skipped. Unknown keys are skipped. Empty input
//! parses to an empty `SessionMeta` (default).
//!
//! See ADR-0003 for the agent-side context (banner-scrape resume).

use std::time::SystemTime;

/// Per-profile session metadata.
///
/// `id` is the agent's session UUID (the banner-scrape token, see ADR-0003).
/// `cwd` is the working directory at session capture; the command palette
/// displays it as `resumed from <C:/app>`. `last_active` is set by the
/// integration on save; defaults to `None` for round-trip-without-IO scenarios.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SessionMeta {
    pub id: String,
    pub cwd: String,
    pub last_active: Option<SystemTime>,
}

impl SessionMeta {
    /// `true` when there's no useful data — adapters use this to decide
    /// between `claude --resume <id>` and `claude --continue`.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.id.is_empty() && self.cwd.is_empty()
    }
}

/// Parse a `key=value` text blob into a `SessionMeta`. Tolerant of:
/// - Missing keys (any subset is accepted).
/// - Unknown keys (silently dropped).
/// - Lines without `=` (silently dropped).
/// - CRLF / LF / CR line endings.
/// - Trailing whitespace.
///
/// Never fails — returns `SessionMeta::default()` on completely malformed
/// input. Matches the C++ `load_session_meta` behaviour.
#[must_use]
pub fn parse_session_meta(text: &str) -> SessionMeta {
    let mut meta = SessionMeta::default();
    for raw in text.lines() {
        let line = raw.trim_end();
        let Some(eq) = line.find('=') else {
            continue;
        };
        let key = &line[..eq];
        let val = &line[eq + 1..];
        match key {
            "id" => meta.id = val.to_string(),
            "cwd" => meta.cwd = val.to_string(),
            _ => {}
        }
    }
    meta
}

/// Serialize a `SessionMeta` to the wire format. Empty fields are omitted.
/// Always ends with a trailing newline so concatenation stays well-formed.
#[must_use]
pub fn serialize_session_meta(meta: &SessionMeta) -> String {
    let mut out = String::new();
    if !meta.id.is_empty() {
        out.push_str("id=");
        out.push_str(&meta.id);
        out.push('\n');
    }
    if !meta.cwd.is_empty() {
        out.push_str("cwd=");
        out.push_str(&meta.cwd);
        out.push('\n');
    }
    out
}

/// Persistence interface for session metadata.
///
/// `muxdock-platform` provides the concrete file-backed implementation (one
/// file per profile under the platform's data dir); tests use the in-memory
/// implementation below.
///
/// `profile_id` is the slugified profile name from `profiles.toml`.
pub trait SessionStore: Send {
    /// Load metadata for `profile_id`. Returns `SessionMeta::default()` if
    /// nothing has been saved yet — never an error path.
    fn load(&self, profile_id: &str) -> SessionMeta;

    /// Save metadata for `profile_id`. No-ops if `meta.id` is empty (no
    /// point persisting an empty resume token; matches C++ `save_session_meta`).
    fn save(&mut self, profile_id: &str, meta: &SessionMeta);
}

/// In-memory `SessionStore` implementation, intended for tests and the
/// transient adapter layer. The key is the `profile_id`; the value is the
/// last-saved `SessionMeta`.
#[derive(Default)]
pub struct InMemorySessionStore {
    entries: std::collections::HashMap<String, SessionMeta>,
}

impl InMemorySessionStore {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of profiles with stored metadata.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

impl SessionStore for InMemorySessionStore {
    fn load(&self, profile_id: &str) -> SessionMeta {
        self.entries.get(profile_id).cloned().unwrap_or_default()
    }

    fn save(&mut self, profile_id: &str, meta: &SessionMeta) {
        if meta.id.is_empty() {
            return;
        }
        self.entries.insert(profile_id.to_string(), meta.clone());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_basic_id_and_cwd() {
        let m = parse_session_meta("id=abc-123\ncwd=C:/code/app\n");
        assert_eq!(m.id, "abc-123");
        assert_eq!(m.cwd, "C:/code/app");
    }

    #[test]
    fn parse_tolerates_missing_keys() {
        let m = parse_session_meta("id=only\n");
        assert_eq!(m.id, "only");
        assert!(m.cwd.is_empty());
    }

    #[test]
    fn parse_skips_unknown_keys_and_blank_lines() {
        let m = parse_session_meta("\nid=x\nfoo=bar\nno-equals-line\ncwd=/tmp\n");
        assert_eq!(m.id, "x");
        assert_eq!(m.cwd, "/tmp");
    }

    #[test]
    fn parse_handles_crlf_endings() {
        let m = parse_session_meta("id=u\r\ncwd=/p\r\n");
        assert_eq!(m.id, "u");
        assert_eq!(m.cwd, "/p");
    }

    #[test]
    fn serialize_round_trip() {
        let m = SessionMeta {
            id: "u".into(),
            cwd: "/p".into(),
            last_active: None,
        };
        let s = serialize_session_meta(&m);
        let m2 = parse_session_meta(&s);
        assert_eq!(m, m2);
    }

    #[test]
    fn serialize_omits_empty_fields() {
        let m = SessionMeta {
            id: "u".into(),
            cwd: String::new(),
            last_active: None,
        };
        let s = serialize_session_meta(&m);
        assert_eq!(s, "id=u\n");
    }

    #[test]
    fn is_empty_default() {
        assert!(SessionMeta::default().is_empty());
        assert!(
            !SessionMeta {
                id: "x".into(),
                ..Default::default()
            }
            .is_empty()
        );
    }

    #[test]
    fn in_memory_store_save_and_load() {
        let mut store = InMemorySessionStore::new();
        assert!(store.load("p1").is_empty());

        let meta = SessionMeta {
            id: "abc".into(),
            cwd: "/work".into(),
            last_active: None,
        };
        store.save("p1", &meta);
        assert_eq!(store.load("p1"), meta);
        assert!(store.load("p2").is_empty()); // unrelated profile untouched
        assert_eq!(store.len(), 1);
    }

    #[test]
    fn in_memory_store_skips_empty_id() {
        let mut store = InMemorySessionStore::new();
        let empty = SessionMeta::default();
        store.save("p1", &empty);
        assert!(store.is_empty());

        // Saving an entry with no id but a cwd is also skipped — matches
        // the C++ `save_session_meta` behaviour (m.id.empty() check).
        let cwd_only = SessionMeta {
            cwd: "/work".into(),
            ..Default::default()
        };
        store.save("p1", &cwd_only);
        assert!(store.is_empty());
    }

    #[test]
    fn in_memory_store_overwrites_on_resave() {
        let mut store = InMemorySessionStore::new();
        store.save(
            "p1",
            &SessionMeta {
                id: "old".into(),
                cwd: "/old".into(),
                last_active: None,
            },
        );
        store.save(
            "p1",
            &SessionMeta {
                id: "new".into(),
                cwd: "/new".into(),
                last_active: None,
            },
        );
        let m = store.load("p1");
        assert_eq!(m.id, "new");
        assert_eq!(m.cwd, "/new");
    }
}
