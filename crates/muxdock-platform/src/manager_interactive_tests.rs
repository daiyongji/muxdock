use super::*;
use crate::manager_execution::{ExecutionPreviewRequest, ExecutionTransport, ManagerExecution};
use crate::manager_setup::{create_manager_in_directory, prepare_create};
use muxdock_core::manager::{Change, DecisionRequest, EventId, OperationId, TaskId, TaskSpec};
use muxdock_core::manager_workspace::{CreationProject, ManagerId, ManagerSettings};
use std::io::BufRead as _;
use std::sync::Mutex;

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn hook(kind: &str, prompt: Option<&str>, prompt_id: &str) -> HookPayload {
    HookPayload {
        session_id: "session".into(),
        cwd: String::new(),
        hook_event_name: kind.into(),
        agent_id: None,
        prompt_id: Some(prompt_id.into()),
        prompt: prompt.map(str::to_owned),
        last_assistant_message: Some("检查完成🙂".into()),
        error: None,
    }
}

#[test]
fn interactive_reports_only_the_original_prompt_once() {
    let mut state = TurnTracker::new("task".into());
    assert!(state.event(&hook("Stop", None, "first")).is_empty());
    assert!(matches!(
        state
            .event(&hook("UserPromptSubmit", Some("task"), "first"))
            .as_slice(),
        [output::Observation::Session(_)]
    ));
    assert!(
        state
            .event(&hook("UserPromptSubmit", Some("task"), "first"))
            .is_empty()
    );
    assert!(state.event(&hook("PreToolUse", None, "foreign")).is_empty());
    assert!(matches!(
        state.event(&hook("PreToolUse", None, "first")).as_slice(),
        [output::Observation::Started]
    ));
    assert!(state.event(&hook("PreToolUse", None, "first")).is_empty());
    assert!(matches!(
        state.event(&hook("Stop", None, "first")).as_slice(),
        [output::Observation::Result { .. }]
    ));
    assert!(state.event(&hook("Stop", None, "first")).is_empty());
    assert!(
        state
            .event(&hook("UserPromptSubmit", Some("follow up"), "next"))
            .is_empty()
    );
}

#[test]
fn interactive_human_takeover_never_attributes_later_answers_to_the_task() {
    let mut state = TurnTracker::new("task".into());
    let _ = state.event(&hook("UserPromptSubmit", Some("task"), "first"));
    assert!(matches!(
        state
            .event(&hook("UserPromptSubmit", Some("different task"), "second"))
            .as_slice(),
        [output::Observation::Error(_)]
    ));
    assert!(state.event(&hook("Stop", None, "second")).is_empty());
    assert!(state.event(&hook("Stop", None, "first")).is_empty());
}

#[test]
fn interactive_text_only_turn_and_api_failure_remain_distinct() {
    let mut state = TurnTracker::new("task".into());
    let _ = state.event(&hook("UserPromptSubmit", Some("task"), "first"));
    assert!(matches!(
        state.event(&hook("Stop", None, "first")).as_slice(),
        [
            output::Observation::Started,
            output::Observation::Result { .. }
        ]
    ));
    let mut failed = TurnTracker::new("task".into());
    let _ = failed.event(&hook("UserPromptSubmit", Some("task"), "first"));
    assert!(matches!(
        failed.event(&hook("StopFailure", None, "first")).as_slice(),
        [output::Observation::Error(_)]
    ));
    assert!(failed.event(&hook("Stop", None, "first")).is_empty());
}

