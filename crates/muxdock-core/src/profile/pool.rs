//! Window-level profile catalog: profiles + MRU + diagnostics.
//!
//! Pure data type. Filesystem binding (load from disk, watch for
//! reloads, persist `mru.txt`) lives in `muxdock-platform` (N2). The C++
//! `profile_pool.cpp` mixed those concerns; we split them.

use std::collections::HashMap;

use super::loader::LoadError;
use super::schema::Profile;

/// Window-level profile catalog. Shared by the command palette overlay
/// and the sidebar launcher (M9.2+ in v0; N4 in the rewrite).
#[derive(Default)]
pub struct ProfilePool {
    pub profiles: Vec<Profile>,
    /// Profile id → epoch-ms at last apply. Updated by `touch_mru`.
    pub mru: HashMap<String, i64>,
    /// Parse diagnostics from the last `load_into`.
    pub errors: Vec<LoadError>,
}

impl ProfilePool {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Replace `profiles` and `errors` with the result of parsing
    /// `toml_text`. `mru` is preserved across reloads — touching a
    /// no-longer-present id is harmless and falls out of the lookup.
    pub fn load_from_toml(&mut self, toml_text: &str) {
        let result = super::loader::parse_profiles(toml_text);
        self.profiles = result.profiles;
        self.errors = result.errors;
    }

    /// Bump MRU for `profile_id` to `now_epoch_ms`. No-op when the id is
    /// empty or doesn't appear in `profiles`. Matches the C++ semantics
    /// (the C++ `touch_mru` also walks the pool to validate, then writes).
    pub fn touch_mru(&mut self, profile_id: &str, now_epoch_ms: i64) {
        if profile_id.is_empty() {
            return;
        }
        if !self.profiles.iter().any(|p| p.id == profile_id) {
            return;
        }
        self.mru.insert(profile_id.to_string(), now_epoch_ms);
    }

    /// Look up a profile by id. Linear scan — pools are small (PRD
    /// observes "<<100 profiles in practice"), so a hash index isn't
    /// worth the lifetime gymnastics.
    #[must_use]
    pub fn find(&self, profile_id: &str) -> Option<&Profile> {
        self.profiles.iter().find(|p| p.id == profile_id)
    }

    /// Return all profiles sorted by MRU descending (most-recent first),
    /// then by `name` ascending for stable presentation. Profiles never
    /// touched fall to the end of the MRU group with `last_used = None`.
    #[must_use]
    pub fn sorted_by_mru(&self) -> Vec<&Profile> {
        let mut out: Vec<&Profile> = self.profiles.iter().collect();
        out.sort_by(|a, b| {
            let am = self.mru.get(&a.id).copied();
            let bm = self.mru.get(&b.id).copied();
            // Some(_) < None so touched profiles come first; among touched,
            // the *higher* timestamp wins (reverse natural order).
            match (am, bm) {
                (Some(x), Some(y)) => y.cmp(&x).then_with(|| a.name.cmp(&b.name)),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => a.name.cmp(&b.name),
            }
        });
        out
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn pool_load_from_toml_round_trip() {
        let mut pool = ProfilePool::new();
        pool.load_from_toml(
            r#"
[[profile]]
name = "Alpha"
[[profile]]
name = "Beta"
"#,
        );
        assert_eq!(pool.profiles.len(), 2);
        assert!(pool.errors.is_empty());
        assert_eq!(pool.find("alpha").unwrap().name, "Alpha");
    }

    #[test]
    fn touch_mru_ignores_unknown_id() {
        let mut pool = ProfilePool::new();
        pool.load_from_toml(
            r#"[[profile]]
name = "Alpha"
"#,
        );
        pool.touch_mru("ghost", 1_000);
        pool.touch_mru("", 2_000);
        assert!(pool.mru.is_empty());
        pool.touch_mru("alpha", 3_000);
        assert_eq!(pool.mru.get("alpha"), Some(&3_000));
    }

    #[test]
    fn sorted_by_mru_recent_first_then_alpha() {
        let mut pool = ProfilePool::new();
        pool.load_from_toml(
            r#"
[[profile]]
name = "Alpha"
[[profile]]
name = "Beta"
[[profile]]
name = "Gamma"
"#,
        );
        // Alpha = oldest, Beta = newest, Gamma = untouched.
        pool.touch_mru("alpha", 100);
        pool.touch_mru("beta", 200);
        let sorted: Vec<&str> = pool
            .sorted_by_mru()
            .iter()
            .map(|p| p.name.as_str())
            .collect();
        assert_eq!(sorted, vec!["Beta", "Alpha", "Gamma"]);
    }

    #[test]
    fn load_preserves_mru_across_reload() {
        let mut pool = ProfilePool::new();
        pool.load_from_toml(
            r#"[[profile]]
name = "Alpha"
"#,
        );
        pool.touch_mru("alpha", 42);
        // Reload — same content. MRU should survive.
        pool.load_from_toml(
            r#"[[profile]]
name = "Alpha"
"#,
        );
        assert_eq!(pool.mru.get("alpha"), Some(&42));
    }

    #[test]
    fn errors_surface_on_pool() {
        let mut pool = ProfilePool::new();
        pool.load_from_toml(
            r#"
[[profile]]
name = "Bad"
[profile.target]
type = "ssh"
"#,
        );
        // Parses (target.host empty diagnostic), but pool still has 1 profile
        // and the errors list is populated.
        assert_eq!(pool.profiles.len(), 1);
        assert!(pool.errors.iter().any(|e| e.field == "target.host"));
    }
}
