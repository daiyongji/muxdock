//! Change-gated `git status` for the local Agent Dock (ADR-0218).
//!
//! The dock used to run `git status`, two `git diff --shortstat`s and a
//! `git rev-parse` for every local session every 4 s, each with a hidden
//! `conhost.exe` on Windows. Most of those polls find nothing new, and on
//! Windows every process start costs kernel objects that some machines never
//! return.
//!
//! This cache keeps one entry per working tree (sessions in the same repository
//! share it) and a file-system watch on the tree and its git directories.
//! `git` runs again only after a watched change, after [`MAX_STALENESS`], or on
//! every call when the watch could not be set up. Changes the git result cannot
//! depend on are ignored: object writes and `*.lock` files in the git
//! directories (the index or ref update that follows is seen), and anything in
//! a directory `git` reports as ignored, such as a build `target/`.
//!
//! A directory that is not in a working tree is checked again every
//! [`NON_REPO_RECHECK`], instead of failing a `git status` every poll.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};

use muxdock_core::agent_dock::GitInfo;
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};

use crate::git::{RepoPaths, read_git_status, read_ignored_dirs, read_repo_paths};

/// A watched repository is read again at least this often, which covers a
/// change the watch missed (a network drive, a dropped notification).
#[allow(clippy::duration_suboptimal_units)] // `Duration::from_mins` is newer than the MSRV.
pub const MAX_STALENESS: Duration = Duration::from_secs(300);

/// How often a directory outside any working tree is checked again.
pub const NON_REPO_RECHECK: Duration = Duration::from_secs(30);

/// Entries no session asked for in this long are dropped and unwatched.
#[allow(clippy::duration_suboptimal_units)] // `Duration::from_mins` is newer than the MSRV.
pub const FORGET_AFTER: Duration = Duration::from_secs(120);

/// Ignored directories kept per repository for event filtering.
const IGNORED_DIR_LIMIT: usize = 512;

/// [`crate::read_git_info`] for the dock poll: the cached result unless the
/// working tree changed since the last read (see the module docs).
#[must_use]
pub fn read_git_info_when_changed(cwd: &Path) -> Option<GitInfo> {
    CACHE.read(cwd, Instant::now())
}

static CACHE: LazyLock<Cache> = LazyLock::new(Cache::default);

/// State the watcher thread shares with the cache for one repository.
#[derive(Default)]
struct RepoFlags {
    dirty: AtomicBool,
    ignored_stale: AtomicBool,
    ignored: RwLock<Vec<PathBuf>>,
}

/// One watched path and the repository it belongs to.
struct WatchRoot {
    path: PathBuf,
    git_dirs: Vec<PathBuf>,
    flags: Arc<RepoFlags>,
}

impl WatchRoot {
    /// Whether a change at `path` can change this repository's git result.
    fn affects(&self, path: &Path) -> bool {
        if !path.starts_with(&self.path) {
            return false;
        }
        if let Some(git_dir) = self.git_dirs.iter().find(|dir| path.starts_with(dir)) {
            let objects = git_dir.join("objects");
            let lock_file = path.extension().is_some_and(|ext| ext == "lock");
            return !path.starts_with(objects) && !lock_file;
        }
        !self
            .flags
            .ignored
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .any(|dir| path.starts_with(dir))
    }
}

struct CwdEntry {
    toplevel: Option<PathBuf>,
    checked_at: Instant,
    last_used: Instant,
}

struct RepoEntry {
    paths: RepoPaths,
    flags: Arc<RepoFlags>,
    watched: Vec<PathBuf>,
    watching: bool,
    info: Option<GitInfo>,
    refreshed_at: Option<Instant>,
    last_used: Instant,
}

enum WatcherSlot {
    Untried,
    Ready(RecommendedWatcher),
    Failed,
}

struct State {
    watcher: WatcherSlot,
    watch_counts: HashMap<PathBuf, usize>,
    cwds: HashMap<PathBuf, CwdEntry>,
    repos: HashMap<PathBuf, RepoEntry>,
}

struct Cache {
    state: Mutex<State>,
    roots: Arc<RwLock<Vec<WatchRoot>>>,
}

impl Default for Cache {
    fn default() -> Self {
        Self {
            state: Mutex::new(State {
                watcher: WatcherSlot::Untried,
                watch_counts: HashMap::new(),
                cwds: HashMap::new(),
                repos: HashMap::new(),
            }),
            roots: Arc::new(RwLock::new(Vec::new())),
        }
    }
}

impl Cache {
    // The cache stays locked while git runs: the dock poll reads one repo at a
    // time, and two reads must not both refresh the same entry.
    #[allow(clippy::significant_drop_tightening)]
    fn read(&self, cwd: &Path, now: Instant) -> Option<GitInfo> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        self.forget_unused(&mut state, now);

