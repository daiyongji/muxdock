//! Opt-in Q10-Q12 diagnostic for native Agent sessions.
//!
//! Run muxdock --manager-session-probe with newline-delimited JSON on stdin.
//! Each response echoes id and contains either {ok:true,result:...} or
//! {ok:false,error:...}. This is an isolated PTY harness, not the Manager API:
//! it neither opens the GUI nor loads its configuration, contacts existing
//! sessions, reads Agent memory, or claims that written input was accepted.
//! Child programs inherit their normal environment plus explicit overrides.
//! Writes use the synchronous production PTY transport without a write timeout.
//! Input readiness, semantic delivery and GUI/Live Remote behavior remain unverified.
//! Shutdown and stdin EOF close only children created by this process.

use std::collections::HashMap;
use std::io::{self, BufRead, Read, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;

use iced::keyboard::{Key, Location, Modifiers, key::Named};
use muxdock_core::vt::parser::VtParser;
use muxdock_core::vt::screen::{ModeState, ScreenBuffer, ScreenSize};
use muxdock_platform::pty::{Pty, PtySize, SpawnConfig, spawn_pty};
use serde_json::{Value, json};

pub const PROBE_ARG: &str = "--manager-session-probe";

const MAX_REQUEST_BYTES: usize = 64 * 1024;
const MAX_TEXT_BYTES: usize = 16 * 1024;
const MAX_SCREEN_BYTES: usize = 64 * 1024;
const MAX_SESSIONS: usize = 8;
// Some ConPTY readers do not return EOF until process exit. Do not accumulate
// an unbounded number of detached reader handles through repeated open/close.
const MAX_OPENS: usize = 32;
const MAX_SESSION_ID_BYTES: usize = 64;
const SCROLLBACK_ROWS: usize = 256;

type SharedWriter = Arc<Mutex<Box<dyn Write + Send>>>;

struct ProbeScreen {
    parser: VtParser<ScreenBuffer>,
    output_bytes: u64,
    eof: bool,
    reader_error: Option<String>,
}

struct ProbeSession {
    pty: Box<dyn Pty>,
    writer: SharedWriter,
    screen: Arc<Mutex<ProbeScreen>>,
    normalize_tabs: bool,
    exited: bool,
}

impl ProbeSession {
    fn open(config: &SpawnConfig, size: ScreenSize, normalize_tabs: bool) -> Result<Self, String> {
        let mut pty = spawn_pty(config, PtySize::new(size.cols, size.rows))
            .map_err(|error| error.to_string())?;
        let writer = Arc::new(Mutex::new(pty.writer()));
        let mut buffer = ScreenBuffer::new(size);
        buffer.set_scrollback_capacity(SCROLLBACK_ROWS);
        let reply_writer = Arc::clone(&writer);
        // Same parser -> writer lock order as the application. Send releases
        // the parser lock before acquiring writer, so DSR cannot deadlock it.
        buffer.set_reply_writer(move |reply| {
            if let Ok(mut writer) = reply_writer.lock()
                && let Err(error) = writer
                    .write_all(reply.as_bytes())
                    .and_then(|()| writer.flush())
            {
                eprintln!("[manager-probe] terminal reply failed: {error}");
            }
        });
        let screen = Arc::new(Mutex::new(ProbeScreen {
            parser: VtParser::new(buffer),
            output_bytes: 0,
            eof: false,
            reader_error: None,
        }));
        let reader_screen = Arc::clone(&screen);
        let reader = pty.reader();
        if let Err(error) = thread::Builder::new()
            .name("manager-session-probe-reader".into())
            .spawn(move || read_output(reader, &reader_screen))
        {
            let _ = pty.kill();
            return Err(format!("could not start terminal reader: {error}"));
        }
        Ok(Self {
            pty,
            writer,
            screen,
            normalize_tabs,
            exited: false,
        })
    }

    fn alive(&mut self) -> Result<bool, String> {
        if !self.exited {
            self.exited = self.pty.try_wait().map_err(|error| error.to_string())?;
        }
        Ok(!self.exited)
    }

    fn inspect(&mut self) -> Result<Value, String> {
        let alive = self.alive()?;
        let state = self
            .screen
            .lock()
            .map_err(|_| "terminal parser lock poisoned")?;
        let screen = state.parser.sink();
        let (text, truncated) = screen_text(screen);
        let modes = screen.modes();
        let snapshot = json!({
            "pid": self.pty.process_id(),
            "alive": alive,
            "screen": text,
            "screen_truncated": truncated,
            "title": screen.title(),
            "cols": screen.size().cols,
            "rows": screen.size().rows,
            "cursor": {"row":screen.cursor_row(),"col":screen.cursor_col()},
            "modes": {
                "bracketed_paste": modes.bracketed_paste,
                "win32_input": modes.win32_input_mode,
                "cursor_keys_application": modes.cursor_keys_application,
                "alternate_screen": screen.on_alt_screen()
            },
            "output_bytes": state.output_bytes,
            "reader_eof": state.eof,
            "reader_error": state.reader_error,
            "readiness": "unverified"
        });
        drop(state);
        Ok(snapshot)
    }

    fn modes(&self) -> Result<ModeState, String> {
        self.screen
            .lock()
            .map(|state| *state.parser.sink().modes())
            .map_err(|_| "terminal parser lock poisoned".into())
    }

    fn write(&mut self, bytes: &[u8]) -> Result<Value, String> {
        if !self.alive()? {
            return Err("session child has exited".into());
        }
        let mut writer = self
            .writer
            .lock()
            .map_err(|_| "terminal writer lock poisoned")?;
        writer
            .write_all(bytes)
            .and_then(|()| writer.flush())
            .map_err(|error| format!("terminal write failed; delivery is uncertain: {error}"))?;
        drop(writer);
        Ok(json!({
            "written": bytes.len(),
            "delivery": "written_to_pty",
            "acknowledged": false
        }))
    }
}

impl Drop for ProbeSession {
    fn drop(&mut self) {
        if !self.exited
            && let Err(error) = self.pty.kill()
        {
            eprintln!("[manager-probe] owned child cleanup failed: {error}");
        }
        // Do not join a potentially blocked ConPTY reader. It keeps draining
        // while the owned master closes; all reader threads end at probe exit.
    }
}

fn read_output(mut reader: Box<dyn Read + Send>, screen: &Mutex<ProbeScreen>) {
    let mut bytes = [0_u8; 4096];
    loop {
        let read = reader.read(&mut bytes);
        let Ok(mut state) = screen.lock() else {
            return;
        };
        match read {
            Ok(0) => {
                state.eof = true;
                return;
            }
            Ok(count) => {
                state.parser.feed(&bytes[..count]);
                state.output_bytes = state.output_bytes.saturating_add(count as u64);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => {
                state.reader_error = Some(error.to_string());
                return;
            }
        }
    }
}

fn screen_text(screen: &ScreenBuffer) -> (String, bool) {
    let mut text = String::new();
    for row in 0..screen.size().rows {
        let row_text = screen.row_text(row);
        let line = row_text.trim_end();
        if row != 0 {
            text.push('\n');
        }
        text.push_str(line);
        if text.len() > MAX_SCREEN_BYTES {
            let mut boundary = MAX_SCREEN_BYTES;
            while !text.is_char_boundary(boundary) {
                boundary -= 1;
            }
            text.truncate(boundary);
            return (text, true);
        }
    }
    (text, false)
}

fn paste_bytes(text: &str, modes: ModeState, normalize_tabs: bool, submit: bool) -> Vec<u8> {
    let mut bytes = crate::terminal_handler::terminal_paste_bytes(
        text,
        modes.bracketed_paste,
        modes.win32_input_mode,
        normalize_tabs,
    );
    // Deliberately identical to MuxDockApp::inject_into_session: a literal CR
    // follows the production paste transport, including DEC mode 9001.
    if submit {
        bytes.push(b'\r');
    }
    bytes
}

fn key_bytes(key: &str, modes: ModeState) -> Result<Vec<u8>, String> {
    if key == "escape" && modes.win32_input_mode {
        return Ok(crate::terminal_handler::win32_input_escape_bytes(
            Modifiers::empty(),
        ));
    }
    let (key, modifiers, text) = match key {
        "enter" => (Key::Named(Named::Enter), Modifiers::empty(), None),
        "escape" => (Key::Named(Named::Escape), Modifiers::empty(), None),
        "ctrl_c" => (Key::Character("c".into()), Modifiers::CTRL, Some("\x03")),
        "up" => (Key::Named(Named::ArrowUp), Modifiers::empty(), None),
        "down" => (Key::Named(Named::ArrowDown), Modifiers::empty(), None),
        _ => return Err("key must be enter, escape, ctrl_c, up, or down".into()),
    };
    crate::input::key_to_bytes(
        &key,
        modifiers,
        text,
        modes.cursor_keys_application,
        Location::Standard,
    )
    .ok_or_else(|| "key has no terminal encoding".into())
}

#[derive(Default)]
struct Probe {
    sessions: HashMap<String, ProbeSession>,
    opens: usize,
}

impl Probe {
    fn request(&mut self, request: &Value) -> Result<Value, String> {
        let op = required_str(request, "op")?;
        if op == "shutdown" {
            return Ok(self.close_all());
        }
        let session_id = required_str(request, "session")?;
        validate_session_id(session_id)?;
        if op == "open" {
            if self.sessions.contains_key(session_id) {
                return Err("session already exists".into());
            }
            if self.sessions.len() >= MAX_SESSIONS || self.opens >= MAX_OPENS {
                return Err("probe session or lifetime open limit reached".into());
            }
            let (config, size, normalize_tabs) = open_config(request)?;
            let session = ProbeSession::open(&config, size, normalize_tabs)?;
            let pid = session.pty.process_id();
            self.sessions.insert(session_id.into(), session);
            self.opens += 1;
            return Ok(
                json!({"pid":pid,"cols":size.cols,"rows":size.rows,"readiness":"unverified"}),
            );
        }
        let session = self.sessions.get_mut(session_id).ok_or_else(|| {
            "unknown session; this probe only controls its own children".to_owned()
        })?;
        match op {
            "inspect" => session.inspect(),
            "send" => {
                let text = required_str(request, "text")?;
                if text.len() > MAX_TEXT_BYTES {
                    return Err("text exceeds 16384 UTF-8 bytes".into());
                }
                let submit = optional_bool(request, "submit", false)?;
                let bytes = paste_bytes(text, session.modes()?, session.normalize_tabs, submit);
                session.write(&bytes)
            }
            "key" => {
                let bytes = key_bytes(required_str(request, "key")?, session.modes()?)?;
                session.write(&bytes)
            }
            "close" => {
                session.pty.kill().map_err(|error| error.to_string())?;
                self.sessions.remove(session_id);
                Ok(json!({"close_requested":true}))
            }
            _ => Err("unknown op; use open, inspect, send, key, close, or shutdown".into()),
        }
    }

    fn close_all(&mut self) -> Value {
        let count = self.sessions.len();
        // Drop owns cleanup, including stdin EOF, stdout failure and shutdown.
        self.sessions.clear();
        json!({"close_requested":count})
    }
}

fn required_str<'a>(request: &'a Value, name: &str) -> Result<&'a str, String> {
    request
        .get(name)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("{name} must be a string"))
}

