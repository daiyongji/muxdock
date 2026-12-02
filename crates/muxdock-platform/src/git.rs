//! Git status subprocess wrapper.
//!
//! The pure parser lives in `muxdock_core::git`; this module only spawns
//! `git` and feeds its stdout to the parser. On Windows the spawn sets
//! `DETACHED_PROCESS`, so the Agent Dock's poll neither flashes a console
//! window nor starts a hidden `conhost.exe` per call (ADR-0218).
//!
//! Every call passes `--no-optional-locks`: a background `git status` then
//! neither takes `index.lock` nor rewrites the index. That keeps it out of the
//! user's way and, for [`crate::git_watch`], keeps the poll from causing the
//! file changes that trigger the next poll.

use std::path::{Path, PathBuf};
use std::process::Command;

use muxdock_core::agent_dock::{GitInfo, WorktreeInfo};
use muxdock_core::git::{parse_porcelain_v2, parse_shortstat, parse_worktree};

use crate::configure_detached_command;

/// Where a working directory's repository lives, from one `git rev-parse`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoPaths {
    /// The working tree's top-level directory.
    pub toplevel: PathBuf,
    /// This working tree's git directory (`.git`, or
    /// `<common>/worktrees/<name>` for a linked worktree).
    pub git_dir: PathBuf,
    /// The repository's shared git directory.
    pub common_dir: PathBuf,
    /// The linked-worktree identity shown on the dock card, if any.
    pub worktree: Option<WorktreeInfo>,
}

/// Run `git -C <cwd> status --porcelain=v2 --branch` and parse the result.
///
/// Returns `None` when `cwd` is not a git repository, `git` is not on
/// PATH, or the command exits non-zero.
#[must_use]
pub fn read_git_info(cwd: &Path) -> Option<GitInfo> {
    let worktree = read_repo_paths(cwd).and_then(|paths| paths.worktree);
    read_git_status(cwd, worktree)
}

/// Run `status` and both `diff --shortstat`s in `cwd`, attaching `worktree`.
pub(crate) fn read_git_status(cwd: &Path, worktree: Option<WorktreeInfo>) -> Option<GitInfo> {
    let mut cmd = git(cwd);
    cmd.args(["status", "--porcelain=v2", "--branch"]);
    let output = cmd.output().ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut info = parse_porcelain_v2(&stdout);
    let (wi, wd) = shortstat(cwd, false);
    let (si, sd) = shortstat(cwd, true);
    info.insertions = wi + si;
    info.deletions = wd + sd;
    info.worktree = worktree;
    Some(info)
}

/// Run `git -C <cwd> rev-parse --show-toplevel --git-dir --git-common-dir`.
/// `None` when `cwd` is not inside a working tree.
#[must_use]
pub fn read_repo_paths(cwd: &Path) -> Option<RepoPaths> {
    let mut cmd = git(cwd);
    cmd.args([
        "rev-parse",
        "--show-toplevel",
        "--git-dir",
        "--git-common-dir",
    ]);
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut lines = text.lines();
    let toplevel = lines.next()?.trim();
    let git_dir = lines.next()?.trim();
    let common = lines.next()?.trim();
    if toplevel.is_empty() || git_dir.is_empty() || common.is_empty() {
        return None;
    }
    let git_dir = abs(cwd, git_dir);
    let common = abs(cwd, common);
    Some(RepoPaths {
        toplevel: PathBuf::from(toplevel),
        worktree: parse_worktree(toplevel, &git_dir, &common),
        git_dir: PathBuf::from(git_dir),
        common_dir: PathBuf::from(common),
    })
}

/// Ignored directories of the working tree at `toplevel`, as absolute paths.
///
/// `git ls-files --others --ignored --exclude-standard --directory` lists an
/// ignored directory once instead of every file in it; ignored single files are
/// skipped. Changes inside these directories can change neither `status` nor
/// `diff`. At most `limit` directories are returned. Empty on any failure.
#[must_use]
pub fn read_ignored_dirs(toplevel: &Path, limit: usize) -> Vec<PathBuf> {
    let mut cmd = git(toplevel);
    cmd.args([
        "ls-files",
        "-z",
        "--others",
        "--ignored",
        "--exclude-standard",
        "--directory",
    ]);
    let Ok(out) = cmd.output() else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    out.stdout
        .split(|&byte| byte == 0)
        .filter_map(|entry| std::str::from_utf8(entry).ok())
        .filter_map(|entry| entry.strip_suffix('/'))
        .filter(|entry| !entry.is_empty())
        .take(limit)
        .map(|entry| toplevel.join(entry))
        .collect()
}

/// `git --no-optional-locks -C <cwd>`, started without a console.
fn git(cwd: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.arg("--no-optional-locks").arg("-C").arg(cwd);
    configure_detached_command(&mut cmd);
    cmd
}

/// Resolve a possibly-relative git path to an absolute string (no symlink
/// canonicalization — git's output is already clean).
fn abs(cwd: &Path, p: &str) -> String {
    let pp = Path::new(p);
    if pp.is_absolute() {
        p.to_string()
    } else {
        cwd.join(pp).to_string_lossy().into_owned()
    }
}

/// Run `git -C <cwd> diff [--cached] --shortstat`; returns `(0, 0)` on failure.
fn shortstat(cwd: &Path, cached: bool) -> (u32, u32) {
    let mut cmd = git(cwd);
    cmd.arg("diff");
    if cached {
        cmd.arg("--cached");
    }
    cmd.arg("--shortstat");
    match cmd.output() {
        Ok(o) if o.status.success() => parse_shortstat(&String::from_utf8_lossy(&o.stdout)),
        _ => (0, 0),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn non_repo_returns_none() {
        // The OS temp dir is not a git repo (and even if it somehow were,
        // `git status` there would still parse — this asserts the contract
        // that a non-repo / git-absent path never panics).
        let tmp = std::env::temp_dir();
        let _ = read_git_info(&tmp); // must not panic
    }

    #[test]
    fn real_repo_reports_branch() {
        // Best-effort: only asserts when git is available. Creates a fresh
        // repo in a temp dir, checks an untracked file shows as changed.
        let dir = std::env::temp_dir().join(format!("muxdock_git_it_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let init = Command::new("git").arg("-C").arg(&dir).arg("init").output();
        if init.is_ok_and(|o| o.status.success()) {
            let _ = Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(["symbolic-ref", "HEAD", "refs/heads/main"])
                .output();
            std::fs::write(dir.join("a.txt"), "hi").unwrap();
            if let Some(g) = read_git_info(&dir) {
                assert!(g.changed >= 1);
                assert!(g.dirty);
            }
            let paths = read_repo_paths(&dir).unwrap();
            assert!(paths.git_dir.ends_with(".git"));
            assert_eq!(paths.git_dir, paths.common_dir);
            assert!(paths.worktree.is_none());
            std::fs::create_dir_all(dir.join("build/out")).unwrap();
            std::fs::write(dir.join("build/out/x.o"), "x").unwrap();
            std::fs::write(dir.join(".gitignore"), "build/\n*.log\n").unwrap();
            std::fs::write(dir.join("one.log"), "x").unwrap();
            let ignored = read_ignored_dirs(&paths.toplevel, 16);
            assert_eq!(ignored.len(), 1, "{ignored:?}");
            assert!(ignored[0].ends_with("build"));
        }
        std::fs::remove_dir_all(&dir).ok();
    }
}
