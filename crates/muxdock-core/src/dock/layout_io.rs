//! `muxdock-core::dock::layout_io` — `version 3` S-expression serializer
//! and reader for the n-ary dock tree.
//!
//! Wire format:
//! ```text
//! version 3
//! tree (split row (0.5000 (tabs active=0 t:0)) (0.5000 (tabs active=1 t:1 p:sessions)))
//! ```
//! - leaf: `(tabs active=<n> <tok>...)`, `<tok>` = `View::kind_token()`.
//! - split: `(split <row|col> (<weight> <node>)...)`, always >=2 children.
//!
//! In-memory only — no filesystem access. Reader never panics: malformed
//! input yields `Err(ParseError)`, and the caller falls back to a default
//! layout. Focus is not serialized in this slice (added in Slice 2).

use std::fmt::Write as _;

use super::tree::{Axis, Build, DockNode, DockTree, NodeId};
use super::view::{SessionId, View};

/// Reason a layout string could not be parsed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParseError {
    /// No recognized `version 3` header / `tree` line.
    NoTree,
    /// Structural error (unbalanced parens, bad token) with a message.
    Malformed(String),
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NoTree => write!(f, "no version-3 tree found"),
            Self::Malformed(m) => write!(f, "malformed dock layout: {m}"),
        }
    }
}

impl std::error::Error for ParseError {}

/// Serialize `tree` to the `version 3` text format.
#[must_use]
pub fn to_sexpr(tree: &DockTree) -> String {
    let mut out = String::with_capacity(128);
    out.push_str("version 3\n");
    out.push_str("tree ");
    write_node(&mut out, tree, tree.root());
    out.push('\n');
    out
}

fn write_node(out: &mut String, tree: &DockTree, id: NodeId) {
    match tree.node(id) {
        DockNode::TabGroup { tabs, active } => {
            let _ = write!(out, "(tabs active={active}");
            for v in tabs {
                out.push(' ');
                out.push_str(&v.kind_token());
            }
            out.push(')');
        }
        DockNode::Split {
            axis,
            children,
            weights,
        } => {
            let axis_tok = match axis {
                Axis::Row => "row",
                Axis::Col => "col",
            };
            let _ = write!(out, "(split {axis_tok}");
            for (i, &child) in children.iter().enumerate() {
                let w = weights.get(i).copied().unwrap_or(1.0);
                let _ = write!(out, " ({w:.4} ");
                write_node(out, tree, child);
                out.push(')');
            }
            out.push(')');
        }
    }
}

/// Serialize `tree` to the `version 4` format.
///
/// Resolves each terminal's `SessionId` to an opaque string token (e.g. a
/// profile id) via `resolve`. A terminal that resolves to `None` is
/// omitted from its tab group. Panels serialize by kind exactly as in v3.
pub fn to_sexpr_with<F>(tree: &DockTree, resolve: F) -> String
where
    F: Fn(SessionId) -> Option<String>,
{
    let mut out = String::with_capacity(128);
    out.push_str("version 4\n");
    out.push_str("tree ");
    write_node_with(&mut out, tree, tree.root(), &resolve);
    out.push('\n');
    out
}

fn write_node_with<F>(out: &mut String, tree: &DockTree, id: NodeId, resolve: &F)
where
    F: Fn(SessionId) -> Option<String>,
{
    match tree.node(id) {
        DockNode::TabGroup { tabs, active } => {
            let _ = write!(out, "(tabs active={active}");
            for v in tabs {
                let View::Terminal(sid) = v;
                if let Some(token) = resolve(*sid) {
                    let _ = write!(out, " t:{}", quote(&token));
                }
                // None → terminal dropped (no profile to restore).
            }
            out.push(')');
        }
        DockNode::Split {
            axis,
            children,
            weights,
        } => {
            let axis_tok = match axis {
                Axis::Row => "row",
                Axis::Col => "col",
            };
            let _ = write!(out, "(split {axis_tok}");
            for (i, &child) in children.iter().enumerate() {
                let w = weights.get(i).copied().unwrap_or(1.0);
                let _ = write!(out, " ({w:.4} ");
                write_node_with(out, tree, child, resolve);
                out.push(')');
            }
            out.push(')');
        }
    }
}

