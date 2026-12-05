//! Control endpoint for Claude Code UI tests (ADR-0268).
//!
//! Served only in the UI test scope (`--isolated-gui-root <dir> --ui-test`):
//! JSON lines over loopback TCP, every request carrying the token the
//! launcher wrote to stdin. Requests reach the iced update loop as
//! `Message::UiTest` and are answered from there (`ui_test_app`), so a
//! command sees exactly the state the UI shows.

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use futures_util::{SinkExt, Stream};
use muxdock_core::MutexExt as _;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::oneshot;

/// Version of the request/response protocol; `hello` reports it.
pub const PROTOCOL: u32 = 1;
/// The launcher's token is random; shorter ones are refused.
pub const MIN_TOKEN_LEN: usize = 32;
/// The file in the isolated root that names the endpoint's port.
pub const ENDPOINT_FILE: &str = "ui-test-endpoint.json";
const MAX_LINE: usize = 1024 * 1024;
const MAX_TOKEN_LINE: u64 = 4096;

struct Scope {
    token: String,
    root: PathBuf,
}

static SCOPE: OnceLock<Scope> = OnceLock::new();

/// Reads the token from the first line of `input` (the launcher's stdin pipe;
/// an environment variable would be inherited by every terminal).
///
/// # Errors
/// The line cannot be read, or the token is too short or not printable ASCII.
pub fn read_token(input: impl BufRead) -> Result<String, String> {
    let mut line = String::new();
    input
        .take(MAX_TOKEN_LINE)
        .read_line(&mut line)
        .map_err(|error| format!("cannot read the UI test token from stdin: {error}"))?;
    let token = line.trim();
    if token.len() < MIN_TOKEN_LEN || !token.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err(format!(
            "--ui-test needs a token of at least {MIN_TOKEN_LEN} printable ASCII characters on stdin"
        ));
    }
    Ok(token.to_owned())
}

/// Turns on the UI test scope for this process.
pub fn enable(token: String, root: PathBuf) {
    if SCOPE.set(Scope { token, root }).is_ok() {
        crate::app_isolation_policy::enable_ui_test();
    }
}

pub fn enabled() -> bool {
    SCOPE.get().is_some()
}

/// Where a request's answer goes. Cloneable so it can ride an iced
/// `Message`; the first answer wins.
#[derive(Clone)]
pub struct Reply(Arc<Mutex<Option<oneshot::Sender<Result<Value, String>>>>>);

impl Reply {
    fn new(sender: oneshot::Sender<Result<Value, String>>) -> Self {
        Self(Arc::new(Mutex::new(Some(sender))))
    }

    pub fn send(&self, result: Result<Value, String>) {
        let sender = self.0.lock_or_recover().take();
        if let Some(sender) = sender {
            let _ = sender.send(result);
        }
    }

    #[cfg(test)]
    pub fn for_test() -> (Self, oneshot::Receiver<Result<Value, String>>) {
        let (sender, receiver) = oneshot::channel();
        (Self::new(sender), receiver)
    }
}

impl std::fmt::Debug for Reply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Reply")
    }
}

/// One command for the app.
#[derive(Clone, Debug)]
pub struct Request {
    pub cmd: String,
    pub params: Value,
    pub reply: Reply,
}

impl Request {
    fn param(&self, name: &str) -> Option<&Value> {
        self.params.get(name).filter(|value| !value.is_null())
    }

    pub fn str(&self, name: &str) -> Result<&str, String> {
        self.opt_str(name)
            .ok_or_else(|| format!("missing string parameter `{name}`"))
    }

    pub fn opt_str(&self, name: &str) -> Option<&str> {
        self.param(name).and_then(Value::as_str)
    }

    pub fn usize(&self, name: &str) -> Result<usize, String> {
        self.param(name)
            .and_then(Value::as_u64)
            .and_then(|value| usize::try_from(value).ok())
            .ok_or_else(|| format!("missing non-negative integer parameter `{name}`"))
    }

    pub fn i32(&self, name: &str) -> Result<i32, String> {
        self.param(name)
            .and_then(Value::as_i64)
            .and_then(|value| i32::try_from(value).ok())
            .ok_or_else(|| format!("missing integer parameter `{name}`"))
    }

    pub fn u16(&self, name: &str) -> Result<u16, String> {
        self.param(name)
            .and_then(Value::as_u64)
            .and_then(|value| u16::try_from(value).ok())
            .ok_or_else(|| format!("missing parameter `{name}` (0 to 65535)"))
    }

    pub fn opt_u32(&self, name: &str) -> Option<u32> {
        self.param(name)
            .and_then(Value::as_u64)
            .and_then(|value| u32::try_from(value).ok())
    }

    pub fn flag(&self, name: &str) -> bool {
        self.param(name).and_then(Value::as_bool).unwrap_or(false)
    }
}

/// A parsed request line: id, command and parameters.
#[derive(Debug, PartialEq)]
struct Line {
    id: Value,
    cmd: String,
    params: Value,
}

/// Why a line was refused, and whether the connection ends.
#[derive(Debug, PartialEq)]
struct Refusal {
    id: Value,
    error: String,
    close: bool,
}