        let cwd_key = normalize(cwd);
        let recheck = state.cwds.get(&cwd_key).is_none_or(|entry| {
            entry.toplevel.is_none()
                && now.saturating_duration_since(entry.checked_at) >= NON_REPO_RECHECK
        });
        if recheck {
            let toplevel = read_repo_paths(cwd).map(|paths| {
                let toplevel = normalize(&paths.toplevel);
                if !state.repos.contains_key(&toplevel) {
                    let entry = self.open_repo(&mut state, paths, now);
                    state.repos.insert(toplevel.clone(), entry);
                }
                toplevel
            });
            state.cwds.insert(
                cwd_key.clone(),
                CwdEntry {
                    toplevel,
                    checked_at: now,
                    last_used: now,
                },
            );
        }
        let cwd_entry = state.cwds.get_mut(&cwd_key)?;
        cwd_entry.last_used = now;
        let toplevel = cwd_entry.toplevel.clone()?;
        let repo = state.repos.get_mut(&toplevel)?;
        repo.last_used = now;

        // Clear `dirty` before running git, so a change made while it runs is
        // picked up by the next poll rather than lost.
        let changed = repo.flags.dirty.swap(false, Ordering::AcqRel);
        if refresh_due(repo.refreshed_at, repo.watching, changed, now) {
            if repo.flags.ignored_stale.swap(false, Ordering::AcqRel) {
                *repo
                    .flags
                    .ignored
                    .write()
                    .unwrap_or_else(PoisonError::into_inner) = ignored_dirs(&repo.paths.toplevel);
            }
            repo.info = read_git_status(&repo.paths.toplevel, repo.paths.worktree.clone());
            repo.refreshed_at = Some(now);
        }
        repo.info.clone()
    }

    fn open_repo(&self, state: &mut State, paths: RepoPaths, now: Instant) -> RepoEntry {
        let flags = Arc::new(RepoFlags::default());
        *flags
            .ignored
            .write()
            .unwrap_or_else(PoisonError::into_inner) = ignored_dirs(&paths.toplevel);
        let git_dirs = vec![normalize(&paths.git_dir), normalize(&paths.common_dir)];
        let watched = watch_paths(&paths);
        let mut watching = self.ensure_watcher(state);
        let mut added = Vec::new();
        for path in &watched {
            if !watching {
                break;
            }
            watching = state.watch(path);
            if watching {
                added.push(path.clone());
            }
        }
        if !watching {
            for path in &added {
                state.unwatch(path);
            }
        }
        let watched = if watching { watched } else { Vec::new() };
        let new_roots = watched.iter().map(|path| WatchRoot {
            path: path.clone(),
            git_dirs: git_dirs.clone(),
            flags: Arc::clone(&flags),
        });
        self.roots
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .extend(new_roots);
        RepoEntry {
            paths,
            flags,
            watched,
            watching,
            info: None,
            refreshed_at: None,
            last_used: now,
        }
    }

    fn ensure_watcher(&self, state: &mut State) -> bool {
        if matches!(state.watcher, WatcherSlot::Untried) {
            let roots = Arc::clone(&self.roots);
            state.watcher =
                notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                    on_event(&roots, event);
                })
                .map_or(WatcherSlot::Failed, WatcherSlot::Ready);
        }
        matches!(state.watcher, WatcherSlot::Ready(_))
    }

    fn forget_unused(&self, state: &mut State, now: Instant) {
        let unused = |last_used: Instant| now.saturating_duration_since(last_used) >= FORGET_AFTER;
        state.cwds.retain(|_, entry| !unused(entry.last_used));
        let forgotten: Vec<PathBuf> = state
            .repos
            .iter()
            .filter(|(_, repo)| unused(repo.last_used))
            .map(|(toplevel, _)| toplevel.clone())
            .collect();
        for toplevel in forgotten {
            let Some(repo) = state.repos.remove(&toplevel) else {
                continue;
            };
            for path in &repo.watched {
                state.unwatch(path);
            }
            self.roots
                .write()
                .unwrap_or_else(PoisonError::into_inner)
                .retain(|root| !Arc::ptr_eq(&root.flags, &repo.flags));
            state
                .cwds
                .retain(|_, entry| entry.toplevel.as_ref() != Some(&toplevel));
        }
    }
}

impl State {
    /// Watch `path` recursively, sharing one watch between repositories.
    fn watch(&mut self, path: &Path) -> bool {
        if let Some(count) = self.watch_counts.get_mut(path) {
            *count += 1;
            return true;
        }
        let WatcherSlot::Ready(watcher) = &mut self.watcher else {
            return false;
        };
        if watcher.watch(path, RecursiveMode::Recursive).is_err() {
            return false;
        }
        self.watch_counts.insert(path.to_path_buf(), 1);
        true
    }

