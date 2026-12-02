use super::*;
use std::process::{Child, Command, Stdio};
use std::sync::Barrier;
use std::time::{Duration, Instant};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn parent() -> Result<(tempfile::TempDir, PathBuf), Box<dyn std::error::Error>> {
    let temporary = tempfile::tempdir()?;
    let canonical = fs::canonicalize(temporary.path())?;
    Ok((temporary, canonical))
}

#[test]
fn app_scope_local_install_publishes_complete_paths_and_never_retargets() -> TestResult {
    let (_temporary, parent) = parent()?;
    let requested = parent.join("new-scope");
    let state = ScopeState::new();
    let root = state.install(&requested)?;
    assert_eq!(root, fs::canonicalize(&requested)?);
    let selected = state.directories().clone();
    assert_eq!(selected.root, Some(root.clone()));
    assert_eq!(selected.config, Some(root.join("config")));
    assert_eq!(selected.data, Some(root.join("data")));
    assert_eq!(selected.cache, Some(root.join("cache")));
    assert!(
        selected.legacy_config.is_none()
            && selected.legacy_data.is_none()
            && selected.legacy_cache.is_none()
    );
    for child in ["config", "data", "cache"] {
        assert!(root.join(child).is_dir());
    }
    let other = parent.join("must-not-be-created");
    assert!(state.install(&other).is_err());
    assert!(!other.exists());
    assert_eq!(state.directories(), &selected);
    Ok(())
}

#[test]
fn app_scope_invalid_existing_dot_and_missing_parent_paths_publish_nothing() -> TestResult {
    let (_temporary, parent) = parent()?;
    let existing = parent.join("existing");
    fs::create_dir(&existing)?;
    let file = parent.join("file");
    fs::write(&file, b"owned sentinel")?;
    let nested = parent.join("nested");
    fs::create_dir(&nested)?;
    let mut dot = parent.as_os_str().to_os_string();
    dot.push(std::path::MAIN_SEPARATOR.to_string());
    dot.push(".");
    dot.push(std::path::MAIN_SEPARATOR.to_string());
    dot.push("dot-child");
    let mut parent_dot = nested.as_os_str().to_os_string();
    parent_dot.push(std::path::MAIN_SEPARATOR.to_string());
    parent_dot.push("..");
    parent_dot.push(std::path::MAIN_SEPARATOR.to_string());
    parent_dot.push("escape");
    let parent_dot = PathBuf::from(parent_dot);
    assert!(forbidden_segments(&parent_dot));
    for invalid in [
        PathBuf::from("relative"),
        existing.clone(),
        parent_dot,
        PathBuf::from(dot),
        parent.join("missing").join("child"),
        file.join("child"),
    ] {
        let state = ScopeState::new();
        assert!(
            state.install(&invalid).is_err(),
            "accepted invalid path {invalid:?}"
        );
        assert!(state.initialized.get().is_none());
    }
    assert_eq!(fs::read(&file)?, b"owned sentinel");
    assert_eq!(fs::read_dir(existing)?.count(), 0);
    assert!(!parent.join("dot-child").exists() && !parent.join("missing").exists());
    assert!(!parent.join("escape").exists());
    Ok(())
}

#[test]
fn app_scope_default_selection_rejects_late_install_without_creating_root() -> TestResult {
    let (_temporary, parent) = parent()?;
    let state = ScopeState::new();
    let normal = state.directories().clone();
    assert_eq!(normal, Directories::user());
    assert!(normal.root.is_none());
    let root = parent.join("late-scope");
    assert_eq!(
        state
            .install(&root)
            .err()
            .ok_or("late installation succeeded")?
            .kind(),
        io::ErrorKind::AlreadyExists
    );
    assert!(!root.exists());
    assert_eq!(state.directories(), &normal);
    Ok(())
}