fn parse_line(line: &str, token: &str) -> Result<Line, Refusal> {
    let refuse = |id: Value, error: &str, close: bool| Refusal {
        id,
        error: error.to_owned(),
        close,
    };
    let Ok(Value::Object(mut object)) = serde_json::from_str::<Value>(line) else {
        return Err(refuse(
            Value::Null,
            "a request is one JSON object per line",
            false,
        ));
    };
    let id = object.remove("id").unwrap_or(Value::Null);
    if object.remove("token").as_ref().and_then(Value::as_str) != Some(token) {
        return Err(refuse(id, "wrong token", true));
    }
    let Some(Value::String(cmd)) = object.remove("cmd") else {
        return Err(refuse(id, "missing `cmd`", false));
    };
    Ok(Line {
        id,
        cmd,
        params: Value::Object(object),
    })
}

fn response(id: &Value, result: Result<Value, String>) -> Value {
    match result {
        Ok(result) => json!({ "id": id, "ok": true, "result": result }),
        Err(error) => json!({ "id": id, "ok": false, "error": error }),
    }
}

fn write_endpoint_file(root: &Path, port: u16) -> std::io::Result<()> {
    let body = json!({ "protocol": PROTOCOL, "port": port, "pid": std::process::id() });
    let path = root.join(ENDPOINT_FILE);
    let partial = root.join(format!("{ENDPOINT_FILE}.part"));
    std::fs::write(&partial, body.to_string())?;
    std::fs::rename(partial, path)
}

/// The subscription stream: binds the endpoint, writes the endpoint file and
/// yields each request of every connection.
pub fn stream() -> impl Stream<Item = Request> {
    iced::stream::channel(16, async move |output| {
        let Some(scope) = SCOPE.get() else {
            return;
        };
        let listener = match tokio::net::TcpListener::bind(("127.0.0.1", 0)).await {
            Ok(listener) => listener,
            Err(error) => {
                eprintln!("[ui-test] cannot listen: {error}");
                return;
            }
        };
        let port = match listener.local_addr() {
            Ok(address) => address.port(),
            Err(error) => {
                eprintln!("[ui-test] no local address: {error}");
                return;
            }
        };
        if let Err(error) = write_endpoint_file(&scope.root, port) {
            eprintln!("[ui-test] cannot write {ENDPOINT_FILE}: {error}");
            return;
        }
        eprintln!("[ui-test] listening on 127.0.0.1:{port}");
        loop {
            match listener.accept().await {
                Ok((socket, _)) => {
                    tokio::spawn(serve(socket, output.clone(), &scope.token));
                }
                Err(error) => {
                    eprintln!("[ui-test] accept: {error}");
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                }
            }
        }
    })
}

