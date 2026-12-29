//! Pure detection & resolution of clickable file paths / URLs in terminal output.
//!
//! No I/O lives on the hot path: the widget gathers cells and the app
//! performs the open; everything here is a pure transform so it can be
//! unit-tested exhaustively. (`expand_tilde_local` reads `$HOME` via `dirs`,
//! the one unavoidable environment touch, used only for local `~/` paths.)

use std::ops::Range;
use std::path::PathBuf;

use crate::vt::screen::Cell;

/// What kind of thing a detected token is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenKind {
    WebUrl,
    FileUri,
    /// A Codex artifact on the session's SSH host.
    SandboxUri,
    AbsWindows,
    AbsPosix,
    Tilde,
    Relative,
    /// A bare filename with an extension (no path separator) — clickable so it
    /// can trigger a project search when the direct cwd/project join misses.
    Filename,
}

impl TokenKind {
    fn is_uri(self) -> bool {
        matches!(self, Self::WebUrl | Self::FileUri | Self::SandboxUri)
    }
}

/// A detected clickable token under the cursor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Token {
    pub kind: TokenKind,
    /// Cleaned text: surrounding quotes/brackets, trailing prose punctuation,
    /// and a trailing `:line[:col]` suffix removed.
    pub text: String,
    /// 1-based line number peeled from a `:line[:col]` suffix, if any.
    pub line: Option<u32>,
}

/// A detected link mapped back to its terminal-cell span.
///
/// `end_col` is exclusive. Wide glyph continuation cells are included in the
/// span even though they do not contribute a second character to `token`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CellLink {
    pub token: Token,
    pub start_col: usize,
    pub end_col: usize,
}

/// Trailing chars stripped as prose punctuation. NB: `/` is intentionally
/// absent (a trailing slash marks a directory) and `?`/`!` are absent (they
/// can be legitimate URL tail bytes, and prose rarely puts them right after a
/// path).
const TRAILING_PUNCT: &[char] = &[
    ',', '.', ';', ')', ']', '}', '>', '"', '\'', '`', '\u{2014}',
];
// `@` leads: agents render attached files as an `@<path>` mention (and muxdock
// injects pasted/dropped files that way), so a leading `@` must be peeled to
// recover the path. It only ever strips a *leading* sigil — a mid-token `@`
// (e.g. `user@host`) is untouched.
const LEADING_PUNCT: &[char] = &['(', '[', '{', '<', '"', '\'', '`', '@'];

/// Find the path/URL token whose span contains `char_idx` in `line`.
///
/// Returns `None` when the cursor is on whitespace, between tokens, or the
/// token isn't path-shaped (a bare word with no separator is rejected).
#[must_use]
pub fn find_token(line: &str, char_idx: usize) -> Option<Token> {
    for (span, uri) in sandbox_spans(line) {
        if span.contains(&char_idx) {
            return token_from_uri(uri);
        }
    }
    find_token_impl(line, char_idx, false)
}

/// Codex prints either a Markdown link or its caption followed by the URI
/// in parentheses. Map both pieces to the same URI, in character coordinates
/// for hit-testing and for wide-cell underline placement.
fn sandbox_spans(line: &str) -> impl Iterator<Item = (Range<usize>, &str)> {
    line.match_indices("(sandbox:/")
        .filter_map(|(open, _)| {
            let before = &line[..open];
            let caption = before.trim_end();
            let (label, label_end) = if let Some(head) = caption.strip_suffix(']') {
                (head.rsplit_once('[')?.1, head.chars().count())
            } else {
                // Without Markdown delimiters only take the adjacent word. A
                // separate file or URL before the parentheses keeps its own target.
                if before == caption {
                    return None;
                }
                let word = caption.rsplit(is_token_boundary).next()?;
                if looks_path_shaped(word) {
                    return None;
                }
                (word, caption.chars().count())
            };
            let uri = parenthesized_prefix(&line[open..])?;
            sandbox_path(uri)?;
            let uri_start = before.chars().count() + 1;
            Some([
                (label_end - label.chars().count()..label_end, uri),
                (uri_start..uri_start + uri.chars().count(), uri),
            ])
        })
        .flatten()
        .filter(|(span, _)| !span.is_empty())
}

/// Extract a bare-word candidate that may name a local directory.
///
/// This deliberately does **not** make the candidate generally clickable:
/// callers must first verify that it resolves to an existing local directory.
/// Keeping that filesystem check outside this pure module preserves the normal
/// rejection of prose words while allowing names such as
/// `重复文件_待确认_20260807` to open on click.
#[must_use]
pub fn find_bare_directory_candidate(line: &str, char_idx: usize) -> Option<Token> {
    if find_token(line, char_idx).is_some() {
        return None;
    }
    find_token_impl(line, char_idx, true)
}

fn find_token_impl(line: &str, char_idx: usize, allow_bare_directory: bool) -> Option<Token> {
    let chars: Vec<char> = line.chars().collect();
    if chars.is_empty() {
        return None;
    }
    let idx = char_idx.min(chars.len() - 1);
    if let Some(quoted) = quoted_span(&chars, idx) {
        let whole = parse_path_span(&quoted, allow_bare_directory);

        // Shell commands are often rendered inside a single quoted argument,
        // for example `ssh host 'grep -q "DONE" /tmp/result.log'`. Treating
        // the whole argument as one relative path makes the command prefix
        // clickable and paints an underline across it. Ordinary quoted
        // relative paths such as `docs/my report.md` remain a single token;
        // command-like spans resolve the whitespace-delimited component under
        // the cursor.
        if quoted.chars().any(char::is_whitespace)
            && whole.as_ref().is_some_and(|token| {
                matches!(
                    token.kind,
                    TokenKind::Relative
                        | TokenKind::AbsPosix
                        | TokenKind::AbsWindows
                        | TokenKind::Tilde
                ) && !quoted_shell_command(&quoted)
            })
        {
            return whole;
        }

        if let Some(raw) = ws_span(&chars, idx)
            && let Some(token) = parse_path_span(&raw, allow_bare_directory)
        {
            return Some(token);
        }

        // Preserve quoted filename-like paths with spaces, while rejecting a
        // shell command prefix such as `cat report.log` when the cursor is on
        // that prefix.
        return whole.filter(|token| {
            !quoted.chars().any(char::is_whitespace) || token.kind == TokenKind::Filename
        });
    }

    let raw = ws_span(&chars, idx)?;
    parse_path_span(&raw, allow_bare_directory)
}

/// Whether a whitespace-containing quoted span looks like a shell command
/// rather than a single path/name. Absolute path arguments and nested quotes
/// are unambiguous command signals; ordinary quoted relative paths such as
/// `my dir/report.md` stay intact.
fn quoted_shell_command(quoted: &str) -> bool {
    quoted.contains(['"', '\''])
        || quoted
            .split_whitespace()
            .skip(1)
            .any(|part| part.starts_with('/') || is_abs_windows(part))
}

/// Return path-shaped, unquoted candidates with one or more embedded spaces.
///
/// Plain terminal text has no authoritative boundary for an unquoted path such
/// as `~\Desktop\print data`. Callers must therefore validate these candidates
/// against the local filesystem before treating them as actionable. Candidates
/// are longest-first so the full existing name wins over an existing prefix.
/// Quoted paths remain the responsibility of [`find_token`].
#[must_use]
pub fn find_spaced_path_candidates(line: &str, char_idx: usize) -> Vec<Token> {
    let chars: Vec<char> = line.chars().collect();
    if chars.is_empty() {
        return Vec::new();
    }
    let idx = char_idx.min(chars.len() - 1);
    if quoted_span(&chars, idx).is_some() {
        return Vec::new();
    }

    let mut candidates = Vec::new();
    for start in 0..=idx {
        if is_token_boundary(chars[start]) || (start > 0 && !is_token_boundary(chars[start - 1])) {
            continue;
        }

        // The first whitespace-delimited component must already establish a
        // path. This prevents prompt/status prose before the real path from
        // becoming part of a filesystem candidate.
        let first_end = (start..chars.len())
            .find(|&i| is_token_boundary(chars[i]))
            .unwrap_or(chars.len());
        let first: String = chars[start..first_end].iter().collect();
        let Some(first_token) = parse_path_span(&first, false) else {
            continue;
        };
        if first_token.kind.is_uri() {
            continue;
        }

        for end in idx.saturating_add(1)..=chars.len() {
            if end < chars.len() && !is_token_boundary(chars[end]) {
                continue;
            }
            let raw: String = chars[start..end].iter().collect();
            let raw = raw.trim();
            if !raw.chars().any(char::is_whitespace) {
                continue;
            }
            if let Some(token) = parse_path_span(raw, false)
                && !token.kind.is_uri()
            {
                candidates.push(token);
            }
        }
    }

    candidates.sort_by_key(|token| std::cmp::Reverse(token.text.chars().count()));
    candidates.dedup_by(|a, b| a == b);
    candidates
}

fn parse_path_span(raw: &str, allow_bare_directory: bool) -> Option<Token> {
    let lead = raw.trim().trim_start_matches(LEADING_PUNCT);
    // Strip an agent tool-call wrapper like `Update(` / `Read(` / `Edit(` so the
    // embedded path is detected (the trailing `)` is stripped as prose punct).
    let lead = strip_call_prefix(lead).trim_start_matches(LEADING_PUNCT);

    // URLs / file URIs: never peel `:line:col` (that would eat the port).
    if lead.starts_with("http://") || lead.starts_with("https://") {
        let t = strip_url_cjk_aside(lead).trim_end_matches(TRAILING_PUNCT);
        return (!t.is_empty()).then(|| Token {
            kind: TokenKind::WebUrl,
            text: t.to_string(),
            line: None,
        });
    }
    if lead.starts_with("file://") {
        let t = strip_url_cjk_aside(lead).trim_end_matches(TRAILING_PUNCT);
        return (!t.is_empty()).then(|| Token {
            kind: TokenKind::FileUri,
            text: t.to_string(),
            line: None,
        });
    }

    let lead = strip_glued_comma_suffix(lead);
    let no_punct = lead.trim_end_matches(TRAILING_PUNCT);
    let no_status = strip_glued_cjk_status_suffix(no_punct);
    let no_close = strip_dangling_close_paren(no_status);
    let no_paren = resolve_unclosed_open(no_close);
    let no_annot = strip_trailing_ext_annotation(no_paren);
    if no_annot.starts_with("sandbox:") {
        return token_from_uri(no_annot);
    }
    let (head, line_no) = peel_line_col(no_annot);
    classify_path(head, line_no).or_else(|| {
        (allow_bare_directory && !head.is_empty()).then(|| Token {
            kind: TokenKind::Relative,
            text: head.to_string(),
            line: line_no,
        })
    })
}

