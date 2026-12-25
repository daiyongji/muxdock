use std::{
    collections::VecDeque,
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use muxdock_core::{
    MutexExt,
    tool::ToolKind,
    vt::{ScreenBuffer, ScreenSize, VtParser},
};
use muxdock_platform::{
    Pty, PtySize, SpawnConfig,
    host_service::{LocalListener, LocalStream, ensure_private_dir, write_private_atomic},
    pty::spawn_service_pty,
};
use muxdock_project_proto::snapshot::SnapshotPayload;
use muxdock_share_proto::{payload::TerminalSeq, snapshot::TerminalBootstrapV1};
use subtle::ConstantTimeEq;

use crate::{
    native::NativeObserver,
    protocol::{
        COMPRESSED_SNAPSHOT_FILE, CompressedSnapshot, INPUT_MAX_BYTES, IPC_VERSION, LEASE_MAX_MS,
        NativeTool, READ_MAX_BYTES, REQUEST_MAX_BYTES, RESPONSE_MAX_BYTES, RunState, RunnerCommand,
        RunnerConfig, RunnerDescriptor, RunnerEvent, RunnerReply, RunnerRequest, RunnerStatus,
        TerminalEvent,
    },
    transport,
};

const RING_BYTES: usize = 4 * 1024 * 1024;
const RING_EVENTS: usize = 4096;
const CONNECTION_LIMIT: usize = 16;

struct Controller {
    host_generation: u64,
    generation: u64,
    lease_until: Option<Instant>,
}

struct Terminal {
    parser: VtParser<ScreenBuffer>,
    events: VecDeque<RunnerEvent>,
    bytes: usize,
    seq: u64,
}

struct Runtime {
    config: RunnerConfig,
    controller: Mutex<Controller>,
    terminal: Mutex<Terminal>,
    pty: Mutex<Box<dyn Pty>>,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    status: Mutex<RunnerStatus>,
    native: Mutex<NativeObserver>,
    status_path: Mutex<Option<PathBuf>>,
    shutdown: AtomicBool,
}

/// Run one unique PTY instance. A persisted launch marker deliberately rejects
/// reuse after a crash; a new authorized resume requires a new run ID.
///
/// # Errors
/// Returns invalid configuration, process launch, local IPC or persistence errors.
pub fn run(state_dir: &Path, run_id: &str) -> io::Result<()> {
    if !state_dir.is_absolute() || !valid_run_id(run_id) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "absolute state directory and 32-hex run ID required",
        ));
    }
    let directory = state_dir.join("runs").join(run_id);
    ensure_private_dir(&directory)?;
    let mut config_bytes = Vec::new();
    fs::File::open(directory.join("config.json"))?
        .take((REQUEST_MAX_BYTES + 1) as u64)
        .read_to_end(&mut config_bytes)?;
    if config_bytes.len() > REQUEST_MAX_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "runner config too large",
        ));
    }
    let config: RunnerConfig = serde_json::from_slice(&config_bytes).map_err(io::Error::other)?;
    validate_config(&config, run_id)?;
    // Never unlink this marker: an uncertain/crashed launch must not respawn.
    let _launch_marker = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(directory.join("launched"))?;
    let listener = LocalListener::bind(&directory.join("runner.sock"))?;
    listener.set_nonblocking(true)?;
    let (runtime, descriptor) = start(config, listener.endpoint())?;
    *runtime.status_path.lock_or_recover() = Some(directory.join("status.json"));
    persist(&directory.join("descriptor.json"), &descriptor)?;
    runtime.persist_status()?;
    serve(&directory, &listener, &runtime)
}

