//! Task sessions use the ordinary interactive PTY, with one startup
//! prompt and per-session background observations. No automatic editor typing.
use std::fs::File;
use std::io::{self, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use muxdock_core::manager::Agent;
use muxdock_core::manager_command::NativeCommandEvent;
use muxdock_core::project_view::AgentTool;
use serde::Deserialize;
use serde_json::json;

use super::{Scope, admit_launch, output};
use crate::launch::TerminalAppearance;
use crate::manager_dispatcher::{DispatchError, DispatchTarget};
use crate::manager_receipts::ReceiptPayload;
use crate::manager_setup::VerifiedProjectCatalog;
use crate::manager_workspace_store::FileManagerWorkspaces;
use crate::pty::{Pty, PtyError, PtySize, SpawnConfig};

#[path = "manager_interactive_codex.rs"]
mod codex;

fn task_agent(
    store: &FileManagerWorkspaces,
    target: &DispatchTarget,
) -> Result<Agent, DispatchError> {
    store
        .load(&target.manager_id)?
        .ledger()
        .runs()
        .get(&target.run.run_id)
        .map(|run| run.session.agent)
        .filter(|agent| matches!(agent, Agent::ClaudeCode | Agent::Codex))
        .ok_or(DispatchError::Blocked("interactive task agent unavailable"))
}

/// Native terminal and the working-directory spelling used by the child CLI.
pub struct TaskTerminal {
    pub pty: Box<dyn Pty>,
    pub cwd: String,
}

/// Open a new ordinary terminal for exactly this saved task attempt.
pub fn launch(
    store: &FileManagerWorkspaces,
    target: &DispatchTarget,
    catalog: &VerifiedProjectCatalog,
    size: PtySize,
    classic_renderer: bool,
    codex_inline_renderer: bool,
    appearance: TerminalAppearance,
) -> Result<TaskTerminal, DispatchError> {
    let fresh = store.load(&target.manager_id).is_ok_and(|saved| {
        saved
            .ledger()
            .runs()
            .get(&target.run.run_id)
            .is_some_and(|run| !run.native_launch_attempted)
    });
    let result: Result<TaskTerminal, DispatchError> = (|| {
        let agent = task_agent(store, target)?;
        let tool = if agent == Agent::Codex {
            AgentTool::Codex
        } else {
            AgentTool::ClaudeCode
        };
        let executable = super::program::program(agent)?;
        let mut command = crate::launch::command_for_new_project_session_with_terminal_appearance(
            &tool,
            None,
            classic_renderer,
            codex_inline_renderer,
            None,
            appearance,
        );
        command.program = executable.to_string_lossy().into_owned();
        let saved = store.load(&target.manager_id)?;
        let run = saved
            .ledger()
            .runs()
            .get(&target.run.run_id)
            .ok_or(DispatchError::Blocked("interactive task missing"))?;
        let cwd = crate::manager_native_transport::launch_path(Path::new(&run.location.directory))
            .to_string_lossy()
            .into_owned();
        let pty = launch_with(store, target, catalog, size, command, crate::pty::spawn_pty)?;
        Ok(TaskTerminal { pty, cwd })
    })();
    if fresh && let Err(error) = &result {
        super::record_not_started(store, target, &error.to_string());
    }
    result
}

#[allow(clippy::too_many_lines)] // Admission, file creation and one PTY spawn are one ordered operation.
fn launch_with(
    store: &FileManagerWorkspaces,
    target: &DispatchTarget,
    catalog: &VerifiedProjectCatalog,
    size: PtySize,
    mut command: SpawnConfig,
    spawn: impl FnOnce(&SpawnConfig, PtySize) -> Result<Box<dyn Pty>, PtyError>,
) -> Result<Box<dyn Pty>, DispatchError> {
    let agent = task_agent(store, target)?;
    let protocol = if agent == Agent::Codex { 4 } else { 3 };
    let (scope, mut saved) = admit_launch(store, target, catalog, protocol)?;
    let task_file = scope.inbox.directory().join("native-task.md");
    let mut input = scope.inbox.create_command_file("native-task.md")?;
    input
        .write_all(scope.run.input.as_bytes())
        .and_then(|()| input.flush())
        .map_err(DispatchError::Encoding)?;
    let prompt = startup_prompt(&task_file, &target.run.run_id.0)?;
    command.cwd = Some(crate::manager_native_transport::launch_path(Path::new(
        &scope.run.location.directory,
    )));
    let observer = LaunchObserver::prepare(&scope, &mut command, &prompt)?;
    command.args.extend(["--".into(), prompt.clone()]);
    // Keep protocol/configuration details out of the visible terminal. The
    // short prompt names the immutable task file, avoiding platform argv limits.
    let mut metadata = scope.inbox.create_command_file("native-command.json")?;
    serde_json::to_writer(
        &mut metadata,
        &json!({
            "transport": "interactive", "run": target.run, "program": command.program,
            "directory": scope.run.location.directory,
        }),
    )
    .map_err(|error| DispatchError::Encoding(io::Error::other(error)))?;
    metadata.flush().map_err(DispatchError::Encoding)?;
    let terminal_log = scope.inbox.create_command_file("native-terminal.log")?;
    scope
        .directory
        .revalidate()
        .map_err(DispatchError::Encoding)?;
    catalog
        .revalidate()
        .map_err(|_| DispatchError::Blocked("interactive project catalog changed"))?;
    scope.inbox.verify_command_scope(&saved)?;
    scope.record_locked(&mut saved, NativeCommandEvent::BeginLaunchPrompt)?;
    let mut inner = match spawn(&command, size) {
        Ok(pty) => pty,
        Err(error) => {
            let _ = scope.record_locked(
                &mut saved,
                NativeCommandEvent::Failed {
                    reason: error.to_string(),
                },
            );
            return Err(DispatchError::Encoding(io::Error::other(error)));
        }
    };
    let committed = (|| {
        let pid = inner
            .process_id()
            .ok_or(DispatchError::Blocked("interactive child PID unavailable"))?;
        scope.record_locked(&mut saved, NativeCommandEvent::ChildSpawned { pid })?;
        scope.record_locked(&mut saved, NativeCommandEvent::Written)?;
        Ok::<(), DispatchError>(())
    })();
    if let Err(error) = committed {
        let _ = inner.kill();
        return Err(error);
    }
    // HTTP requests can queue on the bound socket during spawn. Start handling
    // them only after the child and request handoff have been persisted.
    drop(saved);
    let hooks = match observer.start(Arc::clone(&scope), prompt) {
        Ok(hooks) => hooks,
        Err(error) => {
            let _ = inner.kill();
            scope.failed("interactive task observer could not start");
            return Err(DispatchError::Encoding(error));
        }
    };
    Ok(Box::new(InteractivePty {
        inner,
        hooks,
        scope,
        terminal_log,
        exit_recorded: Arc::new(AtomicBool::new(false)),
    }))
}

enum LaunchObserver {
    Claude(HookListener),
    Codex(codex::Observer),
}
impl LaunchObserver {
    fn prepare(
        scope: &Scope,
        command: &mut SpawnConfig,
        prompt: &str,
    ) -> Result<Self, DispatchError> {
        if scope.run.session.agent == Agent::Codex {
            return codex::Observer::new(command, prompt)
                .map(Self::Codex)
                .map_err(DispatchError::Encoding);
        }
        let id = scope
            .run
            .session
            .native_session_id
            .as_deref()
            .ok_or(DispatchError::Blocked(
                "interactive task session ID missing",
            ))?;
        let listener = HookListener::new().map_err(DispatchError::Encoding)?;
        let settings_file = scope
            .inbox
            .directory()
            .join("native-interactive-hooks.json");
        let mut settings = scope
            .inbox
            .create_command_file("native-interactive-hooks.json")?;
        serde_json::to_writer(&mut settings, &listener.settings())
            .map_err(|error| DispatchError::Encoding(io::Error::other(error)))?;
        settings.flush().map_err(DispatchError::Encoding)?;
        command.args.extend([
            "--session-id".into(),
            id.into(),
            "--settings".into(),
            crate::manager_native_transport::launch_path(&settings_file)
                .to_string_lossy()
                .into_owned(),
        ]);
        Ok(Self::Claude(listener))
    }
    fn start(self, scope: Arc<Scope>, prompt: String) -> io::Result<HookServer> {
        match self {
            Self::Claude(listener) => listener.start(scope, TurnTracker::new(prompt)),
            Self::Codex(observer) => observer.start(scope),
        }
    }
}

fn startup_prompt(path: &Path, run_id: &str) -> Result<String, DispatchError> {
    let path = crate::manager_native_transport::launch_path(path);
    let path = path
        .to_str()
        .ok_or(DispatchError::Blocked("task path is not UTF-8"))?;
    let encoded = serde_json::to_string(path)
        .map_err(|error| DispatchError::Encoding(io::Error::other(error)))?;
    Ok(format!(
        "请读取任务文件 {encoded}，完成其中的 MuxDock 任务（{run_id}），按文件中的要求执行并在当前会话汇报结果。"
    ))
}

#[derive(Deserialize)]
struct HookPayload {
    session_id: String,
    cwd: String,
    hook_event_name: String,
    agent_id: Option<String>,
    prompt_id: Option<String>,
    prompt: Option<String>,
    last_assistant_message: Option<String>,
    error: Option<String>,
}

/// One original prompt only. A subsequent human prompt detaches observation of
/// the task without preventing normal conversation or attributing its answer.
struct TurnTracker {
    prompt: String,
    prompt_id: Option<String>,
    submitted: bool,
    started: bool,
    finished: bool,
}
impl TurnTracker {
    fn new(prompt: String) -> Self {
        Self {
            prompt,
            prompt_id: None,
            submitted: false,
            started: false,
            finished: false,
        }
    }
    fn event(&mut self, payload: &HookPayload) -> Vec<output::Observation> {
        use output::Observation;
        if self.finished {
            return vec![];
        }
        if payload.hook_event_name == "UserPromptSubmit" {
            if self.submitted {
                if self.prompt_id.is_some()
                    && self.prompt_id == payload.prompt_id
                    && payload.prompt.as_deref() == Some(&self.prompt)
                {
                    return vec![];
                }
                self.finished = true;
                return vec![Observation::Error(
                    "用户已开始新的输入，原任务结果需人工核实".into(),
                )];
            }
            if payload.prompt.as_deref() != Some(&self.prompt) {
                self.finished = true;
                return vec![Observation::Error(
                    "启动任务提示已被修改，任务结果需人工核实".into(),
                )];
            }
            self.submitted = true;
            self.prompt_id.clone_from(&payload.prompt_id);
            return vec![Observation::Session(payload.session_id.clone())];
        }
        if !self.submitted
            || self
                .prompt_id
                .as_ref()
                .is_some_and(|id| payload.prompt_id.as_ref() != Some(id))
        {
            return vec![];
        }
        let mut events = vec![];
        if matches!(payload.hook_event_name.as_str(), "PreToolUse" | "Stop") && !self.started {
            self.started = true;
            events.push(Observation::Started);
        }
        if payload.hook_event_name == "Stop" {
            self.finished = true;
            if let Some(report) = payload
                .last_assistant_message
                .as_deref()
                .filter(|text| !text.trim().is_empty())
            {
                events.push(Observation::Result {
                    report: output::clip(report, 24 * 1024),
                    failed: false,
                });
            } else {
                events.push(Observation::Error("Claude 本轮结束但未返回结果文字".into()));
            }
        } else if payload.hook_event_name == "StopFailure" {
            self.finished = true;
            events.push(Observation::Error(format!(
                "Claude: {}",
                output::clip(payload.error.as_deref().unwrap_or("本轮执行失败"), 1024)
            )));
        }
        events
    }
}

struct HookListener {
    listener: TcpListener,
    authorization: String,
}
impl HookListener {
    fn new() -> io::Result<Self> {
        use std::fmt::Write as _;
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let mut bytes = [0_u8; 32];
        getrandom::fill(&mut bytes).map_err(io::Error::other)?;
        let mut authorization = String::from("Bearer ");
        for byte in bytes {
            let _ = write!(authorization, "{byte:02x}");
        }
        Ok(Self {
            listener,
            authorization,
        })
    }
    fn settings(&self) -> serde_json::Value {
        let port = self
            .listener
            .local_addr()
            .map_or(0, |address| address.port());
        let hook = json!([{"hooks":[{"type":"http", "url":format!("http://127.0.0.1:{port}/hook"), "timeout":5, "headers":{"Authorization":self.authorization}}]}]);
        json!({"hooks":{"UserPromptSubmit":hook,"PreToolUse":hook,"Stop":hook,"StopFailure":hook}})
    }
    fn start(self, scope: Arc<Scope>, mut tracker: TurnTracker) -> io::Result<HookServer> {
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = Arc::clone(&stop);
        let worker = thread::Builder::new().name("orchestrator-interactive-hooks".into()).spawn(move || {
            while !stopping.load(Ordering::Acquire) {
                let (mut stream, _) = match self.listener.accept() {
                    Ok(connection) => connection,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(20)); continue;
                    }
                    Err(_) => break,
                };
                let payload = crate::manager_claude_hooks::read_request::<HookPayload>(&mut stream, &self.authorization, &stopping);
                let accepted = payload.ok().flatten().is_some_and(|payload| {
                    if payload.agent_id.is_some()
                        || scope.run.session.native_session_id.as_deref() != Some(payload.session_id.as_str())
                        || std::fs::canonicalize(&payload.cwd).ok().as_deref() != Some(Path::new(&scope.directory.identity().canonical_at_claim))
                    { return false; }
                    for event in tracker.event(&payload) {
                        if let Err(error) = record_observation(&scope, event) {
                            tracker.finished = true;
                            scope.failed(&format!("interactive task observation failed: {error}"));
                            break;
                        }
                    }
                    true
                });
                let status = if accepted { "200 OK" } else { "400 Bad Request" };
                // Observation only: never block Stop, approve tools or wake a
                // new turn. The native TUI owns permissions and human input.
                let reply = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}");
                let _ = stream.set_write_timeout(Some(Duration::from_millis(100)));
                let _ = stream.write_all(reply.as_bytes());
            }
        })?;
        Ok(HookServer {
            stop,
            worker: Some(worker),
        })
    }
}