/// Wrap `s` in double quotes, escaping `"` and `\`, so an arbitrary
/// profile id survives tokenization as a single atom.
fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        if ch == '"' || ch == '\\' {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('"');
    out
}

/// Inverse of [`quote`]: strip surrounding quotes and unescape `\"`/`\\`.
/// Returns `None` if `s` is not a quoted run.
fn unquote(s: &str) -> Option<String> {
    let inner = s.strip_prefix('"')?.strip_suffix('"')?;
    let mut out = String::with_capacity(inner.len());
    let mut escaped = false;
    for ch in inner.chars() {
        if escaped {
            out.push(ch);
            escaped = false;
        } else if ch == '\\' {
            escaped = true;
        } else {
            out.push(ch);
        }
    }
    Some(out)
}

/// Parse a `version 4` layout, resolving terminal tokens via `resolve`.
///
/// Each terminal's opaque quoted token is mapped back to a `SessionId` by
/// `resolve` (which typically spawns or looks up a session for the
/// profile id and returns its new id). A token that resolves to `None` is
/// dropped from its tab group.
///
/// # Errors
/// [`ParseError::NoTree`] if there is no `tree` line; [`ParseError::Malformed`]
/// on a structural/token error.
pub fn from_sexpr_with<F>(text: &str, mut resolve: F) -> Result<DockTree, ParseError>
where
    F: FnMut(&str) -> Option<SessionId>,
{
    let body = tree_body(text).ok_or(ParseError::NoTree)?;
    let tokens = tokenize(&body);
    let mut pos = 0usize;
    let build = parse_node_with(&tokens, &mut pos, &mut resolve)?;
    if pos != tokens.len() {
        return Err(ParseError::Malformed(format!(
            "trailing tokens after tree (consumed {pos} of {})",
            tokens.len()
        )));
    }
    Ok(DockTree::from_build(build))
}

/// Parse one `(...)` node, terminals resolved via `resolve`.
fn parse_node_with<F>(tokens: &[Tok], pos: &mut usize, resolve: &mut F) -> Result<Build, ParseError>
where
    F: FnMut(&str) -> Option<SessionId>,
{
    expect(tokens, pos, &Tok::Open)?;
    let head = next_atom(tokens, pos)?;
    let node = match head.as_str() {
        "tabs" => {
            let active_atom = next_atom(tokens, pos)?;
            let active: usize = active_atom
                .strip_prefix("active=")
                .ok_or_else(|| {
                    ParseError::Malformed(format!("expected active=, got {active_atom:?}"))
                })?
                .parse()
                .map_err(|_| ParseError::Malformed(format!("bad active index {active_atom:?}")))?;
            let mut tabs = Vec::new();
            while let Some(Tok::Atom(_)) = tokens.get(*pos) {
                let tok = next_atom(tokens, pos)?;
                if let Some(view) = view_from_token_with(&tok, resolve)? {
                    tabs.push(view);
                }
                // None → terminal whose profile no longer resolves; dropped.
            }
            Build::Leaf { tabs, active }
        }
        "split" => {
            let axis_atom = next_atom(tokens, pos)?;
            let axis = match axis_atom.as_str() {
                "row" => Axis::Row,
                "col" => Axis::Col,
                other => return Err(ParseError::Malformed(format!("bad axis {other:?}"))),
            };
            let mut children = Vec::new();
            while matches!(tokens.get(*pos), Some(Tok::Open)) {
                expect(tokens, pos, &Tok::Open)?;
                let w_atom = next_atom(tokens, pos)?;
                let w: f32 = w_atom
                    .parse()
                    .map_err(|_| ParseError::Malformed(format!("bad weight {w_atom:?}")))?;
                let child = parse_node_with(tokens, pos, resolve)?;
                expect(tokens, pos, &Tok::Close)?;
                children.push((w, child));
            }
            Build::Split { axis, children }
        }
        other => {
            return Err(ParseError::Malformed(format!(
                "unknown node head {other:?}"
            )));
        }
    };
    expect(tokens, pos, &Tok::Close)?;
    Ok(node)
}

