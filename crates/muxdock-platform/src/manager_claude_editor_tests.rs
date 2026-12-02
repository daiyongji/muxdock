//! Bounded native editor capability checks. These are human-routed probes,
//! never an automatic input permit or a screen-based readiness recognizer.

use super::*;
use std::time::{Duration, Instant};

#[test]
#[ignore = "opt-in real Claude external-editor evidence; no submitted prompt"]
fn manager_native_real_claude_external_editor() -> TestResult {
    let input = "  editor evidence \u{9752}42\u{1f642}\r\n\tsecond line\n".repeat(60);
    run_editor_probe(&input, EditorKeyEncoding::ModeAwareRecords)
}

#[test]
#[ignore = "opt-in EOF control only; does not replace the trailing-newline acceptance"]
fn manager_native_real_claude_editor_eof_control() -> TestResult {
    let input = format!(
        "{}END",
        "  editor evidence \u{9752}42\u{1f642}\r\n\tsecond line\n".repeat(60)
    );
    run_editor_probe(&input, EditorKeyEncoding::ModeAwareRecords)
}

#[test]
#[ignore = "opt-in production Ctrl+G encoding control; original full-input acceptance retained"]
fn manager_native_real_claude_editor_production_ctrl_g() -> TestResult {
    let input = "  editor evidence \u{9752}42\u{1f642}\r\n\tsecond line\n".repeat(60);
    run_editor_probe(&input, EditorKeyEncoding::ProductionBel)
}

#[derive(Debug, Clone, Copy)]
enum EditorKeyEncoding {
    ModeAwareRecords,
    ProductionBel,
}

fn run_editor_probe(input: &str, encoding: EditorKeyEncoding) -> TestResult {
    let f = Fixture::with_input(input)?;
    let capture = f.dir.path().join("editor-capture");
    fs::create_dir(&capture)?;
    let mut session = open_capture_session(&f, &capture)?;
    let watchdog = EditorDeadline::start(Arc::clone(&session.guard.pty))?;
    let validation = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        observe_round_trip(&f, &mut session, &capture, input, encoding)
    }));
    let boundary = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> TestResult {
        let callbacks = session.hooks.test_payloads()?;
        println!(
            "Observed native hook callbacks during inspection: {}",
            callbacks.len()
        );
        assert!(
            callbacks.is_empty(),
            "inspection unexpectedly submitted a prompt"
        );
        assert!(
            session.hooks.error().is_none(),
            "inspection hook observer failed"
        );
        let run = f.run()?;
        assert!(run.native_input.is_none());
        assert!(run.claude_turn.is_none());
        assert!(run.stopped_evidence.is_none());
        Ok(())
    }));
    let child = Arc::clone(&session.guard.pty);
    drop(session);
    let until = Instant::now() + Duration::from_secs(8);
    while !child
        .lock()
        .map_err(|_| "owned child poisoned")?
        .try_wait()?
    {
        if Instant::now() >= until {
            return Err("owned editor-validation child exit not observed".into());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    println!(
        "Owned editor-validation child handle confirms exit; no separate prompt submit key sent."
    );
    drop(watchdog);
    boundary.map_err(|_| "inspection boundary assertion failed after owned-child cleanup")??;
    validation.map_err(|_| "native editor assertion failed after owned-child cleanup")?
}

fn wait_capture(
    session: &LocalClaudeSession,
    root: &Path,
    sequence: u32,
) -> Result<String, Box<dyn std::error::Error>> {
    let directory = root.join(format!("{sequence:08}"));
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(failure) = read_receipt(&directory.join("failure.txt"))? {
            return Err(format!(
                "native editor invocation {sequence} entered but failed: {}",
                String::from_utf8_lossy(&failure)
            )
            .into());
        }
        if read_receipt(&directory.join("pid.txt"))?.is_some() {
            let bytes = read_receipt(&directory.join("capture.txt"))?
                .ok_or("helper published PID without full capture")?;
            println!(
                "Editor invocation {sequence}: argv={}, capture_bytes={}",
                String::from_utf8(
                    read_receipt(&directory.join("argv.txt"))?
                        .ok_or("helper did not publish argv")?
                )?,
                bytes.len()
            );
            return String::from_utf8(bytes).map_err(Into::into);
        }
        let view = session.inspect()?;
        if !view.alive || Instant::now() >= until {
            return Err(format!(
                "native editor invocation {sequence} did not export; entered={}, argv={}, capture={}, pid={}; no repeated Ctrl+G or Enter; output={}, modes={:?}; screen: {}",
                directory.try_exists()?, directory.join("argv.txt").try_exists()?, directory.join("capture.txt").try_exists()?, directory.join("pid.txt").try_exists()?,
                view.output_bytes, view.modes, safe_screen(session)?
            ).into());
        }
        std::thread::sleep(Duration::from_millis(30));
    }
}