fn valid_run_id(value: &str) -> bool {
    value.len() == 32 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn valid_geometry(cols: u16, rows: u16) -> bool {
    (1..=500).contains(&cols) && (1..=300).contains(&rows)
}

fn validate_config(config: &RunnerConfig, run_id: &str) -> io::Result<()> {
    if config.run_id != run_id
        || !config.project_path.is_absolute()
        || !config.project_path.is_dir()
        || config.program.is_empty()
        || !Path::new(&config.program).is_absolute()
        || !(32..=256).contains(&config.ipc_secret.len())
        || !valid_geometry(config.cols, config.rows)
        || config.session_id.is_empty()
        || config.session_id.len() > 128
        || config.project_id.is_empty()
        || config.project_id.len() > 128
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid runner configuration",
        ));
    }
    Ok(())
}

fn start(config: RunnerConfig, endpoint: String) -> io::Result<(Arc<Runtime>, RunnerDescriptor)> {
    let started_at_ms = now_ms();
    let spawn = SpawnConfig {
        program: config.program.clone(),
        args: config.args.clone(),
        cwd: Some(config.project_path.clone()),
        env: config.env.clone(),
    };
    let mut pty = spawn_service_pty(&spawn, PtySize::new(config.cols, config.rows))
        .map_err(io::Error::other)?;
    pty.set_nonblocking_io().map_err(io::Error::other)?;
    let reader = pty.try_reader().map_err(io::Error::other)?;
    let writer = Arc::new(Mutex::new(pty.try_writer().map_err(io::Error::other)?));
    // Reply writes must never hold the terminal lock or stop output drainage.
    let (reply_tx, reply_rx) = mpsc::sync_channel::<Vec<u8>>(64);
    let mut screen = ScreenBuffer::new(ScreenSize {
        cols: config.cols,
        rows: config.rows,
    });
    screen.set_scrollback_capacity(1000);
    // Agent TUIs repaint their own screen on resize (ADR-0015). Reflowing
    // their live grid strands old frames in history, so the runner keeps it
    // as a desktop tab does. Tabs take this rule from the snapshot (ADR-0288).
    screen.set_app_managed_screen(repaints_own_screen(config.native_tool));
    screen.set_reply_writer(move |reply| {
        let _ = reply_tx.try_send(reply.as_bytes().to_vec());
    });
    let instance_id = random_id()?;
    let boot_id = muxdock_platform::host_service::machine_boot_id();
    let descriptor = RunnerDescriptor {
        protocol_version: IPC_VERSION,
        run_id: config.run_id.clone(),
        session_id: config.session_id.clone(),
        project_id: config.project_id.clone(),
        instance_id: instance_id.clone(),
        boot_id: boot_id.clone(),
        runner_pid: std::process::id(),
        child_pid: pty.process_id(),
        endpoint,
    };
    let runtime = Arc::new(Runtime {
        status: Mutex::new(RunnerStatus {
            run_id: config.run_id.clone(),
            instance_id,
            boot_id,
            child_pid: pty.process_id(),
            started_at_ms,
            exited_at_ms: None,
            exit_code: None,
            state: RunState::Running,
            native_session_id: config.native_session_id.clone(),
            last_seq: 0,
            host_generation: 0,
            controller_generation: 0,
        }),
        config,
        native: Mutex::new(NativeObserver::default()),
        status_path: Mutex::new(None),
        controller: Mutex::new(Controller {
            host_generation: 0,
            generation: 0,
            lease_until: None,
        }),
        terminal: Mutex::new(Terminal {
            parser: VtParser::new(screen),
            events: VecDeque::new(),
            bytes: 0,
            seq: 0,
        }),
        pty: Mutex::new(pty),
        writer: Arc::clone(&writer),
        shutdown: AtomicBool::new(false),
    });
    thread::spawn(move || {
        while let Ok(reply) = reply_rx.recv() {
            let mut writer = writer.lock_or_recover();
            if let Err(error) = write_bounded(&mut **writer, &reply, || true)
                && error.kind() != io::ErrorKind::TimedOut
            {
                break;
            }
        }
    });
    let reader_runtime = Arc::clone(&runtime);
    thread::spawn(move || read_output(reader, &reader_runtime));
    Ok((runtime, descriptor))
}