/// Map a v4 token to a `View`. `t:"..."` → `resolve(profile_id)` (→ `None`
/// drops the tab); legacy panel tokens are skipped (return `Ok(None)`).
fn view_from_token_with<F>(tok: &str, resolve: &mut F) -> Result<Option<View>, ParseError>
where
    F: FnMut(&str) -> Option<SessionId>,
{
    match tok {
        // Legacy panel tabs are no longer dock views; drop them from old layouts.
        "p:sessions" | "p:agentdock" | "p:providers" => Ok(None),
        _ => {
            let quoted = tok
                .strip_prefix("t:")
                .ok_or_else(|| ParseError::Malformed(format!("unknown view token {tok:?}")))?;
            let profile_id = unquote(quoted)
                .ok_or_else(|| ParseError::Malformed(format!("bad terminal token {tok:?}")))?;
            Ok(resolve(&profile_id).map(View::Terminal))
        }
    }
}

/// Parse a `version 3` layout string into a `DockTree`.
///
/// # Errors
/// Returns [`ParseError::NoTree`] if there is no `tree` line, or
/// [`ParseError::Malformed`] on any structural/token error.
pub fn from_sexpr(text: &str) -> Result<DockTree, ParseError> {
    let body = tree_body(text).ok_or(ParseError::NoTree)?;
    let tokens = tokenize(&body);
    let mut pos = 0usize;
    let build = parse_node(&tokens, &mut pos)?;
    if pos != tokens.len() {
        return Err(ParseError::Malformed(format!(
            "trailing tokens after tree (consumed {pos} of {})",
            tokens.len()
        )));
    }
    Ok(DockTree::from_build(build))
}

fn strip_comment(line: &str) -> &str {
    line.find('#').map_or(line, |p| &line[..p])
}

/// Extract the `tree ...` line's body (the node sexpr) from a layout
/// document, skipping comments/blank lines. Shared by v3 + v4 readers.
fn tree_body(text: &str) -> Option<String> {
    for raw in text.lines() {
        let line = strip_comment(raw).trim();
        if let Some(rest) = line.strip_prefix("tree ") {
            return Some(rest.trim().to_string());
        }
    }
    None
}

/// One lexical token: a paren or an atom (a maximal run of non-paren,
/// non-whitespace characters).
#[derive(Clone, Debug, PartialEq, Eq)]
enum Tok {
    Open,
    Close,
    Atom(String),
}

fn tokenize(s: &str) -> Vec<Tok> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut escaped = false;
    let flush = |cur: &mut String, out: &mut Vec<Tok>| {
        if !cur.is_empty() {
            out.push(Tok::Atom(std::mem::take(cur)));
        }
    };
    for ch in s.chars() {
        // Inside a `"..."` run every char is literal (so a quoted profile
        // id may contain spaces/parens); `\` escapes the next char. The
        // delimiters + escapes are kept raw in the atom and stripped by
        // `unquote` at interpretation time.
        if in_quotes {
            cur.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_quotes = false;
            }
            continue;
        }
        match ch {
            '"' => {
                cur.push(ch);
                in_quotes = true;
            }
            '(' => {
                flush(&mut cur, &mut out);
                out.push(Tok::Open);
            }
            ')' => {
                flush(&mut cur, &mut out);
                out.push(Tok::Close);
            }
            c if c.is_whitespace() => flush(&mut cur, &mut out),
            c => cur.push(c),
        }
    }
    flush(&mut cur, &mut out);
    out
}

fn expect(tokens: &[Tok], pos: &mut usize, want: &Tok) -> Result<(), ParseError> {
    match tokens.get(*pos) {
        Some(t) if t == want => {
            *pos += 1;
            Ok(())
        }
        other => Err(ParseError::Malformed(format!(
            "expected {want:?} at token {pos}, found {other:?}"
        ))),
    }
}