/// The helper's PID is used only to acquire a query/synchronize handle while its
/// file handshake holds it alive. Verify the unique temporary image path before
/// releasing it. Never terminate a numeric PID or treat helper exit as a lease.
#[allow(unsafe_code)] // Bounded Win32 process observation using an owned RAII handle.
fn release_capture(root: &Path, sequence: u32, executable: &Path) -> TestResult {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows::Win32::System::Threading::{
        GetExitCodeProcess, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW, WaitForSingleObject,
    };
    use windows::core::PWSTR;
    let directory = root.join(format!("{sequence:08}"));
    let pid: u32 = String::from_utf8(
        read_receipt(&directory.join("pid.txt"))?.ok_or("capture PID unavailable")?,
    )?
    .parse()?;
    // SAFETY: successful OpenProcess returns a newly owned process handle.
    let raw = unsafe {
        OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
            false,
            pid,
        )?
    };
    let owned = unsafe { OwnedHandle::from_raw_handle(raw.0) };
    let handle = HANDLE(owned.as_raw_handle());
    let mut image = vec![0_u16; 32_768];
    let mut length = u32::try_from(image.len())?;
    // SAFETY: the handle stays owned, and image/length are valid writable buffers.
    unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(image.as_mut_ptr()),
            &raw mut length,
        )?;
    }
    let actual = PathBuf::from(String::from_utf16(&image[..length as usize])?);
    if fs::canonicalize(actual)? != fs::canonicalize(executable)? {
        return Err("capture PID image does not match the unique temporary helper".into());
    }
    if unsafe { WaitForSingleObject(handle, 0) } != WAIT_TIMEOUT {
        return Err("capture helper exited before its release handshake".into());
    }
    fs::File::options()
        .write(true)
        .create_new(true)
        .open(directory.join("release"))?
        .sync_all()?;
    if unsafe { WaitForSingleObject(handle, 8_000) } != WAIT_OBJECT_0 {
        return Err("capture helper did not exit after release within eight seconds".into());
    }
    let mut code = 0;
    unsafe {
        GetExitCodeProcess(handle, &raw mut code)?;
    }
    println!("Editor invocation {sequence}: held handle confirms process exit, code={code}");
    if code != 0 {
        return Err(format!("capture helper failed with exit code {code}").into());
    }
    if read_receipt(&directory.join("source-unchanged.txt"))?.as_deref() != Some(b"true") {
        return Err("capture helper did not confirm unchanged source before exit".into());
    }
    println!("Editor invocation {sequence}: complete source reread unchanged before exit");
    Ok(())
}