fn read_output(mut reader: Box<dyn Read + Send>, runtime: &Runtime) {
    let mut buffer = [0_u8; 16 * 1024];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(length) => {
                let mut terminal = runtime.terminal.lock_or_recover();
                terminal.parser.feed(&buffer[..length]);
                terminal.push(TerminalEvent::Output {
                    data: buffer[..length].to_vec(),
                });
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                if runtime.status.lock_or_recover().state == RunState::Exited {
                    break;
                }
                thread::sleep(Duration::from_millis(2));
            }
            Err(_) => break,
        }
    }
}

fn serve(directory: &Path, listener: &LocalListener, runtime: &Arc<Runtime>) -> io::Result<()> {
    let active = Arc::new(AtomicUsize::new(0));
    let mut exited = None;
    let mut last_state = RunState::Running;
    let mut last_native_id = runtime.status().native_session_id;
    let mut native_polled = Instant::now();
    while !runtime.shutdown.load(Ordering::Relaxed) {
        runtime.poll_exit();
        if native_polled.elapsed() >= Duration::from_millis(250) {
            runtime.poll_native_identity();
            native_polled = Instant::now();
        }
        let status = runtime.status();
        if status.state != last_state || status.native_session_id != last_native_id {
            runtime.persist_status()?;
            last_state = status.state;
            last_native_id.clone_from(&status.native_session_id);
        }
        if status.state == RunState::Exited {
            let exit_time = exited.get_or_insert_with(Instant::now);
            if exit_time.elapsed() >= Duration::from_secs(60) {
                break;
            }
        }
        match listener.accept() {
            Ok(stream) if active.load(Ordering::Relaxed) < CONNECTION_LIMIT => {
                active.fetch_add(1, Ordering::Relaxed);
                let active = Arc::clone(&active);
                let runtime = Arc::clone(runtime);
                thread::spawn(move || {
                    let _ = serve_connection(stream, &runtime);
                    active.fetch_sub(1, Ordering::Relaxed);
                });
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                listener.wait_for_request(Duration::from_millis(25))?;
            }
            Err(error) => return Err(error),
        }
    }
    runtime.persist_status()?;
    match runtime.compressed_snapshot() {
        Ok(snapshot) => persist(&directory.join(COMPRESSED_SNAPSHOT_FILE), &snapshot)?,
        Err(reason) => eprintln!("could not export final terminal snapshot: {reason}"),
    }
    Ok(())
}

fn serve_connection(mut stream: LocalStream, runtime: &Runtime) -> io::Result<()> {
    transport::configure(&stream)?;
    let request = transport::read_frame::<RunnerRequest>(&mut stream, REQUEST_MAX_BYTES)?;
    let reply = runtime.handle(request);
    transport::write_frame(&mut stream, &reply, RESPONSE_MAX_BYTES)
}

impl Runtime {
    fn handle(&self, request: RunnerRequest) -> RunnerReply {
        if request.protocol_version != IPC_VERSION
            || request.run_id != self.config.run_id
            || !bool::from(
                request
                    .ipc_secret
                    .as_bytes()
                    .ct_eq(self.config.ipc_secret.as_bytes()),
            )
        {
            return RunnerReply::error("unauthorized", "runner identity or credential mismatch");
        }
        let mut controller = self.controller.lock_or_recover();
        if matches!(request.command, RunnerCommand::BindHost) {
            if request.host_generation == 0 || request.host_generation < controller.host_generation
            {
                return RunnerReply::error("stale_host", "Host generation is no longer current");
            }
            if request.host_generation > controller.host_generation {
                controller.host_generation = request.host_generation;
                controller.generation = 0;
                controller.lease_until = None;
            }
            return RunnerReply::Ok;
        }
        if request.host_generation == 0 || request.host_generation != controller.host_generation {
            return RunnerReply::error("stale_host", "bind the current Host generation first");
        }
        let reply = self.authorized(request.command, &mut controller);
        drop(controller);
        reply
    }