struct Fixture {
    root: tempfile::TempDir,
    store: FileManagerWorkspaces,
    id: ManagerId,
    catalog: VerifiedProjectCatalog,
}
impl Fixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let root = tempfile::tempdir()?;
        std::fs::create_dir(root.path().join("project"))?;
        let catalog_path = root.path().join("projects.toml");
        std::fs::write(
            &catalog_path,
            format!(
                "version=2\n[[project]]\nid='project'\nname='Test'\ntarget='local'\npath={}\n",
                serde_json::to_string(&root.path().join("project"))?,
            ),
        )?;
        let catalog = VerifiedProjectCatalog::load(&catalog_path)?;
        let store = FileManagerWorkspaces::at(root.path().join("registry"));
        let setup = prepare_create(
            ManagerSettings {
                name: "Interactive fixture".into(),
                workspace: root.path().join("orchestrator"),
                agent: Agent::ClaudeCode,
            },
            vec![CreationProject {
                project_id: "project".into(),
                agent: Some(Agent::ClaudeCode),
            }],
            Some(&catalog),
        )?;
        let id = create_manager_in_directory(&store, &setup)?.manager_id;
        let saved = store.load(&id)?;
        store.transact(
            &id,
            saved.revision(),
            DecisionRequest {
                source_event: EventId("task".into()),
                operation_id: OperationId("task".into()),
                expected_revision: saved.ledger().revision(),
                rationale: "fixture".into(),
                changes: vec![Change::CreateTask {
                    id: TaskId("task".into()),
                    goal_id: None,
                    project_id: "project".into(),
                    spec: TaskSpec {
                        objective: "读取文件并汇报🙂\n".into(),
                        scope: "只读".into(),
                        acceptance: "报告包含真实检查".into(),
                    },
                }],
            },
        )?;
        Ok(Self {
            root,
            store,
            id,
            catalog,
        })
    }
    fn prepare(&self) -> Result<(DispatchTarget, String), Box<dyn std::error::Error>> {
        self.prepare_agent(Agent::ClaudeCode)
    }
    fn prepare_agent(
        &self,
        agent: Agent,
    ) -> Result<(DispatchTarget, String), Box<dyn std::error::Error>> {
        let saved = self.store.load(&self.id)?;
        let service = ManagerExecution::new(&self.store, self.id.clone())?;
        let prepared = service.preview(
            ExecutionPreviewRequest {
                transport: Some(ExecutionTransport::NativeCommand),
                agent: Some(agent),
                task_id: TaskId("task".into()),
                task_revision: 1,
                expected_configuration_revision: saved.revision(),
                expected_ledger_revision: saved.ledger().revision(),
            },
            &self.catalog,
        )?;
        assert_eq!(
            prepared.preview().transport,
            ExecutionTransport::Interactive
        );
        let request = prepared.preview().request_id.clone();
        let result = service.prepare(&request, Some(&prepared))?;
        let target = DispatchTarget {
            manager_id: self.id.clone(),
            configuration_revision: saved.revision(),
            run: result.run,
        };
        Ok((target, request))
    }
}