#[test]
fn app_scope_concurrent_installers_create_exactly_one_scope() -> TestResult {
    let (_temporary, parent) = parent()?;
    let roots = [parent.join("first"), parent.join("second")];
    let state = ScopeState::new();
    let barrier = Barrier::new(2);
    let results = std::thread::scope(|threads| {
        let first = threads.spawn(|| {
            barrier.wait();
            state.install(&roots[0])
        });
        let second = threads.spawn(|| {
            barrier.wait();
            state.install(&roots[1])
        });
        [first.join(), second.join()]
    });
    let mut successes = Vec::new();
    for result in results {
        match result.map_err(|_| "scope worker panicked")? {
            Ok(root) => successes.push(root),
            Err(error) => assert_eq!(error.kind(), io::ErrorKind::AlreadyExists),
        }
    }
    assert_eq!(successes.len(), 1);
    let selected = state.directories();
    assert_eq!(selected.root.as_ref(), successes.first());
    assert_eq!(roots.iter().filter(|root| root.exists()).count(), 1);
    assert_eq!(selected.config, Some(successes[0].join("config")));
    assert_eq!(selected.data, Some(successes[0].join("data")));
    assert_eq!(selected.cache, Some(successes[0].join("cache")));
    Ok(())
}

#[test]
fn app_scope_first_query_racing_install_observes_only_one_complete_choice() -> TestResult {
    let (_temporary, parent) = parent()?;
    let root = parent.join("race");
    let state = ScopeState::new();
    let barrier = Barrier::new(2);
    let (installed, queried) = std::thread::scope(|threads| {
        let install = threads.spawn(|| {
            barrier.wait();
            state.install(&root)
        });
        let query = threads.spawn(|| {
            barrier.wait();
            state.directories().clone()
        });
        (install.join(), query.join())
    });
    let queried = queried.map_err(|_| "path query panicked")?;
    match installed.map_err(|_| "installation panicked")? {
        Ok(root) => {
            assert_eq!(queried.root, Some(root.clone()));
            for child in ["config", "data", "cache"] {
                assert!(root.join(child).is_dir());
            }
        }
        Err(error) => {
            assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
            assert_eq!(queried, Directories::user());
            assert!(!root.exists());
        }
    }
    assert_eq!(state.directories(), &queried);
    Ok(())
}

#[cfg(any(unix, windows))]
#[test]
fn app_scope_link_or_reparse_ancestor_is_rejected_without_writing_target() -> TestResult {
    let (_temporary, parent) = parent()?;
    let target = parent.join("target");
    let alias = parent.join("alias");
    fs::create_dir(&target)?;
    create_alias(&target, &alias)?;
    let state = ScopeState::new();
    let rejected = state.install(&alias.join("must-not-exist"));
    remove_alias(&alias)?;
    assert!(rejected.is_err());
    assert!(state.initialized.get().is_none());
    assert_eq!(fs::read_dir(&target)?.count(), 0);
    Ok(())
}

const CHILD_TEST: &str = "app_scope::tests::app_scope_global_fixture_child";

#[test]
fn app_scope_global_paths_and_migration_are_verified_in_independent_processes() -> TestResult {
    let (_temporary, parent) = parent()?;
    for mode in ["isolated", "default"] {
        let mut command = Command::new(std::env::current_exe()?);
        command
            .args([
                "--exact",
                CHILD_TEST,
                "--ignored",
                "--nocapture",
                "--",
                mode,
            ])
            .arg(parent.join(mode))
            .current_dir(&parent);
        run_owned(&mut command)?;
    }
    assert!(parent.join("isolated/config").is_dir());
    assert!(parent.join("isolated/data/sessions").is_dir());
    assert!(!parent.join("default").exists());
    Ok(())
}