    fn unwatch(&mut self, path: &Path) {
        let Some(count) = self.watch_counts.get_mut(path) else {
            return;
        };
        *count -= 1;
        if *count == 0 {
            self.watch_counts.remove(path);
            if let WatcherSlot::Ready(watcher) = &mut self.watcher {
                let _ = watcher.unwatch(path);
            }
        }
    }
}

fn refresh_due(refreshed_at: Option<Instant>, watching: bool, changed: bool, now: Instant) -> bool {
    refreshed_at
        .is_none_or(|at| !watching || changed || now.saturating_duration_since(at) >= MAX_STALENESS)
}

fn on_event(roots: &RwLock<Vec<WatchRoot>>, event: notify::Result<notify::Event>) {
    let roots = roots.read().unwrap_or_else(PoisonError::into_inner);
    let event = match event {
        Ok(event) if matches!(event.kind, EventKind::Access(_)) => return,
        Ok(event) if !event.need_rescan() && !event.paths.is_empty() => event,
        // An overflow, a rescan request or a watch error: anything may have
        // changed, so read every repository again.
        Ok(_) | Err(_) => {
            for root in roots.iter() {
                root.flags.dirty.store(true, Ordering::Release);
            }
            return;
        }
    };
    for path in &event.paths {
        let path = normalize(path);
        let rules_changed = is_ignore_rule_file(&path);
        for root in roots.iter() {
            if rules_changed && path.starts_with(&root.path) {
                root.flags.ignored_stale.store(true, Ordering::Release);
                root.flags.dirty.store(true, Ordering::Release);
            } else if root.affects(&path) {
                root.flags.dirty.store(true, Ordering::Release);
            }
        }
    }
}

fn is_ignore_rule_file(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name == ".gitignore" || name == "exclude")
}

fn ignored_dirs(toplevel: &Path) -> Vec<PathBuf> {
    read_ignored_dirs(toplevel, IGNORED_DIR_LIMIT)
        .iter()
        .map(|dir| normalize(dir))
        .collect()
}

/// The directories to watch: the working tree and whichever git directories
/// lie outside it, without watching a directory inside another.
fn watch_paths(paths: &RepoPaths) -> Vec<PathBuf> {
    let mut candidates = vec![
        normalize(&paths.toplevel),
        normalize(&paths.git_dir),
        normalize(&paths.common_dir),
    ];
    candidates.sort_by_key(|path| path.components().count());
    let mut chosen: Vec<PathBuf> = Vec::new();
    for path in candidates {
        if !chosen.iter().any(|outer| path.starts_with(outer)) {
            chosen.push(path);
        }
    }
    chosen
}

/// Compare paths from git, the caller and the watcher alike: drop a Windows
/// verbatim disk prefix (`\\?\C:\`), which `Path::starts_with` treats as a
/// different root from `C:\`.
fn normalize(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(rest) if rest.as_bytes().get(1) == Some(&b':') => PathBuf::from(rest),
        _ => path.to_path_buf(),
    }
}