#[test]
#[allow(clippy::too_many_lines)] // One real observer lifecycle through the launch and journal boundary.
fn interactive_codex_launch_preserves_input_and_collects_only_its_first_turn() -> TestResult {
    let f = Fixture::new()?;
    let (target, request) = f.prepare_agent(Agent::Codex)?;
    let home = f.root.path().join("codex");
    let calls = Arc::new(Mutex::new(PtyCalls::default()));
    let mut captured = None;
    let mut pty = launch_with(
        &f.store,
        &target,
        &f.catalog,
        PtySize::default(),
        SpawnConfig {
            program: "codex-fixture".into(),
            env: [("CODEX_HOME".into(), home.to_string_lossy().into_owned())].into(),
            ..SpawnConfig::default()
        },
        |command, _| {
            captured = Some(command.clone());
            Ok(Box::new(MockPty(Arc::clone(&calls))))
        },
    )?;
    let command = captured.ok_or("command")?;
    assert_eq!(command.args.len(), 2);
    assert_eq!(command.args[0], "--");
    assert!(!command.args.iter().any(|arg| matches!(
        arg.as_str(),
        "exec" | "--json" | "--print" | "--settings" | "--dangerously-bypass-hook-trust"
    )));
    pty.writer().write_all(b"human input\r\x03")?;
    pty.resize(PtySize::new(120, 40))?;
    assert_eq!(
        calls.lock().map_err(|_| "calls")?.written,
        b"human input\r\x03"
    );
    assert_eq!(
        calls.lock().map_err(|_| "calls")?.sizes,
        vec![PtySize::new(120, 40)]
    );
    let saved = f.store.load(&f.id)?;
    let run = &saved.ledger().runs()[&target.run.run_id];
    assert_eq!(run.worker_protocol.as_ref().ok_or("protocol")?.version, 4);
    assert!(run.session.native_session_id.is_none());
    assert!(
        super::super::program::command(run).is_err(),
        "legacy exec cannot launch a task"
    );
    let mut wire = serde_json::to_value(saved.ledger())?;
    assert_eq!(wire["version"], 16);
    wire["version"] = 15.into();
    assert!(serde_json::from_value::<muxdock_core::manager::ManagerLedger>(wire).is_err());
    let directory = home.join("sessions/2099/09/16");
    std::fs::create_dir_all(&directory)?;
    let id = "00000000-0000-4000-8000-000000000004";
    let path = directory.join(format!("rollout-2099-09-16T00-00-00-{id}.jsonl"));
    let mut rollout = std::fs::File::create(&path)?;
    for record in [
        json!({"type":"session_meta", "payload":{"id":id,"timestamp":"2099-09-16T00:00:00Z","cwd":command.cwd,"source":"cli"}}),
        json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"original"}}),
        json!({"type":"event_msg","payload":{"type":"user_message","message":command.args.last()}}),
        json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"foreign","last_agent_message":"must ignore"}}),
        json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"original","last_agent_message":"verified Codex outcome🙂"}}),
        json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"follow-up"}}),
        json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"follow-up","last_agent_message":"must not replace"}}),
    ] {
        writeln!(rollout, "{record}")?;
    }
    rollout.flush()?;
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        let saved = f.store.load(&f.id)?;
        let run = &saved.ledger().runs()[&target.run.run_id];
        if run.report.is_some() {
            assert_eq!(run.report.as_deref(), Some("verified Codex outcome🙂"));
            assert!(run.started);
            assert_eq!(
                run.command
                    .as_ref()
                    .ok_or("state")?
                    .native_session_id
                    .as_deref(),
                Some(id)
            );
            assert!(run.stopped_evidence.is_none());
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "Codex observer did not collect: {:?}",
            run.command
        );
        thread::sleep(Duration::from_millis(50));
    }
    assert!(!calls.lock().map_err(|_| "calls")?.killed);
    let service = ManagerExecution::new(&f.store, f.id.clone())?;
    loop {
        match service.prepare(&request, None) {
            Ok(replayed) => {
                assert!(replayed.historical);
                break;
            }
            Err(error) if error.code() == "busy" && std::time::Instant::now() < deadline => {
                thread::sleep(Duration::from_millis(20));
            }
            Err(error) => return Err(error.into()),
        }
    }
    let mut replayed_spawn = false;
    assert!(
        launch_with(
            &f.store,
            &target,
            &f.catalog,
            PtySize::default(),
            SpawnConfig::default(),
            |_, _| {
                replayed_spawn = true;
                Err(PtyError::Io("must not spawn again".into()))
            }
        )
        .is_err()
    );
    assert!(!replayed_spawn);
    assert_eq!(f.store.load(&f.id)?.local_native_launch_attempts(), 1);
    drop(pty);
    assert!(calls.lock().map_err(|_| "calls")?.killed);
    Ok(())
}

#[derive(Default)]
struct PtyCalls {
    written: Vec<u8>,
    sizes: Vec<PtySize>,
    killed: bool,
    exited: bool,
}