async fn serve(
    socket: tokio::net::TcpStream,
    mut output: iced::futures::channel::mpsc::Sender<Request>,
    token: &'static str,
) {
    let (read, mut write) = socket.into_split();
    let mut reader = BufReader::new(read);
    let mut line = String::new();
    loop {
        line.clear();
        let limit = u64::try_from(MAX_LINE).unwrap_or(u64::MAX) + 1;
        match (&mut reader).take(limit).read_line(&mut line).await {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        let (reply, close) = if line.len() > MAX_LINE {
            (
                response(&Value::Null, Err("request too large".to_owned())),
                true,
            )
        } else {
            match parse_line(line.trim_end(), token) {
                Err(refusal) => (response(&refusal.id, Err(refusal.error)), refusal.close),
                Ok(Line { id, cmd, params }) => {
                    let (sender, receiver) = oneshot::channel();
                    let request = Request {
                        cmd,
                        params,
                        reply: Reply::new(sender),
                    };
                    if output.send(request).await.is_err() {
                        return;
                    }
                    let result = receiver
                        .await
                        .unwrap_or_else(|_| Err("the app dropped the request".to_owned()));
                    (response(&id, result), false)
                }
            }
        };
        let mut text = reply.to_string();
        text.push('\n');
        if write.write_all(text.as_bytes()).await.is_err() || close {
            return;
        }
    }
}

/// A window screenshot reduced by a whole factor to at most `max_width`
/// pixels wide, as PNG.
pub struct EncodedScreenshot {
    pub png: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// Window pixels per screenshot pixel.
    pub factor: u32,
}

/// # Errors
/// The pixel buffer does not match the size, or PNG encoding failed.
pub fn encode_screenshot(
    rgba: &[u8],
    width: u32,
    height: u32,
    max_width: u32,
) -> Result<EncodedScreenshot, String> {
    use image::ImageEncoder as _;
    let (w, h) = (width as usize, height as usize);
    if rgba.len() != w * h * 4 || w == 0 || h == 0 {
        return Err(format!(
            "screenshot buffer has {} bytes for {width}x{height}",
            rgba.len()
        ));
    }
    let factor = width.div_ceil(max_width.max(1)).max(1);
    let f = factor as usize;
    let (out_w, out_h) = ((w / f).max(1), (h / f).max(1));
    let pixels = if f == 1 {
        rgba.to_vec()
    } else {
        let mut out = vec![0u8; out_w * out_h * 4];
        let area = u32::try_from(f * f).unwrap_or(u32::MAX);
        for y in 0..out_h {
            for x in 0..out_w {
                let mut sum = [0u32; 4];
                for dy in 0..f {
                    let row = (y * f + dy) * w;
                    for dx in 0..f {
                        let at = (row + x * f + dx) * 4;
                        for (channel, total) in sum.iter_mut().enumerate() {
                            *total += u32::from(rgba[at + channel]);
                        }
                    }
                }
                let at = (y * out_w + x) * 4;
                for (channel, total) in sum.iter().enumerate() {
                    out[at + channel] = u8::try_from(total / area).unwrap_or(u8::MAX);
                }
            }
        }
        out
    };
    let (out_w, out_h) = (
        u32::try_from(out_w).map_err(|error| error.to_string())?,
        u32::try_from(out_h).map_err(|error| error.to_string())?,
    );
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new_with_quality(
        &mut png,
        image::codecs::png::CompressionType::Fast,
        image::codecs::png::FilterType::Sub,
    )
    .write_image(&pixels, out_w, out_h, image::ExtendedColorType::Rgba8)
    .map_err(|error| error.to_string())?;
    Ok(EncodedScreenshot {
        png,
        width: out_w,
        height: out_h,
        factor,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "0123456789abcdef0123456789abcdef";

    #[test]
    fn token_comes_from_the_first_line_and_must_be_long_and_printable() {
        assert_eq!(
            read_token(format!("{TOKEN}\r\nrest").as_bytes()),
            Ok(TOKEN.to_owned())
        );
        for bad in ["", "short\n", "0123456789abcdef 0123456789abcdef\n"] {
            assert!(read_token(bad.as_bytes()).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn request_lines_need_the_token_and_a_command() {
        let line = format!(r#"{{"token":"{TOKEN}","id":7,"cmd":"screen","session":2}}"#);
        assert_eq!(
            parse_line(&line, TOKEN),
            Ok(Line {
                id: json!(7),
                cmd: "screen".to_owned(),
                params: json!({ "session": 2 }),
            })
        );
        let wrong = parse_line(r#"{"token":"nope","id":1,"cmd":"state"}"#, TOKEN);
        assert_eq!(
            wrong,
            Err(Refusal {
                id: json!(1),
                error: "wrong token".to_owned(),
                close: true,
            })
        );
        let no_token = parse_line(r#"{"id":1,"cmd":"state"}"#, TOKEN);
        assert!(no_token.is_err_and(|refusal| refusal.close));
        let no_cmd = parse_line(&format!(r#"{{"token":"{TOKEN}","id":2}}"#), TOKEN);
        assert!(no_cmd.is_err_and(|refusal| !refusal.close && refusal.id == json!(2)));
        assert!(parse_line("[1,2]", TOKEN).is_err_and(|refusal| !refusal.close));
    }

    #[test]
    fn request_parameters_are_typed() {
        let (reply, _receiver) = Reply::for_test();
        let request = Request {
            cmd: "click".to_owned(),
            params: json!({ "x": -3, "session": 4, "enter": true, "text": "hi", "none": null }),
            reply,
        };
        assert_eq!(request.i32("x"), Ok(-3));
        assert_eq!(request.usize("session"), Ok(4));
        assert!(request.usize("x").is_err());
        assert!(request.flag("enter"));
        assert!(!request.flag("missing"));
        assert_eq!(request.str("text"), Ok("hi"));
        assert!(request.str("none").is_err());
        assert_eq!(request.opt_u32("missing"), None);
    }

    #[test]
    fn the_first_reply_wins() {
        let (reply, mut receiver) = Reply::for_test();
        reply.send(Ok(json!(1)));
        reply.send(Ok(json!(2)));
        assert_eq!(receiver.try_recv(), Ok(Ok(json!(1))));
    }

    #[test]
    fn screenshots_shrink_by_a_whole_factor_with_a_box_filter() -> Result<(), String> {
        // 4x2 pixels: left half black, right half white.
        let mut rgba = Vec::new();
        for _ in 0..2 {
            for x in 0..4 {
                let value = if x < 2 { 0 } else { 255 };
                rgba.extend([value, value, value, 255]);
            }
        }
        let full = encode_screenshot(&rgba, 4, 2, 4)?;
        assert_eq!((full.width, full.height, full.factor), (4, 2, 1));
        let half = encode_screenshot(&rgba, 4, 2, 2)?;
        assert_eq!((half.width, half.height, half.factor), (2, 1, 2));
        let decoded = image::load_from_memory(&half.png)
            .map_err(|error| error.to_string())?
            .to_rgba8();
        assert_eq!(decoded.get_pixel(0, 0).0, [0, 0, 0, 255]);
        assert_eq!(decoded.get_pixel(1, 0).0, [255, 255, 255, 255]);
        assert_eq!(encode_screenshot(&rgba, 4, 2, 3)?.factor, 2);
        assert!(encode_screenshot(&rgba, 5, 2, 4).is_err());
        Ok(())
    }
}
