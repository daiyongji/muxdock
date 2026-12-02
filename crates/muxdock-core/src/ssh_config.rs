//! Read-only parser for `~/.ssh/config`. Used by the Add Project dialog to
//! populate its "From SSH config" host picker. Never writes.

use std::path::{Path, PathBuf};

/// One `Host` block, with the values resolved from inside it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostAlias {
    /// The literal alias from the `Host` line (e.g. `prod`).
    pub alias: String,
    /// `HostName` value if set, else `None` (caller should fall back to alias).
    pub host: Option<String>,
    /// `User` value if set.
    pub user: Option<String>,
    /// `Port` value if set.
    pub port: Option<u16>,
}

/// Parse the user's default `~/.ssh/config` (or its platform equivalent).
/// Returns an empty Vec when the file is missing or unreadable.
#[must_use]
pub fn list_hosts() -> Vec<HostAlias> {
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };
    list_hosts_in(&home.join(".ssh").join("config"))
}

/// Parse the SSH config at `path`.
///
/// Follows `Include` directives, up to 3 levels of nesting (conservative
/// guard against cycles). Relative `Include` paths are always resolved
/// against the root config's parent directory, matching OpenSSH semantics.
#[must_use]
pub fn list_hosts_in(path: &Path) -> Vec<HostAlias> {
    let root_ssh_dir = path
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf);
    let mut out = Vec::new();
    parse_file(path, &root_ssh_dir, 0, &mut out);
    out
}

fn parse_file(path: &Path, root_ssh_dir: &Path, depth: u8, out: &mut Vec<HostAlias>) {
    if depth >= 3 {
        return;
    }
    let Ok(text) = std::fs::read_to_string(path) else {
        return;
    };
    let mut current: Option<HostAlias> = None;
    for raw_line in text.lines() {
        let line = strip_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        let Some((key, value)) = split_kv(line) else {
            continue;
        };
        let key_lc = key.to_ascii_lowercase();
        if key_lc == "host" {
            if let Some(done) = current.take() {
                push_if_valid(done, out);
            }
            // OpenSSH allows space-separated patterns on one Host line.
            // Take only the first non-wildcard alias.
            // Only the first non-wildcard token is surfaced; additional aliases on the same Host line are intentionally omitted.
            let alias = value.split_whitespace().find(|tok| !contains_wildcard(tok));
            current = alias.map(|a| HostAlias {
                alias: a.to_string(),
                host: None,
                user: None,
                port: None,
            });
            continue;
        }
        if key_lc == "include" {
            let inc = resolve_include(root_ssh_dir, value);
            parse_file(&inc, root_ssh_dir, depth + 1, out);
            continue;
        }
        if let Some(cur) = current.as_mut() {
            match key_lc.as_str() {
                "hostname" => cur.host = Some(value.to_string()),
                "user" => cur.user = Some(value.to_string()),
                "port" => cur.port = value.parse().ok(),
                _ => {}
            }
        }
    }
    if let Some(done) = current.take() {
        push_if_valid(done, out);
    }
}

fn push_if_valid(alias: HostAlias, out: &mut Vec<HostAlias>) {
    if !contains_wildcard(&alias.alias) {
        out.push(alias);
    }
}

fn strip_comment(line: &str) -> &str {
    line.find('#').map_or(line, |i| &line[..i])
}

fn split_kv(line: &str) -> Option<(&str, &str)> {
    // OpenSSH accepts either `key value` or `key=value`. Whitespace and `=`
    // are interchangeable as the separator.
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
        i += 1;
    }
    if i == 0 || i == bytes.len() {
        return None;
    }
    let key = &line[..i];
    let rest = line[i..].trim_start_matches(|c: char| c.is_whitespace() || c == '=');
    if rest.is_empty() {
        return None;
    }
    Some((key, rest))
}

fn contains_wildcard(s: &str) -> bool {
    s.chars().any(|c| c == '*' || c == '?')
}