    fn authorized(&self, command: RunnerCommand, controller: &mut Controller) -> RunnerReply {
        match command {
            RunnerCommand::BindHost => RunnerReply::Ok,
            RunnerCommand::SetController {
                generation,
                lease_until_ms,
            } => {
                if generation == 0
                    || generation < controller.generation
                    || lease_until_ms > now_ms().saturating_add(LEASE_MAX_MS)
                {
                    return RunnerReply::error(
                        "invalid_lease",
                        "stale controller or excessive lease duration",
                    );
                }
                controller.generation = generation;
                let remaining = lease_until_ms.saturating_sub(now_ms()).min(LEASE_MAX_MS);
                controller.lease_until =
                    (remaining > 0).then(|| Instant::now() + Duration::from_millis(remaining));
                RunnerReply::Ok
            }
            RunnerCommand::Input {
                controller_generation,
                data,
            } => self.input(controller, controller_generation, &data),
            RunnerCommand::Resize {
                controller_generation,
                cols,
                rows,
            } => {
                if !controller.accepts(controller_generation) {
                    return RunnerReply::error(
                        "stale_controller",
                        "resize requires a current controller lease",
                    );
                }
                if !valid_geometry(cols, rows) {
                    return RunnerReply::error("invalid_geometry", "terminal size outside bounds");
                }
                let mut terminal = self.terminal.lock_or_recover();
                let mut pty = self.pty.lock_or_recover();
                if !controller.accepts(controller_generation) {
                    return RunnerReply::error(
                        "stale_controller",
                        "resize lease expired before PTY resize",
                    );
                }
                if let Err(error) = pty.resize(PtySize::new(cols, rows)) {
                    return RunnerReply::error("pty_error", error.to_string());
                }
                drop(pty);
                terminal.parser.sink_mut().resize(ScreenSize { cols, rows });
                terminal.push(TerminalEvent::Resize { cols, rows });
                RunnerReply::Ok
            }
            RunnerCommand::Stop => {
                let result = self.pty.lock_or_recover().kill().map_err(io::Error::other);
                if result.is_ok() {
                    let mut status = self.status.lock_or_recover();
                    if status.state != RunState::Exited {
                        status.state = RunState::Stopping;
                    }
                }
                io_reply(result)
            }
            RunnerCommand::Status => {
                let mut status = self.status.lock_or_recover().clone();
                status.last_seq = self.terminal.lock_or_recover().seq;
                status.host_generation = controller.host_generation;
                status.controller_generation = controller.generation;
                RunnerReply::Status { status }
            }
            RunnerCommand::Snapshot => self.snapshot(),
            RunnerCommand::CompressedSnapshot => match self.compressed_snapshot() {
                Ok(snapshot) => RunnerReply::CompressedSnapshot { snapshot },
                Err(message) => RunnerReply::error("snapshot_error", message),
            },
            RunnerCommand::Read {
                after_seq,
                max_bytes,
            } => self.terminal.lock_or_recover().read(after_seq, max_bytes),
            RunnerCommand::Shutdown => {
                if self.status.lock_or_recover().state != RunState::Exited {
                    return RunnerReply::error(
                        "still_running",
                        "stop and observe exit before shutdown",
                    );
                }
                self.shutdown.store(true, Ordering::Relaxed);
                RunnerReply::Ok
            }
        }
    }

    fn input(&self, controller: &Controller, generation: u64, data: &[u8]) -> RunnerReply {
        if !controller.accepts(generation) {
            return RunnerReply::error(
                "stale_controller",
                "input requires a current controller lease",
            );
        }
        if data.is_empty() || data.len() > INPUT_MAX_BYTES {
            return RunnerReply::error("invalid_input", "input size is outside bounds");
        }
        if self.status.lock_or_recover().state != RunState::Running {
            return RunnerReply::error("not_running", "PTY is not running");
        }
        let mut writer = self.writer.lock_or_recover();
        if let Err(error) = self.observe_input(data, controller) {
            return RunnerReply::error("persistence_error", error.to_string());
        }
        // Controller stays locked through actual writes, which are nonblocking
        // on the Linux server. Recheck expiry before each partial write. A failed
        // or timed-out input is uncertain and must never be replayed by callers.
        io_reply(write_bounded(&mut **writer, data, || {
            controller.accepts(generation)
        }))
    }