/// Stop before an ASCII comma when the prefix is already a complete filename.
///
/// CJK agent prose sometimes uses an ASCII comma without a following space:
/// `docs/spec.md,确认后…`. The whitespace span then includes the prose, while
/// the ordinary trailing-punctuation trim cannot see the comma because it is
/// in the middle. Requiring a recognized extension before the comma preserves
/// commas inside stems (`report,final.md`) and avoids treating every comma in
/// URLs or directory names as a boundary.
fn strip_glued_comma_suffix(s: &str) -> &str {
    for (i, _) in s.match_indices(',') {
        let head = &s[..i];
        let (path, _) = peel_line_col(head);
        if ends_with_recognized_extension(path) {
            return head;
        }
    }
    s
}

/// Stop before a CJK completion status glued directly to a complete filename.
///
/// Agent output can omit whitespace between a generated path and its status,
/// for example `/D:/project/credentials.private.json已同步`. Treating the whole
/// whitespace span as a path makes an existing file appear missing. Keep this
/// deliberately narrow: the suffix must be the complete `已同步` phrase and the
/// preceding text (optionally carrying `:line[:col]`) must already end in a
/// recognized extension. Text before the final extension remains part of the
/// filename (`report.json已同步.backup`).
fn strip_glued_cjk_status_suffix(s: &str) -> &str {
    let Some(head) = s.strip_suffix("已同步") else {
        return s;
    };
    let (path, _) = peel_line_col(head);
    if ends_with_recognized_extension(path) {
        head
    } else {
        s
    }
}

/// Stop a URL before a CJK opening delimiter glued to following prose.
///
/// Full-width brackets are deliberately not general token boundaries because
/// they are valid and common inside CJK filenames. For an auto-detected URL,
/// however, an unescaped opener such as `https://x/report.html（已上线）` is the
/// start of a prose aside; keeping it makes the browser percent-encode the
/// annotation into the request path. A literal bracket that belongs to a URL
/// should already be percent-encoded.
fn strip_url_cjk_aside(s: &str) -> &str {
    s.find(['（', '【', '《', '「']).map_or(s, |i| &s[..i])
}

/// Resolve a token carrying a trailing **unclosed** open paren — ASCII `(…` or
/// full-width `（…`. Two shapes occur in CJK agent output, distinguished by
/// whether the *head* (before the `（`) is itself path-shaped:
///
/// * `report.docx（41 KB` / `file.md(178` — the path is the **head** and `（…` is
///   a size/line aside whose internal space split off the closing `）`. The head
///   (`report.docx`, has an extension) is path-shaped → keep it.
/// * `scratchpad（analyze_history.py` — a `（A + B）` list group written after a
///   directory word; the `（` split the whitespace token so the path is the
///   **tail** *inside* the parens. The head `scratchpad` is a plain word (not
///   path-shaped) → recover the path-shaped tail (a bare filename → project
///   search).
///
/// Rule: keep the head when it is path-shaped; else fall back to a path-shaped
/// tail; else keep the head unchanged (prior behavior). A *balanced* group —
/// whether a name-internal `说明（送软件供应商确认）` or a real `file(1).txt`
/// suffix — has matching depth, never trips the `depth > 0` guard, and is left for
/// [`strip_trailing_ext_annotation`]. ASCII and full-width parens share one depth
/// counter (a mixed `（…)` is too rare to special-case).
fn resolve_unclosed_open(s: &str) -> &str {
    let mut depth = 0u32;
    let mut first_open: Option<(usize, char)> = None;
    for (i, c) in s.char_indices() {
        match c {
            '(' | '（' => {
                if depth == 0 {
                    first_open = Some((i, c));
                }
                depth += 1;
            }
            ')' | '）' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    first_open = None;
                }
            }
            _ => {}
        }
    }
    match first_open {
        Some((i, c)) if depth > 0 => {
            let head = &s[..i];
            let tail = &s[i + c.len_utf8()..];
            if looks_path_shaped(head) {
                head
            } else if looks_path_shaped(tail) {
                tail
            } else {
                head
            }
        }
        _ => s,
    }
}

/// Strip a trailing **dangling** close paren — a `）`/`)` with no matching open
/// within the token. The mirror of [`resolve_unclosed_open`]: an agent's
/// `（A + B）` list group splits on whitespace, so the last item carries an orphan
/// close (`gen_report.py）`) that poisons the extension (`py）` is not a valid
/// ext) and makes the file unclickable. A *balanced* trailing group keeps its
/// close and is left untouched (`out/data（v2）`, `file(1).txt` have equal depth).
/// ASCII `)` is normally peeled earlier by `TRAILING_PUNCT`; the full-width `）`
/// is not, so it must be handled here.
fn strip_dangling_close_paren(s: &str) -> &str {
    let mut out = s;
    while let Some(last @ (')' | '）')) = out.chars().next_back() {
        let opens = out.chars().filter(|c| matches!(c, '(' | '（')).count();
        let closes = out.chars().filter(|c| matches!(c, ')' | '）')).count();
        if closes > opens {
            out = &out[..out.len() - last.len_utf8()];
        } else {
            break;
        }
    }
    out
}

/// Whether `s` would classify as a path/filename (mirrors [`classify_path`]'s
/// acceptance, sans the trailing `:line` peel) — used to decide which side of a
/// broken `（…）` group holds the actual path.
fn looks_path_shaped(s: &str) -> bool {
    !s.is_empty()
        && (is_abs_windows(s)
            || s.starts_with('/')
            || s == "~"
            || s.starts_with("~/")
            || s.starts_with("~\\")
            || s.contains('/')
            || s.contains('\\')
            || looks_like_filename(s))
}

/// Peel a trailing **balanced** parenthetical annotation glued right after a
/// file extension — a no-space size/note aside like `report.docx（248K）` or
/// `x.txt（草稿）`. Unlike the spaced `（41 KB）` (whose internal space splits the
/// whitespace token, leaving a dangling `（41` for [`resolve_unclosed_open`]) and
/// the ASCII `(248K)` (whose `)` is in `TRAILING_PUNCT`, so it too reduces to a
/// dangling open group), a no-space full-width `（248K）` stays balanced — depth
/// returns to 0 — so the depth peeler keeps it and the path never resolves.
///
/// The signal that the trailing `（…）` is an aside and *not* part of the name is
/// that the text before its opening paren already ends in a recognized `.<ext>`
/// — a complete filename. Name-internal parens (`说明（确认）-x.docx`,
/// `界定（初稿）.md`, `report(1).txt`) sit *before* the extension, so the head
/// there does not end in an extension and they are left untouched. A trailing
/// group after no extension (`out/data（v2）`) is a real name part and is kept.
fn strip_trailing_ext_annotation(s: &str) -> &str {
    let mut out = s;
    while let Some(open_i) = trailing_balanced_group_open(out) {
        if ends_with_recognized_extension(&out[..open_i]) {
            out = &out[..open_i];
        } else {
            break;
        }
    }
    out
}

