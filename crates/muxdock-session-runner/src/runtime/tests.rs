use super::*;
use std::{collections::HashMap, io::BufRead};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn terminal() -> Terminal {
    Terminal {
        parser: VtParser::new(ScreenBuffer::new(ScreenSize { cols: 80, rows: 24 })),
        events: VecDeque::new(),
        bytes: 0,
        seq: 0,
    }
}

#[test]
fn reattach_after_wide_repaint_and_alt_resize_keeps_the_same_cut() -> TestResult {
    let mut original = terminal();
    original.parser.sink_mut().set_app_managed_screen(true);
    original.parser.feed("\x1b[?1049h甲乙\rX".as_bytes());
    for _ in 0..24 {
        original.parser.feed(b"\r\n");
    }
    original
        .parser
        .sink_mut()
        .resize(ScreenSize { cols: 72, rows: 24 });
    original.parser.feed("中\rZ".as_bytes());
    let snapshot = original
        .parser
        .export_terminal_bootstrap(TerminalSeq::new(42))?;
    let packed = compress(&snapshot)?;
    assert_eq!(packed.base_terminal_seq, 42);
    let (seq, mut restored) = VtParser::import_terminal_bootstrap(packed.payload.decode()?)?;
    assert_eq!(seq.get(), 42);
    assert_eq!(restored.sink().cell(23, 0).ch, 'Z');
    assert_eq!(restored.sink().cell(23, 1).ch, ' ');
    restored.feed(b"!");
    original.parser.feed(b"!");
    assert_eq!(
        restored.export_terminal_bootstrap(seq)?,
        original.parser.export_terminal_bootstrap(seq)?
    );
    Ok(())
}

#[test]
fn snapshot_and_replay_have_one_cut_across_partial_vt_and_resize() -> TestResult {
    let mut original = terminal();
    original.parser.feed(b"hello\x1b[3");
    original.push(TerminalEvent::Output {
        data: b"hello\x1b[3".to_vec(),
    });
    let snapshot = original
        .parser
        .export_terminal_bootstrap(TerminalSeq::new(original.seq))?;
    let (sequence, mut restored) = VtParser::import_terminal_bootstrap(snapshot)?;
    original.parser.feed(b"1m world");
    original.push(TerminalEvent::Output {
        data: b"1m world".to_vec(),
    });
    original.parser.sink_mut().resize(ScreenSize {
        cols: 100,
        rows: 30,
    });
    original.push(TerminalEvent::Resize {
        cols: 100,
        rows: 30,
    });
    let RunnerReply::Events {
        events, has_more, ..
    } = original.read(sequence.get(), READ_MAX_BYTES)
    else {
        return Err("expected events".into());
    };
    assert!(!has_more);
    for event in events {
        match event.event {
            TerminalEvent::Output { data } => restored.feed(&data),
            TerminalEvent::Resize { cols, rows } => {
                restored.sink_mut().resize(ScreenSize { cols, rows });
            }
        }
    }
    assert_eq!(
        original
            .parser
            .export_terminal_bootstrap(TerminalSeq::new(3))?,
        restored.export_terminal_bootstrap(TerminalSeq::new(3))?
    );
    Ok(())
}

#[test]
fn ring_is_bounded_and_gaps_request_new_snapshot() {
    let mut ring = terminal();
    for _ in 0..=(RING_BYTES / 4096) {
        ring.push(TerminalEvent::Output {
            data: vec![b'x'; 4096],
        });
    }
    assert!(ring.bytes <= RING_BYTES);
    assert!(matches!(ring.read(0, 1), RunnerReply::Gap { .. }));
    assert!(matches!(
        ring.read(ring.seq + 1, READ_MAX_BYTES),
        RunnerReply::Gap { .. }
    ));
}

#[test]
fn screen_answers_dsr_even_without_a_viewer() {
    let replies = Arc::new(Mutex::new(Vec::<u8>::new()));
    let captured = Arc::clone(&replies);
    let mut terminal = terminal();
    terminal.parser.sink_mut().set_reply_writer(move |text| {
        captured
            .lock_or_recover()
            .extend_from_slice(text.as_bytes());
    });
    terminal.parser.feed(b"\x1b[6n");
    assert_eq!(&*replies.lock_or_recover(), b"\x1b[1;1R");
}