    fn observe_input(&self, data: &[u8], controller: &Controller) -> io::Result<()> {
        let mut native = self.native.lock_or_recover();
        if !native.input_rotates(self.config.native_tool, data) {
            return Ok(());
        }
        let mut status = self.status.lock_or_recover();
        native.invalidate(status.native_session_id.as_deref());
        drop(native);
        status.native_session_id = None;
        status.host_generation = controller.host_generation;
        status.controller_generation = controller.generation;
        if let Some(path) = self.status_path.lock_or_recover().as_ref() {
            // Keep status locked through replacement: a concurrent lifecycle
            // save must never overwrite this invalidation with an older ID.
            persist(path, &*status)?;
        }
        drop(status);
        Ok(())
    }

    fn persist_status(&self) -> io::Result<()> {
        let path = self.status_path.lock_or_recover().clone();
        let Some(path) = path else {
            return Ok(());
        };
        let seq = self.terminal.lock_or_recover().seq;
        let mut status = self.status.lock_or_recover();
        status.last_seq = seq;
        persist(&path, &*status)
    }

    #[allow(clippy::significant_drop_tightening)] // Publishing must keep the observer lock so an input invalidation cannot be overwritten.
    fn poll_native_identity(&self) {
        self.poll_exit();
        let status = self.status.lock_or_recover().clone();
        if status.state != RunState::Running {
            return;
        }
        let Some(pid) = status.child_pid else {
            return;
        };
        let mut native = self.native.lock_or_recover();
        let observed = native.observe_claude(&self.config, pid, status.started_at_ms);
        self.poll_exit();
        let mut current = self.status.lock_or_recover();
        if current.state == RunState::Running
            && let Some(id) = observed
        {
            current.native_session_id = Some(id);
        }
    }

    fn status(&self) -> RunnerStatus {
        let controller = self.controller.lock_or_recover();
        let mut status = self.status.lock_or_recover().clone();
        status.last_seq = self.terminal.lock_or_recover().seq;
        status.host_generation = controller.host_generation;
        status.controller_generation = controller.generation;
        status
    }

    /// Cut the terminal state under its lock, then compress it outside.
    fn compressed_snapshot(&self) -> Result<CompressedSnapshot, String> {
        let snapshot = {
            let terminal = self.terminal.lock_or_recover();
            terminal
                .parser
                .export_terminal_bootstrap(TerminalSeq::new(terminal.seq))
                .map_err(|error| error.to_string())?
        };
        compress(&snapshot)
    }

    fn snapshot(&self) -> RunnerReply {
        let terminal = self.terminal.lock_or_recover();
        match terminal
            .parser
            .export_terminal_bootstrap(TerminalSeq::new(terminal.seq))
        {
            Ok(snapshot) => RunnerReply::Snapshot {
                snapshot: Box::new(snapshot),
            },
            Err(error) => RunnerReply::error("snapshot_error", error.to_string()),
        }
    }

    fn poll_exit(&self) {
        if self.status.lock_or_recover().state == RunState::Exited {
            return;
        }
        let mut pty = self.pty.lock_or_recover();
        if pty.try_wait().unwrap_or(false) {
            let exit_code = pty.exit_code();
            drop(pty);
            let mut status = self.status.lock_or_recover();
            status.state = RunState::Exited;
            status.exit_code = exit_code;
            status.exited_at_ms = Some(now_ms());
        }
    }
}

impl Controller {
    fn accepts(&self, generation: u64) -> bool {
        generation != 0
            && generation == self.generation
            && self
                .lease_until
                .is_some_and(|deadline| Instant::now() < deadline)
    }
}