fn next_atom(tokens: &[Tok], pos: &mut usize) -> Result<String, ParseError> {
    match tokens.get(*pos) {
        Some(Tok::Atom(a)) => {
            *pos += 1;
            Ok(a.clone())
        }
        other => Err(ParseError::Malformed(format!(
            "expected atom at token {pos}, found {other:?}"
        ))),
    }
}

/// Parse one `(...)` node into a `Build`.
fn parse_node(tokens: &[Tok], pos: &mut usize) -> Result<Build, ParseError> {
    expect(tokens, pos, &Tok::Open)?;
    let head = next_atom(tokens, pos)?;
    let node = match head.as_str() {
        "tabs" => parse_tabs(tokens, pos)?,
        "split" => parse_split(tokens, pos)?,
        other => {
            return Err(ParseError::Malformed(format!(
                "unknown node head {other:?}"
            )));
        }
    };
    expect(tokens, pos, &Tok::Close)?;
    Ok(node)
}

fn parse_tabs(tokens: &[Tok], pos: &mut usize) -> Result<Build, ParseError> {
    // active=<n>
    let active_atom = next_atom(tokens, pos)?;
    let active: usize = active_atom
        .strip_prefix("active=")
        .ok_or_else(|| ParseError::Malformed(format!("expected active=, got {active_atom:?}")))?
        .parse()
        .map_err(|_| ParseError::Malformed(format!("bad active index {active_atom:?}")))?;
    // zero or more view tokens until Close.
    let mut tabs = Vec::new();
    while let Some(Tok::Atom(_)) = tokens.get(*pos) {
        let tok = next_atom(tokens, pos)?;
        if let Some(view) = view_from_token(&tok)? {
            tabs.push(view);
        }
    }
    Ok(Build::Leaf { tabs, active })
}

fn parse_split(tokens: &[Tok], pos: &mut usize) -> Result<Build, ParseError> {
    let axis_atom = next_atom(tokens, pos)?;
    let axis = match axis_atom.as_str() {
        "row" => Axis::Row,
        "col" => Axis::Col,
        other => return Err(ParseError::Malformed(format!("bad axis {other:?}"))),
    };
    // One or more (weight node) child groups until Close.
    let mut children = Vec::new();
    while matches!(tokens.get(*pos), Some(Tok::Open)) {
        expect(tokens, pos, &Tok::Open)?;
        let w_atom = next_atom(tokens, pos)?;
        let w: f32 = w_atom
            .parse()
            .map_err(|_| ParseError::Malformed(format!("bad weight {w_atom:?}")))?;
        let child = parse_node(tokens, pos)?;
        expect(tokens, pos, &Tok::Close)?;
        children.push((w, child));
    }
    Ok(Build::Split { axis, children })
}

