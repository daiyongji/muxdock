//! Case-insensitive substring search over the catalog. Returns the matching
//! scalar `FieldId`s (in catalog order); an empty query returns all of them.

use super::catalog::{Category, SectionBody};
use super::model::FieldId;

#[must_use]
pub fn search_catalog(catalog: &[Category], query: &str) -> Vec<FieldId> {
    let q = query.trim().to_lowercase();
    let mut out = Vec::new();
    for cat in catalog {
        let cat_hit = cat.label.to_lowercase().contains(&q);
        for sec in &cat.sections {
            let SectionBody::Fields(fields) = &sec.body else {
                continue;
            };
            for f in fields {
                let hit = q.is_empty()
                    || cat_hit
                    || f.label.to_lowercase().contains(&q)
                    || f.description.to_lowercase().contains(&q)
                    || sec.label.to_lowercase().contains(&q);
                if hit {
                    out.push(f.id);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::super::catalog::catalog;
    use super::*;

    #[test]
    fn empty_query_returns_all_scalar_fields() {
        let all = search_catalog(&catalog(), "");
        assert_eq!(all.len(), FieldId::ALL.len());
    }

    #[test]
    fn matches_label_and_related_description() {
        let hits = search_catalog(&catalog(), "scrollback");
        assert_eq!(
            hits,
            vec![FieldId::ScrollbackRows, FieldId::CodexFullscreen]
        );
    }

    #[test]
    fn matches_description_case_insensitive() {
        let hits = search_catalog(&catalog(), "GLYPH");
        assert!(hits.contains(&FieldId::FontFallback));
    }

    #[test]
    fn no_match_is_empty() {
        assert!(search_catalog(&catalog(), "zzzznotathing").is_empty());
    }

    #[test]
    fn category_label_matches_its_fields() {
        let hits = search_catalog(&catalog(), "remote");
        assert!(hits.contains(&FieldId::RemoteStatusSecs));
        assert!(hits.contains(&FieldId::RemoteProbeTimeoutSecs));
    }
}
