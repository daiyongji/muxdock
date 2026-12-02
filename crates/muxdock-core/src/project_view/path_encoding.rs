/// Encode a filesystem path the way Claude Code does for its
/// `~/.claude/projects/` directory names.
///
/// Rules observed from real data:
/// - Strip the colon after drive letter (Windows): `D:` → `D`
/// - Replace `\` and `/` with `-`
/// - Case is preserved (but matching must be case-insensitive)
#[must_use]
pub fn encode_project_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for ch in path.chars() {
        match ch {
            ':' | '\\' | '/' => out.push('-'),
            _ => out.push(ch),
        }
    }
    out
}

/// Check if a Claude Code encoded directory name matches a given path.
/// Comparison is case-insensitive.
#[must_use]
pub fn encoded_matches_path(encoded: &str, path: &str) -> bool {
    let expected = encode_project_path(path);
    encoded.eq_ignore_ascii_case(&expected)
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
    fn match_case_insensitive() {
        assert!(encoded_matches_path("D--git-muxdock", r"D:\git\muxdock"));
        assert!(encoded_matches_path("d--git-muxdock", r"D:\git\muxdock"));
        assert!(encoded_matches_path("D--git-muxdock", r"d:\git\muxdock"));
    }

    #[test]
    fn no_match_different_path() {
        assert!(!encoded_matches_path("D--git-muxdock", r"D:\git\other"));
    }
}
