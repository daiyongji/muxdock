//! Installed-font enumeration for the Settings UI font pickers.
//!
//! Uses `fontdb` (the same font database iced's cosmic-text renderer builds
//! at startup), so every family name returned here is renderable by the
//! settings preview line. Cross-platform by construction — no `#[cfg]`.
//! See ADR-0016.

/// One installed font family.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FontFamilyInfo {
    pub name: String,
    /// True if ANY face in the family is monospaced (Warp's rule) — drives
    /// the pickers' monospace-first filter.
    pub monospace: bool,
}

/// Enumerate installed font families, sorted case-insensitively, deduped.
///
/// Blocking (fontdb scans system font directories; ~100–300 ms cold) —
/// callers run it off the UI thread via `spawn_blocking`.
#[must_use]
pub fn installed_font_families() -> Vec<FontFamilyInfo> {
    let mut db = fontdb::Database::new();
    db.load_system_fonts();
    fold_families(db.faces().filter_map(|face| {
        let name = face.families.first().map(|(n, _)| n.clone())?;
        Some((name, face.monospaced))
    }))
}

/// Fold `(family_name, face_is_monospaced)` pairs into a sorted, deduped
/// family list. Family monospace = OR of its faces. Pure — unit-tested.
fn fold_families(faces: impl Iterator<Item = (String, bool)>) -> Vec<FontFamilyInfo> {
    let mut map = std::collections::BTreeMap::<String, bool>::new();
    for (name, mono) in faces {
        *map.entry(name).or_insert(false) |= mono;
    }
    let mut out: Vec<FontFamilyInfo> = map
        .into_iter()
        .map(|(name, monospace)| FontFamilyInfo { name, monospace })
        .collect();
    out.sort_by_key(|f| f.name.to_lowercase());
    out
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn fam(pairs: &[(&str, bool)]) -> Vec<FontFamilyInfo> {
        fold_families(pairs.iter().map(|(n, m)| ((*n).to_string(), *m)))
    }

    #[test]
    fn folds_faces_into_sorted_deduped_families() {
        let out = fam(&[("Consolas", true), ("Arial", false), ("Consolas", true)]);
        assert_eq!(
            out,
            vec![
                FontFamilyInfo {
                    name: "Arial".into(),
                    monospace: false
                },
                FontFamilyInfo {
                    name: "Consolas".into(),
                    monospace: true
                },
            ]
        );
    }

    #[test]
    fn family_is_monospace_if_any_face_is() {
        // Warp's rule: OR across faces (a family with a mono regular + non-mono italic counts).
        let out = fam(&[("Iosevka", false), ("Iosevka", true)]);
        assert_eq!(
            out,
            vec![FontFamilyInfo {
                name: "Iosevka".into(),
                monospace: true
            }]
        );
    }

    #[test]
    fn sort_is_case_insensitive() {
        let out = fam(&[("b Font", false), ("A Font", false), ("c Font", false)]);
        let names: Vec<&str> = out.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, vec!["A Font", "b Font", "c Font"]);
    }

    #[test]
    fn enumeration_does_not_panic() {
        // Smoke: real system scan. May be empty on a bare CI box; non-empty on dev machines.
        let _ = installed_font_families();
    }
}