fn optional_bool(request: &Value, name: &str, default: bool) -> Result<bool, String> {
    request.get(name).map_or(Ok(default), |value| {
        value
            .as_bool()
            .ok_or_else(|| format!("{name} must be a boolean"))
    })
}

fn validate_session_id(id: &str) -> Result<(), String> {
    if id.is_empty()
        || id.len() > MAX_SESSION_ID_BYTES
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
    {
        return Err(
            "session must be 1-64 ASCII letters, digits, hyphens, underscores or dots".into(),
        );
    }
    Ok(())
}

fn checked_dimension(request: &Value, key: &str, default: u16, max: u16) -> Result<u16, String> {
    request.get(key).map_or(Ok(default), |value| {
        value
            .as_u64()
            .and_then(|number| u16::try_from(number).ok())
            .filter(|number| (1..=max).contains(number))
            .ok_or_else(|| format!("{key} must be an integer in 1..={max}"))
    })
}

fn open_config(request: &Value) -> Result<(SpawnConfig, ScreenSize, bool), String> {
    let program = required_str(request, "program")?;
    let cwd = required_str(request, "cwd")?;
    if !Path::new(program).is_absolute() || !Path::new(program).is_file() {
        return Err("program must be an absolute path to an existing executable file".into());
    }
    if !Path::new(cwd).is_absolute() || !Path::new(cwd).is_dir() {
        return Err("cwd must be an absolute path to an existing directory".into());
    }
    let args = request.get("args").map_or_else(
        || Ok(Vec::new()),
        |value| {
            value
                .as_array()
                .ok_or_else(|| "args must be an array of strings".to_owned())?
                .iter()
                .map(|value| {
                    value
                        .as_str()
                        .filter(|arg| !arg.contains('\0'))
                        .map(str::to_owned)
                        .ok_or_else(|| "args must contain strings without NUL".into())
                })
                .collect::<Result<Vec<_>, String>>()
        },
    )?;
    let mut env = HashMap::new();
    if let Some(values) = request.get("env") {
        let values = values
            .as_object()
            .ok_or_else(|| "env must be an object of string values".to_owned())?;
        for (key, value) in values {
            let value = value
                .as_str()
                .ok_or_else(|| "env must contain only string values".to_owned())?;
            if key.is_empty() || key.contains(['=', '\0']) || value.contains('\0') {
                return Err("invalid environment key or value".into());
            }
            env.insert(key.clone(), value.into());
        }
    }
    Ok((
        SpawnConfig {
            program: program.into(),
            args,
            cwd: Some(cwd.into()),
            env,
        },
        ScreenSize {
            cols: checked_dimension(request, "cols", 120, 240)?,
            rows: checked_dimension(request, "rows", 40, 100)?,
        },
        optional_bool(request, "normalize_tabs", true)?,
    ))
}