/// An independent owned-child deadline remains active if a synchronous PTY
/// write stalls. This bounds the fixture's termination request; it does not add
/// an internal transport timeout or claim that every Windows syscall can cancel.
struct EditorDeadline {
    stop: std::sync::mpsc::Sender<()>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl EditorDeadline {
    fn start(child: OwnedPty) -> Result<Self, io::Error> {
        let (stop, receiver) = std::sync::mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("manager-editor-deadline".into())
            .spawn(move || {
                if receiver.recv_timeout(Duration::from_secs(65)).is_err()
                    && let Ok(mut child) = child.lock()
                {
                    eprintln!("Editor probe deadline: terminating only its owned native child");
                    let _ = child.kill();
                }
            })?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}
impl Drop for EditorDeadline {
    fn drop(&mut self) {
        let _ = self.stop.send(());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn wait_editor_transport(
    session: &LocalClaudeSession,
) -> Result<NativeSessionView, Box<dyn std::error::Error>> {
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        let view = session.inspect()?;
        if view.modes.bracketed_paste {
            return Ok(view);
        }
        if !view.alive || Instant::now() >= until {
            return Err(format!("native terminal transport did not return after editor; no input sent; modes={:?}; screen: {}", view.modes, view.screen.lines().filter(|line| !line.contains("http")).collect::<Vec<_>>().join("\n")).into());
        }
        std::thread::sleep(Duration::from_millis(30));
    }
}

fn request_editor(session: &mut LocalClaudeSession, encoding: EditorKeyEncoding) -> TestResult {
    let modes = session.inspect()?.modes;
    // Preserve the original mode-aware probe. The independent H3 control uses
    // the bare BEL verified through production terminal_key_bytes in the bin.
    let bytes: &[u8] =
        if matches!(encoding, EditorKeyEncoding::ModeAwareRecords) && modes.win32_input_mode {
            b"\x1b[71;34;7;1;8;1_\x1b[71;34;7;0;8;1_"
        } else {
            b"\x07"
        };
    let before = session.inspect()?.output_bytes;
    let started = Instant::now();
    println!(
        "Ctrl+G write begin: encoding={encoding:?}, win32={}, bracketed={}, output={before}, bytes={bytes:?}",
        modes.win32_input_mode, modes.bracketed_paste
    );
    session.write_human(bytes)?;
    println!(
        "Ctrl+G write/flush completed: elapsed_us={}, output={}",
        started.elapsed().as_micros(),
        session.inspect()?.output_bytes
    );
    Ok(())
}

fn safe_screen(session: &LocalClaudeSession) -> Result<String, DispatchError> {
    Ok(session
        .inspect()?
        .screen
        .lines()
        .filter(|line| !line.contains("http"))
        .collect::<Vec<_>>()
        .join("\n"))
}

fn wait_editor_return_output(session: &LocalClaudeSession, baseline: u64) -> TestResult {
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        let view = session.inspect()?;
        // Only schedule a second inspection after terminal output. This is
        // not editor readiness: expanded input can put its prefix off-screen.
        if view.output_bytes > baseline {
            println!(
                "Output in helper release/return window: baseline={baseline}, current={}, win32={}, bracketed={}",
                view.output_bytes, view.modes.win32_input_mode, view.modes.bracketed_paste
            );
            return Ok(());
        }
        if !view.alive || Instant::now() >= until {
            return Err(format!(
                "no new output in helper release/return window; no second key or Enter; {}",
                safe_screen(session)?
            )
            .into());
        }
        std::thread::sleep(Duration::from_millis(30));
    }
}

fn open_capture_session(
    f: &Fixture,
    capture: &Path,
) -> Result<LocalClaudeSession, Box<dyn std::error::Error>> {
    let script = compile_capture_editor(f.dir.path())?;
    let mut command = crate::launch::command_for_new_project_session(
        &AgentTool::ClaudeCode,
        None,
        true,
        true,
        None,
    );
    for name in ["VISUAL", "EDITOR"] {
        command
            .env
            .insert(name.into(), script.to_string_lossy().into());
    }
    command.env.insert(
        "MUXDOCK_EDITOR_CAPTURE".into(),
        capture.to_string_lossy().into(),
    );
    let config = std::env::var_os("CLAUDE_CONFIG_DIR")
        .map(PathBuf::from)
        .or_else(|| dirs::home_dir().map(|p| p.join(".claude")))
        .ok_or("Claude config missing")?;
    LocalClaudeSession::open_with_command(
        &f.store,
        &f.target,
        &f.catalog,
        &f.dir.path().join("receipts"),
        PtySize::new(120, 30),
        command,
        &config,
    )
    .map_err(Into::into)
}

fn observe_round_trip(
    f: &Fixture,
    session: &mut LocalClaudeSession,
    capture: &Path,
    input: &str,
    encoding: EditorKeyEncoding,
) -> TestResult {
    wait_for_real_binding(f, session)?;
    // Inspect the staged prompt before any external-editor round trip:
    // the editor's returned terminal mode is not readiness evidence.
    let view = wait_editor_transport(session)?;
    let normalized = muxdock_core::vt::paste::normalize_text(input, true);
    // Same production CR/tab normalization and bracketed UTF-8 framing.
    // No separate prompt submission key is sent by this capability probe.
    session.write_human(&muxdock_core::vt::paste::encode(
        input,
        view.modes.bracketed_paste,
        view.modes.win32_input_mode,
        true,
    ))?;
    // This fixture's paste chip only permits requesting an export,
    // never Enter or claiming that the exact input was consumed.
    let until = Instant::now() + Duration::from_secs(10);
    while !session
        .inspect()?
        .screen
        .lines()
        .any(|line| line == "\u{276f}\u{a0}[Pasted text #1 +120 lines]")
    {
        if Instant::now() >= until {
            return Err(format!(
                "fixture paste representation not observed; no editor key or Enter; {}",
                safe_screen(session)?
            )
            .into());
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    request_editor(session, encoding)?;
    let actual = wait_capture(session, capture, 1)?;
    println!(
        "Native full-editor export: expected={}, observed={}, exact={}",
        normalized.len(),
        actual.len(),
        normalized == actual
    );
    println!(
        "First export tail bytes: {:?}",
        &actual.as_bytes()[actual.len().saturating_sub(8)..]
    );
    assert_eq!(
        actual, normalized,
        "external editor did not export the exact staged prompt"
    );
    // Reopen unchanged input to detect transformations on editor return.
    // Subsequent output only schedules inspection; it is not return acknowledgment.
    // Snapshot while the helper is held at its file handshake. Taking this
    // only after its exit would miss a redraw completed during the handle wait.
    let before_release = session.inspect()?;
    println!(
        "Before helper release: output={}, win32={}, bracketed={}",
        before_release.output_bytes,
        before_release.modes.win32_input_mode,
        before_release.modes.bracketed_paste
    );
    release_capture(capture, 1, &f.dir.path().join("capture-editor.exe"))?;
    let after_exit = session.inspect()?;
    println!(
        "After first helper exit: output={}, win32={}, bracketed={}",
        after_exit.output_bytes,
        after_exit.modes.win32_input_mode,
        after_exit.modes.bracketed_paste
    );
    wait_editor_return_output(session, before_release.output_bytes)?;
    request_editor(session, encoding)?;
    let returned = wait_capture(session, capture, 2)?;
    release_capture(capture, 2, &f.dir.path().join("capture-editor.exe"))?;
    println!(
        "Native unchanged-editor round trip: expected={}, observed={}, exact={}",
        normalized.len(),
        returned.len(),
        returned == normalized
    );
    println!(
        "Returned export tail bytes: {:?}",
        &returned.as_bytes()[returned.len().saturating_sub(8)..]
    );
    if returned != normalized {
        return Err(format!(
            "native editor return changed exact input: expected={}, observed={}, first_difference={:?}",
            normalized.len(), returned.len(),
            normalized.bytes().zip(returned.bytes()).position(|(a, b)| a != b),
        ).into());
    }
    session.guard.verify()?;
    assert!(session.hooks.test_payloads()?.is_empty());
    assert!(f.run()?.native_input.is_none());
    assert!(f.run()?.claude_turn.is_none());
    assert!(f.run()?.stopped_evidence.is_none());
    assert_eq!(session.inspect()?.editor, NativeEditorState::Unverified);
    Ok(())
}

fn compile_capture_editor(directory: &Path) -> Result<PathBuf, Box<dyn std::error::Error>> {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    let source = directory.join("capture-editor.rs");
    let executable = directory.join("capture-editor.exe");
    // The native helper performs only bounded file I/O. In contrast to cmd.exe,
    // it never reads console input or changes the console/terminal modes.
    fs::write(
        &source,
        include_str!("../tests/fixtures/manager_editor_capture.rs"),
    )?;
    let errors = directory.join("capture-editor-build.log");
    let mut compiler = Command::new("rustc")
        .args(["--edition", "2024", "-D", "warnings"])
        .arg(&source)
        .arg("-o")
        .arg(&executable)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(fs::File::create(&errors)?)
        .creation_flags(0x0800_0000)
        .spawn()?;
    let until = Instant::now() + Duration::from_secs(30);
    loop {
        if let Some(status) = compiler.try_wait()? {
            if !status.success() {
                return Err(format!(
                    "capture helper compilation failed: {}",
                    String::from_utf8_lossy(&read_receipt(&errors)?.unwrap_or_default())
                )
                .into());
            }
            return Ok(executable);
        }
        if Instant::now() >= until {
            compiler.kill()?;
            compiler.wait()?;
            return Err("owned capture helper compiler timed out".into());
        }
        std::thread::sleep(Duration::from_millis(30));
    }
}

#[test]
fn manager_editor_capture_fixture_is_sequenced_and_preserves_source() -> TestResult {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    let dir = tempfile::tempdir()?;
    let executable = compile_capture_editor(dir.path())?;
    let capture = dir.path().join("capture");
    fs::create_dir(&capture)?;
    let source = dir.path().join("original.txt");
    let expected = "  \u{9752}42\u{1f642}\r\n\tsecond line\n";
    fs::write(&source, expected)?;
    for sequence in 1..=2 {
        let stderr_path = dir.path().join(format!("capture-{sequence}-stderr.txt"));
        let started = Instant::now();
        let mut child = Command::new(&executable)
            .arg(&source)
            .env("MUXDOCK_EDITOR_CAPTURE", &capture)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(fs::File::create(&stderr_path)?)
            .creation_flags(0x0800_0000)
            .spawn()?;
        let directory = capture.join(format!("{sequence:08}"));
        // Bounded, but with slack for spawning a fresh helper on a loaded machine.
        let until = Instant::now() + Duration::from_secs(15);
        while !directory.join("pid.txt").try_exists()? {
            let status = child.try_wait()?;
            if status.is_some() || Instant::now() >= until {
                let diagnostic = standalone_capture_diagnostic(&directory, &stderr_path);
                let evidence = dir.keep();
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!(
                    "standalone capture fixture failed to publish; sequence={sequence}, elapsed={:?}, exit_before_cleanup={status:?}, deadline_reached={}, {diagnostic}; retained={}",
                    started.elapsed(), Instant::now() >= until, evidence.display()
                ).into());
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let released = release_capture(&capture, sequence, &executable);
        if released.is_err() {
            let _ = child.kill();
        }
        let status = child.wait()?;
        released?;
        assert!(status.success());
        assert_eq!(
            fs::read(directory.join("capture.txt"))?,
            expected.as_bytes()
        );
        assert_eq!(fs::read(&source)?, expected.as_bytes());
    }
    assert_eq!(
        fs::read(capture.join("00000001/capture.txt"))?,
        fs::read(capture.join("00000002/capture.txt"))?
    );
    Ok(())
}

fn standalone_capture_diagnostic(directory: &Path, stderr: &Path) -> String {
    let files: Vec<_> = ["argv.txt", "capture.txt", "pid.txt", "failure.txt"]
        .into_iter()
        .map(|name| {
            (
                name,
                fs::metadata(directory.join(name)).map(|metadata| metadata.len()),
            )
        })
        .collect();
    let read = |path: &Path| {
        read_receipt(path)
            .map(|bytes| bytes.map(|bytes| String::from_utf8_lossy(&bytes).into_owned()))
    };
    format!(
        "entered={:?}, files={files:?}, failure={:?}, stderr={:?}",
        directory.try_exists(),
        read(&directory.join("failure.txt")),
        read(stderr)
    )
}

#[test]
fn manager_editor_capture_fixture_reports_entry_failures() -> TestResult {
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    let dir = tempfile::tempdir()?;
    let executable = compile_capture_editor(dir.path())?;
    let capture = dir.path().join("capture");
    fs::create_dir(&capture)?;
    for sequence in 1..=2 {
        let mut command = Command::new(&executable);
        command.arg(dir.path().join("missing-source.txt"));
        if sequence == 1 {
            command.arg("unexpected-extra-argument");
        }
        let mut child = command
            .env("MUXDOCK_EDITOR_CAPTURE", &capture)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(0x0800_0000)
            .spawn()?;
        let until = Instant::now() + Duration::from_secs(15);
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if Instant::now() >= until {
                child.kill()?;
                child.wait()?;
                return Err("entry-error fixture did not exit within the bounded wait".into());
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        assert!(!status.success());
        let directory = capture.join(format!("{sequence:08}"));
        assert!(directory.join("argv.txt").is_file());
        let failure = String::from_utf8(fs::read(directory.join("failure.txt"))?)?;
        if sequence == 1 {
            assert_eq!(failure, "unexpected native editor arguments");
        } else {
            assert!(failure.starts_with("source open failed:"));
        }
        assert!(!directory.join("capture.txt").try_exists()?);
        assert!(!directory.join("pid.txt").try_exists()?);
    }
    Ok(())
}
