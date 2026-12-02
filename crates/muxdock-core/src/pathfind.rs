//! Pure file-search matching & ranking for the clickable-path search fallback.
//!
//! Detection/resolution live in `pathlink`; this module decides which on-disk
//! candidates a clicked token matches, and in what order. No I/O.

use crate::pathlink::{Token, TokenKind};

/// What a failed direct resolve needs to start a project search.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchHint {
    /// Basename to match on disk.
    pub captured: String,
    /// The clicked token text (partial path), used to rank multiple matches.
    pub hint: String,
}

/// A search hint for project-relative tokens (`Relative`/`Filename`); `None` for
/// absolute/tilde/URL tokens, which name a specific location, not a project file.
#[must_use]
pub fn search_hint(token: &Token) -> Option<SearchHint> {
    matches!(token.kind, TokenKind::Relative | TokenKind::Filename).then(|| SearchHint {
        captured: basename_of(&token.text).to_string(),
        hint: token.text.clone(),
    })
}

/// Does a candidate basename match the clicked token?
///
/// Exact equality, or the candidate ends with `captured` at a **space boundary**
/// (the char before the suffix is a space) — so a leading list-number/word that
/// `ws_span` couldn't capture is absorbed (`"my report.docx"` matches
/// `captured = "report.docx"`), but a glued prefix is rejected (`"myindex.html"`
/// does not match `"index.html"`). Only spaces are boundaries — `ws_span` never
/// splits on `-`/`_`/CJK, so a captured chunk already spans those.
#[must_use]
pub fn name_matches(captured: &str, candidate: &str) -> bool {
    candidate == captured
        || candidate
            .strip_suffix(captured)
            .is_some_and(|prefix| prefix.ends_with(' '))
}

/// Last `/`- or `\`-delimited segment of a token.
#[must_use]
pub fn basename_of(token: &str) -> &str {
    token.rsplit(['/', '\\']).next().unwrap_or(token)
}

/// Normalize one `find` output line: strip a leading `./` and a trailing `\r`.
#[must_use]
pub fn normalize_find_line(line: &str) -> &str {
    let trimmed = line.trim_end_matches('\r');
    trimmed.strip_prefix("./").unwrap_or(trimmed)
}

/// Backslash-escape `find` glob metacharacters so `captured` is literal inside
/// a `find -name "*<captured>"` pattern.
#[must_use]
pub fn glob_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '*' | '?' | '[') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn segs(p: &str) -> Vec<&str> {
    p.split(['/', '\\']).filter(|s| !s.is_empty()).collect()
}

/// Trailing-segment overlap between `hint` and a candidate path.
fn suffix_overlap(hint_segs: &[&str], cand: &str) -> usize {
    let cs = segs(cand);
    let mut n = 0;
    while n < hint_segs.len()
        && n < cs.len()
        && hint_segs[hint_segs.len() - 1 - n] == cs[cs.len() - 1 - n]
    {
        n += 1;
    }
    n
}

/// Order candidates for the menu: most trailing-path overlap with the clicked
/// token first, then shallower, then shorter, then lexicographic (stable,
/// deterministic — no mtime).
#[must_use]
pub fn rank_candidates(hint: &str, cands: &[String]) -> Vec<String> {
    let hint_segs = segs(hint);
    let mut v: Vec<String> = cands.to_vec();
    v.sort_by(|a, b| {
        suffix_overlap(&hint_segs, b)
            .cmp(&suffix_overlap(&hint_segs, a))
            .then(segs(a).len().cmp(&segs(b).len()))
            .then(a.len().cmp(&b.len()))
            .then_with(|| a.cmp(b))
    });
    v
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn name_matches_exact_and_space_anchored_suffix() {
        assert!(name_matches("a.py", "a.py")); // exact
        assert!(name_matches("report.docx", "my report.docx")); // "my " ends space
        assert!(name_matches(
            "全价值链建议书.docx",
            "1. 全价值链建议书.docx"
        )); // "1. " ends space
    }

    #[test]
    fn name_matches_rejects_glued_and_midname_fragments() {
        assert!(!name_matches("index.html", "myindex.html")); // glued: prefix "my"
        assert!(!name_matches("建议书.docx", "立项建议书.docx")); // no space before suffix
        assert!(!name_matches("a.py", "b.py")); // unrelated
    }

    #[test]
    fn basename_of_takes_last_segment() {
        assert_eq!(basename_of("scripts/x.py"), "x.py");
        assert_eq!(basename_of("a\\b\\c.txt"), "c.txt");
        assert_eq!(basename_of("plain.md"), "plain.md");
        assert_eq!(basename_of(".muxdock/upload/a.png"), "a.png");
    }

    #[test]
    fn normalize_find_line_strips_dot_slash_and_cr() {
        assert_eq!(normalize_find_line("./a/b.py"), "a/b.py");
        assert_eq!(normalize_find_line("a/b.py\r"), "a/b.py");
        assert_eq!(normalize_find_line("./x\r"), "x");
    }

    #[test]
    fn glob_escape_escapes_metachars_only() {
        assert_eq!(glob_escape("a.py"), "a.py");
        assert_eq!(glob_escape("a*b?[c].py"), r"a\*b\?\[c].py");
    }

    #[test]
    fn rank_prefers_longest_path_suffix_match() {
        let hint = "scripts/x.py";
        let cands = vec![
            "a/x.py".to_string(),
            "tools/scripts/x.py".to_string(),
            "x.py".to_string(),
        ];
        let ranked = rank_candidates(hint, &cands);
        assert_eq!(ranked[0], "tools/scripts/x.py"); // 2-segment suffix overlap
    }

    #[test]
    fn search_hint_only_for_relative_and_filename() {
        use crate::pathlink::{Token, TokenKind};
        let rel = Token {
            kind: TokenKind::Relative,
            text: "scripts/x.py".into(),
            line: None,
        };
        let h = search_hint(&rel).unwrap();
        assert_eq!(h.captured, "x.py");
        assert_eq!(h.hint, "scripts/x.py");

        let bare = Token {
            kind: TokenKind::Filename,
            text: "a.docx".into(),
            line: None,
        };
        assert_eq!(search_hint(&bare).unwrap().captured, "a.docx");

        let abs = Token {
            kind: TokenKind::AbsPosix,
            text: "/etc/hosts".into(),
            line: None,
        };
        assert!(search_hint(&abs).is_none()); // absolute → no project search
    }

    #[test]
    fn rank_tiebreaks_shallower_then_shorter_then_lex() {
        let hint = "x.py"; // 1 segment → overlap is 1 for every candidate
        let cands = vec![
            "b/x.py".to_string(),
            "a/x.py".to_string(),
            "x.py".to_string(),
        ];
        let ranked = rank_candidates(hint, &cands);
        assert_eq!(ranked, vec!["x.py", "a/x.py", "b/x.py"]); // shallow first, then lex
    }
}