impl Terminal {
    fn push(&mut self, event: TerminalEvent) {
        let Some(seq) = self.seq.checked_add(1) else {
            return;
        };
        self.seq = seq;
        self.bytes += event_size(&event);
        self.events.push_back(RunnerEvent { seq, event });
        while self.bytes > RING_BYTES || self.events.len() > RING_EVENTS {
            if let Some(event) = self.events.pop_front() {
                self.bytes -= event_size(&event.event);
            }
        }
    }

    fn read(&self, after_seq: u64, max_bytes: usize) -> RunnerReply {
        if after_seq > self.seq
            || self
                .events
                .front()
                .is_some_and(|event| after_seq < event.seq.saturating_sub(1))
        {
            return RunnerReply::Gap { last_seq: self.seq };
        }
        let limit = max_bytes.clamp(16 * 1024, READ_MAX_BYTES);
        let mut bytes = 0;
        let events: Vec<_> = self
            .events
            .iter()
            .filter(|event| event.seq > after_seq)
            .take_while(|event| {
                bytes += event_size(&event.event);
                bytes <= limit
            })
            .cloned()
            .collect();
        let end = events.last().map_or(after_seq, |event| event.seq);
        RunnerReply::Events {
            events,
            last_seq: self.seq,
            has_more: end < self.seq,
        }
    }
}

fn event_size(event: &TerminalEvent) -> usize {
    match event {
        TerminalEvent::Output { data } => data.len(),
        TerminalEvent::Resize { .. } => 16,
    }
}

fn io_reply(result: io::Result<()>) -> RunnerReply {
    result.map_or_else(
        |error| RunnerReply::error("pty_error", error.to_string()),
        |()| RunnerReply::Ok,
    )
}

fn write_bounded(
    writer: &mut dyn Write,
    mut bytes: &[u8],
    authorized: impl Fn() -> bool,
) -> io::Result<()> {
    let deadline = Instant::now() + Duration::from_millis(250);
    while !bytes.is_empty() {
        if !authorized() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "input lease expired during PTY write; result uncertain",
            ));
        }
        match writer.write(bytes) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "PTY writer closed",
                ));
            }
            Ok(count) => bytes = &bytes[count..],
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "PTY input timed out; result uncertain",
                    ));
                }
                thread::sleep(Duration::from_millis(2));
            }
            Err(error) => return Err(error),
        }
    }
    writer.flush()
}

fn compress(snapshot: &TerminalBootstrapV1) -> Result<CompressedSnapshot, String> {
    Ok(CompressedSnapshot {
        base_terminal_seq: snapshot.base_terminal_seq.get(),
        payload: SnapshotPayload::encode(snapshot).map_err(|error| error.to_string())?,
    })
}

fn persist(path: &Path, value: &impl serde::Serialize) -> io::Result<()> {
    let bytes = serde_json::to_vec(value).map_err(io::Error::other)?;
    write_private_atomic(path, &bytes)
}

fn now_ms() -> u64 {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(u64::MAX)
}

fn random_id() -> io::Result<String> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut bytes = [0_u8; 16];
    getrandom::fill(&mut bytes).map_err(io::Error::other)?;
    Ok(bytes
        .iter()
        .flat_map(|byte| {
            [
                char::from(HEX[usize::from(byte >> 4)]),
                char::from(HEX[usize::from(byte & 15)]),
            ]
        })
        .collect())
}

/// True when the run's program draws its own screen, as every agent does.
fn repaints_own_screen(tool: Option<NativeTool>) -> bool {
    match tool {
        Some(NativeTool::ClaudeCode) => ToolKind::ClaudeCode,
        Some(NativeTool::Codex) => ToolKind::Codex,
        Some(NativeTool::OpenCode) => ToolKind::OpenCode,
        None => ToolKind::Shell,
    }
    .repaints_own_screen()
}

#[cfg(test)]
mod tests;