fn record_observation(
    scope: &Scope,
    event: output::Observation,
) -> Result<(), crate::manager_store::ManagerStoreError> {
    match event {
        output::Observation::Session(session_id) => {
            scope.record(NativeCommandEvent::SessionBound { session_id })
        }
        output::Observation::Started => {
            scope.record(NativeCommandEvent::Started)?;
            scope.publish(1, ReceiptPayload::Started)
        }
        output::Observation::Result { report, failed } => {
            scope.record(NativeCommandEvent::Result {
                report: report.clone(),
                is_error: failed,
            })?;
            scope.publish(2, ReceiptPayload::Result { report })
        }
        output::Observation::Error(reason) => {
            scope.failed(&reason);
            Ok(())
        }
    }
}

struct HookServer {
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}
impl Drop for HookServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct InteractivePty {
    inner: Box<dyn Pty>,
    hooks: HookServer,
    scope: Arc<Scope>,
    terminal_log: File,
    exit_recorded: Arc<AtomicBool>,
}
impl InteractivePty {
    fn record_exit(&self, code: Option<i32>) {
        self.hooks.stop.store(true, Ordering::Release);
        if !self.exit_recorded.swap(true, Ordering::AcqRel) {
            let _ = self.scope.record(NativeCommandEvent::Exited { code });
        }
    }
}
impl Pty for InteractivePty {
    fn resize(&mut self, size: PtySize) -> Result<(), PtyError> {
        self.inner.resize(size)
    }
    fn writer(&self) -> Box<dyn Write + Send> {
        self.inner.writer()
    }
    fn reader(&self) -> Box<dyn Read + Send> {
        self.try_reader().unwrap_or_else(|_| Box::new(io::empty()))
    }
    fn try_writer(&self) -> Result<Box<dyn Write + Send>, PtyError> {
        self.inner.try_writer()
    }
    fn try_reader(&self) -> Result<Box<dyn Read + Send>, PtyError> {
        Ok(Box::new(TerminalLogReader {
            inner: self.inner.try_reader()?,
            log: self
                .terminal_log
                .try_clone()
                .map_err(|e| PtyError::Io(e.to_string()))?,
            logged: 0,
        }))
    }
    fn kill(&mut self) -> Result<(), PtyError> {
        self.inner.kill()
    }
    fn try_wait(&mut self) -> Result<bool, PtyError> {
        let exited = self.inner.try_wait()?;
        if exited {
            let code = self.inner.exit_code();
            self.record_exit(code);
        }
        Ok(exited)
    }
    fn exit_code(&mut self) -> Option<i32> {
        let code = self.inner.exit_code();
        if code.is_some() {
            self.record_exit(code);
        }
        code
    }
    fn process_id(&self) -> Option<u32> {
        self.inner.process_id()
    }
    fn arm_exit_watcher(
        &mut self,
        on_exit: Box<dyn FnOnce() + Send + 'static>,
    ) -> Result<(), PtyError> {
        let stop = Arc::clone(&self.hooks.stop);
        self.inner.arm_exit_watcher(Box::new(move || {
            stop.store(true, Ordering::Release);
            on_exit();
        }))
    }
}
impl Drop for InteractivePty {
    fn drop(&mut self) {
        if self.inner.try_wait().unwrap_or(false) {
            let code = self.inner.exit_code();
            self.record_exit(code);
        } else {
            let _ = self.inner.kill();
        }
        self.hooks.stop.store(true, Ordering::Release);
    }
}
struct TerminalLogReader {
    inner: Box<dyn Read + Send>,
    log: File,
    logged: usize,
}
impl Read for TerminalLogReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(buffer)?;
        let logged = count.min((4 * 1024 * 1024_usize).saturating_sub(self.logged));
        if logged > 0 {
            let _ = self.log.write_all(&buffer[..logged]);
            self.logged += logged;
        }
        Ok(count)
    }
}

#[cfg(test)]
#[path = "manager_interactive_tests.rs"]
mod tests;