/// Byte index of the opening paren of a balanced `(…)`/`（…）` group that ends at
/// the very last char of `s`, or `None` when the last char isn't a close paren
/// or the group never balances. ASCII and full-width parens share one counter.
fn trailing_balanced_group_open(s: &str) -> Option<usize> {
    if !matches!(s.chars().next_back(), Some(')' | '）')) {
        return None;
    }
    let mut depth = 0u32;
    for (i, c) in s.char_indices().rev() {
        match c {
            ')' | '）' => depth += 1,
            '(' | '（' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// Strip a leading `Identifier(` prefix — e.g. the `Update(` in an agent's
/// `Update(path)` tool-call rendering — so the embedded path is detected.
///
/// Only fires when an identifier (starting with a letter/`_`, then
/// letters/digits/`_`/`.`/`-`) is immediately followed by `(` at the start; a
/// real path like `src/foo` (no leading `ident(`) and a Windows drive `C:\x`
/// (followed by `:` not `(`) are left untouched.
fn strip_call_prefix(s: &str) -> &str {
    let bytes = s.as_bytes();
    if bytes
        .first()
        .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
    {
        let mut i = 1;
        while i < bytes.len()
            && (bytes[i].is_ascii_alphanumeric() || matches!(bytes[i], b'_' | b'.' | b'-'))
        {
            i += 1;
        }
        if bytes.get(i) == Some(&b'(') {
            return &s[i + 1..];
        }
    }
    s
}

/// Return the contents of an outer pair while preserving parentheses inside
/// filenames such as report(2).html.
fn parenthesized_prefix(s: &str) -> Option<&str> {
    let open = s.chars().next()?;
    let close = match open {
        '(' => ')',
        '（' => '）',
        _ => return None,
    };
    let mut depth = 0usize;
    for (i, ch) in s.char_indices() {
        if ch == open {
            depth += 1;
        } else if ch == close {
            depth -= 1;
            if depth == 0 {
                return Some(&s[open.len_utf8()..i]);
            }
        }
    }
    None
}

fn ws_span(chars: &[char], idx: usize) -> Option<String> {
    if is_token_boundary(chars[idx]) {
        return None;
    }
    let mut s = idx;
    while s > 0 && !is_token_boundary(chars[s - 1]) {
        s -= 1;
    }
    let mut e = idx;
    while e + 1 < chars.len() && !is_token_boundary(chars[e + 1]) {
        e += 1;
    }
    let raw: String = chars[s..=e].iter().collect();
    // In "(out/index.html)已经生成" the closing parenthesis is inside the
    // whitespace span. Keep the whole span if it has its own extension,
    // e.g. "（notes.md）归档.html".
    if let Some(inner) = parenthesized_prefix(&raw)
        && ends_with_recognized_extension(peel_line_col(inner).0)
        && !ends_with_recognized_extension(peel_line_col(&raw).0)
    {
        return (idx - s <= inner.chars().count()).then(|| inner.to_owned());
    }
    Some(raw)
}

/// A token boundary: any whitespace (incl. the ideographic space `　`, which is
/// Unicode `White_Space`), plus CJK separator / sentence-terminal punctuation that
/// delimits items in agent prose but is not whitespace — `、，。；：！？`. The
/// bracket pairs `（）【】《》「」` are deliberately NOT boundaries: they can sit
/// inside a name (a trailing unbalanced `(…`/`（…` annotation is peeled separately
/// by `resolve_unclosed_open`/`strip_dangling_close_paren`).
fn is_token_boundary(c: char) -> bool {
    c.is_whitespace() || matches!(c, '、' | '，' | '。' | '；' | '：' | '！' | '？')
}

/// If `idx` is strictly inside a `"..."` or `'...'` pair, return its contents
/// (lets quoted paths with spaces be detected).
fn quoted_span(chars: &[char], idx: usize) -> Option<String> {
    for quote in ['"', '\''] {
        let positions: Vec<usize> = chars
            .iter()
            .enumerate()
            .filter(|&(_, &c)| c == quote)
            .map(|(i, _)| i)
            .collect();
        let mut k = 0;
        while k + 1 < positions.len() {
            let (a, b) = (positions[k], positions[k + 1]);
            if a < idx && idx < b {
                return Some(chars[a + 1..b].iter().collect());
            }
            k += 2;
        }
    }
    None
}

/// Peel a trailing `:line` or `:line:col` (all-digit segments) off `s`,
/// returning the path head and the line number. Drive letters (`C:\`) are
/// safe — their colon is followed by a non-digit.
fn peel_line_col(s: &str) -> (&str, Option<u32>) {
    fn split_colon_digits(s: &str) -> Option<(&str, &str)> {
        let i = s.rfind(':')?;
        let (head, tail) = (&s[..i], &s[i + 1..]);
        (!tail.is_empty() && !head.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()))
            .then_some((head, tail))
    }
    if let Some((h1, last)) = split_colon_digits(s) {
        if let Some((h2, mid)) = split_colon_digits(h1)
            && let Ok(n) = mid.parse::<u32>()
            && n != 0
        {
            return (h2, Some(n)); // path:line:col
        }
        if let Ok(n) = last.parse::<u32>()
            && n != 0
        {
            return (h1, Some(n)); // path:line; column (if any) deliberately dropped — API exposes line only
        }
    }
    (s, None)
}

fn classify_path(text: &str, line: Option<u32>) -> Option<Token> {
    if text.is_empty() {
        return None;
    }
    let kind = if is_abs_windows(text) {
        TokenKind::AbsWindows
    } else if text.starts_with('/') {
        TokenKind::AbsPosix
    } else if text == "~" || text.starts_with("~/") || text.starts_with("~\\") {
        TokenKind::Tilde
    } else if text.contains('/') || text.contains('\\') {
        TokenKind::Relative
    } else if looks_like_filename(text) {
        TokenKind::Filename
    } else {
        return None; // bare word, not path-shaped
    };
    Some(Token {
        kind,
        text: text.to_string(),
        line,
    })
}

/// A bare word "looks like a filename" when it has a non-empty stem and a final
/// `.<ext>` of 1–8 alphanumeric chars containing at least one ASCII letter.
///
/// `x.py`/`references.html`/`参数….docx` qualify; `v1.2`/`1.2.3` and
/// a trailing prose period `end.` do not.
#[must_use]
pub fn looks_like_filename(s: &str) -> bool {
    match s.rsplit_once('.') {
        Some((stem, ext)) => {
            !stem.is_empty()
                && !stem.chars().any(is_forbidden_bare_filename_stem_char)
                && (1..=8).contains(&ext.chars().count())
                && ext.chars().all(|c| c.is_ascii_alphanumeric())
                && ext.chars().any(|c| c.is_ascii_alphabetic())
                && !(stem.bytes().all(|b| b.is_ascii_digit())
                    && ext.as_bytes().first().is_some_and(u8::is_ascii_digit))
        }
        None => false,
    }
}

/// Whether a detected link should receive the terminal's persistent underline.
///
/// Path detection is deliberately broader than the visual affordance: absolute
/// and relative paths remain clickable, but extensionless directory-looking
/// paths (and slash commands such as `/model`) stay visually owned by the TUI.
/// A line suffix is a strong file signal even for extensionless files. URLs
/// remain underlined; file URIs use the same filename-shaped heuristic as plain
/// paths. This stays pure because render-time local/remote filesystem probes
/// would make terminal painting block on I/O.
#[must_use]
pub fn shows_persistent_underline(token: &Token) -> bool {
    match token.kind {
        TokenKind::WebUrl | TokenKind::Filename => true,
        TokenKind::FileUri | TokenKind::SandboxUri => {
            let path = token
                .text
                .strip_prefix("file://")
                .unwrap_or(&token.text)
                .split(['?', '#'])
                .next()
                .unwrap_or_default();
            ends_with_recognized_extension(path)
        }
        TokenKind::AbsWindows | TokenKind::AbsPosix | TokenKind::Tilde | TokenKind::Relative => {
            token.line.is_some() || ends_with_recognized_extension(&token.text)
        }
    }
}

fn ends_with_recognized_extension(s: &str) -> bool {
    let tail = s.rsplit(['/', '\\']).next().unwrap_or(s);
    match tail.rsplit_once('.') {
        Some((stem, ext)) => {
            !stem.is_empty()
                && (1..=8).contains(&ext.chars().count())
                && ext.chars().all(|c| c.is_ascii_alphanumeric())
                && ext.chars().any(|c| c.is_ascii_alphabetic())
        }
        None => false,
    }
}

fn is_forbidden_bare_filename_stem_char(c: char) -> bool {
    matches!(
        c,
        '/' | '\\'
            | ':'
            | '('
            | ')'
            | '['
            | ']'
            | '{'
            | '}'
            | '<'
            | '>'
            | '&'
            | '|'
            | '='
            | '"'
            | '\''
            | '`'
    )
}

fn is_abs_windows(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
}

/// Build the visible text of a cell run and the char index that cell-column
/// `col` lands on.
///
/// The run may be a single terminal row or several soft-wrapped rows
/// concatenated (so a path that wraps across rows is one logical line), hence
/// `col` is a `usize` (it can exceed one row's width).
///
/// Skips width-0 continuation cells; a wide (width-2) glyph maps both its
/// columns to its single char. `'\0'` cells render as a space. The returned
/// index clamps to the last char when `col` is past the run's content.
#[must_use]
pub fn line_from_cells(cells: &[Cell], col: usize) -> (String, usize) {
    let mut s = String::new();
    let mut char_idx = 0usize;
    let mut found: Option<usize> = None;
    for (c, cell) in cells.iter().enumerate() {
        if cell.width == 0 {
            continue;
        }
        let start_col = c;
        let span = usize::from(cell.width.max(1));
        if found.is_none() && col >= start_col && col < start_col + span {
            found = Some(char_idx);
        }
        s.push(if cell.ch == '\0' { ' ' } else { cell.ch });
        char_idx += 1;
    }
    let idx = found.unwrap_or_else(|| char_idx.saturating_sub(1));
    (s, idx)
}

/// Detect every actionable-looking link in one physical terminal row and map
/// each token back to the cells that display it.
///
/// Explicit OSC 8 spans take precedence over plain-text detection. Plain text
/// uses the same [`find_token`] parser as click hit-testing, so the persistent
/// visual affordance and click behavior cannot drift apart.
#[must_use]
pub fn links_from_cells(cells: &[Cell], hyperlink_uri: impl Fn(u32) -> String) -> Vec<CellLink> {
    let mut links = Vec::new();
    let mut covered = vec![false; cells.len()];

    // OSC 8 already supplies exact cell spans. Coalesce adjacent cells with
    // the same id so one underline quad can cover the whole label.
    let mut col = 0usize;
    while col < cells.len() {
        let id = cells[col].link_id;
        if id == 0 {
            col += 1;
            continue;
        }
        let start = col;
        col += 1;
        while col < cells.len() && cells[col].link_id == id {
            col += 1;
        }
        if let Some(token) = token_from_uri(&hyperlink_uri(id)) {
            covered[start..col].fill(true);
            links.push(CellLink {
                token,
                start_col: start,
                end_col: col,
            });
        }
    }

    // Build both the visible string and a char-index -> cell-span map once.
    let mut line = String::new();
    let mut char_cells = Vec::new();
    for (cell_col, cell) in cells.iter().enumerate() {
        if cell.width == 0 {
            continue;
        }
        line.push(if cell.ch == '\0' { ' ' } else { cell.ch });
        char_cells.push((
            cell_col,
            cell_col.saturating_add(usize::from(cell.width.max(1))),
        ));
    }
    // Reserve explicit captions and their targets before scanning individual
    // words, so a filename in a Markdown caption gets only one underline.
    for (span, uri) in sandbox_spans(&line) {
        if let Some(token) = token_from_uri(uri) {
            push_cell_link(&mut links, &mut covered, token, span, &char_cells);
        }
    }
    let chars: Vec<char> = line.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        if is_token_boundary(chars[i]) {
            i += 1;
            continue;
        }

        // A quoted path may contain spaces, so treat the quoted contents as
        // one candidate. Other candidates use the parser's normal boundaries.
        let quoted_candidate = matches!(chars[i], '"' | '\'');
        let (candidate_start, candidate_end, probe) = if quoted_candidate {
            let quote = chars[i];
            chars[i + 1..].iter().position(|c| *c == quote).map_or_else(
                || {
                    let end = (i + 1..chars.len())
                        .find(|&j| is_token_boundary(chars[j]))
                        .unwrap_or(chars.len());
                    (i, end, i)
                },
                |rel_end| {
                    let end = i + 1 + rel_end;
                    (i + 1, end, i + 1)
                },
            )
        } else {
            let end = (i + 1..chars.len())
                .find(|&j| is_token_boundary(chars[j]))
                .unwrap_or(chars.len());
            (i, end, i)
        };

        let token_at_probe =
            (candidate_start < candidate_end).then(|| find_token_impl(&line, probe, false));
        let scan_inside_quote = quoted_candidate && token_at_probe == Some(None);
        if let Some(Some(token)) = token_at_probe {
            let raw: String = chars[candidate_start..candidate_end].iter().collect();
            if let Some(byte_start) = raw.find(&token.text) {
                let start = candidate_start + raw[..byte_start].chars().count();
                let span = start..start + token.text.chars().count();
                push_cell_link(&mut links, &mut covered, token, span, &char_cells);
            }
        }

        // A quoted shell command is not one path token. Keep scanning its
        // contents so a nested path (`... 'cat /tmp/result.log'`) can be
        // underlined at its own cell span.
        i = if scan_inside_quote {
            i + 1
        } else if candidate_end > i {
            // Skip the closing quote as well when this was a balanced quote.
            if matches!(chars[i], '"' | '\'') && candidate_end < chars.len() {
                candidate_end + 1
            } else {
                candidate_end
            }
        } else {
            i + 1
        };
    }

    links.sort_by_key(|link| link.start_col);
    links
}

fn push_cell_link(
    links: &mut Vec<CellLink>,
    covered: &mut [bool],
    token: Token,
    span: Range<usize>,
    char_cells: &[(usize, usize)],
) {
    let (Some(&(start_col, _)), Some(&(_, end_col))) = (
        char_cells.get(span.start),
        char_cells.get(span.end.saturating_sub(1)),
    ) else {
        return;
    };
    let end_col = end_col.min(covered.len());
    if start_col >= end_col || covered[start_col..end_col].iter().any(|v| *v) {
        return;
    }
    covered[start_col..end_col].fill(true);
    links.push(CellLink {
        token,
        start_col,
        end_col,
    });
}

/// Only an absolute path is meaningful on the current SSH connection. Never
/// interpret an authority as a different host or a relative path as a project file.
fn sandbox_path(uri: &str) -> Option<&str> {
    let path = uri.strip_prefix("sandbox:")?;
    let rest = path.strip_prefix('/')?;
    (!rest.is_empty() && !rest.starts_with('/') && !path.contains(char::is_control)).then_some(path)
}

/// Classify an explicit OSC 8 hyperlink URI (`Cell.link_id` → this URI).
/// Web and file URIs are supported. Codex sandbox URIs require an SSH target.
#[must_use]
pub fn token_from_uri(uri: &str) -> Option<Token> {
    let u = uri.trim();
    let kind = if u.starts_with("http://") || u.starts_with("https://") {
        TokenKind::WebUrl
    } else if u.starts_with("file://") {
        TokenKind::FileUri
    } else {
        sandbox_path(u)?;
        TokenKind::SandboxUri
    };
    Some(Token {
        kind,
        text: u.to_string(),
        line: None,
    })
}

/// Where the focused session runs, in terms `resolve` understands. The bin
/// builds this from its own `DockTarget` (which `muxdock-core` can't see).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkTarget {
    Local {
        cwd: String,
    },
    Remote {
        host_arg: String,
        port: Option<u16>,
        project_path: String,
    },
    /// A terminal relayed from another `MuxDock` instance. The viewer must not
    /// resolve this path from display-only session metadata: it forwards the
    /// cleaned token so the owning client can resolve it against its real
    /// local/SSH target.
    Relay,
    Unsupported,
}