#[test]
fn interactive_codex_exit_stops_observation_even_while_the_terminal_is_held() -> TestResult {
    let f = Fixture::new()?;
    let (target, _) = f.prepare_agent(Agent::Codex)?;
    let calls = Arc::new(Mutex::new(PtyCalls::default()));
    let mut pty = launch_with(
        &f.store,
        &target,
        &f.catalog,
        PtySize::default(),
        SpawnConfig {
            env: [(
                "CODEX_HOME".into(),
                f.root.path().join("codex").to_string_lossy().into_owned(),
            )]
            .into(),
            ..SpawnConfig::default()
        },
        |_, _| Ok(Box::new(MockPty(Arc::clone(&calls)))),
    )?;
    calls.lock().map_err(|_| "calls")?.exited = true;
    assert!(pty.try_wait()?);
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let saved = f.store.load(&f.id)?;
        let run = &saved.ledger().runs()[&target.run.run_id];
        let state = run.command.as_ref().ok_or("state")?;
        if state.failure.is_some() {
            assert!(state.exited);
            assert!(run.report.is_none() && !run.started);
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "held terminal retained its observer"
        );
        thread::sleep(Duration::from_millis(20));
    }
    assert!(!calls.lock().map_err(|_| "calls")?.killed);
    drop(pty);
    Ok(())
}
struct MockPty(Arc<Mutex<PtyCalls>>);
struct MockWriter(Arc<Mutex<PtyCalls>>);
impl Write for MockWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .map_err(|_| io::Error::other("fixture poisoned"))?
            .written
            .extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl Pty for MockPty {
    fn resize(&mut self, size: PtySize) -> Result<(), PtyError> {
        self.0
            .lock()
            .map_err(|_| PtyError::Io("fixture".into()))?
            .sizes
            .push(size);
        Ok(())
    }
    fn writer(&self) -> Box<dyn Write + Send> {
        Box::new(MockWriter(Arc::clone(&self.0)))
    }
    fn reader(&self) -> Box<dyn Read + Send> {
        Box::new(io::Cursor::new(b"\x1b[31mClaude UI\r\n".to_vec()))
    }
    fn try_writer(&self) -> Result<Box<dyn Write + Send>, PtyError> {
        Ok(self.writer())
    }
    fn try_reader(&self) -> Result<Box<dyn Read + Send>, PtyError> {
        Ok(self.reader())
    }
    fn kill(&mut self) -> Result<(), PtyError> {
        self.0
            .lock()
            .map_err(|_| PtyError::Io("fixture".into()))?
            .killed = true;
        Ok(())
    }
    fn try_wait(&mut self) -> Result<bool, PtyError> {
        Ok(self
            .0
            .lock()
            .map_err(|_| PtyError::Io("fixture".into()))?
            .exited)
    }
    fn exit_code(&mut self) -> Option<i32> {
        self.0.lock().ok()?.exited.then_some(0)
    }
    fn process_id(&self) -> Option<u32> {
        Some(4242)
    }
    fn arm_exit_watcher(
        &mut self,
        _on_exit: Box<dyn FnOnce() + Send + 'static>,
    ) -> Result<(), PtyError> {
        Ok(())
    }
}

