//! File-backed MRU store — persists `profile_id → epoch_ms` to
//! `<data_dir>/muxdock/mru.txt`.
//!
//! Wire format (matches the C++ `mru_path()` / `load_mru()` semantics):
//!
//! ```text
//! profile-id-1=1716840123456
//! profile-id-2=1716839900000
//! ```
//!
//! Lines without `=` are skipped. Non-integer values are skipped. Empty
//! / missing / corrupt files all return an empty map without erroring.
//!
//! # Atomic write
//!
//! Same pattern as `FileSessionStore::save`: write `mru.txt.tmp` then
//! rename. Failures are logged + swallowed.
//!
//! # Why a single file
//!
//! Sessions get one file per profile because they grow with the profile
//! count and we want concurrent reads to be cheap. MRU is a single
//! frequently-touched dictionary — one file rewritten on every touch
//! is exactly what the C++ shipped, well within the few-KB ceiling
//! that load_mru() promised.

use std::collections::HashMap;
use std::path::PathBuf;

const FILE_NAME: &str = "mru.txt";

/// File-backed MRU map: `profile_id → epoch_ms`. Resolved once at
/// construction time so the integration doesn't repeatedly re-resolve
/// `data_dir()`.
pub struct FileMruStore {
    /// `<data_dir>/muxdock/mru.txt`. None when `data_dir()` is unavailable
    /// — the store is then a silent sink.
    path: Option<PathBuf>,
}

impl FileMruStore {
    /// Resolve the MRU file path under `data_dir()`. Creates the parent
    /// directory if needed; logs but never errors.
    #[must_use]
    pub fn new() -> Self {
        let path = super::paths::data_dir().map(|p| {
            if let Err(e) = std::fs::create_dir_all(&p) {
                eprintln!(
                    "[muxdock-platform] failed to create MRU dir {}: {e}",
                    p.display()
                );
            }
            p.join(FILE_NAME)
        });
        Self { path }
    }

    /// Load all entries. Empty / missing / corrupt files all yield
    /// `HashMap::new()` rather than an error.
    #[must_use]
    pub fn load(&self) -> HashMap<String, i64> {
        let Some(path) = &self.path else {
            return HashMap::new();
        };
        match std::fs::read_to_string(path) {
            Ok(text) => parse(&text),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => HashMap::new(),
            Err(e) => {
                eprintln!(
                    "[muxdock-platform] mru load failed at {}: {e}",
                    path.display()
                );
                HashMap::new()
            }
        }
    }

    /// Persist all entries. Atomic via `mru.txt.tmp` → rename.
    pub fn save(&self, entries: &HashMap<String, i64>) {
        let Some(path) = &self.path else {
            return;
        };
        let body = serialize(entries);
        let tmp = path.with_extension("txt.tmp");
        if let Err(e) = std::fs::write(&tmp, &body) {
            eprintln!(
                "[muxdock-platform] mru save failed: write {} → {e}",
                tmp.display()
            );
            return;
        }
        if let Err(e) = std::fs::rename(&tmp, path) {
            eprintln!(
                "[muxdock-platform] mru save failed: rename {} → {} → {e}",
                tmp.display(),
                path.display()
            );
        }
    }
}

impl Default for FileMruStore {
    fn default() -> Self {
        Self::new()
    }
}

fn parse(text: &str) -> HashMap<String, i64> {
    let mut out = HashMap::new();
    for line in text.lines() {
        let line = line.trim_end();
        let Some(eq) = line.find('=') else {
            continue;
        };
        let id = line[..eq].trim();
        let val = line[eq + 1..].trim();
        if id.is_empty() {
            continue;
        }
        if let Ok(n) = val.parse::<i64>() {
            out.insert(id.to_string(), n);
        }
    }
    out
}

fn serialize(entries: &HashMap<String, i64>) -> String {
    // Sort by id so the file is stable across writes — easier to diff
    // and keeps the test suite deterministic.
    let mut keys: Vec<&String> = entries.keys().collect();
    keys.sort();
    let mut out = String::with_capacity(entries.len() * 32);
    for k in keys {
        out.push_str(k);
        out.push('=');
        out.push_str(&entries[k].to_string());
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn make_isolated_store(tag: &str) -> (FileMruStore, PathBuf) {
        let tmp = std::env::temp_dir().join(format!("muxdock-mru-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let store = FileMruStore {
            path: Some(tmp.join(FILE_NAME)),
        };
        (store, tmp)
    }

    #[test]
    fn round_trip_sorted_entries() {
        let (store, _dir) = make_isolated_store("round-trip");
        let mut m = HashMap::new();
        m.insert("alpha".to_string(), 100);
        m.insert("beta".to_string(), 200);
        store.save(&m);
        let loaded = store.load();
        assert_eq!(loaded, m);
    }

    #[test]
    fn load_missing_returns_empty() {
        let (store, _dir) = make_isolated_store("missing");
        assert!(store.load().is_empty());
    }

    #[test]
    fn parse_skips_malformed_lines() {
        let text = "alpha=100\n\nno-equals\n=42\nbeta=not-an-int\ngamma=200\n";
        let m = parse(text);
        assert_eq!(m.get("alpha"), Some(&100));
        assert_eq!(m.get("gamma"), Some(&200));
        assert!(!m.contains_key("beta"));
        assert!(!m.contains_key(""));
        assert_eq!(m.len(), 2);
    }

    #[test]
    fn serialize_is_sorted_for_stable_diffs() {
        let mut m = HashMap::new();
        m.insert("zeta".to_string(), 1);
        m.insert("alpha".to_string(), 2);
        m.insert("nu".to_string(), 3);
        let s = serialize(&m);
        let lines: Vec<&str> = s.lines().collect();
        assert_eq!(lines, vec!["alpha=2", "nu=3", "zeta=1"]);
    }

    #[test]
    fn save_overwrites_atomically() {
        let (store, _dir) = make_isolated_store("overwrite");
        let mut m1 = HashMap::new();
        m1.insert("p".to_string(), 100);
        store.save(&m1);
        let mut m2 = HashMap::new();
        m2.insert("p".to_string(), 200);
        store.save(&m2);
        assert_eq!(store.load(), m2);
    }
}
