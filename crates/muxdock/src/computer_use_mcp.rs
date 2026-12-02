//! muxdock's own stdio MCP server: `muxdock --computer-use-mcp`.
//!
//! Exposes [`muxdock_platform::computer_use`] as MCP tools so a test-agent
//! session can drive the real desktop (screenshot via vision, click/type via
//! synthetic input). Transport is newline-delimited JSON-RPC 2.0 over
//! stdin/stdout — the same shape muxdock's other protocols use.
//!
//! STDOUT DISCIPLINE (load-bearing): stdout carries ONLY JSON-RPC. Every log
//! goes to stderr — a single stray stdout byte silently breaks the MCP client.
//! This runs as a headless process (no GUI/wgpu); see the entry branch in
//! `main`. Design: `docs/superpowers/specs/2026-06-20-native-computer-use-design.md`.

use std::io::{BufRead, Write};

use base64::Engine;
use serde_json::{Value, json};

use muxdock_platform::computer_use as cu;

/// MCP protocol revision this server speaks (echoes the client's when given).
const DEFAULT_PROTOCOL: &str = "2025-06-18";
pub const SERVER_NAME: &str = "muxdock-computer-use";
/// CLI flag that selects the headless computer-use MCP server mode.
pub const MCP_ARG: &str = "--computer-use-mcp";

/// Run the stdio MCP server until stdin closes. Returns a process exit code.
#[must_use]
pub fn run() -> i32 {
    eprintln!("[cu-mcp] muxdock computer-use MCP server starting (stdio)");
    // Per-monitor DPI awareness so synthetic input maps to the same physical
    // pixels `screenshot`/`screen_size` report. Without this the headless
    // process is DPI-unaware (winit never runs here) and clicks miss on scaled
    // displays. Must precede any input/metrics call.
    cu::ensure_dpi_aware();
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    for line in stdin.lock().lines() {
        let line = match line {
            Ok(l) => l,
            Err(e) => {
                eprintln!("[cu-mcp] stdin read error: {e}");
                break;
            }
        };
        if line.trim().is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("[cu-mcp] ignoring non-JSON line: {e}");
                continue;
            }
        };
        if let Some(resp) = handle(&req) {
            // Compact (no embedded newlines) + a single trailing newline.
            if writeln!(stdout, "{resp}").is_err() {
                break;
            }
            let _ = stdout.flush();
        }
    }
    eprintln!("[cu-mcp] stdin closed; exiting");
    0
}

/// Dispatch one JSON-RPC message. `None` for notifications (no reply).
fn handle(req: &Value) -> Option<Value> {
    let method = req
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let id = req.get("id").cloned();
    match method {
        "initialize" => Some(ok(id, initialize_result(req))),
        "tools/list" => Some(ok(id, json!({ "tools": tool_specs() }))),
        "tools/call" => Some(tools_call(id, req)),
        "ping" => Some(ok(id, json!({}))),
        // Notifications (no id) need no response.
        _ if id.is_none() => None,
        _ => Some(err(id, -32601, &format!("method not found: {method}"))),
    }
}

fn ok(id: Option<Value>, result: Value) -> Value {
    let mut o = serde_json::Map::new();
    o.insert("jsonrpc".into(), json!("2.0"));
    o.insert("id".into(), id.unwrap_or(Value::Null));
    o.insert("result".into(), result);
    Value::Object(o)
}

fn err(id: Option<Value>, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id.unwrap_or(Value::Null), "error": { "code": code, "message": message } })
}

fn initialize_result(req: &Value) -> Value {
    // Echo the client's protocol version when present (most compatible).
    let proto = req
        .get("params")
        .and_then(|p| p.get("protocolVersion"))
        .and_then(Value::as_str)
        .unwrap_or(DEFAULT_PROTOCOL);
    json!({
        "protocolVersion": proto,
        "capabilities": { "tools": {} },
        "serverInfo": { "name": SERVER_NAME, "version": env!("CARGO_PKG_VERSION") },
    })
}