#[test]
#[ignore = "Invoked only by the independent process app-scope fixture"]
fn app_scope_global_fixture_child() -> TestResult {
    let args: Vec<_> = std::env::args_os().collect();
    let separator = args
        .iter()
        .position(|value| value == "--")
        .ok_or("scope fixture argv boundary missing")?;
    let tail = &args[separator + 1..];
    if tail.len() != 2 {
        return Err("scope fixture requires mode and root".into());
    }
    let root = PathBuf::from(&tail[1]);
    if tail[0] == "default" {
        assert!(!is_isolated());
        assert_eq!(
            crate::paths::config_dir(),
            dirs::config_dir().map(|path| path.join("muxdock"))
        );
        assert!(install_isolated(&root).is_err());
        assert!(!root.exists());
        return Ok(());
    }
    if tail[0] != "isolated" {
        return Err("invalid scope fixture mode".into());
    }
    let root = install_isolated(&root)?;
    assert!(is_isolated());
    assert_eq!(crate::paths::config_dir(), Some(root.join("config")));
    assert_eq!(crate::paths::data_dir(), Some(root.join("data")));
    assert_eq!(crate::paths::cache_dir(), Some(root.join("cache")));
    assert_eq!(crate::paths::crash_dir(), Some(root.join("cache/crash")));
    assert_eq!(crate::paths::legacy_config_dir(), None);
    assert_eq!(crate::paths::legacy_data_dir(), None);
    assert_eq!(crate::paths::legacy_cache_dir(), None);
    crate::paths::migrate_legacy_dirs();
    for child in ["config", "data", "cache"] {
        assert_eq!(fs::read_dir(root.join(child))?.count(), 0);
    }
    let _settings = crate::settings::FileSettings::new();
    let _sessions = crate::session_store::FileSessionStore::new();
    assert!(root.join("data/sessions").is_dir());
    let managers = crate::manager_workspace_store::FileManagerWorkspaces::in_app_data()
        .ok_or("Manager path unavailable")?;
    assert_eq!(managers.root(), root.join("data/managers"));
    assert!(!managers.root().exists());
    assert!(install_isolated(&root.join("second")).is_err());
    assert!(!root.join("second").exists());
    Ok(())
}

struct OwnedChild(Child);
impl Drop for OwnedChild {
    fn drop(&mut self) {
        if self.0.try_wait().ok().flatten().is_none() {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

fn run_owned(command: &mut Command) -> io::Result<()> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    crate::configure_background_command(command);
    let mut child = OwnedChild(command.spawn()?);
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child.0.try_wait()? {
            return if status.success() {
                Ok(())
            } else {
                Err(io::Error::other(format!(
                    "owned scope fixture exited with {status}"
                )))
            };
        }
        if Instant::now() >= deadline {
            return Err(io::Error::other(
                "owned scope fixture exceeded 10s deadline",
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(unix)]
fn create_alias(target: &Path, alias: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, alias)
}
#[cfg(unix)]
fn remove_alias(alias: &Path) -> io::Result<()> {
    fs::remove_file(alias)
}
#[cfg(windows)]
fn remove_alias(alias: &Path) -> io::Result<()> {
    fs::remove_dir(alias)
}

#[cfg(windows)]
fn create_alias(target: &Path, alias: &Path) -> io::Result<()> {
    let quote = |path: &Path| -> io::Result<String> {
        Ok(format!(
            "'{}'",
            path.to_str()
                .ok_or_else(|| io::Error::other("fixture path is not UTF-8"))?
                .replace('\'', "''")
        ))
    };
    let powershell = PathBuf::from(
        std::env::var_os("SystemRoot").ok_or_else(|| io::Error::other("SystemRoot unavailable"))?,
    )
    .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let script = format!(
        "$ErrorActionPreference='Stop'; New-Item -ItemType Junction -Path {} -Value {} | Out-Null",
        quote(alias)?,
        quote(target)?
    );
    let mut command = Command::new(powershell);
    command
        .args(["-NoProfile", "-NonInteractive", "-Command"])
        .arg(script);
    run_owned(&mut command)
}