fn send_hook(
    settings: &serde_json::Value,
    mut payload: serde_json::Value,
    key: Option<&str>,
) -> Result<bool, Box<dyn std::error::Error>> {
    let hook = &settings["hooks"]["UserPromptSubmit"][0]["hooks"][0];
    let address = hook["url"]
        .as_str()
        .ok_or("url")?
        .strip_prefix("http://")
        .ok_or("scheme")?
        .trim_end_matches("/hook");
    let mut stream = std::net::TcpStream::connect(address)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    if payload.get("agent_id").is_none() {
        payload["agent_id"] = serde_json::Value::Null;
    }
    let body = serde_json::to_vec(&payload)?;
    let auth = key.unwrap_or(hook["headers"]["Authorization"].as_str().ok_or("auth")?);
    write!(
        stream,
        "POST /hook HTTP/1.1\r\nHost: {address}\r\nAuthorization: {auth}\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )?;
    stream.write_all(&body)?;
    let mut reader = io::BufReader::new(stream);
    let mut reply = String::new();
    while !reply.ends_with("\r\n\r\n") {
        if reader.read_line(&mut reply)? == 0 {
            return Err("missing hook response".into());
        }
    }
    let mut body = [0_u8; 2];
    reader.read_exact(&mut body)?;
    // Hooks must not contain a Stop decision that starts another Claude turn.
    assert_eq!(body, *b"{}");
    Ok(reply.starts_with("HTTP/1.1 200"))
}

#[test]
#[allow(clippy::too_many_lines)] // One launch checks real HTTP attribution and replay against the same saved Run.
fn interactive_launch_has_real_input_resize_bound_hooks_and_no_replayed_spawn() -> TestResult {
    let f = Fixture::new()?;
    let (target, request) = f.prepare()?;
    let calls = Arc::new(Mutex::new(PtyCalls::default()));
    let mut captured = None;
    let mut pty = launch_with(
        &f.store,
        &target,
        &f.catalog,
        PtySize::new(80, 24),
        SpawnConfig {
            program: "fixture".into(),
            ..SpawnConfig::default()
        },
        |command, _| {
            captured = Some(command.clone());
            Ok(Box::new(MockPty(Arc::clone(&calls))))
        },
    )?;
    let command = captured.ok_or("missing command")?;
    assert!(!command.args.iter().any(|arg| matches!(
        arg.as_str(),
        "--print" | "-p" | "stream-json" | "--verbose" | "--replay-user-messages"
    )));
    let settings_index = command
        .args
        .iter()
        .position(|arg| arg == "--settings")
        .ok_or("settings")?;
    let settings_path = Path::new(&command.args[settings_index + 1]);
    let settings: serde_json::Value = serde_json::from_slice(&std::fs::read(settings_path)?)?;
    let native = f.store.load(&f.id)?.ledger().runs()[&target.run.run_id].clone();
    assert_eq!(
        std::fs::read_to_string(
            settings_path
                .parent()
                .ok_or("parent")?
                .join("native-task.md")
        )?,
        native.input
    );
    let mut wire = serde_json::to_value(f.store.load(&f.id)?.ledger())?;
    assert_eq!(wire["version"], 15);
    wire["version"] = 14.into();
    assert!(serde_json::from_value::<muxdock_core::manager::ManagerLedger>(wire).is_err());
    assert!(
        calls.lock().map_err(|_| "calls")?.written.is_empty(),
        "startup never types into the editor"
    );
    pty.writer().write_all(b"human input\r\x03")?;
    pty.resize(PtySize::new(111, 37))?;
    let mut output = vec![];
    pty.reader().read_to_end(&mut output)?;
    assert_eq!(output, b"\x1b[31mClaude UI\r\n");
    assert_eq!(
        calls.lock().map_err(|_| "calls")?.written,
        b"human input\r\x03"
    );
    assert_eq!(
        calls
            .lock()
            .map_err(|_| "calls")?
            .sizes
            .last()
            .map(|size| (size.cols, size.rows)),
        Some((111, 37))
    );
    let base = json!({ "session_id":native.session.native_session_id, "cwd":f.root.path().join("project"), "hook_event_name":"UserPromptSubmit", "prompt":command.args.last(), "prompt_id":"original" });
    assert!(!send_hook(&settings, base.clone(), Some("Bearer wrong"))?);
    let mut foreign = base.clone();
    foreign["session_id"] = json!("foreign");
    assert!(!send_hook(&settings, foreign, None)?);
    let mut subagent = base.clone();
    subagent["agent_id"] = json!("child");
    assert!(!send_hook(&settings, subagent, None)?);
    assert!(send_hook(&settings, base.clone(), None)?);
    let mut stopped = base;
    stopped["hook_event_name"] = json!("Stop");
    stopped["last_assistant_message"] = json!("verified task outcome");
    assert!(send_hook(&settings, stopped.clone(), None)?);
    let saved = f.store.load(&f.id)?;
    let run = &saved.ledger().runs()[&target.run.run_id];
    assert!(run.started);
    assert_eq!(run.report.as_deref(), Some("verified task outcome"));
    assert!(run.stopped_evidence.is_none());
    assert!(!run.command.as_ref().ok_or("command")?.exited);
    assert!(
        !calls.lock().map_err(|_| "calls")?.killed,
        "result keeps the interactive conversation alive"
    );
    assert!(send_hook(&settings, stopped, None)?);
    assert_eq!(
        f.store.load(&f.id)?.ledger().revision(),
        saved.ledger().revision()
    );
    let historical = ManagerExecution::new(&f.store, f.id.clone())?.prepare(&request, None)?;
    assert!(historical.historical);
    assert!(
        launch_with(
            &f.store,
            &target,
            &f.catalog,
            PtySize::default(),
            SpawnConfig::default(),
            |_, _| Err(PtyError::Io("must not spawn again".into()))
        )
        .is_err()
    );
    assert_eq!(f.store.load(&f.id)?.local_native_launch_attempts(), 1);
    drop(pty);
    assert!(calls.lock().map_err(|_| "calls")?.killed);
    Ok(())
}

#[test]
fn interactive_spawn_failure_keeps_the_attempt_and_never_grants_a_report() -> TestResult {
    let f = Fixture::new()?;
    let (target, _) = f.prepare()?;
    assert!(
        launch_with(
            &f.store,
            &target,
            &f.catalog,
            PtySize::default(),
            SpawnConfig::default(),
            |_, _| Err(PtyError::Spawn("fixture failure".into()))
        )
        .is_err()
    );
    let saved = f.store.load(&f.id)?;
    let run = &saved.ledger().runs()[&target.run.run_id];
    assert_eq!(saved.local_native_launch_attempts(), 1);
    assert!(run.command.as_ref().ok_or("command")?.failure.is_some());
    assert!(!run.started && run.report.is_none() && run.stopped_evidence.is_none());
    Ok(())
}

#[test]
fn interactive_real_pty_accepts_keyboard_and_preserves_terminal_output() -> TestResult {
    let fixture = Fixture::new()?;
    let (target, _) = fixture.prepare()?;
    let executable = std::env::current_exe()?;
    let mut pty = launch_with(
        &fixture.store,
        &target,
        &fixture.catalog,
        PtySize::new(90, 28),
        SpawnConfig::default(),
        |_, size| {
            crate::pty::spawn_pty(
                &SpawnConfig {
                    program: executable.to_string_lossy().into_owned(),
                    args: vec![
                        "--exact".into(),
                        "manager_native_command::interactive::tests::interactive_pty_child_fixture"
                            .into(),
                        "--ignored".into(),
                        "--nocapture".into(),
                    ],
                    cwd: Some(fixture.root.path().join("project")),
                    env: [("MUXDOCK_INTERACTIVE_PTY_FIXTURE".into(), "1".into())].into(),
                },
                size,
            )
        },
    )?;
    let writer = Arc::new(Mutex::new(pty.try_writer()?));
    let mut reader = pty.try_reader()?;
    let mut screen =
        muxdock_core::vt::ScreenBuffer::new(muxdock_core::vt::ScreenSize { cols: 90, rows: 28 });
    let reply_writer = Arc::clone(&writer);
    screen.set_reply_writer(move |reply| {
        if let Ok(mut writer) = reply_writer.lock() {
            let _ = writer
                .write_all(reply.as_bytes())
                .and_then(|()| writer.flush());
        }
    });
    let mut parser = muxdock_core::vt::VtParser::new(screen);
    let (sender, receiver) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let mut buffer = [0_u8; 4096];
        while let Ok(count) = reader.read(&mut buffer) {
            parser.feed(&buffer[..count]);
            if count == 0 || sender.send(buffer[..count].to_vec()).is_err() {
                break;
            }
        }
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut output = String::new();
    let mut sent = false;
    while std::time::Instant::now() < deadline {
        if let Ok(bytes) = receiver.recv_timeout(Duration::from_millis(25)) {
            output.push_str(&String::from_utf8_lossy(&bytes));
        }
        if !sent && output.contains("PTY READY") {
            pty.resize(PtySize::new(100, 32))?;
            let mut writer = writer.lock().map_err(|_| "PTY writer poisoned")?;
            writer.write_all(b"human-keyboard\r")?;
            writer.flush()?;
            drop(writer);
            sent = true;
        }
        if output.contains("PTY RECEIVED:human-keyboard") {
            break;
        }
    }
    assert!(
        sent && output.contains("PTY RECEIVED:human-keyboard"),
        "interactive PTY did not echo user input: {output}"
    );
    Ok(())
}

#[test]
#[ignore = "internal non-Agent PTY child fixture"]
fn interactive_pty_child_fixture() -> TestResult {
    if std::env::var("MUXDOCK_INTERACTIVE_PTY_FIXTURE").as_deref() != Ok("1") {
        return Err("internal fixture only".into());
    }
    println!("PTY READY");
    io::stdout().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    println!("PTY RECEIVED:{}", line.trim());
    io::stdout().flush()?;
    Ok(())
}