#[test]
fn expired_lease_stops_partial_input_before_more_bytes_are_written() {
    struct OneByteWriter(Vec<u8>);
    impl Write for OneByteWriter {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0.push(bytes[0]);
            Ok(1)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let checks = AtomicUsize::new(0);
    let mut writer = OneByteWriter(Vec::new());
    let result = write_bounded(&mut writer, b"must-not-complete", || {
        checks.fetch_add(1, Ordering::Relaxed) < 2
    });
    assert!(result.is_err());
    assert_eq!(writer.0, b"mu");
}

#[test]
fn unread_pty_input_times_out_without_blocking_control_forever() {
    struct FullWriter;
    impl Write for FullWriter {
        fn write(&mut self, _bytes: &[u8]) -> io::Result<usize> {
            Err(io::ErrorKind::WouldBlock.into())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let started = Instant::now();
    let result = write_bounded(&mut FullWriter, b"input", || true);
    assert!(matches!(result, Err(error) if error.kind() == io::ErrorKind::TimedOut));
    assert!(started.elapsed() < Duration::from_secs(2));
}

/// Child fixture, executed only inside a PTY by the integration test below.
#[test]
#[ignore = "PTY child fixture, invoked by real_pty_survives_controller_disconnect"]
fn pty_fixture() {
    if std::env::var("MUXDOCK_RUNNER_TEST_CHILD").as_deref() != Ok("1") {
        return;
    }
    assert!(std::env::var_os("NOTIFY_SOCKET").is_none());
    assert_eq!(
        std::env::var("MUXDOCK_AGENT_ENV_FIXTURE").as_deref(),
        Ok("retained")
    );
    println!("RUNNER_FIXTURE_READY");
    let _ = io::stdout().flush();
    for line in io::stdin().lock().lines() {
        let Ok(line) = line else {
            break;
        };
        println!("RUNNER_FIXTURE_OUTPUT:{line}");
        let _ = io::stdout().flush();
        if line.contains("finish-fixture") {
            break;
        }
    }
}

struct Cleanup(Arc<Runtime>);
impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = self.0.pty.lock_or_recover().kill();
    }
}

/// A temporary directory whose path has no symlink, which Host state refuses:
/// macOS's TMPDIR is under the `/var` link. Windows keeps the plain path,
/// because `canonicalize` adds a `\\?\` prefix there.
fn real_tempdir() -> io::Result<tempfile::TempDir> {
    if cfg!(unix) {
        tempfile::tempdir_in(std::env::temp_dir().canonicalize()?)
    } else {
        tempfile::tempdir()
    }
}

fn config(path: &Path) -> io::Result<RunnerConfig> {
    Ok(RunnerConfig {
        session_id: "session".into(),
        run_id: "0123456789abcdef0123456789abcdef".into(),
        project_id: "project".into(),
        project_path: path.to_owned(),
        program: std::env::current_exe()?.to_string_lossy().into_owned(),
        args: vec![
            "--ignored".into(),
            "--exact".into(),
            "runtime::tests::pty_fixture".into(),
            "--nocapture".into(),
        ],
        env: HashMap::from([
            ("MUXDOCK_RUNNER_TEST_CHILD".into(), "1".into()),
            (
                "NOTIFY_SOCKET".into(),
                "host-service-notification-socket".into(),
            ),
            ("MUXDOCK_AGENT_ENV_FIXTURE".into(), "retained".into()),
        ]),
        cols: 80,
        rows: 24,
        ipc_secret: "0123456789abcdef0123456789abcdef".into(),
        native_session_id: None,
        native_tool: None,
    })
}

fn command(runtime: &Runtime, host_generation: u64, command: RunnerCommand) -> RunnerReply {
    runtime.handle(RunnerRequest {
        protocol_version: IPC_VERSION,
        run_id: runtime.config.run_id.clone(),
        ipc_secret: runtime.config.ipc_secret.clone(),
        host_generation,
        command,
    })
}

fn wait_output(runtime: &Runtime, needle: &str) -> io::Result<()> {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let terminal = runtime.terminal.lock_or_recover();
        let bytes: Vec<_> = terminal
            .events
            .iter()
            .flat_map(|event| match &event.event {
                TerminalEvent::Output { data } => data.clone(),
                TerminalEvent::Resize { .. } => Vec::new(),
            })
            .collect();
        if String::from_utf8_lossy(&bytes).contains(needle) {
            return Ok(());
        }
        drop(terminal);
        if Instant::now() >= deadline {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                format!("missing fixture output: {needle}"),
            ));
        }
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
#[allow(clippy::too_many_lines)] // One lifecycle preserves and compares the same real PTY.
fn real_pty_survives_controller_disconnect() -> TestResult {
    let directory = real_tempdir()?;
    let mut config = config(directory.path())?;
    config.native_tool = Some(crate::protocol::NativeTool::Codex);
    config.native_session_id = Some("01234567-89ab-cdef-0123-456789abcdef".into());
    let (runtime, _) = start(config, "fixture".into())?;
    let status_path = directory.path().join("status.json");
    *runtime.status_path.lock_or_recover() = Some(status_path.clone());
    let _cleanup = Cleanup(Arc::clone(&runtime));
    wait_output(&runtime, "RUNNER_FIXTURE_READY")?;
    assert!(matches!(
        command(&runtime, 1, RunnerCommand::BindHost),
        RunnerReply::Ok
    ));
    assert!(matches!(
        command(
            &runtime,
            1,
            RunnerCommand::SetController {
                generation: 1,
                lease_until_ms: now_ms() + 10_000
            }
        ),
        RunnerReply::Ok
    ));
    assert!(matches!(
        command(
            &runtime,
            1,
            RunnerCommand::Input {
                controller_generation: 1,
                data: b"first-fixture\r\n".to_vec()
            }
        ),
        RunnerReply::Ok
    ));
    wait_output(&runtime, "RUNNER_FIXTURE_OUTPUT:first-fixture")?;
    let before = runtime.status();
    // Losing every Host client leaves PTY ownership with this independent runner.
    assert!(matches!(
        command(&runtime, 2, RunnerCommand::BindHost),
        RunnerReply::Ok
    ));
    assert!(matches!(
        command(&runtime, 1, RunnerCommand::Stop),
        RunnerReply::Error { .. }
    ));
    assert!(matches!(
        command(
            &runtime,
            2,
            RunnerCommand::Input {
                controller_generation: 1,
                data: b"bad\n".to_vec()
            }
        ),
        RunnerReply::Error { .. }
    ));
    assert!(matches!(
        command(
            &runtime,
            2,
            RunnerCommand::SetController {
                generation: 2,
                lease_until_ms: now_ms().saturating_sub(1)
            }
        ),
        RunnerReply::Ok
    ));
    assert!(matches!(
        command(
            &runtime,
            2,
            RunnerCommand::Resize {
                controller_generation: 2,
                cols: 100,
                rows: 30
            }
        ),
        RunnerReply::Error { .. }
    ));
    assert!(matches!(
        command(
            &runtime,
            2,
            RunnerCommand::SetController {
                generation: 3,
                lease_until_ms: now_ms() + 10_000
            }
        ),
        RunnerReply::Ok
    ));
    assert!(matches!(
        command(
            &runtime,
            2,
            RunnerCommand::Input {
                controller_generation: 3,
                data: b"second-fixture\r\n".to_vec()
            }
        ),
        RunnerReply::Ok
    ));
    wait_output(&runtime, "RUNNER_FIXTURE_OUTPUT:second-fixture")?;
    assert_eq!(runtime.status().child_pid, before.child_pid);
    assert_eq!(runtime.status().instance_id, before.instance_id);
    assert!(matches!(
        command(
            &runtime,
            2,
            RunnerCommand::Input {
                controller_generation: 3,
                data: b"/clear\r\n".to_vec()
            }
        ),
        RunnerReply::Ok
    ));
    assert!(runtime.status().native_session_id.is_none());
    let saved: RunnerStatus = serde_json::from_slice(&std::fs::read(status_path)?)?;
    assert!(saved.native_session_id.is_none());
    assert!(matches!(
        command(&runtime, 2, RunnerCommand::Stop),
        RunnerReply::Ok
    ));
    let deadline = Instant::now() + Duration::from_secs(10);
    while runtime.status().state != RunState::Exited {
        runtime.poll_exit();
        if Instant::now() >= deadline {
            return Err("PTY did not exit".into());
        }
        thread::sleep(Duration::from_millis(20));
    }
    assert!(runtime.status().exited_at_ms.is_some());
    Ok(())
}

