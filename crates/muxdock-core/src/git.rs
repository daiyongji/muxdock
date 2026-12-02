//! Pure parser for `git status --porcelain=v2 --branch` output.
//!
//! I/O-free by design: the subprocess that produces this text lives in
//! `muxdock-platform::git` (it needs `CREATE_NO_WINDOW` on Windows, which
//! is `#[cfg(windows)]` — only allowed in `muxdock-platform`).

use crate::agent_dock::{GitInfo, WorktreeInfo};

/// Parse `git status --porcelain=v2 --branch` stdout into a [`GitInfo`].
///
/// Branch comes from the `# branch.head <name>` header line
/// (`(detached)` → detached HEAD). Per-file lines:
/// - `1 <XY> …` / `2 <XY> …`: `X` = index/staged status, `Y` = worktree
///   status. A non-`.` `X` increments `staged`; a non-`.` `Y` increments
///   `changed`.
/// - `u …`: unmerged (conflict) → counts as both staged and changed.
/// - `? …`: untracked → increments `changed`.
///
/// `!` (ignored) lines are skipped.
#[must_use]
pub fn parse_porcelain_v2(stdout: &str) -> GitInfo {
    let mut branch = "(no branch)".to_string();
    let mut changed: u32 = 0;
    let mut staged: u32 = 0;
    let mut ahead: u32 = 0;
    let mut behind: u32 = 0;

    for line in stdout.lines() {
        if let Some(rest) = line.strip_prefix("# branch.head ") {
            branch = rest.trim().to_string();
        } else if let Some(rest) = line.strip_prefix("# branch.ab ") {
            // Format: "+<ahead> -<behind>"
            for tok in rest.split_whitespace() {
                if let Some(n) = tok.strip_prefix('+') {
                    ahead = n.parse().unwrap_or(0);
                } else if let Some(n) = tok.strip_prefix('-') {
                    behind = n.parse().unwrap_or(0);
                }
            }
        } else if let Some(rest) = line.strip_prefix("1 ").or_else(|| line.strip_prefix("2 ")) {
            // rest starts with the 2-char XY field.
            let xy = rest.as_bytes();
            let x = xy.first().copied().unwrap_or(b'.');
            let y = xy.get(1).copied().unwrap_or(b'.');
            if x != b'.' {
                staged += 1;
            }
            if y != b'.' {
                changed += 1;
            }
        } else if line.starts_with("u ") {
            // Unmerged: conflict touches both index and worktree.
            staged += 1;
            changed += 1;
        } else if line.starts_with("? ") {
            changed += 1;
        }
        // "!" ignored lines and "# …" headers other than branch.head: skip.
    }

    GitInfo {
        branch,
        dirty: changed > 0 || staged > 0,
        changed,
        staged,
        insertions: 0,
        deletions: 0,
        ahead,
        behind,
        worktree: None,
    }
}

/// Parse `git diff --shortstat` output into `(insertions, deletions)`.
///
/// Example input: ` 3 files changed, 42 insertions(+), 10 deletions(-)`.
/// Either the insertions or deletions clause may be absent. Empty input
/// (no changes) yields `(0, 0)`.
#[must_use]
pub fn parse_shortstat(s: &str) -> (u32, u32) {
    let mut insertions = 0;
    let mut deletions = 0;
    for clause in s.split(',') {
        let clause = clause.trim();
        if clause.contains("insertion")
            && let Some(rest) = clause.split(" insertion").next()
        {
            insertions = rest.trim().parse().unwrap_or(0);
        } else if clause.contains("deletion")
            && let Some(rest) = clause.split(" deletion").next()
        {
            deletions = rest.trim().parse().unwrap_or(0);
        }
    }
    (insertions, deletions)
}

/// Decide whether a cwd is a *linked* git worktree from three
/// `git rev-parse` outputs, all of which the caller has already resolved
/// to absolute paths:
///
/// - `toplevel`  = `--show-toplevel`     (the worktree root)
/// - `git_dir`   = `--git-dir`           (`<main>/.git/worktrees/<name>` when linked)
/// - `common`    = `--git-common-dir`    (always `<main>/.git`)
///
/// Returns `Some` only when `git_dir != common` (i.e. a linked worktree),
/// with `name` = leaf of `toplevel` and `repo` = leaf of the directory that
/// contains the common `.git`. Returns `None` for the main working tree or
/// any unusable input. Tolerates mixed `/`/`\` separators and trailing slashes.
#[must_use]
pub fn parse_worktree(toplevel: &str, git_dir: &str, common: &str) -> Option<WorktreeInfo> {
    let toplevel = normalize_path(toplevel);
    let git_dir = normalize_path(git_dir);
    let common = normalize_path(common);
    if git_dir.is_empty() || common.is_empty() || git_dir == common {
        return None;
    }
    let name = leaf(&toplevel)?;
    let repo = repo_name(&common)?;
    Some(WorktreeInfo { name, repo })
}