/// A resolved open action handed to the app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ResolvedOpen {
    LocalPath(PathBuf),
    RemotePath {
        host_arg: String,
        port: Option<u16>,
        remote_abs: String,
    },
    /// A cleaned file token that must be resolved by the Live Share host.
    /// Web URLs deliberately remain [`Self::Url`] and open on the viewer.
    RelayPath(Token),
    Url(String),
    Unsupported,
}

/// Resolve a detected token against the session target. Pure except for the
/// `Tilde` + `Local` case, which reads `$HOME`.
#[must_use]
pub fn resolve(token: &Token, target: &LinkTarget) -> ResolvedOpen {
    match token.kind {
        TokenKind::WebUrl => ResolvedOpen::Url(token.text.clone()),
        TokenKind::SandboxUri => match (target, sandbox_path(&token.text)) {
            (LinkTarget::Remote { host_arg, port, .. }, Some(path)) => ResolvedOpen::RemotePath {
                host_arg: host_arg.clone(),
                port: *port,
                remote_abs: path.to_owned(),
            },
            _ => ResolvedOpen::Unsupported,
        },
        _ if matches!(target, LinkTarget::Relay) => ResolvedOpen::RelayPath(token.clone()),
        TokenKind::FileUri => resolve_file_uri(&token.text, target),
        _ => resolve_path(token, target),
    }
}

fn resolve_path(token: &Token, target: &LinkTarget) -> ResolvedOpen {
    match target {
        LinkTarget::Local { cwd } => {
            ResolvedOpen::LocalPath(local_abs(&token.text, token.kind, cwd))
        }
        LinkTarget::Remote {
            host_arg,
            port,
            project_path,
        } => ResolvedOpen::RemotePath {
            host_arg: host_arg.clone(),
            port: *port,
            remote_abs: remote_abs(&token.text, token.kind, project_path),
        },
        LinkTarget::Relay => ResolvedOpen::RelayPath(token.clone()),
        LinkTarget::Unsupported => ResolvedOpen::Unsupported,
    }
}

fn local_abs(text: &str, kind: TokenKind, cwd: &str) -> PathBuf {
    match kind {
        TokenKind::AbsWindows | TokenKind::AbsPosix => {
            PathBuf::from(local_absolute_text(text, kind, std::path::MAIN_SEPARATOR))
        }
        TokenKind::Tilde => expand_tilde_local(text),
        _ => PathBuf::from(cwd).join(text.strip_prefix("./").unwrap_or(text)),
    }
}

/// Normalize the `/C:/...` spelling emitted by some Windows-native agents.
///
/// It resembles a POSIX absolute path to the tokenizer, but Windows APIs need
/// the drive letter at the start. Keep the spelling untouched on POSIX hosts
/// (where `/C:/...` can be a real path) and for remote targets, which do not use
/// this local-only helper.
fn local_absolute_text(text: &str, kind: TokenKind, separator: char) -> &str {
    if separator == '\\'
        && kind == TokenKind::AbsPosix
        && text.strip_prefix('/').is_some_and(is_abs_windows)
    {
        &text[1..]
    } else {
        text
    }
}

fn expand_tilde_local(text: &str) -> PathBuf {
    let home = dirs::home_dir().unwrap_or_default();
    if text == "~" {
        return home;
    }
    let rest = text
        .strip_prefix("~/")
        .or_else(|| text.strip_prefix("~\\"))
        .unwrap_or(text);
    home.join(rest)
}

fn remote_abs(text: &str, kind: TokenKind, project_path: &str) -> String {
    match kind {
        // Absolute / tilde pass through; the remote shell expands `~`.
        TokenKind::AbsPosix | TokenKind::Tilde | TokenKind::AbsWindows => text.to_string(),
        _ => posix_join(project_path, text.strip_prefix("./").unwrap_or(text)),
    }
}

fn resolve_file_uri(uri: &str, target: &LinkTarget) -> ResolvedOpen {
    let rest = uri.strip_prefix("file://").unwrap_or(uri);
    let stripped = rest.trim_start_matches('/');
    match target {
        LinkTarget::Local { .. } => {
            let p = if is_abs_windows(stripped) {
                stripped.to_string()
            } else {
                format!("/{stripped}")
            };
            ResolvedOpen::LocalPath(PathBuf::from(p))
        }
        LinkTarget::Remote { host_arg, port, .. } => ResolvedOpen::RemotePath {
            host_arg: host_arg.clone(),
            port: *port,
            remote_abs: format!("/{stripped}"),
        },
        LinkTarget::Relay => ResolvedOpen::RelayPath(Token {
            kind: TokenKind::FileUri,
            text: uri.to_owned(),
            line: None,
        }),
        LinkTarget::Unsupported => ResolvedOpen::Unsupported,
    }
}

/// Join a POSIX base and a relative path with `/` (never `std::path` — the
/// client may be Windows while the path is remote POSIX).
#[must_use]
pub fn posix_join(base: &str, rel: &str) -> String {
    let b = base.trim_end_matches('/');
    let r = rel.trim_start_matches('/');
    if b.is_empty() {
        format!("/{r}")
    } else {
        format!("{b}/{r}")
    }
}

/// Which link gesture a modifier combination selects on a left-press over a
/// resolved path. `Ctrl` (Win/Linux) or `Cmd`/logo (macOS) is the activation
/// modifier; adding `Shift` switches open → share.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkAction {
    /// No activation modifier held — treat as a normal click (select / forward).
    None,
    /// Open the resolved target (current default).
    Open,
    /// Share the resolved file via the OS share UI.
    Share,
}

/// Pure router for the open-vs-share decision. See [`LinkAction`].
#[must_use]
pub fn link_action(ctrl: bool, logo: bool, shift: bool) -> LinkAction {
    if !(ctrl || logo) {
        LinkAction::None
    } else if shift {
        LinkAction::Share
    } else {
        LinkAction::Open
    }
}

/// Replace a loopback host in an `http(s)` URL with `host`.
///
/// Preserves scheme, userinfo, port, path, query, and fragment. Non-loopback
/// URLs are returned unchanged. Used for SSH sessions so a remote dev server's
/// `localhost:PORT` opens against the real host on the client.
#[must_use]
pub fn rewrite_loopback(url: &str, host: &str) -> String {
    let Some((scheme, rest)) = split_scheme(url) else {
        return url.to_string();
    };
    let auth_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(auth_end);
    let (userinfo, hostport) = match authority.rsplit_once('@') {
        Some((u, hp)) => (Some(u), hp),
        None => (None, authority),
    };
    let (h, port) = split_host_port(hostport);
    if !is_loopback(h) {
        return url.to_string();
    }
    let mut out = String::with_capacity(url.len() + host.len());
    out.push_str(scheme);
    if let Some(u) = userinfo {
        out.push_str(u);
        out.push('@');
    }
    out.push_str(host);
    if let Some(p) = port {
        out.push(':');
        out.push_str(p);
    }
    out.push_str(tail);
    out
}