#[test]
fn authenticated_ipc_rejects_wrong_secret_and_reconnects() -> TestResult {
    let directory = real_tempdir()?;
    let listener = LocalListener::bind(&directory.path().join("ipc.sock"))?;
    let endpoint = listener.endpoint();
    let config = config(directory.path())?;
    let (runtime, _) = start(config.clone(), endpoint.clone())?;
    let _cleanup = Cleanup(Arc::clone(&runtime));
    let worker_runtime = Arc::clone(&runtime);
    let worker = thread::spawn(move || -> io::Result<()> {
        for _ in 0..3 {
            serve_connection(listener.accept()?, &worker_runtime)?;
        }
        Ok(())
    });
    let mut request = RunnerRequest {
        protocol_version: IPC_VERSION,
        run_id: config.run_id,
        ipc_secret: "wrong".into(),
        host_generation: 1,
        command: RunnerCommand::BindHost,
    };
    assert!(matches!(
        crate::transport::request(&endpoint, &request)?,
        RunnerReply::Error { .. }
    ));
    request.ipc_secret = config.ipc_secret;
    assert!(matches!(
        crate::transport::request(&endpoint, &request)?,
        RunnerReply::Ok
    ));
    request.command = RunnerCommand::Status;
    assert!(matches!(
        crate::transport::request(&endpoint, &request)?,
        RunnerReply::Status { .. }
    ));
    worker.join().map_err(|_| "IPC test thread panicked")??;
    Ok(())
}