/// JSON-Schema tool definitions advertised to the agent.
fn tool_specs() -> Value {
    let obj = |props: Value, required: Value| json!({ "type": "object", "properties": props, "required": required });
    json!([
        {
            "name": "screenshot",
            "description": "Capture the real desktop as a PNG image. Omit window_id for the whole primary monitor, or pass a window_id from list_windows for one window. Coordinates elsewhere are physical pixels matching this image.",
            "inputSchema": obj(json!({
                "window_id": { "type": "integer", "description": "Optional window id from list_windows" }
            }), json!([])),
        },
        {
            "name": "screen_size",
            "description": "Primary monitor size in physical pixels (width, height).",
            "inputSchema": obj(json!({}), json!([])),
        },
        {
            "name": "list_windows",
            "description": "List visible top-level windows with id, title, app, and physical-pixel rect.",
            "inputSchema": obj(json!({}), json!([])),
        },
        {
            "name": "foreground_window",
            "description": "Bring a window (by list_windows id) to the foreground. REQUIRED before clicking/typing into a GPU/canvas app like muxdock, which ignores background input.",
            "inputSchema": obj(json!({ "id": { "type": "integer" } }), json!(["id"])),
        },
        {
            "name": "move_mouse",
            "description": "Move the cursor to absolute physical pixels (x, y).",
            "inputSchema": obj(json!({ "x": {"type":"integer"}, "y": {"type":"integer"} }), json!(["x","y"])),
        },
        {
            "name": "click",
            "description": "Move to (x, y) then click. button: left|right|middle (default left). count: clicks (default 1, use 2 for double-click).",
            "inputSchema": obj(json!({
                "x": {"type":"integer"}, "y": {"type":"integer"},
                "button": {"type":"string","enum":["left","right","middle"]},
                "count": {"type":"integer","minimum":1}
            }), json!(["x","y"])),
        },
        {
            "name": "scroll",
            "description": "Vertical scroll by dy notches; positive scrolls down.",
            "inputSchema": obj(json!({ "dy": {"type":"integer"} }), json!(["dy"])),
        },
        {
            "name": "type_text",
            "description": "Type unicode text into the focused control.",
            "inputSchema": obj(json!({ "text": {"type":"string"} }), json!(["text"])),
        },
        {
            "name": "key",
            "description": "Press a key chord, e.g. 'ctrl+shift+t', 'enter', 'esc', 'ctrl+a'.",
            "inputSchema": obj(json!({ "chord": {"type":"string"} }), json!(["chord"])),
        },
        {
            "name": "wait",
            "description": "Sleep for ms milliseconds (let the UI settle).",
            "inputSchema": obj(json!({ "ms": {"type":"integer","minimum":0} }), json!(["ms"])),
        },
    ])
}

fn tools_call(id: Option<Value>, req: &Value) -> Value {
    let params = req.get("params").cloned().unwrap_or(Value::Null);
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    match dispatch(name, &args) {
        Ok(content) => ok(id, json!({ "content": content, "isError": false })),
        Err(e) => ok(
            id,
            json!({ "content": [text_content(&format!("error: {e}"))], "isError": true }),
        ),
    }
}

fn text_content(s: &str) -> Value {
    json!({ "type": "text", "text": s })
}

fn arg_i32(args: &Value, key: &str) -> Result<i32, String> {
    let v = args
        .get(key)
        .and_then(Value::as_i64)
        .ok_or_else(|| format!("missing integer arg '{key}'"))?;
    i32::try_from(v).map_err(|_| format!("arg '{key}' out of i32 range"))
}

