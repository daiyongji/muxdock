/// Longest `~/.claude/projects/` directory name Claude Code writes before it
/// shortens one with a hash suffix.
const MAX_ENCODED_LEN: usize = 200;

/// Encode a filesystem path the way Claude Code names its
/// `~/.claude/projects/` directories (ADR-0285).
///
/// Claude Code 2.1 replaces every UTF-16 code unit outside `[A-Za-z0-9]` with
/// `-` (`path.replace(/[^a-zA-Z0-9]/g, "-")`), so `:`, `\`, `/`, `.`, `_`,
/// spaces and non-ASCII text all become `-`; a character outside the BMP
/// becomes `--`. A name longer than 200 characters keeps its first 200 and
/// gets `-` plus the base-36 absolute value of the path's 32-bit Java-style
/// string hash. Case is preserved; match case-insensitively.
///
/// Claude encodes its process working directory, which never ends in a
/// separator unless it is a root, so a trailing separator is dropped first.
#[must_use]
pub fn encode_project_path(path: &str) -> String {
    let path = without_trailing_separators(path);
    let encoded: String = path
        .encode_utf16()
        .map(|unit| match u8::try_from(unit) {
            Ok(byte) if byte.is_ascii_alphanumeric() => char::from(byte),
            _ => '-',
        })
        .collect();
    if encoded.len() <= MAX_ENCODED_LEN {
        return encoded;
    }
    // Every character of `encoded` is ASCII, so byte 200 is a char boundary.
    format!(
        "{}-{}",
        &encoded[..MAX_ENCODED_LEN],
        base36(java_string_hash(path).unsigned_abs())
    )
}

/// Check if a Claude Code encoded directory name matches a given path.
/// Comparison is case-insensitive.
#[must_use]
pub fn encoded_matches_path(encoded: &str, path: &str) -> bool {
    let expected = encode_project_path(path);
    encoded.eq_ignore_ascii_case(&expected)
}

/// Whether two paths name the same project, ignoring ASCII case and treating
/// `:`, `\` and `/` alike. Codex matches rollout `cwd`s with this; unlike
/// [`encode_project_path`] it keeps `D:\git\a.b` and `D:\git\a_b` apart.
pub(crate) fn same_project_path(a: &str, b: &str) -> bool {
    let normalise = |path: &str| -> String {
        path.chars()
            .map(|ch| {
                if matches!(ch, ':' | '\\' | '/') {
                    '-'
                } else {
                    ch
                }
            })
            .collect()
    };
    normalise(a).eq_ignore_ascii_case(&normalise(b))
}

/// `path` without trailing `/` or `\`, unless that would leave a root (`/`,
/// `C:\`) without its separator.
fn without_trailing_separators(path: &str) -> &str {
    let trimmed = path.trim_end_matches(['/', '\\']);
    if trimmed.is_empty() || trimmed.ends_with(':') {
        path
    } else {
        trimmed
    }
}

/// JavaScript's `(h << 5) - h + charCodeAt(i) | 0` over the UTF-16 code units,
/// the hash Claude Code puts on a shortened directory name.
fn java_string_hash(path: &str) -> i32 {
    path.encode_utf16().fold(0i32, |hash, unit| {
        hash.wrapping_mul(31).wrapping_add(i32::from(unit))
    })
}

/// `n.toString(36)` for a non-negative integer.
fn base36(mut n: u32) -> String {
    const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut out = Vec::new();
    loop {
        out.push(DIGITS[(n % 36) as usize]);
        n /= 36;
        if n == 0 {
            break;
        }
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn encode_windows_path() {
        assert_eq!(encode_project_path(r"D:\git\muxdock"), "D--git-muxdock");
    }

    #[test]
    fn encode_unix_path() {
        assert_eq!(encode_project_path("/home/user/app"), "-home-user-app");
    }

    #[test]
    fn encode_forward_slash_windows() {
        assert_eq!(encode_project_path("D:/git/muxdock"), "D--git-muxdock");
    }

    #[test]
    fn every_non_alphanumeric_becomes_a_dash() {
        // Claude Code: path.replace(/[^a-zA-Z0-9]/g, "-").
        assert_eq!(
            encode_project_path(r"C:\Users\yong.ji\my_work\app v2"),
            "C--Users-yong-ji-my-work-app-v2"
        );
        assert_eq!(
            encode_project_path("/home/u/.config/x-y"),
            "-home-u--config-x-y"
        );
        // One dash per UTF-16 code unit: a BMP character gives one, an
        // astral character (a surrogate pair) gives two.
        assert_eq!(encode_project_path(r"D:\项目\a"), "D-----a");
        assert_eq!(encode_project_path("/x/\u{1F600}"), "-x---");
    }

    #[test]
    fn trailing_separator_is_dropped_but_roots_keep_theirs() {
        assert_eq!(
            encode_project_path(r"C:\git\jumpproxy\"),
            "C--git-jumpproxy"
        );
        assert_eq!(encode_project_path("/home/u/app/"), "-home-u-app");
        assert_eq!(encode_project_path(r"C:\"), "C--");
        assert_eq!(encode_project_path("/"), "-");
    }

    #[test]
    fn long_names_keep_200_characters_and_a_hash() {
        let path = format!("/{}", "a".repeat(250));
        let encoded = encode_project_path(&path);
        // Claude Code 2.1.334: `${n.slice(0,200)}-${Math.abs(hash(path)).toString(36)}`.
        let expected_hash = base36(java_string_hash(&path).unsigned_abs());
        assert_eq!(encoded, format!("-{}-{expected_hash}", "a".repeat(199)));
        // A name of exactly 200 characters is kept whole.
        let exact = format!("/{}", "b".repeat(199));
        assert_eq!(encode_project_path(&exact), format!("-{}", "b".repeat(199)));
    }

    #[test]
    fn java_string_hash_matches_javascript() {
        // Values from node: the `(h << 5) - h + c | 0` loop, then toString(36).
        assert_eq!(java_string_hash(""), 0);
        assert_eq!(java_string_hash("a"), 97);
        assert_eq!(java_string_hash("hello"), 99_162_322);
        assert_eq!(java_string_hash("polygenelubricants"), i32::MIN);
        assert_eq!(base36(i32::MIN.unsigned_abs()), "zik0zk");
        assert_eq!(base36(0), "0");
        assert_eq!(base36(35), "z");
        assert_eq!(base36(36), "10");
    }

    #[test]
    fn match_case_insensitive() {
        assert!(encoded_matches_path("D--git-muxdock", r"D:\git\muxdock"));
        assert!(encoded_matches_path("d--git-muxdock", r"D:\git\muxdock"));
        assert!(encoded_matches_path("D--git-muxdock", r"d:\git\muxdock"));
    }

    #[test]
    fn no_match_different_path() {
        assert!(!encoded_matches_path("D--git-muxdock", r"D:\git\other"));
    }

    #[test]
    fn same_project_path_ignores_case_and_separator_style_only() {
        assert!(same_project_path(r"D:\git\muxdock", "d:/git/muxdock"));
        assert!(!same_project_path(r"D:\git\a.b", r"D:\git\a_b"));
        assert!(!same_project_path(r"D:\git\a", r"D:\git\b"));
    }
}