#[cfg(unix)]
#[test]
fn real_unix_pty_waiting_for_dsr_starts_without_clients() -> TestResult {
    let directory = tempfile::tempdir()?;
    let mut config = config(directory.path())?;
    config.program = "/bin/sh".into();
    config.args = vec!["-c".into(), r#"stty raw -echo; printf '\033[6n'; reply=$(dd bs=1 count=6 2>/dev/null); printf 'DSR_REPLY=%s\n' "$reply"; sleep 10"#.into()];
    let (runtime, _) = start(config, "fixture".into())?;
    let _cleanup = Cleanup(Arc::clone(&runtime));
    wait_output(&runtime, "DSR_REPLY=\u{1b}[1;1R")?;
    Ok(())
}

#[test]
fn compressed_snapshot_carries_the_same_terminal_state_and_cut() -> TestResult {
    let mut terminal = terminal();
    for line in 0..200 {
        let data = format!("line {line}: {}\r\n", "terminal output ".repeat(4)).into_bytes();
        terminal.parser.feed(&data);
        terminal.push(TerminalEvent::Output { data });
    }
    let snapshot = terminal
        .parser
        .export_terminal_bootstrap(TerminalSeq::new(terminal.seq))?;
    let compressed = compress(&snapshot)?;
    assert_eq!(compressed.base_terminal_seq, terminal.seq);
    assert_eq!(compressed.payload.decode()?, snapshot);
    let json = serde_json::to_vec(&compressed)?;
    assert!(json.len() * 4 < serde_json::to_vec(&snapshot)?.len());
    let reply: RunnerReply =
        serde_json::from_slice(&serde_json::to_vec(&RunnerReply::CompressedSnapshot {
            snapshot: compressed.clone(),
        })?)?;
    assert!(
        matches!(reply, RunnerReply::CompressedSnapshot { snapshot } if snapshot == compressed)
    );
    Ok(())
}

#[test]
fn agent_runs_keep_their_live_grid_on_resize() {
    for tool in [
        NativeTool::ClaudeCode,
        NativeTool::Codex,
        NativeTool::OpenCode,
    ] {
        assert!(repaints_own_screen(Some(tool)), "{tool:?}");
    }
    assert!(!repaints_own_screen(None));
}