#[cfg(test)]
mod tests {
    #![allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::significant_drop_tightening
    )]
    use super::*;
    use std::process::Command;

    fn root(path: &str, git_dirs: &[&str], ignored: &[&str]) -> WatchRoot {
        let flags = Arc::new(RepoFlags::default());
        *flags.ignored.write().unwrap() = ignored.iter().map(PathBuf::from).collect();
        WatchRoot {
            path: PathBuf::from(path),
            git_dirs: git_dirs.iter().map(PathBuf::from).collect(),
            flags,
        }
    }

    #[test]
    fn source_and_index_changes_affect_the_repo() {
        let root = root("/r", &["/r/.git"], &["/r/target"]);
        assert!(root.affects(Path::new("/r/src/main.rs")));
        assert!(
            root.affects(Path::new("/r/Cargo.lock")),
            "a tracked lock file"
        );
        assert!(root.affects(Path::new("/r/.git/index")));
        assert!(root.affects(Path::new("/r/.git/HEAD")));
        assert!(root.affects(Path::new("/r/.git/refs/heads/main")));
    }

    #[test]
    fn noise_does_not_affect_the_repo() {
        let root = root("/r", &["/r/.git"], &["/r/target"]);
        assert!(!root.affects(Path::new("/r/target/debug/app.exe")));
        assert!(!root.affects(Path::new("/r/target")));
        assert!(!root.affects(Path::new("/r/.git/objects/ab/cdef")));
        assert!(!root.affects(Path::new("/r/.git/index.lock")));
        assert!(!root.affects(Path::new("/r/.git/refs/heads/main.lock")));
        assert!(!root.affects(Path::new("/other/file")));
        assert!(!root.affects(Path::new("/rr/file")), "a sibling prefix");
    }

    #[test]
    fn linked_worktree_watches_the_tree_and_the_common_dir() {
        let paths = RepoPaths {
            toplevel: PathBuf::from("/w/feature"),
            git_dir: PathBuf::from("/r/.git/worktrees/feature"),
            common_dir: PathBuf::from("/r/.git"),
            worktree: None,
        };
        let mut watched = watch_paths(&paths);
        watched.sort();
        assert_eq!(
            watched,
            vec![PathBuf::from("/r/.git"), PathBuf::from("/w/feature")]
        );
    }

    #[test]
    fn plain_repo_watches_only_the_tree() {
        let paths = RepoPaths {
            toplevel: PathBuf::from("/r"),
            git_dir: PathBuf::from("/r/.git"),
            common_dir: PathBuf::from("/r/.git"),
            worktree: None,
        };
        assert_eq!(watch_paths(&paths), vec![PathBuf::from("/r")]);
    }

    #[test]
    fn verbatim_disk_prefix_is_dropped() {
        assert_eq!(
            normalize(Path::new(r"\\?\D:\git\repo")),
            PathBuf::from(r"D:\git\repo")
        );
        assert_eq!(
            normalize(Path::new(r"\\?\UNC\server\share")),
            PathBuf::from(r"\\?\UNC\server\share")
        );
    }

    #[test]
    fn refresh_is_due_only_on_change_staleness_or_without_a_watch() {
        let now = Instant::now();
        assert!(refresh_due(None, true, false, now));
        assert!(!refresh_due(Some(now), true, false, now));
        assert!(refresh_due(Some(now), true, true, now));
        assert!(refresh_due(Some(now), false, false, now));
        assert!(refresh_due(Some(now), true, false, now + MAX_STALENESS));
    }

    fn git(dir: &Path, args: &[&str]) -> bool {
        Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .is_ok_and(|out| out.status.success())
    }

    fn wait_until(mut condition: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if condition() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }

    /// End to end against a real repository and the real watcher: a source
    /// edit and a staged file mark the repo dirty, ignored output does not, and
    /// a clean read reuses the cached result without running git.
    #[test]
    fn real_repo_is_read_again_only_after_a_relevant_change() {
        let dir = tempfile::tempdir().unwrap();
        let repo = dir.path();
        if !git(repo, &["init", "-q"]) {
            eprintln!("skipped: git unavailable");
            return;
        }
        let _ = git(repo, &["symbolic-ref", "HEAD", "refs/heads/main"]);
        std::fs::write(repo.join(".gitignore"), "target/\n").unwrap();
        std::fs::create_dir_all(repo.join("target")).unwrap();
        std::fs::write(repo.join("a.txt"), "one\n").unwrap();

        let cache = Cache::default();
        let now = Instant::now();
        let first = cache.read(repo, now).expect("a repository");
        assert_eq!(first.changed, 2, "{first:?}");
        let flags = {
            let state = cache.state.lock().unwrap();
            assert_eq!(state.repos.len(), 1);
            let repo_entry = state.repos.values().next().unwrap();
            if !repo_entry.watching {
                eprintln!("skipped: no file watcher on this platform");
                return;
            }
            Arc::clone(&repo_entry.flags)
        };

        // Let any events from the setup itself arrive, then start clean.
        std::thread::sleep(Duration::from_millis(300));
        flags.dirty.store(false, Ordering::Release);

        std::fs::write(repo.join("target/build.out"), "noise").unwrap();
        std::thread::sleep(Duration::from_millis(500));
        assert!(
            !flags.dirty.load(Ordering::Acquire),
            "ignored output must not mark the repo dirty"
        );
        assert_eq!(cache.read(repo, now).unwrap(), first, "cached result");

        std::fs::write(repo.join("b.txt"), "two\n").unwrap();
        assert!(wait_until(|| flags.dirty.load(Ordering::Acquire)));
        let second = cache.read(repo, now).unwrap();
        assert_eq!(second.changed, 3, "{second:?}");

        assert!(git(repo, &["add", "b.txt"]));
        assert!(wait_until(|| flags.dirty.load(Ordering::Acquire)));
        let third = cache.read(repo, now).unwrap();
        assert_eq!(third.staged, 1, "{third:?}");

        // Entries no session asked for are dropped together with their watches.
        let other = tempfile::tempdir().unwrap();
        assert!(cache.read(other.path(), now + FORGET_AFTER).is_none());
        let state = cache.state.lock().unwrap();
        assert!(state.repos.is_empty());
        assert!(state.watch_counts.is_empty());
        assert!(cache.roots.read().unwrap().is_empty());
    }
}