/// Map a `kind_token()` string back to a `View`. Legacy panel tokens are
/// skipped (return `Ok(None)`) so old layouts load without their panels.
fn view_from_token(tok: &str) -> Result<Option<View>, ParseError> {
    match tok {
        "p:sessions" | "p:agentdock" | "p:providers" => Ok(None),
        _ => {
            if let Some(num) = tok.strip_prefix("t:") {
                let id: u64 = num
                    .parse()
                    .map_err(|_| ParseError::Malformed(format!("bad session id {tok:?}")))?;
                Ok(Some(View::Terminal(SessionId(id))))
            } else {
                Err(ParseError::Malformed(format!("unknown view token {tok:?}")))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use crate::dock::tree::Side;

    fn term(n: u64) -> View {
        View::Terminal(SessionId(n))
    }

    fn round_trip(tree: &DockTree) -> String {
        let s = to_sexpr(tree);
        let back = from_sexpr(&s).unwrap();
        to_sexpr(&back)
    }

    #[test]
    fn empty_tree_round_trips() {
        let t = DockTree::new();
        let s = to_sexpr(&t);
        assert!(s.starts_with("version 3\n"));
        assert!(s.contains("tree (tabs active=0)"));
        assert_eq!(round_trip(&t), s);
    }

    #[test]
    fn single_terminal_round_trips() {
        let mut t = DockTree::new();
        t.split(t.root(), Side::Right, term(7)).unwrap();
        let s = to_sexpr(&t);
        assert!(s.contains("tree (tabs active=0 t:7)"));
        assert_eq!(round_trip(&t), s);
    }

    #[test]
    fn split_with_multiple_tabs_round_trips() {
        let mut t = DockTree::new();
        let a = t.split(t.root(), Side::Right, term(1)).unwrap();
        t.insert_tab(a, 1, term(3)).unwrap(); // a = [t1, t3], active=1
        let _b = t.split(a, Side::Right, term(2)).unwrap(); // root = Row[a, b]
        let s = to_sexpr(&t);
        // Round-trip must reproduce the exact serialized structure.
        assert_eq!(round_trip(&t), s);
        // Spot-check shape.
        assert!(s.contains("(split row "));
        assert!(s.contains("active=1 t:1 t:3"));
        assert!(s.contains("t:2"));
    }

    #[test]
    fn nested_split_round_trips() {
        let mut t = DockTree::new();
        let a = t.split(t.root(), Side::Right, term(1)).unwrap();
        let b = t.split(a, Side::Right, term(2)).unwrap();
        t.split(b, Side::Bottom, term(3)).unwrap(); // Row[a, Col[b,c]]
        let s = to_sexpr(&t);
        assert!(s.contains("(split row "));
        assert!(s.contains("(split col "));
        assert_eq!(round_trip(&t), s);
    }

    #[test]
    fn weights_survive_round_trip() {
        let mut t = DockTree::new();
        let a = t.split(t.root(), Side::Right, term(1)).unwrap();
        t.split(a, Side::Right, term(2)).unwrap();
        // Drag the divider so weights are uneven, then round-trip.
        let split = t.root();
        t.set_divider(split, 0, 40.0, 204);
        let before = to_sexpr(&t);
        assert_eq!(round_trip(&t), before);
    }

    #[test]
    fn missing_tree_line_errors() {
        assert_eq!(from_sexpr("version 3\n").unwrap_err(), ParseError::NoTree);
        assert_eq!(from_sexpr("garbage").unwrap_err(), ParseError::NoTree);
    }

    #[test]
    fn malformed_tree_errors_not_panics() {
        // Unbalanced parens.
        assert!(matches!(
            from_sexpr("tree (split row (1.0 (tabs active=0 t:1))").unwrap_err(),
            ParseError::Malformed(_)
        ));
        // Bad token.
        assert!(matches!(
            from_sexpr("tree (tabs active=0 q:bogus)").unwrap_err(),
            ParseError::Malformed(_)
        ));
        // Bad axis.
        assert!(matches!(
            from_sexpr("tree (split diag (1.0 (tabs active=0)) (1.0 (tabs active=0)))")
                .unwrap_err(),
            ParseError::Malformed(_)
        ));
    }

    #[test]
    fn comments_and_blank_lines_tolerated() {
        let s = "# a comment\nversion 3\n\ntree (tabs active=0 t:5)  # trailing\n";
        let back = from_sexpr(s).unwrap();
        assert!(to_sexpr(&back).contains("t:5"));
    }

    #[test]
    fn degenerate_single_child_split_is_normalized() {
        // A hand-written split with one child must collapse to the leaf.
        let s = "tree (split row (1.0 (tabs active=0 t:9)))";
        let back = from_sexpr(s).unwrap();
        let out = to_sexpr(&back);
        assert!(out.contains("tree (tabs active=0 t:9)"));
        assert!(!out.contains("split"));
    }

    // ── v4 resolver-based serialization ──────────────────────────────

    #[test]
    fn v4_round_trips_via_resolver() {
        let mut t = DockTree::new();
        let a = t.split(t.root(), Side::Right, term(7)).unwrap();
        t.insert_tab(a, 1, term(9)).unwrap();
        t.split(a, Side::Right, term(8)).unwrap(); // root = Row[a, b]
        // SessionId(7) -> "claude", SessionId(8) -> "shell", SessionId(9) -> "codex".
        let text = to_sexpr_with(&t, |sid| match sid.0 {
            7 => Some("claude".to_string()),
            8 => Some("shell".to_string()),
            9 => Some("codex".to_string()),
            _ => None,
        });
        assert!(text.starts_with("version 4\n"));
        assert!(text.contains("t:\"claude\""));
        assert!(text.contains("t:\"shell\""));
        assert!(text.contains("t:\"codex\""));
        // Inverse resolver: profile id -> SessionId.
        let back = from_sexpr_with(&text, |pid| match pid {
            "claude" => Some(SessionId(7)),
            "shell" => Some(SessionId(8)),
            "codex" => Some(SessionId(9)),
            _ => None,
        })
        .unwrap();
        // Re-serialize with the same resolver: structure is identical.
        let again = to_sexpr_with(&back, |sid| match sid.0 {
            7 => Some("claude".to_string()),
            8 => Some("shell".to_string()),
            9 => Some("codex".to_string()),
            _ => None,
        });
        assert_eq!(again, text);
    }

    #[test]
    fn v4_quoted_profile_id_with_spaces_round_trips() {
        let mut t = DockTree::new();
        t.split(t.root(), Side::Right, term(1)).unwrap();
        let text = to_sexpr_with(&t, |_| Some("my profile (work)".to_string()));
        assert!(text.contains("t:\"my profile (work)\""));
        let back = from_sexpr_with(&text, |pid| {
            (pid == "my profile (work)").then_some(SessionId(1))
        })
        .unwrap();
        // The single terminal survived the space-containing token.
        assert_eq!(back.tabs_of(back.root()).unwrap().0, &[term(1)]);
    }

    #[test]
    fn v4_escapes_quote_and_backslash_in_profile_id() {
        let mut t = DockTree::new();
        t.split(t.root(), Side::Right, term(1)).unwrap();
        let weird = r#"a"b\c"#;
        let text = to_sexpr_with(&t, |_| Some(weird.to_string()));
        let mut seen = None;
        let back = from_sexpr_with(&text, |pid| {
            seen = Some(pid.to_string());
            Some(SessionId(1))
        })
        .unwrap();
        assert_eq!(seen.as_deref(), Some(weird)); // exact round-trip through escaping
        assert_eq!(back.tabs_of(back.root()).unwrap().0, &[term(1)]);
    }

    #[test]
    fn v4_unresolved_terminal_token_is_dropped() {
        let mut t = DockTree::new();
        let a = t.split(t.root(), Side::Right, term(1)).unwrap();
        t.insert_tab(a, 1, term(2)).unwrap(); // leaf a = [t1, t2]
        let text = to_sexpr_with(&t, |sid| Some(format!("p{}", sid.0)));
        // On load, "p1" resolves but "p2" does not → t2 dropped.
        let back = from_sexpr_with(&text, |pid| (pid == "p1").then_some(SessionId(1))).unwrap();
        assert_eq!(back.tabs_of(back.root()).unwrap().0, &[term(1)]);
    }

    #[test]
    fn v4_missing_tree_errors() {
        assert_eq!(
            from_sexpr_with("version 4\n", |_| Some(SessionId(0))).unwrap_err(),
            ParseError::NoTree
        );
    }

    #[test]
    fn legacy_panel_tokens_are_skipped() {
        // A v3 layout with a panel tab beside a terminal: the panel drops,
        // the terminal survives.
        let s = "version 3\ntree (tabs active=0 t:5 p:sessions p:agentdock p:providers)\n";
        let back = from_sexpr(s).unwrap();
        let (tabs, _) = back.tabs_of(back.root()).unwrap();
        assert_eq!(tabs, &[term(5)]);

        // Also check all three panel tokens are skipped in v4.
        let v4 =
            "version 4\ntree (tabs active=0 t:\"myprof\" p:sessions p:agentdock p:providers)\n";
        let back4 = from_sexpr_with(v4, |pid| (pid == "myprof").then_some(SessionId(5))).unwrap();
        let (tabs4, _) = back4.tabs_of(back4.root()).unwrap();
        assert_eq!(tabs4, &[term(5)]);
    }
}