/// Bounded JSONL framing. A too-long line is drained without buffering it, so
/// the next request remains readable without arbitrary memory growth.
fn read_line(reader: &mut impl BufRead, bytes: &mut Vec<u8>) -> io::Result<Option<bool>> {
    bytes.clear();
    let mut oversized = false;
    let mut observed = false;
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            return Ok(observed.then_some(oversized));
        }
        observed = true;
        let newline = available.iter().position(|byte| *byte == b'\n');
        let count = newline.map_or(available.len(), |index| index + 1);
        if bytes.len().saturating_add(count) > MAX_REQUEST_BYTES {
            oversized = true;
        }
        if !oversized {
            bytes.extend_from_slice(&available[..count]);
        }
        reader.consume(count);
        if newline.is_some() {
            return Ok(Some(oversized));
        }
    }
}

fn response(probe: &mut Probe, bytes: &[u8]) -> (Value, bool) {
    let request: Value = match serde_json::from_slice(bytes) {
        Ok(value) => value,
        Err(error) => {
            return (
                json!({"id":null,"ok":false,"error":error.to_string()}),
                false,
            );
        }
    };
    let id = request.get("id").cloned().unwrap_or(Value::Null);
    let shutdown = request.get("op").and_then(Value::as_str) == Some("shutdown");
    match probe.request(&request) {
        Ok(result) => (json!({"id":id,"ok":true,"result":result}), shutdown),
        Err(error) => (json!({"id":id,"ok":false,"error":error}), false),
    }
}