/// Expand a leading `~` or `~/` to the user's home directory.
/// Returns the path unchanged (as `PathBuf`) if it does not start with `~`.
fn expand_tilde(path: &str) -> PathBuf {
    if path == "~" {
        return dirs::home_dir().unwrap_or_else(|| PathBuf::from("~"));
    }
    if let Some(rest) = path.strip_prefix("~/")
        && let Some(home) = dirs::home_dir()
    {
        return home.join(rest);
    }
    PathBuf::from(path)
}

/// Resolve an `Include` value to an absolute path.
///
/// Resolution order (matches OpenSSH):
/// 1. Expand a leading `~` to the home directory.
/// 2. If the result is absolute, use it directly.
/// 3. Otherwise, join against `root_ssh_dir` (the directory of the top-level
///    config file — OpenSSH always resolves relative includes against `~/.ssh/`,
///    not against the including file's parent).
fn resolve_include(root_ssh_dir: &Path, value: &str) -> PathBuf {
    let expanded = expand_tilde(value);
    if expanded.is_absolute() {
        expanded
    } else {
        root_ssh_dir.join(expanded)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name)
    }

    #[test]
    fn parses_basic_aliases_and_skips_wildcards() {
        let hosts = list_hosts_in(&fixture("ssh_config_basic.txt"));
        let aliases: Vec<&str> = hosts.iter().map(|h| h.alias.as_str()).collect();
        assert_eq!(aliases, vec!["prod", "edge"]);
        assert_eq!(hosts[0].host.as_deref(), Some("prod.example.com"));
        assert_eq!(hosts[0].user.as_deref(), Some("deploy"));
        assert_eq!(hosts[0].port, Some(2222));
        assert_eq!(hosts[1].user.as_deref(), Some("root"));
        assert_eq!(hosts[1].port, None);
    }

    #[test]
    fn follows_include() {
        let hosts = list_hosts_in(&fixture("ssh_config_with_include.txt"));
        let aliases: Vec<&str> = hosts.iter().map(|h| h.alias.as_str()).collect();
        // Include is processed first (before sibling Host lines).
        assert!(aliases.contains(&"subalias"));
        assert!(aliases.contains(&"topalias"));
    }

    #[test]
    fn skips_wildcard_only_host_lines() {
        let hosts = list_hosts_in(&fixture("ssh_config_wildcard.txt"));
        let aliases: Vec<&str> = hosts.iter().map(|h| h.alias.as_str()).collect();
        assert_eq!(aliases, vec!["realhost"]);
    }

    #[test]
    fn missing_file_yields_empty() {
        let hosts = list_hosts_in(Path::new("/nonexistent/ssh_config_xyz.txt"));
        assert!(hosts.is_empty());
    }

    #[test]
    fn relative_include_resolves_against_root_dir_not_parent() {
        // Create a temporary directory tree:
        //   root/config         contains `Include nested/sub`
        //   root/nested/sub     contains `Include extra` (relative path)
        //   root/extra          contains `Host fromroot`
        // Expectation: `fromroot` IS in the parsed list, because `extra`
        // resolves relative to `root/`, not relative to `nested/`.
        use std::fs;
        let dir = std::env::temp_dir().join(format!(
            "muxdock_ssh_config_root_test_{}",
            std::time::SystemTime::now()
                .duration_since(std::time::SystemTime::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos())
        ));
        fs::create_dir_all(dir.join("nested")).unwrap();
        fs::write(dir.join("config"), "Include nested/sub\n").unwrap();
        fs::write(dir.join("nested/sub"), "Include extra\n").unwrap();
        fs::write(
            dir.join("extra"),
            "Host fromroot\n    HostName r.example.com\n",
        )
        .unwrap();

        let hosts = list_hosts_in(&dir.join("config"));
        let aliases: Vec<&str> = hosts.iter().map(|h| h.alias.as_str()).collect();
        assert!(aliases.contains(&"fromroot"), "got {aliases:?}");
    }
}