fn split_scheme(url: &str) -> Option<(&str, &str)> {
    for s in ["http://", "https://"] {
        if let Some(rest) = url.strip_prefix(s) {
            return Some((&url[..s.len()], rest));
        }
    }
    None
}

fn split_host_port(hp: &str) -> (&str, Option<&str>) {
    if let Some(rest) = hp.strip_prefix('[')
        && let Some(end) = rest.find(']')
    {
        let host = &rest[..end];
        let port = rest[end + 1..].strip_prefix(':');
        return (host, port);
    }
    match hp.rsplit_once(':') {
        Some((h, p)) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => (h, Some(p)),
        _ => (hp, None),
    }
}

fn is_loopback(h: &str) -> bool {
    matches!(h, "localhost" | "127.0.0.1" | "0.0.0.0" | "::1")
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn kind_at(line: &str, idx: usize) -> Option<TokenKind> {
        find_token(line, idx).map(|t| t.kind)
    }

    #[test]
    fn relative_with_separator() {
        let t = find_token("see docs/divergences.md now", 8).unwrap();
        assert_eq!(t.kind, TokenKind::Relative);
        assert_eq!(t.text, "docs/divergences.md");
        assert_eq!(t.line, None);
    }

    #[test]
    fn trailing_emdash_and_spaces_are_not_captured() {
        // The screenshot layout: "src/io/gvcf_writer.cpp        — BG ..."
        let line = "src/io/gvcf_writer.cpp        — BG block combiner";
        let t = find_token(line, 4).unwrap();
        assert_eq!(t.text, "src/io/gvcf_writer.cpp");
    }

    #[test]
    fn directory_trailing_slash_kept() {
        let t = find_token("tests/consistency/logs/ has logs", 2).unwrap();
        assert_eq!(t.text, "tests/consistency/logs/");
        assert_eq!(t.kind, TokenKind::Relative);
    }

    #[test]
    fn line_col_suffix_peeled() {
        let t = find_token("at src/main.rs:42:10 here", 3).unwrap();
        assert_eq!(t.text, "src/main.rs");
        assert_eq!(t.line, Some(42));
    }

    #[test]
    fn trailing_period_then_line() {
        let t = find_token("edit src/main.rs:42.", 6).unwrap();
        assert_eq!(t.text, "src/main.rs");
        assert_eq!(t.line, Some(42));
    }

    #[test]
    fn absolute_posix_and_windows() {
        assert_eq!(kind_at("/home/me/x.txt", 1), Some(TokenKind::AbsPosix));
        assert_eq!(
            kind_at(r"C:\Users\me\a.png", 1),
            Some(TokenKind::AbsWindows)
        );
        assert_eq!(kind_at("C:/Users/me/a.png", 1), Some(TokenKind::AbsWindows));
    }

    #[test]
    fn tilde_path() {
        let t = find_token("~/code/x.rs", 0).unwrap();
        assert_eq!(t.kind, TokenKind::Tilde);
        assert_eq!(t.text, "~/code/x.rs");
    }

    #[test]
    fn quoted_path_with_spaces() {
        let line = r#"open "my dir/a b.txt" please"#;
        let t = find_token(line, 10).unwrap();
        assert_eq!(t.text, "my dir/a b.txt");
    }

    #[test]
    fn quoted_absolute_path_with_spaces_stays_one_token() {
        let line = r#"open "/home/my report.md" please"#;
        let t = find_token(line, 14).unwrap();
        assert_eq!(t.kind, TokenKind::AbsPosix);
        assert_eq!(t.text, "/home/my report.md");
    }

    #[test]
    fn http_url_keeps_port_and_query() {
        let t = find_token("see http://localhost:3000/x?q=1 ok", 10).unwrap();
        assert_eq!(t.kind, TokenKind::WebUrl);
        assert_eq!(t.text, "http://localhost:3000/x?q=1");
    }

    #[test]
    fn http_url_stops_before_glued_fullwidth_paren_aside() {
        let line = "评估完成：http://192.168.1.69:9661/report.html（已挂到 references.html 索引）";
        let t = find_token(line, click_in(line, "192.168")).unwrap();
        assert_eq!(t.kind, TokenKind::WebUrl);
        assert_eq!(t.text, "http://192.168.1.69:9661/report.html");
    }

    #[test]
    fn file_uri() {
        let t = find_token("file:///home/me/x.txt", 0).unwrap();
        assert_eq!(t.kind, TokenKind::FileUri);
    }

    #[test]
    fn rejects_bare_word_and_endash_range() {
        assert_eq!(find_token("the harness ran", 5), None); // no separator
        assert_eq!(find_token("phases M0–M9 froze", 7), None); // en-dash, no sep
        assert_eq!(find_token("a b c", 1), None); // whitespace at idx
    }

    #[test]
    fn strips_agent_tool_call_wrapper() {
        // Claude Code / agent tool-call rendering: `Update(<path>)`.
        let t = find_token("⏺ Update(crates/muxdock/src/main.rs)", 12).unwrap();
        assert_eq!(t.kind, TokenKind::Relative);
        assert_eq!(t.text, "crates/muxdock/src/main.rs");
        // With a line suffix inside the parens.
        let t = find_token("Read(src/lib.rs:10)", 6).unwrap();
        assert_eq!(t.text, "src/lib.rs");
        assert_eq!(t.line, Some(10));
    }

    #[test]
    fn cjk_ideographic_comma_is_a_token_boundary() {
        // Real case: a `、`-separated list of files in CJK prose. Clicking the
        // first item must yield just `scripts/…py`, not `…py、.docx、HTML`.
        let line = "本轮新增的 scripts/generate_param_word.py、.docx、HTML 文档、references.html";
        let t = find_token(line, 15).unwrap();
        assert_eq!(t.kind, TokenKind::Relative);
        assert_eq!(t.text, "scripts/generate_param_word.py");
    }

    #[test]
    fn cjk_separators_break_the_token() {
        assert_eq!(
            find_token("见 src/a.rs、src/b.rs", 3).unwrap().text,
            "src/a.rs"
        );
        assert_eq!(
            find_token("改 docs/x.md，然后", 3).unwrap().text,
            "docs/x.md"
        );
        assert_eq!(find_token("看 lib/y.py。完成", 3).unwrap().text, "lib/y.py");
    }

    #[test]
    fn ascii_comma_before_glued_prose_ends_a_complete_path() {
        // Real case: Chinese prose used an ASCII comma without a following
        // space. The whitespace span used to swallow the prose into the path
        // and attempted to open a non-existent `...md,确认后...` file.
        let line = "docs/superpowers/specs/2026-07-20-report-export-design.md,确认后我转 writing-plans 出实施计划";
        let t = find_token(line, click_in(line, "report-export")).unwrap();
        assert_eq!(t.kind, TokenKind::Relative);
        assert_eq!(
            t.text,
            "docs/superpowers/specs/2026-07-20-report-export-design.md"
        );

        let t = find_token("src/main.rs:42,确认后继续", 4).unwrap();
        assert_eq!(t.text, "src/main.rs");
        assert_eq!(t.line, Some(42));
    }

    #[test]
    fn ascii_comma_inside_filename_stem_is_kept() {
        let t = find_token("open docs/report,final.md now", 12).unwrap();
        assert_eq!(t.text, "docs/report,final.md");

        let t = find_token("see https://example.test/report.md,part next", 10).unwrap();
        assert_eq!(t.text, "https://example.test/report.md,part");
    }

    #[test]
    fn parenthesized_file_before_prose_uses_only_the_ssh_project_path() {
        let path = "script/demo_report/results/index.html";
        let line = format!("离线回测网页 ({path})已经可以打开");
        let token = find_token(&line, click_in(&line, "index.html")).unwrap();
        assert_eq!(token.text, path);
        assert_eq!(
            crate::pathfind::search_hint(&token).unwrap().captured,
            "index.html"
        );
        let ssh = LinkTarget::Remote {
            host_arg: "demo-host".into(),
            port: None,
            project_path: "/work/demo".into(),
        };
        assert_eq!(
            resolve(&token, &ssh),
            ResolvedOpen::RemotePath {
                host_arg: "demo-host".into(),
                port: None,
                remote_abs: format!("/work/demo/{path}"),
            }
        );
        assert_eq!(find_token(&line, click_in(&line, "已经")), None);
        let links = links_from_cells(&cells_of(&line), |_| unreachable!());
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].token, token);
        let start = "离线回测网页 (".chars().count();
        assert_eq!(
            (links[0].start_col, links[0].end_col),
            (start, start + path.len())
        );
    }

    #[test]
    fn parenthesized_file_keeps_nested_groups_and_line_numbers() {
        for line in [
            "(out/report(2).html:42:3)已经生成",
            "（out/report(2).html:42:3）可查看",
        ] {
            let token = find_token(line, click_in(line, "report")).unwrap();
            assert_eq!(token.text, "out/report(2).html");
            assert_eq!(token.line, Some(42));
        }
        let filename = "（notes.md）归档.html";
        assert_eq!(find_token(filename, 2).unwrap().text, filename);
    }

    #[test]
    fn glued_synced_status_after_extension_ends_the_complete_path() {
        // Reported 2026-08-25: the agent emitted a slash-prefixed Windows path
        // followed immediately by the CJK status text `已同步`. The whitespace
        // span swallowed that status and local open reported the combined name
        // as missing even though the `.json` file existed.
        let line = "  - /D:/项目资料/2026年/2026年演示改造项目/00-项目总清单/99-账号密码与凭据-受限/样例2026账号凭据.private.json已同步";
        let expected = "/D:/项目资料/2026年/2026年演示改造项目/00-项目总清单/99-账号密码与凭据-受限/样例2026账号凭据.private.json";
        let t = find_token(line, click_in(line, "样例2026")).unwrap();

        assert_eq!(t.kind, TokenKind::AbsPosix);
        assert_eq!(t.text, expected);
        assert_eq!(
            local_absolute_text(&t.text, t.kind, '\\'),
            expected.strip_prefix('/').unwrap()
        );
    }

    #[test]
    fn synced_text_before_the_final_extension_stays_in_the_filename() {
        let line = "D:/项目资料/样例2026账号凭据.private.json已同步.backup";
        let t = find_token(line, click_in(line, "已同步")).unwrap();

        assert_eq!(t.kind, TokenKind::AbsWindows);
        assert_eq!(t.text, line);
    }

    #[test]
    fn strips_trailing_unclosed_fullwidth_paren_annotation() {
        // Real case (CJK deliverable + size annotation, no ASCII space before
        // `（`): `…docx（41 KB）`. The whitespace-delimited token is
        // `…docx（41` (the `）` is past the space). The balanced
        // `（送软件供应商确认）` inside the name must survive; only the trailing
        // unclosed `（41` is stripped.
        let line = "  doc/参数取值方法说明（送软件供应商确认）-20260618.docx（41 KB）";
        let t = find_token(line, 29).unwrap();
        assert_eq!(t.kind, TokenKind::Relative);
        assert_eq!(
            t.text,
            "doc/参数取值方法说明（送软件供应商确认）-20260618.docx"
        );
    }

    #[test]
    fn balanced_fullwidth_parens_in_name_are_kept() {
        // No trailing annotation — a fully balanced `（…）` is part of the name.
        let t = find_token("docs/界定（初稿）.md", 3).unwrap();
        assert_eq!(t.text, "docs/界定（初稿）.md");
    }

    #[test]
    fn strips_trailing_balanced_fullwidth_annotation_after_ext() {
        // Real case (nova /git/plan): a **no-space** full-width size annotation
        // glued after the extension — `…docx（248K）`. Unlike the spaced
        // `（41 KB）` (whose internal space splits the whitespace token to a
        // dangling `（41`), `（248K）` stays *balanced* and was kept, so the path
        // resolved to a non-existent file and left-click did nothing. The
        // trailing `（…）` after a complete `.docx` is an aside and must be peeled,
        // while the name-internal `（看图说明）` (before the ext) is preserved.
        let line = "  doc/流程梳理-还没弄明白的检查项（看图说明）-20260625.docx（248K）";
        let t = find_token(line, 25).unwrap();
        assert_eq!(t.kind, TokenKind::Relative);
        assert_eq!(
            t.text,
            "doc/流程梳理-还没弄明白的检查项（看图说明）-20260625.docx"
        );
    }

    /// Char index of the first byte of `needle` within `line` (CJK-safe — byte
    /// offset → char offset), for clicking inside a known substring.
    fn click_in(line: &str, needle: &str) -> usize {
        let byte = line.find(needle).unwrap();
        line[..byte].chars().count() + 1
    }

    #[test]
    fn fullwidth_paren_group_opening_recovers_inner_filename() {
        // Real case: an agent lists two bare filenames inside a full-width paren
        // group `（A + B）` after a directory word. The `（` spans the
        // whitespace-split token, so clicking the first file yields the token
        // `scratchpad（analyze_history.py`. The unclosed `（…` looks like a
        // trailing annotation, but the head `scratchpad` is a plain word (not a
        // path) and the file lives *inside* the parens — recover it as a bare
        // filename so the project search can find it.
        let line = "分析脚本在 scratchpad（analyze_history.py + gen_report.py），只读";
        let t = find_token(line, click_in(line, "analyze_history")).unwrap();
        assert_eq!(t.kind, TokenKind::Filename);
        assert_eq!(t.text, "analyze_history.py");
    }

    #[test]
    fn fullwidth_paren_group_closing_strips_dangling_close() {
        // Same construct, second file: the token is `gen_report.py）` — a trailing
        // **dangling** full-width close paren (its `（` lived in the opening token).
        // It is in neither TRAILING_PUNCT nor any balanced peeler, so it poisoned
        // the extension and the file was unclickable. Strip the unmatched close.
        let line = "分析脚本在 scratchpad（analyze_history.py + gen_report.py），只读";
        let t = find_token(line, click_in(line, "gen_report")).unwrap();
        assert_eq!(t.kind, TokenKind::Filename);
        assert_eq!(t.text, "gen_report.py");
    }

    #[test]
    fn trailing_balanced_paren_without_extension_is_kept() {
        // A trailing balanced group not preceded by a recognized extension is a
        // real name part (a directory `data（v2）`), not a size/note aside — keep it.
        let t = find_token("see out/data（v2） done", 4).unwrap();
        assert_eq!(t.text, "out/data（v2）");
    }

    #[test]
    fn strips_trailing_ascii_line_annotation() {
        // Real case (homebox /git/mytrade): a CJK "(178 行)" line aside appended
        // with **ASCII** parens — `file.md(178 行)`. The space before `行` splits
        // the whitespace token to `file.md(178`, leaving a dangling ASCII `(`
        // that must be peeled (the full-width peeler missed it) so the path
        // resolves instead of flashing "not found".
        let line = "  docs/plans/2026-06-25-cache-pool-open-validation.md(178 行), 后续";
        let t = find_token(line, 20).unwrap();
        assert_eq!(t.kind, TokenKind::Relative);
        assert_eq!(
            t.text,
            "docs/plans/2026-06-25-cache-pool-open-validation.md"
        );
    }

    #[test]
    fn strips_unclosed_ascii_paren_after_trailing_close_is_peeled() {
        // No space: `docs/x.md(178)` — TRAILING_PUNCT eats the `)` first, leaving
        // the now-unclosed `(178`, which the paren peeler then strips.
        let t = find_token("see docs/x.md(178) here", 8).unwrap();
        assert_eq!(t.text, "docs/x.md");
    }

    #[test]
    fn balanced_ascii_parens_in_name_are_kept() {
        // A real `file(1).txt` suffix is balanced (depth returns to 0) and must
        // survive — only a *dangling* open group is truncated.
        let t = find_token("out/report(1).txt done", 4).unwrap();
        assert_eq!(t.text, "out/report(1).txt");
    }

    #[test]
    fn strips_leading_at_mention_sigil() {
        // muxdock injects pasted/dropped files as an `@<ref>` mention; the agent
        // echoes it verbatim. Ctrl-clicking it must resolve the path WITHOUT the
        // leading `@` (else a remote join yields `/proj/@.muxdock/...` → not found).
        let t = find_token("@.muxdock/upload/muxdock-paste-1781744236010-0.png", 5).unwrap();
        assert_eq!(t.kind, TokenKind::Relative);
        assert_eq!(t.text, ".muxdock/upload/muxdock-paste-1781744236010-0.png");
    }

    #[test]
    fn at_mention_resolves_to_real_remote_path() {
        // The reported bug: clicking `@.muxdock/upload/x.png` in an SSH session
        // must stat `/git/plan/.muxdock/upload/x.png`, not `/git/plan/@.muxdock/...`.
        let token = find_token("@.muxdock/upload/x.png", 5).unwrap();
        let target = LinkTarget::Remote {
            host_arg: "nova".into(),
            port: None,
            project_path: "/git/plan".into(),
        };
        assert_eq!(
            resolve(&token, &target),
            ResolvedOpen::RemotePath {
                host_arg: "nova".into(),
                port: None,
                remote_abs: "/git/plan/.muxdock/upload/x.png".into(),
            }
        );
    }

    #[test]
    fn legacy_doyen_at_mention_still_resolves() {
        // Pre-rename transcripts may still contain old attachment mentions. New
        // writes use `.muxdock`, but old echoed paths should remain clickable.
        let token = find_token("@.doyen/upload/x.png", 5).unwrap();
        let target = LinkTarget::Remote {
            host_arg: "nova".into(),
            port: None,
            project_path: "/git/plan".into(),
        };
        assert_eq!(token.text, ".doyen/upload/x.png");
        assert_eq!(
            resolve(&token, &target),
            ResolvedOpen::RemotePath {
                host_arg: "nova".into(),
                port: None,
                remote_abs: "/git/plan/.doyen/upload/x.png".into(),
            }
        );
    }

    #[test]
    fn at_mention_without_separator_is_still_rejected() {
        // `@alice` is a username mention, not a path — stripping `@` leaves a
        // bare word, which classify_path rejects.
        assert_eq!(find_token("@alice please review", 2), None);
    }

    #[test]
    fn call_prefix_strip_does_not_create_false_paths() {
        // No path separator after stripping → still rejected (not a path).
        assert_eq!(find_token("print(x)", 6), None);
        // A plain path with no wrapper is untouched.
        assert_eq!(find_token("src/main.rs", 0).unwrap().text, "src/main.rs");
        // Windows drive path is untouched (`:` follows the letter, not `(`).
        assert_eq!(
            find_token(r"C:\a\b", 1).unwrap().kind,
            TokenKind::AbsWindows
        );
    }

    #[test]
    fn slash_token_without_extension_is_relative() {
        // `GQ/PL` IS path-shaped; the existence check (not find_token) filters it.
        assert_eq!(kind_at("GQ/PL emission", 0), Some(TokenKind::Relative));
    }

    #[test]
    fn empty_and_whitespace_lines_yield_none() {
        assert_eq!(find_token("", 0), None);
        assert_eq!(find_token("   ", 1), None);
    }

    #[test]
    fn char_idx_past_end_clamps_to_last_token() {
        // Oversized index clamps to the last char, still finding the path.
        assert_eq!(find_token("src/x.rs", 9999), find_token("src/x.rs", 7));
        assert!(find_token("src/x.rs", 9999).is_some());
    }

    #[test]
    fn line_zero_suffix_is_not_treated_as_line() {
        let t = find_token("see src/main.rs:0 ok", 5).unwrap();
        // `:0` is not a valid 1-based line, so it stays part of the path text.
        assert_eq!(t.line, None);
    }

    fn cells_of(text: &str) -> Vec<Cell> {
        text.chars()
            .map(|ch| Cell {
                ch,
                width: 1,
                ..Cell::default()
            })
            .collect()
    }

    #[test]
    fn line_from_cells_maps_column_to_char() {
        let cells = cells_of("docs/x.md");
        let (line, idx) = line_from_cells(&cells, 5);
        assert_eq!(line, "docs/x.md");
        assert_eq!(idx, 5);
        assert_eq!(line.chars().nth(idx), Some('x'));
    }

    #[test]
    fn line_from_cells_skips_continuation_and_maps_wide() {
        // A wide glyph: width-2 cell followed by a width-0 continuation.
        let cells = vec![
            Cell {
                ch: 'a',
                width: 1,
                ..Cell::default()
            },
            Cell {
                ch: '中',
                width: 2,
                ..Cell::default()
            },
            Cell {
                ch: '\0',
                width: 0,
                ..Cell::default()
            },
            Cell {
                ch: 'b',
                width: 1,
                ..Cell::default()
            },
        ];
        let (line, _) = line_from_cells(&cells, 0);
        assert_eq!(line, "a中b");
        // Column 1 and 2 both belong to the wide glyph (char index 1).
        assert_eq!(line_from_cells(&cells, 1).1, 1);
        assert_eq!(line_from_cells(&cells, 2).1, 1);
        // Column 3 is 'b' (char index 2).
        assert_eq!(line_from_cells(&cells, 3).1, 2);
    }

    #[test]
    fn line_from_cells_handles_concatenated_wrapped_rows() {
        // A path that soft-wrapped: row 1 "docs/a/b" (cols 0..8) + row 2
        // "c/d.md" (cols 8..14), concatenated into one logical run. A column
        // in the second-row region must map across the boundary.
        let mut cells = cells_of("docs/a/b");
        cells.extend(cells_of("c/d.md"));
        let (line, idx) = line_from_cells(&cells, 9);
        assert_eq!(line, "docs/a/bc/d.md");
        assert_eq!(line.chars().nth(idx), Some('/')); // concatenated col 9
        // find_token over the reassembled line recovers the whole path.
        assert_eq!(find_token(&line, idx).unwrap().text, "docs/a/bc/d.md");
    }

    #[test]
    fn links_from_cells_maps_plain_path_to_cell_span() {
        let cells: Vec<Cell> = "see src/main.rs:42 now"
            .chars()
            .map(|ch| Cell {
                ch,
                width: 1,
                ..Cell::default()
            })
            .collect();
        let links = links_from_cells(&cells, |_| String::new());
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].token.text, "src/main.rs");
        assert_eq!(links[0].token.line, Some(42));
        assert_eq!(
            &cells[links[0].start_col..links[0].end_col]
                .iter()
                .map(|c| c.ch)
                .collect::<String>(),
            "src/main.rs"
        );
    }

    #[test]
    fn links_from_cells_handles_quoted_path_with_spaces() {
        let cells: Vec<Cell> = "open \"docs/my report.md\" next"
            .chars()
            .map(|ch| Cell {
                ch,
                width: 1,
                ..Cell::default()
            })
            .collect();
        let links = links_from_cells(&cells, |_| String::new());
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].token.text, "docs/my report.md");
        assert_eq!(links[0].start_col, 6);
        assert_eq!(links[0].end_col, 23);
    }

    #[test]
    fn shell_command_quotes_only_underline_the_embedded_paths() {
        let line = "Bash(until timeout 15 ssh -o BatchMode=yes me@192.168.1.20 'grep -q \"CHAIN DONE\" /home/me/job/run20.log'; do sleep 30; done; timeout 15 ssh -o BatchMode=yes me@192.168.1.20 'cat /home/me/job/run20.log')";
        let cells: Vec<Cell> = line
            .chars()
            .map(|ch| Cell {
                ch,
                width: 1,
                ..Cell::default()
            })
            .collect();
        let links = links_from_cells(&cells, |_| String::new());

        assert_eq!(
            links
                .iter()
                .map(|link| (link.token.text.as_str(), link.start_col, link.end_col))
                .collect::<Vec<_>>(),
            vec![
                ("/home/me/job/run20.log", 81, 103),
                ("/home/me/job/run20.log", 178, 200),
            ]
        );
        assert!(find_token(line, 60).is_none());
        assert_eq!(find_token(line, 81).unwrap().text, "/home/me/job/run20.log");
    }

    #[test]
    fn links_from_cells_prefers_osc8_span_over_text_detection() {
        let mut cells: Vec<Cell> = "example"
            .chars()
            .map(|ch| Cell {
                ch,
                width: 1,
                ..Cell::default()
            })
            .collect();
        for cell in &mut cells {
            cell.link_id = 7;
        }
        let links = links_from_cells(&cells, |id| {
            assert_eq!(id, 7);
            "https://example.com".to_string()
        });
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].token.kind, TokenKind::WebUrl);
        assert_eq!(links[0].start_col, 0);
        assert_eq!(links[0].end_col, 7);
    }

    #[test]
    fn persistent_underline_skips_directories_and_slash_commands() {
        for (kind, text) in [
            (TokenKind::AbsPosix, "/git/mytrade"),
            (TokenKind::AbsWindows, r"D:\git\muxdock"),
            (TokenKind::AbsPosix, "/model"),
            (TokenKind::Relative, "crates/muxdock-core"),
            (TokenKind::FileUri, "file:///git/mytrade"),
        ] {
            assert!(
                !shows_persistent_underline(&tok(kind, text)),
                "{text} should stay clickable without a persistent underline"
            );
        }
    }

    #[test]
    fn persistent_underline_keeps_urls_and_file_shaped_paths() {
        for (kind, text) in [
            (TokenKind::WebUrl, "https://example.com/docs"),
            (TokenKind::Filename, "README.md"),
            (TokenKind::Relative, "src/main.rs"),
            (TokenKind::AbsWindows, r"D:\git\muxdock\README.md"),
            (TokenKind::AbsPosix, "/git/mytrade/report.docx"),
            (TokenKind::FileUri, "file:///git/mytrade/report.docx"),
        ] {
            assert!(
                shows_persistent_underline(&tok(kind, text)),
                "{text} should keep its persistent underline"
            );
        }

        let mut extensionless_file_with_line = tok(TokenKind::AbsPosix, "/etc/hosts");
        extensionless_file_with_line.line = Some(12);
        assert!(shows_persistent_underline(&extensionless_file_with_line));
    }

    #[test]
    fn token_from_uri_classifies() {
        assert_eq!(
            token_from_uri("https://x.com/a").unwrap().kind,
            TokenKind::WebUrl
        );
        assert_eq!(
            token_from_uri("file:///home/x").unwrap().kind,
            TokenKind::FileUri
        );
        assert_eq!(token_from_uri("mailto:a@b.com"), None);
    }

    #[test]
    fn codex_sandbox_title_and_uri_open_the_same_absolute_ssh_file() {
        use crate::vt::{ScreenBuffer, ScreenSize, VtParser};

        let title = "点击打开虚构钢厂排产演示";
        let uri = "sandbox:/mnt/data/plan-synthetic-demo-20261227.html";
        let line = format!("• {title} ({uri})。");
        let mut parser = VtParser::new(ScreenBuffer::new(ScreenSize { cols: 100, rows: 1 }));
        parser.feed(line.as_bytes());
        let screen = parser.into_sink();
        let cells: Vec<_> = (0..100).map(|col| *screen.cell(0, col)).collect();
        let links = links_from_cells(&cells, |_| unreachable!());
        let title_end = 2 + title.chars().count() * 2;
        let uri_start = title_end + 2;
        assert_eq!(
            links
                .iter()
                .map(|l| (l.start_col, l.end_col))
                .collect::<Vec<_>>(),
            [(2, title_end), (uri_start, uri_start + uri.len())]
        );
        let ssh = LinkTarget::Remote {
            host_arg: "demo-host".into(),
            port: Some(2222),
            project_path: "/work/demo".into(),
        };
        for link in links {
            assert!(shows_persistent_underline(&link.token));
            for col in link.start_col..link.end_col {
                let (text, idx) = line_from_cells(&cells, col);
                assert_eq!(find_token(&text, idx).as_ref(), Some(&link.token));
            }
            assert_eq!(crate::pathfind::search_hint(&link.token), None);
            assert_eq!(
                resolve(&link.token, &ssh),
                ResolvedOpen::RemotePath {
                    host_arg: "demo-host".into(),
                    port: Some(2222),
                    remote_abs: "/mnt/data/plan-synthetic-demo-20261227.html".into(),
                }
            );
        }
        assert!(find_token(&line, 2 + title.chars().count()).is_none());
    }

    #[test]
    fn sandbox_links_accept_plain_and_markdown_only_on_ssh() {
        let uri = "sandbox:/mnt/data/demo.html";
        let token = token_from_uri(uri).unwrap();
        assert_eq!(find_token(uri, 0).unwrap(), token);
        let markdown = format!("see [Demo page]({uri})");
        for part in ["Demo", "page", "sandbox:", "demo.html"] {
            assert_eq!(
                find_token(&markdown, click_in(&markdown, part)).unwrap(),
                token
            );
        }
        assert_eq!(find_token(&markdown, 0), None);
        for target in [
            LinkTarget::Local {
                cwd: "/work".into(),
            },
            LinkTarget::Relay,
            LinkTarget::Unsupported,
        ] {
            assert_eq!(resolve(&token, &target), ResolvedOpen::Unsupported);
        }
        for bad in [
            "sandbox:/",
            "sandbox:relative/demo.html",
            "sandbox://other/demo.html",
        ] {
            assert_eq!(token_from_uri(bad), None);
            assert_eq!(find_token(bad, 0), None);
        }
    }

    #[test]
    fn sandbox_captions_keep_distinct_targets_and_respect_osc8() {
        use crate::vt::{ScreenBuffer, ScreenSize, VtParser};

        let line = "First (sandbox:/mnt/data/a(2).html) Second (sandbox:/mnt/data/b.html)";
        assert_eq!(
            find_token(line, 0).unwrap().text,
            "sandbox:/mnt/data/a(2).html"
        );
        assert_eq!(
            find_token(line, click_in(line, "Second")).unwrap().text,
            "sandbox:/mnt/data/b.html"
        );
        let explicit = "sandbox:/mnt/data/explicit.html";
        let mut parser = VtParser::new(ScreenBuffer::new(ScreenSize { cols: 80, rows: 1 }));
        parser.feed(format!("\x1b]8;;{explicit}\x1b\\First\x1b]8;;\x1b\\").as_bytes());
        parser.feed(&line.as_bytes()["First".len()..]);
        let screen = parser.into_sink();
        let cells: Vec<_> = (0..80).map(|col| *screen.cell(0, col)).collect();
        let links = links_from_cells(&cells, |id| screen.hyperlink_uri(id).to_owned());
        assert_eq!(links.len(), 4);
        assert_eq!(links[0].token, token_from_uri(explicit).unwrap());
        assert_eq!((links[0].start_col, links[0].end_col), (0, 5));
        assert_eq!(links[1].token.text, "sandbox:/mnt/data/a(2).html");
        assert_eq!(links[2].token, links[3].token);
        assert_eq!(
            find_token("notes.md (sandbox:/mnt/data/demo.html)", 0)
                .unwrap()
                .text,
            "notes.md"
        );
    }

    fn tok(kind: TokenKind, text: &str) -> Token {
        Token {
            kind,
            text: text.to_string(),
            line: None,
        }
    }

    #[test]
    fn resolve_relative_local_joins_cwd() {
        let target = LinkTarget::Local {
            cwd: "/proj".into(),
        };
        let r = resolve(&tok(TokenKind::Relative, "docs/x.md"), &target);
        assert_eq!(
            r,
            ResolvedOpen::LocalPath(PathBuf::from("/proj").join("docs/x.md"))
        );
    }

    #[test]
    fn resolve_relative_remote_posix_join() {
        let target = LinkTarget::Remote {
            host_arg: "me@h".into(),
            port: Some(2222),
            project_path: "/home/me/proj".into(),
        };
        let r = resolve(&tok(TokenKind::Relative, "./src/a.rs"), &target);
        assert_eq!(
            r,
            ResolvedOpen::RemotePath {
                host_arg: "me@h".into(),
                port: Some(2222),
                remote_abs: "/home/me/proj/src/a.rs".into(),
            }
        );
    }

    #[test]
    fn resolve_absolute_passthrough() {
        let local = LinkTarget::Local {
            cwd: "/proj".into(),
        };
        assert_eq!(
            resolve(&tok(TokenKind::AbsPosix, "/etc/hosts"), &local),
            ResolvedOpen::LocalPath(PathBuf::from("/etc/hosts"))
        );
        let remote = LinkTarget::Remote {
            host_arg: "h".into(),
            port: None,
            project_path: "/p".into(),
        };
        assert!(matches!(
            resolve(&tok(TokenKind::AbsPosix, "/etc/hosts"), &remote),
            ResolvedOpen::RemotePath { remote_abs, .. } if remote_abs == "/etc/hosts"
        ));
    }

    #[test]
    fn slash_prefixed_windows_drive_is_normalized_only_for_windows_local() {
        let text = "/C:/Users/Administrator/Desktop/report.pptx";
        assert_eq!(
            local_absolute_text(text, TokenKind::AbsPosix, '\\'),
            "C:/Users/Administrator/Desktop/report.pptx"
        );
        assert_eq!(local_absolute_text(text, TokenKind::AbsPosix, '/'), text);
        assert_eq!(local_absolute_text(text, TokenKind::AbsWindows, '\\'), text);
    }

    #[test]
    fn slash_prefixed_windows_drive_stays_posix_for_remote_target() {
        let target = LinkTarget::Remote {
            host_arg: "h".into(),
            port: None,
            project_path: "/p".into(),
        };
        assert_eq!(
            resolve(
                &tok(TokenKind::AbsPosix, "/C:/Users/me/report.pptx"),
                &target
            ),
            ResolvedOpen::RemotePath {
                host_arg: "h".into(),
                port: None,
                remote_abs: "/C:/Users/me/report.pptx".into(),
            }
        );
    }

    #[test]
    fn resolve_url_passes_through_for_app_rewrite() {
        let remote = LinkTarget::Remote {
            host_arg: "h".into(),
            port: None,
            project_path: "/p".into(),
        };
        assert_eq!(
            resolve(&tok(TokenKind::WebUrl, "http://localhost:3000"), &remote),
            ResolvedOpen::Url("http://localhost:3000".into())
        );
    }

    #[test]
    fn resolve_relay_defers_cleaned_path_token_to_host() {
        let mut token = tok(TokenKind::Relative, "docs/report.pdf");
        token.line = Some(42);

        assert_eq!(
            resolve(&token, &LinkTarget::Relay),
            ResolvedOpen::RelayPath(token)
        );
    }

    #[test]
    fn resolve_relay_defers_file_uri_but_not_web_url() {
        let file = tok(TokenKind::FileUri, "file:///home/me/report.pdf");
        assert_eq!(
            resolve(&file, &LinkTarget::Relay),
            ResolvedOpen::RelayPath(file)
        );
        assert_eq!(
            resolve(
                &tok(TokenKind::WebUrl, "https://example.com/report"),
                &LinkTarget::Relay
            ),
            ResolvedOpen::Url("https://example.com/report".into())
        );
    }

    #[test]
    fn resolve_unsupported_target() {
        assert_eq!(
            resolve(&tok(TokenKind::Relative, "a/b"), &LinkTarget::Unsupported),
            ResolvedOpen::Unsupported
        );
    }

    #[test]
    fn file_uri_posix_local() {
        let local = LinkTarget::Local {
            cwd: "/proj".into(),
        };
        assert_eq!(
            resolve(&tok(TokenKind::FileUri, "file:///home/me/x"), &local),
            ResolvedOpen::LocalPath(PathBuf::from("/home/me/x"))
        );
    }

    #[test]
    fn posix_join_basics() {
        assert_eq!(posix_join("/a/", "/b"), "/a/b");
        assert_eq!(posix_join("/a", "b/c"), "/a/b/c");
        assert_eq!(posix_join("", "b"), "/b");
    }

    #[test]
    fn rewrite_loopback_swaps_host_keeps_rest() {
        assert_eq!(
            rewrite_loopback("http://localhost:3000/x?q=1#f", "h.example.com"),
            "http://h.example.com:3000/x?q=1#f"
        );
        assert_eq!(rewrite_loopback("http://127.0.0.1/p", "h"), "http://h/p");
        assert_eq!(
            rewrite_loopback("http://[::1]:8080/a", "h"),
            "http://h:8080/a"
        );
        assert_eq!(
            rewrite_loopback("http://user@localhost:5/p", "h"),
            "http://user@h:5/p"
        );
    }

    #[test]
    fn rewrite_loopback_leaves_others_untouched() {
        assert_eq!(
            rewrite_loopback("https://example.com/x", "h"),
            "https://example.com/x"
        );
        assert_eq!(
            rewrite_loopback("ftp://localhost/x", "h"),
            "ftp://localhost/x"
        );
    }

    #[test]
    fn bare_filename_with_extension_is_clickable() {
        let t = find_token("see references.html now", 5).unwrap();
        assert_eq!(t.kind, TokenKind::Filename);
        assert_eq!(t.text, "references.html");

        let t = find_token("generate_param_word.py failed", 3).unwrap();
        assert_eq!(t.kind, TokenKind::Filename);
        assert_eq!(t.text, "generate_param_word.py");
    }

    #[test]
    fn bare_word_without_extension_is_still_rejected() {
        assert_eq!(find_token("the harness ran", 1), None); // no dot
        assert_eq!(find_token("see Makefile here", 5), None); // no extension
        assert_eq!(find_token("done end. now", 5), None); // empty ext
        assert_eq!(find_token("bumped v1.2 today", 8), None); // numeric-only ext
    }

    #[test]
    fn bare_local_directory_name_is_only_an_explicit_candidate() {
        let line = "重复文件已经移至：重复文件_待确认_20260807，目录内共 180 个文件";
        let idx = click_in(line, "重复文件_待确认_20260807");

        assert_eq!(find_token(line, idx), None);
        assert_eq!(
            find_bare_directory_candidate(line, idx),
            Some(tok(TokenKind::Relative, "重复文件_待确认_20260807"))
        );
    }

    #[test]
    fn quoted_bare_directory_with_spaces_is_a_candidate() {
        let line = "open directory \"duplicate files\" now";
        let idx = click_in(line, "duplicate");

        assert_eq!(find_token(line, idx), None);
        assert_eq!(
            find_bare_directory_candidate(line, idx),
            Some(tok(TokenKind::Relative, "duplicate files"))
        );
    }

    #[test]
    fn unquoted_spaced_path_candidates_recover_the_full_codex_status_directory() {
        let line = r"gpt-5.6-terra medium  ~\Desktop\打印资料 yy";
        let expected = tok(TokenKind::Tilde, r"~\Desktop\打印资料 yy");

        for clicked in ["打印资料", "yy"] {
            let candidates = find_spaced_path_candidates(line, click_in(line, clicked));
            assert_eq!(candidates.first(), Some(&expected), "clicked {clicked}");
        }
    }

    #[test]
    fn spaced_path_candidates_do_not_swallow_prompt_prose_before_the_path() {
        let line = r"status ready  ~\Desktop\print data";
        let candidates = find_spaced_path_candidates(line, click_in(line, "print"));

        assert_eq!(
            candidates.first(),
            Some(&tok(TokenKind::Tilde, r"~\Desktop\print data"))
        );
        assert!(
            candidates
                .iter()
                .all(|token| !token.text.starts_with("status"))
        );
    }

    #[test]
    fn decimal_durations_are_not_clickable_filenames() {
        assert_eq!(find_token("3 passed in 0.12s", 14), None);
        assert_eq!(find_token("elapsed 1.23ms total", 10), None);
    }

    #[test]
    fn code_member_chains_are_not_clickable_filenames() {
        assert_eq!(
            find_token("Path(__file__).resolve().parent.parent", 8),
            None
        );
        assert_eq!(
            find_token("str(Path(__file__).resolve().parent.parent))", 14),
            None
        );
    }

    #[test]
    fn link_action_none_without_open_modifier() {
        assert_eq!(link_action(false, false, false), LinkAction::None);
        // Shift alone is not an activation modifier.
        assert_eq!(link_action(false, false, true), LinkAction::None);
    }

    #[test]
    fn link_action_open_with_ctrl_or_logo_no_shift() {
        assert_eq!(link_action(true, false, false), LinkAction::Open);
        assert_eq!(link_action(false, true, false), LinkAction::Open);
    }

    #[test]
    fn link_action_share_with_open_modifier_and_shift() {
        assert_eq!(link_action(true, false, true), LinkAction::Share);
        assert_eq!(link_action(false, true, true), LinkAction::Share);
    }
}