#[must_use]
pub fn run() -> i32 {
    eprintln!("[manager-probe] isolated native PTY probe; no GUI or existing sessions");
    let mut probe = Probe::default();
    let stdin = io::stdin();
    let mut reader = stdin.lock();
    let stdout = io::stdout();
    let mut writer = stdout.lock();
    let mut bytes = Vec::new();
    let mut exit_code = 0;
    loop {
        let (reply, shutdown) = match read_line(&mut reader, &mut bytes) {
            Ok(None) => break,
            Ok(Some(true)) => (
                json!({"id":null,"ok":false,"error":"request exceeds 65536 bytes"}),
                false,
            ),
            Ok(Some(false)) if bytes.iter().all(u8::is_ascii_whitespace) => continue,
            Ok(Some(false)) => response(&mut probe, &bytes),
            Err(error) => {
                eprintln!("[manager-probe] stdin failed: {error}");
                exit_code = 1;
                break;
            }
        };
        if writeln!(writer, "{reply}")
            .and_then(|()| writer.flush())
            .is_err()
        {
            exit_code = 1;
            break;
        }
        if shutdown {
            break;
        }
    }
    probe.close_all();
    exit_code
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn oversized_line_is_bounded_and_next_request_survives() -> Result<(), io::Error> {
        let mut input = vec![b'x'; MAX_REQUEST_BYTES + 10];
        input.extend_from_slice(b"\n{\"id\":2,\"op\":\"shutdown\"}\n");
        let mut reader = Cursor::new(input);
        let mut line = Vec::new();
        assert_eq!(read_line(&mut reader, &mut line)?, Some(true));
        assert!(line.len() <= MAX_REQUEST_BYTES);
        assert_eq!(read_line(&mut reader, &mut line)?, Some(false));
        let (reply, shutdown) = response(&mut Probe::default(), &line);
        assert_eq!(reply["id"], 2);
        assert_eq!(reply["ok"], true);
        assert!(shutdown);
        Ok(())
    }

    #[test]
    fn partial_final_line_and_malformed_json_return_errors_without_spawning()
    -> Result<(), io::Error> {
        let mut reader = Cursor::new(b"{broken".as_slice());
        let mut line = Vec::new();
        assert_eq!(read_line(&mut reader, &mut line)?, Some(false));
        assert_eq!(response(&mut Probe::default(), &line).0["ok"], false);
        assert_eq!(read_line(&mut reader, &mut line)?, None);
        Ok(())
    }

    #[test]
    fn existing_external_sessions_cannot_be_addressed() {
        let mut probe = Probe::default();
        let (reply, shutdown) = response(
            &mut probe,
            br#"{"id":"check","op":"inspect","session":"external"}"#,
        );
        assert_eq!(reply["id"], "check");
        assert_eq!(reply["ok"], false);
        assert!(!shutdown);
        assert!(probe.sessions.is_empty());
    }

    #[test]
    fn startup_requires_explicit_absolute_program_and_cwd() {
        assert!(open_config(&json!({"program":"claude","cwd":"."})).is_err());
        assert!(validate_session_id("../existing/session").is_err());
        assert!(checked_dimension(&json!({"rows":10000}), "rows", 40, 100).is_err());
        assert!(optional_bool(&json!({"submit":"yes"}), "submit", false).is_err());
    }

    #[test]
    fn paste_matches_production_transport_and_literal_submit() {
        let mut modes = ModeState {
            bracketed_paste: true,
            ..ModeState::default()
        };
        assert_eq!(
            paste_bytes("hello", modes, true, true),
            b"\x1b[200~hello\x1b[201~\r"
        );
        modes.win32_input_mode = true;
        let mut expected = crate::terminal_handler::terminal_text_bytes("你好", true);
        expected.push(b'\r');
        assert_eq!(paste_bytes("你好", modes, true, true), expected);
    }

    #[test]
    fn keys_follow_application_cursor_and_win32_escape_modes() -> Result<(), String> {
        let mut modes = ModeState::default();
        assert_eq!(key_bytes("up", modes)?, b"\x1b[A");
        modes.cursor_keys_application = true;
        assert_eq!(key_bytes("up", modes)?, b"\x1bOA");
        assert_eq!(key_bytes("down", modes)?, b"\x1bOB");
        modes.win32_input_mode = true;
        assert_eq!(
            key_bytes("escape", modes)?,
            crate::terminal_handler::win32_input_escape_bytes(Modifiers::empty())
        );
        assert_eq!(key_bytes("ctrl_c", modes)?, b"\x03");
        assert_eq!(key_bytes("enter", modes)?, b"\r");
        assert!(key_bytes("unrecognized", modes).is_err());
        Ok(())
    }

    #[test]
    fn real_vt_parser_answers_dsr_and_reports_clean_screen() -> Result<(), String> {
        let replies = Arc::new(Mutex::new(Vec::new()));
        let target = Arc::clone(&replies);
        let mut screen = ScreenBuffer::new(ScreenSize { cols: 40, rows: 3 });
        screen.set_reply_writer(move |reply| {
            if let Ok(mut bytes) = target.lock() {
                bytes.extend_from_slice(reply.as_bytes());
            }
        });
        let mut parser = VtParser::new(screen);
        parser.feed(b"\x1b]0;probe title\x07hello\x1b[6n\x1b[?2004h\x1b[?9001h");
        let reply = replies.lock().map_err(|_| "reply lock poisoned")?;
        assert_eq!(*reply, b"\x1b[1;6R");
        assert_eq!(parser.sink().title(), "probe title");
        assert_eq!(screen_text(parser.sink()).0, "hello\n\n");
        assert!(parser.sink().modes().bracketed_paste);
        assert!(parser.sink().modes().win32_input_mode);
        Ok(())
    }
}
