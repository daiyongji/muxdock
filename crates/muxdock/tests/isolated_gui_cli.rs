//! Real executable rejection checks. These paths must never initialize a GUI.

use std::process::{Child, Command, Output, Stdio};
use std::time::{Duration, Instant};

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

struct OwnedChild(Option<Child>);

impl Drop for OwnedChild {
    fn drop(&mut self) {
        if let Some(child) = &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn rejected(args: &[std::ffi::OsString], cwd: &std::path::Path) -> TestResult<Output> {
    let child = Command::new(env!("CARGO_BIN_EXE_muxdock"))
        .args(args)
        .current_dir(cwd)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let mut child = OwnedChild(Some(child));
    let started = Instant::now();
    loop {
        if child
            .0
            .as_mut()
            .ok_or("owned child missing")?
            .try_wait()?
            .is_some()
        {
            break;
        }
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "CLI did not exit"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let output = child
        .0
        .take()
        .ok_or("owned child missing")?
        .wait_with_output()?;
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("[isolated-gui]"));
    Ok(output)
}

#[test]
fn isolated_gui_cli_binary_rejects_mixed_modes_without_creating_root() -> TestResult {
    let parent = tempfile::tempdir()?;
    let root = parent.path().join("new-app");
    for extra in [
        "--computer-use-mcp",
        "--manager-session-probe",
        "--manager-read-mcp",
        "--manager-planning-mcp",
        "muxdock://live-share/isolated-rejection",
        "--isolated-gui-root",
    ] {
        let args = vec![
            "--isolated-gui-root".into(),
            root.clone().into_os_string(),
            extra.into(),
        ];
        rejected(&args, parent.path())?;
        assert!(!root.exists());
    }
    assert_eq!(std::fs::read_dir(parent.path())?.count(), 0);
    for flag in ["--isolated-guiroot", "--isolated-guiRoot"] {
        rejected(&[flag.into(), root.clone().into_os_string()], parent.path())?;
        assert!(!root.exists());
    }
    Ok(())
}

#[test]
fn isolated_gui_cli_binary_rejects_existing_root_without_modifying_it() -> TestResult {
    let parent = tempfile::tempdir()?;
    let root = parent.path().join("existing-app");
    std::fs::create_dir(&root)?;
    let sentinel = root.join("keep.txt");
    std::fs::write(&sentinel, b"unchanged existing app data")?;
    rejected(
        &["--isolated-gui-root".into(), root.clone().into_os_string()],
        parent.path(),
    )?;
    assert_eq!(std::fs::read(&sentinel)?, b"unchanged existing app data");
    assert_eq!(std::fs::read_dir(&root)?.count(), 1);
    Ok(())
}

#[test]
fn isolated_gui_cli_binary_rejects_traversal_before_creating_directories() -> TestResult {
    let parent = tempfile::tempdir()?;
    let spelling = format!("{}/unused/../new-app", parent.path().display());
    rejected(
        &["--isolated-gui-root".into(), spelling.into()],
        parent.path(),
    )?;
    assert_eq!(std::fs::read_dir(parent.path())?.count(), 0);
    Ok(())
}