/// Low-cost path normalization (no filesystem access): backslashes → `/`,
/// then strip a single trailing `/`.
fn normalize_path(p: &str) -> String {
    let mut s = p.trim().replace('\\', "/");
    if s.ends_with('/') {
        s.pop();
    }
    s
}

/// Last non-empty `/`-separated segment of an already-normalized path.
fn leaf(norm: &str) -> Option<String> {
    norm.rsplit('/').find(|s| !s.is_empty()).map(str::to_string)
}

/// Repo display name from an already-normalized common-git-dir path.
/// Normal repo: `<main>/.git` → leaf of `<main>`. Bare repo worktree:
/// `<...>/foo.git` → `foo`.
fn repo_name(common_norm: &str) -> Option<String> {
    let last = leaf(common_norm)?;
    if last == ".git" {
        let parent = common_norm.rsplit_once('/').map(|(p, _)| p)?;
        leaf(parent)
    } else {
        Some(last.strip_suffix(".git").unwrap_or(&last).to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_repo_on_main() {
        let out = "# branch.oid abc123\n# branch.head main\n# branch.upstream origin/main\n";
        let g = parse_porcelain_v2(out);
        assert_eq!(g.branch, "main");
        assert!(!g.dirty);
        assert_eq!(g.changed, 0);
        assert_eq!(g.staged, 0);
    }

    #[test]
    fn modified_unstaged_file() {
        // worktree-modified, not staged: XY = ".M"
        let out = "# branch.head main\n1 .M N... 100644 100644 100644 aaa bbb src/foo.rs\n";
        let g = parse_porcelain_v2(out);
        assert_eq!(g.changed, 1);
        assert_eq!(g.staged, 0);
        assert!(g.dirty);
    }

    #[test]
    fn staged_file() {
        // staged-modified, clean worktree: XY = "M."
        let out = "# branch.head main\n1 M. N... 100644 100644 100644 aaa bbb src/foo.rs\n";
        let g = parse_porcelain_v2(out);
        assert_eq!(g.changed, 0);
        assert_eq!(g.staged, 1);
        assert!(g.dirty);
    }

    #[test]
    fn staged_and_modified_same_file() {
        // staged AND further modified: XY = "MM" → counts toward both
        let out = "# branch.head dev\n1 MM N... 100644 100644 100644 aaa bbb a.rs\n";
        let g = parse_porcelain_v2(out);
        assert_eq!(g.changed, 1);
        assert_eq!(g.staged, 1);
        assert!(g.dirty);
    }

    #[test]
    fn untracked_file() {
        let out = "# branch.head main\n? newfile.txt\n";
        let g = parse_porcelain_v2(out);
        assert_eq!(g.changed, 1);
        assert_eq!(g.staged, 0);
        assert!(g.dirty);
    }

    #[test]
    fn renamed_file_two_prefix() {
        // rename staged: type-2 line, XY = "R."
        let out =
            "# branch.head main\n2 R. N... 100644 100644 100644 aaa bbb R100 new.rs\told.rs\n";
        let g = parse_porcelain_v2(out);
        assert_eq!(g.staged, 1);
        assert_eq!(g.changed, 0);
    }

    #[test]
    fn unmerged_conflict_counts_both() {
        let out = "# branch.head main\nu UU N... 100644 100644 100644 100644 a b c d conflict.rs\n";
        let g = parse_porcelain_v2(out);
        assert_eq!(g.staged, 1);
        assert_eq!(g.changed, 1);
        assert!(g.dirty);
    }

    #[test]
    fn detached_head() {
        let out = "# branch.oid abc\n# branch.head (detached)\n";
        let g = parse_porcelain_v2(out);
        assert_eq!(g.branch, "(detached)");
    }

    #[test]
    fn no_branch_header_yields_fallback() {
        let g = parse_porcelain_v2("");
        assert_eq!(g.branch, "(no branch)");
        assert!(!g.dirty);
    }

    #[test]
    fn ignored_lines_skipped() {
        let out = "# branch.head main\n! ignored.txt\n";
        let g = parse_porcelain_v2(out);
        assert_eq!(g.changed, 0);
        assert_eq!(g.staged, 0);
        assert!(!g.dirty);
    }

    #[test]
    fn branch_ab_populates_ahead_behind() {
        let out = "# branch.head main\n# branch.ab +3 -2\n";
        let g = parse_porcelain_v2(out);
        assert_eq!(g.ahead, 3);
        assert_eq!(g.behind, 2);
    }

    #[test]
    fn missing_branch_ab_is_zero() {
        let out = "# branch.head main\n";
        let g = parse_porcelain_v2(out);
        assert_eq!(g.ahead, 0);
        assert_eq!(g.behind, 0);
    }

    #[test]
    fn mixed_counts() {
        let out = "# branch.head main\n\
                   1 .M N... 100644 100644 100644 a b w.rs\n\
                   1 M. N... 100644 100644 100644 a b s.rs\n\
                   ? u.rs\n";
        let g = parse_porcelain_v2(out);
        assert_eq!(g.changed, 2); // .M + untracked
        assert_eq!(g.staged, 1); // M.
        assert!(g.dirty);
    }

    #[test]
    fn shortstat_full() {
        let s = " 3 files changed, 42 insertions(+), 10 deletions(-)";
        assert_eq!(parse_shortstat(s), (42, 10));
    }

    #[test]
    fn shortstat_insertions_only() {
        let s = " 1 file changed, 5 insertions(+)";
        assert_eq!(parse_shortstat(s), (5, 0));
    }

    #[test]
    fn shortstat_deletions_only() {
        let s = " 1 file changed, 7 deletions(-)";
        assert_eq!(parse_shortstat(s), (0, 7));
    }

    #[test]
    fn shortstat_empty() {
        assert_eq!(parse_shortstat(""), (0, 0));
    }
}

#[cfg(test)]
mod worktree_tests {
    #![allow(clippy::expect_used)] // test helpers carry detail in their panics
    use super::parse_worktree;

    #[test]
    fn main_checkout_is_none() {
        // In the main working tree, git-dir == git-common-dir.
        assert_eq!(
            parse_worktree(
                "/home/u/muxdock",
                "/home/u/muxdock/.git",
                "/home/u/muxdock/.git"
            ),
            None
        );
    }

    #[test]
    fn linked_worktree_posix() {
        let wt = parse_worktree(
            "/home/u/muxdock/.worktrees/feat-x",
            "/home/u/muxdock/.git/worktrees/feat-x",
            "/home/u/muxdock/.git",
        )
        .expect("should detect linked worktree");
        assert_eq!(wt.name, "feat-x");
        assert_eq!(wt.repo, "muxdock");
    }

    #[test]
    fn linked_worktree_windows_mixed_separators() {
        let wt = parse_worktree(
            r"D:\git\muxdock\.claude\worktrees\lexical-spinning-tide",
            r"D:\git\muxdock/.git/worktrees/lexical-spinning-tide",
            r"D:\git\muxdock\.git",
        )
        .expect("should detect linked worktree");
        assert_eq!(wt.name, "lexical-spinning-tide");
        assert_eq!(wt.repo, "muxdock");
    }

    #[test]
    fn trailing_slashes_tolerated() {
        let wt = parse_worktree(
            "/home/u/muxdock/.worktrees/feat-x/",
            "/home/u/muxdock/.git/worktrees/feat-x/",
            "/home/u/muxdock/.git/",
        )
        .expect("should detect linked worktree");
        assert_eq!(wt.name, "feat-x");
        assert_eq!(wt.repo, "muxdock");
    }

    #[test]
    fn malformed_inputs_are_none_not_panic() {
        assert_eq!(parse_worktree("", "", ""), None);
        assert_eq!(parse_worktree("/x", "/x/.git", "/x/.git"), None);
    }

    #[test]
    fn bare_repo_linked_worktree() {
        // A bare repo's --git-common-dir is the repo root itself (foo.git),
        // not a .git subdir; repo name strips the .git suffix.
        let wt = parse_worktree(
            "/home/u/feature-a",
            "/srv/repos/foo.git/worktrees/feature-a",
            "/srv/repos/foo.git",
        )
        .expect("bare repo linked worktree");
        assert_eq!(wt.name, "feature-a");
        assert_eq!(wt.repo, "foo");
    }
}
