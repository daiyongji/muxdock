//! `cargo xtask ui-test-mcp`: an MCP stdio server that lets Claude Code
//! launch and drive `MuxDock` UI test instances (ADR-0268).
//!
//! Each instance is a copy of the debug build started with
//! `--isolated-gui-root <new dir> --ui-test`, a fresh token on stdin and a
//! cleaned environment. Tools forward to the instance's loopback control
//! endpoint (`crates/muxdock/src/ui_test.rs`); `wait_for` polls it, and
//! screenshots come back as MCP images.

use std::collections::BTreeMap;
use std::collections::hash_map::RandomState;
use std::fs;
use std::hash::{BuildHasher as _, Hasher as _};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitCode, Stdio};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};

const ENDPOINT_FILE: &str = "ui-test-endpoint.json";
const LAUNCH_TIMEOUT: Duration = Duration::from_secs(90);
const QUIT_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
const WAIT_DEFAULT_S: u64 = 30;
const WAIT_MAX_S: u64 = 600;
const POLL: Duration = Duration::from_millis(500);
const RUN_DIR_MAX_AGE: Duration = Duration::from_hours(24);
/// Variables a test instance must not inherit: Claude Code's own session
/// markers turn off transcript saving in the Agents it starts, and cargo's
/// and `MuxDock`'s variables change how the app behaves.
const SCRUBBED_ENV_PREFIXES: &[&str] = &["CLAUDE", "AI_AGENT", "CARGO", "MUXDOCK_"];

const INSTRUCTIONS: &str = "Drive MuxDock UI test instances. Start with `launch` (builds and starts \
an isolated copy of the debug build), use `state`, `screen` and `wait_for` to read it, \
`open_session`, `type`, `key` to act on terminals, `screenshot` plus `click`/`ui_key`/`ui_text` for \
dialogs and layout, and `quit` every instance when done. Sessions run real Agents with the \
user's accounts and files: keep prompts trivial and read-only. See the muxdock-ui-test skill.";

struct Instance {
    child: Child,
    token: String,
    port: u16,
    run_dir: PathBuf,
    log: PathBuf,
    connection: Option<(BufReader<TcpStream>, TcpStream)>,
    next_id: u64,
    /// Window pixels per pixel of the last screenshot.
    factor: u32,
}

impl Instance {
    fn request(&mut self, cmd: &str, params: &Value) -> Result<Value, String> {
        for attempt in 0..2 {
            if self.connection.is_none() {
                let stream = TcpStream::connect(("127.0.0.1", self.port))
                    .map_err(|error| format!("cannot reach the instance: {error}"))?;
                stream
                    .set_read_timeout(Some(REQUEST_TIMEOUT))
                    .map_err(|error| error.to_string())?;
                let reader = BufReader::new(stream.try_clone().map_err(|error| error.to_string())?);
                self.connection = Some((reader, stream));
            }
            self.next_id += 1;
            let mut request = params.as_object().cloned().unwrap_or_default();
            request.insert("token".to_owned(), json!(self.token));
            request.insert("id".to_owned(), json!(self.next_id));
            request.insert("cmd".to_owned(), json!(cmd));
            let mut line = Value::Object(request).to_string();
            line.push('\n');
            let Some((reader, writer)) = self.connection.as_mut() else {
                continue;
            };
            let mut answer = String::new();
            let sent = writer
                .write_all(line.as_bytes())
                .and_then(|()| writer.flush());
            let read = sent.and_then(|()| reader.read_line(&mut answer));
            match read {
                Ok(n) if n > 0 => {
                    let answer: Value =
                        serde_json::from_str(&answer).map_err(|error| error.to_string())?;
                    return if answer["ok"].as_bool() == Some(true) {
                        Ok(answer["result"].clone())
                    } else {
                        Err(answer["error"]
                            .as_str()
                            .unwrap_or("request failed")
                            .to_owned())
                    };
                }
                _ if attempt == 0 => self.connection = None,
                Ok(_) => return Err("the instance closed the connection".to_owned()),
                Err(error) => return Err(format!("the instance did not answer: {error}")),
            }
        }
        Err("the instance closed the connection".to_owned())
    }

    fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

struct Server {
    root: PathBuf,
    instances: BTreeMap<String, Instance>,
    launched: u32,
}

/// Runs the server until stdin closes, then stops every instance.
pub fn run(workspace_root: &Path) -> ExitCode {
    let mut server = Server {
        root: workspace_root.to_owned(),
        instances: BTreeMap::new(),
        launched: 0,
    };
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
            continue;
        }
        if let Some(response) = server.handle_line(&line) {
            let mut text = response.to_string();
            text.push('\n');
            if stdout
                .write_all(text.as_bytes())
                .and_then(|()| stdout.flush())
                .is_err()
            {
                break;
            }
        }
    }
    let ids: Vec<String> = server.instances.keys().cloned().collect();
    for id in ids {
        let _ = server.quit(&id);
    }
    ExitCode::SUCCESS
}

fn rpc_error(id: &Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

impl Server {
    fn handle_line(&mut self, line: &str) -> Option<Value> {
        let Ok(message) = serde_json::from_str::<Value>(line) else {
            return Some(rpc_error(&Value::Null, -32700, "parse error"));
        };
        let id = message.get("id").cloned()?;
        let method = message["method"].as_str().unwrap_or_default();
        let result = match method {
            "initialize" => json!({
                "protocolVersion": message["params"]["protocolVersion"]
                    .as_str()
                    .unwrap_or("2025-06-18"),
                "capabilities": { "tools": {} },
                "serverInfo": { "name": "muxdock-ui-test", "version": env!("CARGO_PKG_VERSION") },
                "instructions": INSTRUCTIONS,
            }),
            "ping" => json!({}),
            "tools/list" => json!({ "tools": tool_list() }),
            "tools/call" => {
                let name = message["params"]["name"].as_str().unwrap_or_default();
                let arguments = message["params"]["arguments"].clone();
                let arguments = if arguments.is_object() {
                    arguments
                } else {
                    json!({})
                };
                match self.call(name, &arguments) {
                    Ok(content) => json!({ "content": content }),
                    Err(error) => json!({
                        "content": [{ "type": "text", "text": error }],
                        "isError": true,
                    }),
                }
            }
            _ => return Some(rpc_error(&id, -32601, "method not found")),
        };
        Some(json!({ "jsonrpc": "2.0", "id": id, "result": result }))
    }

    fn call(&mut self, name: &str, args: &Value) -> Result<Vec<Value>, String> {
        match name {
            "launch" => self.launch(args).map(|value| vec![text_json(&value)]),
            "instances" => Ok(vec![text_json(&self.list())]),
            "quit" => {
                let id = self.instance_id(args)?;
                self.quit(&id).map(|value| vec![text_json(&value)])
            }
            "log" => {
                let instance = self.instance(args)?;
                let lines = args["lines"].as_u64().unwrap_or(60);
                Ok(vec![text(tail(
                    &instance.log,
                    usize::try_from(lines).unwrap_or(60),
                ))])
            }
            "screenshot" => self.screenshot(args),
            "screen" => {
                let result = self.instance(args)?.request("screen", &forwarded(args))?;
                Ok(vec![text(screen_text(&result))])
            }
            "click" | "hover" | "scroll" => {
                let instance = self.instance(args)?;
                let mut params = forwarded(args);
                if !args["window_pixels"].as_bool().unwrap_or(false) {
                    scale_point(&mut params, instance.factor);
                }
                instance
                    .request(name, &params)
                    .map(|value| vec![text_json(&value)])
            }
            "wait_for" => self.wait_for(args).map(|value| vec![text_json(&value)]),
            "state" | "open_session" | "type" | "key" | "close" | "resize" | "ui_text"
            | "ui_key" => {
                let result = self.instance(args)?.request(name, &forwarded(args))?;
                Ok(vec![text_json(&result)])
            }
            other => Err(format!("unknown tool {other}")),
        }
    }

    fn instance_id(&self, args: &Value) -> Result<String, String> {
        if let Some(id) = args["instance"].as_str() {
            return self
                .instances
                .contains_key(id)
                .then(|| id.to_owned())
                .ok_or_else(|| format!("no instance {id}; call `instances`"));
        }
        self.instances
            .keys()
            .next_back()
            .cloned()
            .ok_or_else(|| "no instance is running; call `launch` first".to_owned())
    }

    fn instance(&mut self, args: &Value) -> Result<&mut Instance, String> {
        let id = self.instance_id(args)?;
        let exited = self
            .instances
            .get_mut(&id)
            .is_some_and(|instance| !instance.alive());
        if exited {
            let log = self
                .instances
                .remove(&id)
                .map_or_default(|instance| tail(&instance.log, 30));
            return Err(format!("instance {id} has exited; last log lines:\n{log}"));
        }
        self.instances
            .get_mut(&id)
            .ok_or_else(|| format!("no instance {id}"))
    }

    fn list(&mut self) -> Value {
        let mut out = Vec::new();
        for (id, instance) in &mut self.instances {
            out.push(json!({
                "instance": id,
                "pid": instance.child.id(),
                "running": instance.alive(),
                "run_dir": instance.run_dir,
                "log": instance.log,
            }));
        }
        Value::Array(out)
    }

    fn launch(&mut self, args: &Value) -> Result<Value, String> {
        if args["build"].as_bool().unwrap_or(true) {
            build_debug(&self.root)?;
        }
        let source = self.root.join("target").join("debug");
        let base = std::env::temp_dir().join("muxdock-ui-test");
        remove_old_run_dirs(&base);
        self.launched += 1;
        let stamp = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        let id = format!("i{}", self.launched);
        let run_dir = base.join(format!("{stamp}-{}-{id}", std::process::id()));
        fs::create_dir_all(&run_dir).map_err(|error| format!("{}: {error}", run_dir.display()))?;
        let exe = copy_build(&source, &run_dir)?;
        let root = run_dir.join("root");
        let log = run_dir.join("muxdock.log");
        let log_file = fs::File::create(&log).map_err(|error| error.to_string())?;
        let log_err = log_file.try_clone().map_err(|error| error.to_string())?;
        let token = new_token();
        let mut command = Command::new(&exe);
        command
            .arg("--isolated-gui-root")
            .arg(&root)
            .arg("--ui-test")
            .current_dir(&run_dir)
            .stdin(Stdio::piped())
            .stdout(log_file)
            .stderr(log_err);
        for (key, _) in std::env::vars_os() {
            if scrubbed(&key.to_string_lossy()) {
                command.env_remove(key);
            }
        }
        let mut child = command
            .spawn()
            .map_err(|error| format!("cannot start {}: {error}", exe.display()))?;
        if let Some(mut stdin) = child.stdin.take() {
            let _ = writeln!(stdin, "{token}");
        }
        let started = Instant::now();
        let endpoint = root.join(ENDPOINT_FILE);
        let port = loop {
            if let Some(port) = fs::read_to_string(&endpoint)
                .ok()
                .and_then(|body| serde_json::from_str::<Value>(&body).ok())
                .and_then(|body| body["port"].as_u64())
                .and_then(|port| u16::try_from(port).ok())
            {
                break port;
            }
            if let Ok(Some(status)) = child.try_wait() {
                return Err(format!(
                    "MuxDock exited ({status}) before it was ready:\n{}",
                    tail(&log, 30)
                ));
            }
            if started.elapsed() > LAUNCH_TIMEOUT {
                muxdock_platform::proc_kill::kill_process_tree(child.id());
                return Err(format!(
                    "MuxDock was not ready after {LAUNCH_TIMEOUT:?}:\n{}",
                    tail(&log, 30)
                ));
            }
            std::thread::sleep(Duration::from_millis(200));
        };
        let mut instance = Instance {
            child,
            token,
            port,
            run_dir: run_dir.clone(),
            log: log.clone(),
            connection: None,
            next_id: 0,
            factor: 1,
        };
        let hello = loop {
            let hello = instance.request("hello", &json!({}))?;
            if hello["ready"].as_bool() == Some(true) {
                break hello;
            }
            if started.elapsed() > LAUNCH_TIMEOUT {
                muxdock_platform::proc_kill::kill_process_tree(instance.child.id());
                return Err("the main window never opened".to_owned());
            }
            std::thread::sleep(Duration::from_millis(200));
        };
        if let (Some(width), Some(height)) = (args["width"].as_u64(), args["height"].as_u64()) {
            instance.request("resize", &json!({ "width": width, "height": height }))?;
        }
        let pid = instance.child.id();
        self.instances.insert(id.clone(), instance);
        Ok(json!({
            "instance": id,
            "pid": pid,
            "version": hello["version"],
            "run_dir": run_dir,
            "log": log,
        }))
    }

    fn quit(&mut self, id: &str) -> Result<Value, String> {
        let mut instance = self
            .instances
            .remove(id)
            .ok_or_else(|| format!("no instance {id}"))?;
        let asked = instance.alive() && instance.request("quit", &json!({})).is_ok();
        let started = Instant::now();
        while asked && instance.alive() && started.elapsed() < QUIT_TIMEOUT {
            std::thread::sleep(Duration::from_millis(200));
        }
        let forced = instance.alive();
        if forced {
            muxdock_platform::proc_kill::kill_process_tree(instance.child.id());
            let _ = instance.child.wait();
        }
        Ok(json!({ "instance": id, "forced": forced, "log": instance.log }))
    }

    fn screenshot(&mut self, args: &Value) -> Result<Vec<Value>, String> {
        let instance = self.instance(args)?;
        let result = instance.request("screenshot", &forwarded(args))?;
        let factor = result["factor"]
            .as_u64()
            .and_then(|factor| u32::try_from(factor).ok())
            .unwrap_or(1)
            .max(1);
        instance.factor = factor;
        let data = result["png_base64"]
            .as_str()
            .ok_or("the screenshot has no image")?
            .to_owned();
        let note = format!(
            "{}x{} screenshot of a {}x{} window (1 screenshot pixel = {factor} window pixels). \
             click/hover/scroll take coordinates in this screenshot's pixels.",
            result["width"], result["height"], result["window_width"], result["window_height"],
        );
        Ok(vec![
            json!({ "type": "image", "data": data, "mimeType": "image/png" }),
            text(note),
        ])
    }

    fn wait_for(&mut self, args: &Value) -> Result<Value, String> {
        let timeout = Duration::from_secs(
            args["timeout_s"]
                .as_u64()
                .unwrap_or(WAIT_DEFAULT_S)
                .min(WAIT_MAX_S),
        );
        let condition = Condition::parse(args)?;
        let started = Instant::now();
        loop {
            let instance = self.instance(args)?;
            let observed = condition.observe(instance)?;
            if let Some(observed) = observed.met {
                return Ok(json!({
                    "met": true,
                    "after_ms": u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                    "observed": observed,
                }));
            }
            if started.elapsed() >= timeout {
                return Err(format!(
                    "timed out after {timeout:?}; last observed: {}",
                    observed.last
                ));
            }
            std::thread::sleep(POLL);
        }
    }
}

/// What `wait_for` waits for.
#[derive(Debug, PartialEq)]
enum Condition {
    Text {
        session: u64,
        text: String,
        gone: bool,
    },
    Status {
        session: u64,
        status: String,
    },
    Dialog {
        dialog: String,
        gone: bool,
    },
    Flash {
        text: String,
    },
}

struct Observation {
    met: Option<Value>,
    last: Value,
}

impl Condition {
    fn parse(args: &Value) -> Result<Self, String> {
        let gone = args["gone"].as_bool().unwrap_or(false);
        let session = args["session"].as_u64();
        if let Some(text) = args["text"].as_str() {
            let session = session.ok_or("waiting for text needs `session`")?;
            return Ok(Self::Text {
                session,
                text: text.to_owned(),
                gone,
            });
        }
        if let Some(status) = args["status"].as_str() {
            let session = session.ok_or("waiting for a status needs `session`")?;
            return Ok(Self::Status {
                session,
                status: status.to_lowercase(),
            });
        }
        if let Some(dialog) = args["dialog"].as_str() {
            return Ok(Self::Dialog {
                dialog: dialog.to_owned(),
                gone,
            });
        }
        if let Some(text) = args["flash"].as_str() {
            return Ok(Self::Flash {
                text: text.to_owned(),
            });
        }
        Err(
            "give one of `text` (with `session`), `status` (with `session`), `dialog` or `flash`"
                .to_owned(),
        )
    }

    fn observe(&self, instance: &mut Instance) -> Result<Observation, String> {
        Ok(match self {
            Self::Text {
                session,
                text,
                gone,
            } => {
                let screen = instance.request("screen", &json!({ "session": session }))?;
                let lines = screen_lines(&screen);
                let found = lines.iter().any(|line| line.contains(text.as_str()));
                let last = json!(lines.join("\n"));
                Observation {
                    met: (found != *gone).then(|| last.clone()),
                    last,
                }
            }
            Self::Status { session, status } => {
                let state = instance.request("state", &json!({}))?;
                let current = session_status(&state, *session);
                let met = current
                    .as_deref()
                    .is_some_and(|current| current.to_lowercase().contains(status.as_str()));
                let last = json!(current);
                Observation {
                    met: met.then(|| last.clone()),
                    last,
                }
            }
            Self::Dialog { dialog, gone } => {
                let state = instance.request("state", &json!({}))?;
                let value = state["dialogs"]
                    .get(dialog.as_str())
                    .cloned()
                    .ok_or_else(|| {
                        format!("unknown dialog {dialog}; `state` lists them under `dialogs`")
                    })?;
                let open = !matches!(value, Value::Null | Value::Bool(false));
                Observation {
                    met: (open != *gone).then(|| value.clone()),
                    last: value,
                }
            }
            Self::Flash { text } => {
                let state = instance.request("state", &json!({}))?;
                let flash = state["flash"]["text"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                let last = json!(flash);
                Observation {
                    met: flash.contains(text.as_str()).then(|| last.clone()),
                    last,
                }
            }
        })
    }
}

fn session_status(state: &Value, session: u64) -> Option<String> {
    state["sessions"]
        .as_array()?
        .iter()
        .find(|entry| entry["session"].as_u64() == Some(session))
        .map(|entry| {
            if entry["held_exit"].as_bool() == Some(true) || entry["exited"].as_bool() == Some(true)
            {
                "exited".to_owned()
            } else {
                entry["status"].as_str().unwrap_or("unknown").to_owned()
            }
        })
}

fn screen_lines(screen: &Value) -> Vec<String> {
    screen["text"].as_array().map_or_default(|lines| {
        lines
            .iter()
            .map(|line| line.as_str().unwrap_or_default().to_owned())
            .collect()
    })
}

/// A terminal screen as text: a header with the cursor and modes, then the
/// visible rows.
fn screen_text(screen: &Value) -> String {
    let mut out = format!(
        "session {} · {}x{} · cursor row {} col {}{} · alt screen {} · title {}\n",
        screen["session"],
        screen["cols"],
        screen["rows"],
        screen["cursor"]["row"],
        screen["cursor"]["col"],
        if screen["cursor"]["visible"].as_bool() == Some(false) {
            " (hidden)"
        } else {
            ""
        },
        screen["alt_screen"],
        screen["title"],
    );
    let lines = screen_lines(screen);
    let last = lines
        .iter()
        .rposition(|line| !line.trim().is_empty())
        .map_or(0, |at| at + 1);
    for line in &lines[..last] {
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// Tool arguments the instance takes as they are.
fn forwarded(args: &Value) -> Value {
    let mut params = args.as_object().cloned().unwrap_or_default();
    params.remove("instance");
    params.remove("window_pixels");
    Value::Object(params)
}

/// Screenshot pixels to window pixels: the centre of the block one
/// screenshot pixel stands for.
fn scale_point(params: &mut Value, factor: u32) {
    let factor = i64::from(factor.max(1));
    for axis in ["x", "y"] {
        if let Some(value) = params[axis].as_i64() {
            params[axis] = json!(value * factor + factor / 2);
        }
    }
}

fn text(text: impl Into<String>) -> Value {
    json!({ "type": "text", "text": text.into() })
}

fn text_json(value: &Value) -> Value {
    text(serde_json::to_string_pretty(value).unwrap_or_default())
}

fn scrubbed(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    SCRUBBED_ENV_PREFIXES
        .iter()
        .any(|prefix| upper.starts_with(prefix))
}

fn new_token() -> String {
    let mut hasher = Sha256::new();
    for round in 0..4u64 {
        let mut random = RandomState::new().build_hasher();
        random.write_u64(round);
        hasher.update(random.finish().to_le_bytes());
    }
    hasher.update(
        SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos())
            .to_le_bytes(),
    );
    hasher.update(std::process::id().to_le_bytes());
    hasher
        .finalize()
        .iter()
        .fold(String::with_capacity(64), |mut out, byte| {
            use std::fmt::Write as _;
            let _ = write!(out, "{byte:02x}");
            out
        })
}

fn build_debug(root: &Path) -> Result<(), String> {
    let output = Command::new("cargo")
        .args(["build", "-p", "muxdock"])
        .current_dir(root)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("cannot run cargo: {error}"))?;
    if output.status.success() {
        return Ok(());
    }
    let log = String::from_utf8_lossy(&output.stderr);
    let lines: Vec<&str> = log.lines().collect();
    let start = lines.len().saturating_sub(40);
    Err(format!(
        "cargo build -p muxdock failed:\n{}",
        lines[start..].join("\n")
    ))
}

/// Copies the binary and the DLLs beside it, so the running instance never
/// holds `target/debug/muxdock.exe` open and rebuilds keep working.
fn copy_build(source: &Path, run_dir: &Path) -> Result<PathBuf, String> {
    let exe_name = format!("muxdock{}", std::env::consts::EXE_SUFFIX);
    let exe = source.join(&exe_name);
    if !exe.is_file() {
        return Err(format!(
            "{} does not exist; build it or pass build: true",
            exe.display()
        ));
    }
    let entries = fs::read_dir(source).map_err(|error| error.to_string())?;
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let library = Path::new(name.as_ref()).extension().is_some_and(|ext| {
            ext.eq_ignore_ascii_case("dll") || ext.eq_ignore_ascii_case("dylib")
        });
        if path.is_file() && (name == exe_name || library) {
            fs::copy(&path, run_dir.join(name.as_ref()))
                .map_err(|error| format!("copy {}: {error}", path.display()))?;
        }
    }
    Ok(run_dir.join(exe_name))
}

fn remove_old_run_dirs(base: &Path) {
    let Ok(entries) = fs::read_dir(base) else {
        return;
    };
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age > RUN_DIR_MAX_AGE);
        if old {
            // A directory still in use fails to delete; that is fine.
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

fn tail(path: &Path, lines: usize) -> String {
    let body = fs::read(path).unwrap_or_default();
    let body = String::from_utf8_lossy(&body);
    let all: Vec<&str> = body.lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

fn schema(properties: Value, required: &[&str]) -> Value {
    let mut properties = match properties {
        Value::Object(properties) => properties,
        _ => serde_json::Map::new(),
    };
    properties.insert(
        "instance".to_owned(),
        json!({ "type": "string", "description": "Instance id from launch; default the newest" }),
    );
    json!({ "type": "object", "properties": properties, "required": required })
}

#[allow(clippy::too_many_lines)] // One declarative table.
fn tool_list() -> Value {
    let session = json!({ "type": "integer", "description": "Session index from state" });
    let modifier = |name: &str| json!({ "type": "boolean", "description": format!("Hold {name}") });
    let point = json!({
        "x": { "type": "integer", "description": "Screenshot pixel x" },
        "y": { "type": "integer", "description": "Screenshot pixel y" },
        "window_pixels": { "type": "boolean", "description": "x/y are window pixels, not screenshot pixels" },
    });
    let with = |mut base: Value, extra: Value| {
        if let (Some(base), Some(extra)) = (base.as_object_mut(), extra.as_object()) {
            base.extend(extra.clone());
        }
        base
    };
    json!([
        {
            "name": "launch",
            "description": "Build the debug MuxDock (cargo build -p muxdock) and start an isolated UI test instance: fresh app storage, real terminals and SSH, the user's real accounts. Waits until the window is ready. Returns the instance id.",
            "inputSchema": schema(json!({
                "build": { "type": "boolean", "description": "Run cargo build first (default true)" },
                "width": { "type": "integer", "description": "Window width in logical pixels" },
                "height": { "type": "integer", "description": "Window height in logical pixels" },
            }), &[]),
        },
        { "name": "instances", "description": "List running test instances.", "inputSchema": schema(json!({}), &[]) },
        {
            "name": "state",
            "description": "App state as JSON: windows with panes and tabs, sessions (index, tool, name, target, status, Agent Dock card fields, Session Connect line), open dialogs (Session Connect rows), the last flash message.",
            "inputSchema": schema(json!({}), &[]),
        },
        {
            "name": "screen",
            "description": "A session's visible terminal text, cursor, size and modes.",
            "inputSchema": schema(json!({ "session": session }), &["session"]),
        },
        {
            "name": "open_session",
            "description": "Open a new tab with an Agent or shell, like + New → a folder. Local by default; give ssh for a remote host. Returns the session index. A new folder may show the Agent's trust prompt: answer it with key.",
            "inputSchema": schema(json!({
                "agent": { "type": "string", "enum": ["claude", "codex", "opencode", "shell"] },
                "path": { "type": "string", "description": "Project folder (local path, or remote path with ssh); a shell starts there, local only" },
                "ssh": {
                    "type": "object",
                    "description": "Remote host: an ssh config alias or hostname",
                    "properties": {
                        "host": { "type": "string" },
                        "user": { "type": "string" },
                        "port": { "type": "integer" },
                    },
                    "required": ["host"],
                },
            }), &["agent"]),
        },
        {
            "name": "type",
            "description": "Type text into a session as a person's paste; with enter, press Enter as its own key after the Agent has taken the text.",
            "inputSchema": schema(json!({
                "session": session,
                "text": { "type": "string" },
                "enter": { "type": "boolean" },
            }), &["session"]),
        },
        {
            "name": "key",
            "description": "Press a key in a session's tab (focuses it first): enter, escape, tab, backspace, delete, up, down, left, right, home, end, pageup, pagedown, space, f1-f12, or one character.",
            "inputSchema": schema(json!({
                "session": session,
                "key": { "type": "string" },
                "ctrl": modifier("Ctrl"),
                "alt": modifier("Alt"),
                "shift": modifier("Shift"),
            }), &["session", "key"]),
        },
        {
            "name": "close",
            "description": "Close a session's tab like the user would.",
            "inputSchema": schema(json!({ "session": session }), &["session"]),
        },
        {
            "name": "resize",
            "description": "Resize the main window (logical pixels).",
            "inputSchema": schema(json!({
                "width": { "type": "integer" },
                "height": { "type": "integer" },
            }), &["width", "height"]),
        },
        {
            "name": "screenshot",
            "description": "Screenshot of the main window as the desktop shows it, even when covered. Later click/hover/scroll coordinates use this screenshot's pixels.",
            "inputSchema": schema(json!({
                "max_width": { "type": "integer", "description": "Largest width in pixels (default 1600)" },
            }), &[]),
        },
        {
            "name": "click",
            "description": "Click in the window without moving the real mouse or taking focus.",
            "inputSchema": schema(with(point.clone(), json!({
                "button": { "type": "string", "enum": ["left", "right", "middle"] },
                "double": { "type": "boolean" },
            })), &["x", "y"]),
        },
        {
            "name": "hover",
            "description": "Move the virtual pointer (hover effects, tooltips).",
            "inputSchema": schema(point.clone(), &["x", "y"]),
        },
        {
            "name": "scroll",
            "description": "Turn the mouse wheel at a point; positive lines scroll up.",
            "inputSchema": schema(with(point, json!({ "lines": { "type": "integer" } })), &["x", "y", "lines"]),
        },
        {
            "name": "ui_text",
            "description": "Type text into the focused widget of the window (a dialog field, the search box).",
            "inputSchema": schema(json!({ "text": { "type": "string" } }), &["text"]),
        },
        {
            "name": "ui_key",
            "description": "Press a key in the window (app shortcuts, dialogs): same key names as key.",
            "inputSchema": schema(json!({
                "key": { "type": "string" },
                "ctrl": modifier("Ctrl"),
                "alt": modifier("Alt"),
                "shift": modifier("Shift"),
            }), &["key"]),
        },
        {
            "name": "wait_for",
            "description": "Poll until a condition holds: text on a session's screen (or gone), a session status (running, idle, waiting, exited; substring), a dialog from state.dialogs open (or gone), or a flash message.",
            "inputSchema": schema(json!({
                "session": session,
                "text": { "type": "string" },
                "status": { "type": "string" },
                "dialog": { "type": "string" },
                "flash": { "type": "string" },
                "gone": { "type": "boolean" },
                "timeout_s": { "type": "integer", "description": "Default 30, at most 600" },
            }), &[]),
        },
        {
            "name": "log",
            "description": "The instance's last log lines (stderr).",
            "inputSchema": schema(json!({ "lines": { "type": "integer" } }), &[]),
        },
        {
            "name": "quit",
            "description": "Close an instance and its sessions; forces it after 10 s.",
            "inputSchema": schema(json!({}), &[]),
        },
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server() -> Server {
        Server {
            root: PathBuf::from("."),
            instances: BTreeMap::new(),
            launched: 0,
        }
    }

    #[test]
    fn initialize_and_tools_list_answer_json_rpc() {
        let mut server = server();
        let init = server
            .handle_line(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#)
            .unwrap_or_default();
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(init["result"]["serverInfo"]["name"], "muxdock-ui-test");
        assert_eq!(
            server.handle_line(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#),
            None
        );
        let list = server
            .handle_line(r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#)
            .unwrap_or_default();
        let names: Vec<&str> = list["result"]["tools"].as_array().map_or_default(|tools| {
            tools
                .iter()
                .filter_map(|tool| tool["name"].as_str())
                .collect()
        });
        for name in [
            "launch",
            "state",
            "screen",
            "screenshot",
            "click",
            "wait_for",
            "quit",
        ] {
            assert!(names.contains(&name), "{name}");
        }
        let unknown = server
            .handle_line(r#"{"jsonrpc":"2.0","id":3,"method":"resources/list"}"#)
            .unwrap_or_default();
        assert_eq!(unknown["error"]["code"], -32601);
    }

    #[test]
    fn calls_without_an_instance_are_tool_errors() {
        let mut server = server();
        let reply = server
            .handle_line(r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"state","arguments":{}}}"#)
            .unwrap_or_default();
        assert_eq!(reply["result"]["isError"], true);
        let message = reply["result"]["content"][0]["text"]
            .as_str()
            .unwrap_or_default();
        assert!(message.contains("launch"), "{message}");
    }

    #[test]
    fn screenshot_coordinates_map_to_pixel_centres() {
        let mut params = json!({ "x": 10, "y": 3, "lines": 2 });
        scale_point(&mut params, 2);
        assert_eq!(params, json!({ "x": 21, "y": 7, "lines": 2 }));
        let mut same = json!({ "x": 10, "y": 3 });
        scale_point(&mut same, 1);
        assert_eq!(same, json!({ "x": 10, "y": 3 }));
    }

    #[test]
    fn the_environment_loses_agent_cargo_and_muxdock_variables() {
        for key in [
            "CLAUDECODE",
            "claude_code_entrypoint",
            "AI_AGENT",
            "CARGO_MANIFEST_DIR",
            "MUXDOCK_DEBUG",
        ] {
            assert!(scrubbed(key), "{key}");
        }
        for key in ["PATH", "USERPROFILE", "RUSTUP_HOME", "SSH_AUTH_SOCK"] {
            assert!(!scrubbed(key), "{key}");
        }
    }

    #[test]
    fn tokens_are_long_and_differ() {
        let (a, b) = (new_token(), new_token());
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
    }

    #[test]
    fn wait_conditions_need_their_session() {
        assert_eq!(
            Condition::parse(&json!({ "session": 1, "text": "PONG" })),
            Ok(Condition::Text {
                session: 1,
                text: "PONG".to_owned(),
                gone: false
            })
        );
        assert_eq!(
            Condition::parse(&json!({ "session": 0, "status": "Idle" })),
            Ok(Condition::Status {
                session: 0,
                status: "idle".to_owned()
            })
        );
        assert_eq!(
            Condition::parse(&json!({ "dialog": "session_connect", "gone": true })),
            Ok(Condition::Dialog {
                dialog: "session_connect".to_owned(),
                gone: true
            })
        );
        assert!(Condition::parse(&json!({ "text": "x" })).is_err());
        assert!(Condition::parse(&json!({})).is_err());
    }

    #[test]
    fn session_status_reports_exits_first() {
        let state = json!({ "sessions": [
            { "session": 0, "status": "Running", "exited": false, "held_exit": false },
            { "session": 2, "status": "Idle", "exited": false, "held_exit": true },
        ]});
        assert_eq!(session_status(&state, 0).as_deref(), Some("Running"));
        assert_eq!(session_status(&state, 2).as_deref(), Some("exited"));
        assert_eq!(session_status(&state, 1), None);
    }

    #[test]
    fn screen_text_drops_trailing_blank_rows() {
        let screen = json!({
            "session": 0, "cols": 80, "rows": 4,
            "cursor": { "row": 1, "col": 2, "visible": true },
            "alt_screen": false, "title": "claude",
            "text": ["one", "two", "", ""],
        });
        let text = screen_text(&screen);
        assert!(text.ends_with("one\ntwo\n"), "{text}");
        assert!(
            text.starts_with("session 0 · 80x4 · cursor row 1 col 2"),
            "{text}"
        );
    }
}
