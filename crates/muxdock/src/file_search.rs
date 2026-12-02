//! Impure file-search executors for the clickable-path search fallback. Pure
//! matching/ranking lives in `muxdock_core::pathfind`.

use std::path::{Path, PathBuf};

use muxdock_core::pathfind::name_matches;

/// Directory names pruned from the local walk (and the remote `find`). Not
/// `.gitignore`-derived — fixed, so gitignored build artifacts are still found.
pub const BLOCKLIST: &[&str] = &[
    ".git",
    "node_modules",
    "target",
    ".venv",
    "venv",
    "dist",
    "build",
    ".next",
    ".cache",
    "__pycache__",
    ".idea",
    ".gradle",
];

const MAX_DEPTH: usize = 12;
const MAX_RESULTS: usize = 100;

/// Where to search and how to reach it.
#[derive(Clone, Debug)]
pub enum SearchScope {
    Local {
        root: PathBuf,
    },
    Ssh {
        host_arg: String,
        port: Option<u16>,
        project: String,
    },
}

/// Recursively find files under `root` whose name matches `captured`
/// (`pathfind::name_matches`), pruning `BLOCKLIST` dirs, bounded by depth and
/// result count. Returns project-relative `/`-joined paths.
#[must_use]
pub fn search_local(root: &Path, captured: &str) -> Vec<String> {
    let mut out = Vec::new();
    walk(root, root, 0, captured, &mut out);
    out
}

fn walk(root: &Path, dir: &Path, depth: usize, captured: &str, out: &mut Vec<String>) {
    if depth > MAX_DEPTH || out.len() >= MAX_RESULTS {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if out.len() >= MAX_RESULTS {
            return;
        }
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_dir() {
            if BLOCKLIST.contains(&name.as_ref()) {
                continue;
            }
            walk(root, &path, depth + 1, captured, out);
        } else if ft.is_file() && name_matches(captured, &name) {
            let Ok(rel) = path.strip_prefix(root) else {
                continue;
            };
            out.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn search_local_finds_match_and_prunes_blocklist() {
        let base = std::env::temp_dir().join("muxdock_search_local_test");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("doc")).unwrap();
        std::fs::create_dir_all(base.join("node_modules/pkg")).unwrap();
        // Target lives under doc/ (a gitignored-style artifact — found anyway).
        std::fs::write(base.join("doc/report.docx"), b"x").unwrap();
        // A decoy with the same name inside a pruned dir must NOT be found.
        std::fs::write(base.join("node_modules/pkg/report.docx"), b"x").unwrap();

        let hits = search_local(&base, "report.docx");
        assert_eq!(hits, vec!["doc/report.docx".to_string()]);

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn search_local_space_anchored_suffix_match() {
        let base = std::env::temp_dir().join("muxdock_search_local_space_test");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        std::fs::write(base.join("my report.docx"), b"x").unwrap();

        let hits = search_local(&base, "report.docx"); // captured tail
        assert_eq!(hits, vec!["my report.docx".to_string()]);

        let _ = std::fs::remove_dir_all(&base);
    }
}