/// Run one tool, returning MCP content blocks.
fn dispatch(name: &str, args: &Value) -> Result<Value, String> {
    match name {
        "screenshot" => {
            let png = match args.get("window_id").and_then(Value::as_u64) {
                Some(id) => {
                    let id = u32::try_from(id).map_err(|_| "window_id out of range".to_string())?;
                    cu::screenshot_window(id)?
                }
                None => cu::screenshot_primary()?,
            };
            let data = base64::engine::general_purpose::STANDARD.encode(&png);
            Ok(json!([
                { "type": "image", "data": data, "mimeType": "image/png" }
            ]))
        }
        "screen_size" => {
            let (w, h) = cu::screen_size()?;
            Ok(json!([text_content(&format!("{w}x{h}"))]))
        }
        "list_windows" => {
            let windows = cu::list_windows()?;
            let listing = serde_json::to_string(&windows).map_err(|e| e.to_string())?;
            Ok(json!([text_content(&listing)]))
        }
        "foreground_window" => {
            let id = args
                .get("id")
                .and_then(Value::as_u64)
                .ok_or("missing integer arg 'id'")?;
            let id = u32::try_from(id).map_err(|_| "id out of range".to_string())?;
            cu::foreground_window(id)?;
            Ok(json!([text_content("ok")]))
        }
        "move_mouse" => {
            cu::move_mouse(arg_i32(args, "x")?, arg_i32(args, "y")?)?;
            Ok(json!([text_content("ok")]))
        }
        "click" => {
            let button = args.get("button").and_then(Value::as_str).unwrap_or("left");
            let count =
                u32::try_from(args.get("count").and_then(Value::as_u64).unwrap_or(1)).unwrap_or(1);
            cu::click(arg_i32(args, "x")?, arg_i32(args, "y")?, button, count)?;
            Ok(json!([text_content("ok")]))
        }
        "scroll" => {
            cu::scroll(arg_i32(args, "dy")?)?;
            Ok(json!([text_content("ok")]))
        }
        "type_text" => {
            let text = args
                .get("text")
                .and_then(Value::as_str)
                .ok_or("missing string arg 'text'")?;
            cu::type_text(text)?;
            Ok(json!([text_content("ok")]))
        }
        "key" => {
            let chord = args
                .get("chord")
                .and_then(Value::as_str)
                .ok_or("missing string arg 'chord'")?;
            cu::key(chord)?;
            Ok(json!([text_content("ok")]))
        }
        "wait" => {
            let ms = args.get("ms").and_then(Value::as_u64).unwrap_or(0);
            std::thread::sleep(std::time::Duration::from_millis(ms));
            Ok(json!([text_content("ok")]))
        }
        other => Err(format!("unknown tool: {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initialize_echoes_client_protocol() {
        let req = json!({"jsonrpc":"2.0","id":1,"method":"initialize",
            "params":{"protocolVersion":"2025-03-26"}});
        let resp = handle(&req).expect("response");
        assert_eq!(resp["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(resp["result"]["serverInfo"]["name"], SERVER_NAME);
        assert_eq!(resp["id"], 1);
    }

    #[test]
    fn initialize_defaults_protocol_when_absent() {
        let req = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}});
        let resp = handle(&req).expect("response");
        assert_eq!(resp["result"]["protocolVersion"], DEFAULT_PROTOCOL);
    }

    #[test]
    fn initialized_notification_has_no_response() {
        let req = json!({"jsonrpc":"2.0","method":"notifications/initialized"});
        assert!(handle(&req).is_none());
    }

    #[test]
    fn tools_list_advertises_screenshot_and_click() {
        let req = json!({"jsonrpc":"2.0","id":2,"method":"tools/list"});
        let resp = handle(&req).expect("response");
        let tools = resp["result"]["tools"].as_array().expect("array");
        let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
        assert!(names.contains(&"screenshot"));
        assert!(names.contains(&"click"));
        assert!(names.contains(&"foreground_window"));
    }

    #[test]
    fn unknown_method_is_jsonrpc_error() {
        let req = json!({"jsonrpc":"2.0","id":9,"method":"bogus/thing"});
        let resp = handle(&req).expect("response");
        assert_eq!(resp["error"]["code"], -32601);
    }

    #[test]
    fn unknown_tool_call_returns_iserror_content() {
        let req = json!({"jsonrpc":"2.0","id":3,"method":"tools/call",
            "params":{"name":"nope","arguments":{}}});
        let resp = handle(&req).expect("response");
        assert_eq!(resp["result"]["isError"], true);
    }
}
