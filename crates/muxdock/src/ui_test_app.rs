//! The UI test commands (ADR-0268), run inside the iced update loop.
//!
//! [`crate::ui_test`] owns the endpoint; this module answers its requests
//! against the live app state. Sessions are addressed by the app's session
//! index, the same one the Agent Dock and Session Connect use.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Duration;

use iced::{Size, Task, keyboard, window};
use muxdock_core::MutexExt as _;
use muxdock_core::project_view::{AgentTool, ProjectTarget};
use muxdock_platform::ui_input;
use serde_json::{Value, json};

use crate::session::{DockTarget, view_sidx};
use crate::ui_test::{self, Reply, Request};
use crate::{Message, MuxDockApp, ShutdownAction};

/// How long modifiers stay held in the window thread's keyboard state after
/// a posted key, so winit sees them when it handles the key.
const MODIFIER_HOLD: Duration = Duration::from_millis(150);
/// Posted input is handled after the command returns; answering a little
/// later lets the next `state` or `screenshot` see its effect.
const INPUT_SETTLE: Duration = Duration::from_millis(120);
/// Default screenshot width limit, in screenshot pixels.
const SCREENSHOT_MAX_WIDTH: u32 = 1600;

/// What a command does once it has run.
enum Step {
    /// Answered now.
    Done(Value),
    /// Answered now; the app still has work to do.
    DoneThen(Value, Task<Message>),
    /// The task answers through `Message::UiTestReply`.
    Later(Task<Message>),
}

/// Input posted to the main window.
#[derive(Clone, Copy, Debug)]
enum WindowInput {
    Click {
        x: i32,
        y: i32,
        button: ui_input::MouseButton,
        count: u32,
    },
    Hover {
        x: i32,
        y: i32,
    },
    Scroll {
        x: i32,
        y: i32,
        lines: i32,
    },
    Key(ui_input::VirtualKey, ui_input::Modifiers),
}

fn modifiers_of(request: &Request) -> ui_input::Modifiers {
    ui_input::Modifiers {
        ctrl: request.flag("ctrl"),
        alt: request.flag("alt"),
        shift: request.flag("shift"),
    }
}

fn iced_modifiers(modifiers: ui_input::Modifiers) -> keyboard::Modifiers {
    let mut out = keyboard::Modifiers::empty();
    out.set(keyboard::Modifiers::CTRL, modifiers.ctrl);
    out.set(keyboard::Modifiers::ALT, modifiers.alt);
    out.set(keyboard::Modifiers::SHIFT, modifiers.shift);
    out
}

/// A key name as iced reports it, plus the text a real keypress carries.
fn iced_key(
    name: &str,
    modifiers: ui_input::Modifiers,
) -> Result<(keyboard::Key, Option<String>), String> {
    use keyboard::key::Named;
    let lower = name.trim().to_ascii_lowercase();
    let named = match lower.as_str() {
        "enter" | "return" => Some(Named::Enter),
        "escape" | "esc" => Some(Named::Escape),
        "tab" => Some(Named::Tab),
        "backspace" => Some(Named::Backspace),
        "delete" | "del" => Some(Named::Delete),
        "insert" => Some(Named::Insert),
        "space" => Some(Named::Space),
        "up" | "arrowup" => Some(Named::ArrowUp),
        "down" | "arrowdown" => Some(Named::ArrowDown),
        "left" | "arrowleft" => Some(Named::ArrowLeft),
        "right" | "arrowright" => Some(Named::ArrowRight),
        "home" => Some(Named::Home),
        "end" => Some(Named::End),
        "pageup" => Some(Named::PageUp),
        "pagedown" => Some(Named::PageDown),
        "f1" => Some(Named::F1),
        "f2" => Some(Named::F2),
        "f3" => Some(Named::F3),
        "f4" => Some(Named::F4),
        "f5" => Some(Named::F5),
        "f6" => Some(Named::F6),
        "f7" => Some(Named::F7),
        "f8" => Some(Named::F8),
        "f9" => Some(Named::F9),
        "f10" => Some(Named::F10),
        "f11" => Some(Named::F11),
        "f12" => Some(Named::F12),
        _ => None,
    };
    let plain = !modifiers.ctrl && !modifiers.alt;
    if let Some(named) = named {
        let text = (named == Named::Space && plain).then(|| " ".to_owned());
        return Ok((keyboard::Key::Named(named), text));
    }
    let mut chars = name.chars();
    match (chars.next(), chars.next()) {
        (Some(ch), None) if !ch.is_control() => {
            let key = ch.to_lowercase().collect::<String>();
            let text = plain.then(|| {
                if modifiers.shift {
                    ch.to_uppercase().collect()
                } else {
                    ch.to_string()
                }
            });
            Ok((keyboard::Key::Character(key.into()), text))
        }
        _ => Err(format!("unknown key `{name}`")),
    }
}

/// A screenshot answer: PNG as base64 plus the sizes a caller needs to map
/// its pixels back to window input coordinates.
fn screenshot_reply(rgba: &[u8], width: u32, height: u32, max_width: u32) -> Result<Value, String> {
    let encoded = ui_test::encode_screenshot(rgba, width, height, max_width)?;
    Ok(json!({
        "png_base64": base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            &encoded.png,
        ),
        "width": encoded.width,
        "height": encoded.height,
        "factor": encoded.factor,
        "window_width": width,
        "window_height": height,
    }))
}

/// Answers a window-input command once the app has had time to handle it.
fn settle(reply: Reply, result: Result<(), String>) -> Task<Message> {
    match result {
        Ok(()) => Task::perform(tokio::time::sleep(INPUT_SETTLE), move |()| {
            Message::UiTestReply(reply, Ok(json!({})))
        }),
        Err(error) => Task::done(Message::UiTestReply(reply, Err(error))),
    }
}

fn target_json(target: &DockTarget) -> Value {
    match target {
        DockTarget::Local => json!({ "kind": "local" }),
        DockTarget::Ssh {
            host_arg,
            port,
            project_path,
        } => json!({ "kind": "ssh", "host": host_arg, "port": port, "path": project_path }),
        DockTarget::Wsl { distro } => json!({ "kind": "wsl", "distro": distro }),
        DockTarget::Unsupported => json!({ "kind": "unsupported" }),
    }
}

/// The percent the card's context meter shows: Codex's own figure, else the
/// share of the window the latest turn used.
fn context_percent(entry: &muxdock_core::agent_dock::AgentDockEntry) -> Option<u8> {
    if let Some(percent) = entry.context_used_percent.filter(|percent| *percent <= 100) {
        return Some(percent);
    }
    let usage = entry.usage.filter(|usage| usage.limit_tokens > 0)?;
    let percent = usage
        .context_used_percent(entry.tool.context_baseline_tokens())
        .round()
        .clamp(0.0, 100.0);
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // 0..=100
    Some(percent as u8)
}

fn card_json(entry: &muxdock_core::agent_dock::AgentDockEntry) -> Value {
    let activity = entry.activity.as_ref();
    json!({
        "status": entry.status.label(),
        "cwd": entry.cwd,
        "host": entry.host.label,
        "model": entry.model,
        "effort": entry.effort,
        "context_percent": context_percent(entry),
        "context_tokens": entry.usage.map(|usage| json!({
            "used": usage.used_tokens,
            "limit": usage.limit_tokens,
        })),
        "git_branch": entry.git.as_ref().map(|git| git.branch.clone()),
        "git_dirty": entry.git.as_ref().map(|git| git.dirty),
        "summary": activity.and_then(|activity| activity.summary.clone()),
        "task": activity.and_then(|activity| activity.task.clone()),
        "action": activity.and_then(|activity| activity.action.clone()),
        "connections": entry.connections.as_ref().map(|line| json!({
            "peers": line.peers,
            "waiting": line.waiting,
            "paused": line.paused,
        })),
        "live_share": entry.live_share.as_ref().map(|status| format!("{status:?}")),
    })
}

impl MuxDockApp {
    pub(crate) fn handle_ui_test(&mut self, request: &Request) -> Task<Message> {
        match self.ui_test_command(request) {
            Ok(Step::Done(value)) => {
                request.reply.send(Ok(value));
                Task::none()
            }
            Ok(Step::DoneThen(value, task)) => {
                request.reply.send(Ok(value));
                task
            }
            Ok(Step::Later(task)) => task,
            Err(error) => {
                request.reply.send(Err(error));
                Task::none()
            }
        }
    }

    fn ui_test_command(&mut self, request: &Request) -> Result<Step, String> {
        match request.cmd.as_str() {
            "hello" => Ok(Step::Done(self.ui_test_hello())),
            "state" => Ok(Step::Done(self.ui_test_state())),
            "screen" => self
                .ui_test_screen(request.usize("session")?)
                .map(Step::Done),
            "open_session" => self.ui_test_open_session(request),
            "type" => self.ui_test_type(request),
            "key" => self.ui_test_key(request),
            "close" => self.ui_test_close(request.usize("session")?),
            "resize" => {
                let main = self.ui_test_main_window()?;
                let size = Size::new(
                    f32::from(request.u16("width")?),
                    f32::from(request.u16("height")?),
                );
                Ok(Step::DoneThen(json!({}), window::resize(main, size)))
            }
            "screenshot" => self.ui_test_screenshot(request),
            "click" => {
                let button = match request.opt_str("button").unwrap_or("left") {
                    "left" => ui_input::MouseButton::Left,
                    "right" => ui_input::MouseButton::Right,
                    "middle" => ui_input::MouseButton::Middle,
                    other => return Err(format!("unknown button `{other}`")),
                };
                let count = if request.flag("double") { 2 } else { 1 };
                self.ui_test_window_input(
                    request,
                    WindowInput::Click {
                        x: request.i32("x")?,
                        y: request.i32("y")?,
                        button,
                        count,
                    },
                )
            }
            "hover" => self.ui_test_window_input(
                request,
                WindowInput::Hover {
                    x: request.i32("x")?,
                    y: request.i32("y")?,
                },
            ),
            "scroll" => self.ui_test_window_input(
                request,
                WindowInput::Scroll {
                    x: request.i32("x")?,
                    y: request.i32("y")?,
                    lines: request.i32("lines")?,
                },
            ),
            "ui_text" => self.ui_test_window_text(request),
            "ui_key" => {
                let name = request.str("key")?;
                let key =
                    ui_input::virtual_key(name).ok_or_else(|| format!("unknown key `{name}`"))?;
                self.ui_test_window_input(request, WindowInput::Key(key, modifiers_of(request)))
            }
            "quit" => Ok(Step::DoneThen(
                json!({}),
                self.start_app_shutdown(ShutdownAction::Exit),
            )),
            other => Err(format!("unknown command `{other}`")),
        }
    }

    fn ui_test_main_window(&self) -> Result<window::Id, String> {
        self.main_window
            .filter(|id| self.windows.contains_key(id))
            .ok_or_else(|| "the main window is not open yet".to_owned())
    }

    fn ui_test_session(&self, idx: usize) -> Result<&crate::session::TerminalSession, String> {
        self.sessions
            .get(idx)
            .and_then(Option::as_ref)
            .ok_or_else(|| format!("no session {idx}"))
    }

    fn ui_test_live_sessions(&self) -> BTreeSet<usize> {
        self.sessions
            .iter()
            .enumerate()
            .filter_map(|(idx, slot)| slot.as_ref().map(|_| idx))
            .collect()
    }

    /// The window, pane and tab position showing session `idx`.
    fn ui_test_tab_of(
        &self,
        idx: usize,
    ) -> Option<(window::Id, muxdock_core::dock::NodeId, usize)> {
        self.windows.iter().find_map(|(&id, win)| {
            win.tree.leaves().into_iter().find_map(|leaf| {
                let (tabs, _) = win.tree.tabs_of(leaf)?;
                let position = tabs.iter().position(|view| view_sidx(view) == idx)?;
                Some((id, leaf, position))
            })
        })
    }

    fn ui_test_hello(&self) -> Value {
        json!({
            "protocol": ui_test::PROTOCOL,
            "version": env!("CARGO_PKG_VERSION"),
            "pid": std::process::id(),
            "ready": self.ui_test_main_window().is_ok(),
        })
    }

    fn ui_test_state(&self) -> Value {
        let entries = self.build_agent_dock_entries();
        let sessions: Vec<Value> = self
            .sessions
            .iter()
            .enumerate()
            .filter_map(|(idx, slot)| slot.as_ref().map(|session| (idx, session)))
            .map(|(idx, session)| {
                let entry = entries.iter().find(|entry| entry.session_idx == idx);
                let title = session.screen.lock_or_recover().title().to_owned();
                json!({
                    "session": idx,
                    "tool": session.tool.display_name(),
                    "name": self.session_connect_info(idx, session).name,
                    "title": title,
                    "target": target_json(&session.dock_target),
                    "exited": session.exited.load(std::sync::atomic::Ordering::Relaxed),
                    "held_exit": session.exit_state.is_some(),
                    "relay": session.is_relay(),
                    "status": entry.map(|entry| entry.status.label()),
                    "card": entry.map(card_json),
                })
            })
            .collect();
        let mut windows: Vec<(bool, Value)> = self
            .windows
            .iter()
            .map(|(&id, win)| {
                let tree = &win.tree;
                let panes: Vec<Value> = tree
                    .leaves()
                    .into_iter()
                    .filter_map(|leaf| {
                        let (tabs, active) = tree.tabs_of(leaf)?;
                        Some(json!({
                            "focused": tree.focused() == Some(leaf),
                            "active_tab": active,
                            "sessions": tabs.iter().map(view_sidx).collect::<Vec<_>>(),
                        }))
                    })
                    .collect();
                let main = Some(id) == self.main_window;
                (
                    main,
                    json!({
                        "main": main,
                        "focused": self.focused_window == Some(id),
                        "size": [win.window_size.width, win.window_size.height],
                        "scale": win.window_scale,
                        "side_panel": win.active_side_panel.map(|kind| format!("{kind:?}")),
                        "context_menu": win.context_menu.is_some(),
                        "panes": panes,
                    }),
                )
            })
            .collect();
        windows.sort_by_key(|(main, _)| !main);
        let session_connect = self.session_connect_dialog.as_ref().map(|dialog| {
            let model = &dialog.model;
            json!({
                "session": dialog.session_idx,
                "sender_note": model.sender_note,
                "rows": model.rows.iter().map(|row| json!({
                    "session": row.session_idx,
                    "name": row.name,
                    "agent": row.agent,
                    "location": row.location,
                    "status": row.status,
                    "checked": row.checked,
                    "enabled": row.enabled,
                    "reason": row.reason,
                })).collect::<Vec<_>>(),
            })
        });
        json!({
            "windows": windows.into_iter().map(|(_, window)| window).collect::<Vec<_>>(),
            "focused_session": self.focused_session_idx(),
            "sessions": sessions,
            "dialogs": {
                "session_connect": session_connect,
                "settings": self.settings_overlay.is_some(),
                "project": self.project_dialog.is_some(),
                "location_picker": self.location_picker.is_some(),
                "launcher_menu": self.launcher.menu.as_ref().map(|menu| format!("{menu:?}")),
                "palette": self.palette.is_some(),
                "scheduled_input": self.scheduled_input_dialog.is_some(),
                "live_share_start": self.live_share_start.is_some(),
                "live_share_join": self.live_share_join.is_some(),
                "close_confirmation": self.close_confirmation_open,
            },
            "flash": self.status_flash.as_ref().map(|(text, at)| json!({
                "text": text,
                "age_ms": u64::try_from(at.elapsed().as_millis()).unwrap_or(u64::MAX),
            })),
        })
    }

    fn ui_test_screen(&self, idx: usize) -> Result<Value, String> {
        let session = self.ui_test_session(idx)?;
        let screen = session.screen.lock_or_recover();
        let size = screen.size();
        let text: Vec<String> = (0..size.rows)
            .map(|row| screen.row_text(row).trim_end().to_owned())
            .collect();
        let modes = screen.modes();
        let modes = json!({
            "bracketed_paste": modes.bracketed_paste,
            "cursor_keys_application": modes.cursor_keys_application,
            "win32_input": modes.win32_input_mode,
            "mouse": modes.mouse_normal || modes.mouse_button_event || modes.mouse_any_event,
        });
        let cursor = json!({
            "row": screen.cursor_row(),
            "col": screen.cursor_col(),
            "visible": screen.cursor_visible(),
        });
        let alt_screen = screen.on_alt_screen();
        let title = screen.title().to_owned();
        drop(screen);
        Ok(json!({
            "session": idx,
            "rows": size.rows,
            "cols": size.cols,
            "cursor": cursor,
            "alt_screen": alt_screen,
            "title": title,
            "modes": modes,
            "text": text,
        }))
    }

    fn ui_test_open_session(&mut self, request: &Request) -> Result<Step, String> {
        self.ui_test_main_window()?;
        let agent = request.str("agent")?;
        let before = self.ui_test_live_sessions();
        let flash_before = self.status_flash.as_ref().map(|(_, at)| *at);
        let task = if agent == "shell" {
            if request.params.get("ssh").is_some_and(|ssh| !ssh.is_null()) {
                return Err(
                    "a shell opens only locally; use ssh with claude, codex or opencode".to_owned(),
                );
            }
            let cwd = request.opt_str("path").map(PathBuf::from);
            if let Some(cwd) = &cwd
                && !cwd.is_dir()
            {
                return Err(format!("{} is not a folder", cwd.display()));
            }
            self.new_shell_tab_in_focused(cwd.as_deref())?;
            Task::none()
        } else {
            let agent = match agent {
                "claude" => AgentTool::ClaudeCode,
                "codex" => AgentTool::Codex,
                "opencode" => AgentTool::OpenCode,
                other => {
                    return Err(format!(
                        "unknown agent `{other}` (claude, codex, opencode, shell)"
                    ));
                }
            };
            let path = request.str("path")?.to_owned();
            let target = match request.params.get("ssh").filter(|ssh| !ssh.is_null()) {
                None => ProjectTarget::Local,
                Some(ssh) => ProjectTarget::Ssh {
                    host: ssh
                        .get("host")
                        .and_then(Value::as_str)
                        .ok_or("ssh needs a `host`")?
                        .to_owned(),
                    user: ssh
                        .get("user")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    port: ssh
                        .get("port")
                        .and_then(Value::as_u64)
                        .and_then(|port| u16::try_from(port).ok()),
                },
            };
            self.update(Message::LauncherLaunchLocation {
                target,
                path,
                agent,
            })
        };
        let opened: Vec<usize> = self
            .ui_test_live_sessions()
            .difference(&before)
            .copied()
            .collect();
        if let [idx] = opened.as_slice() {
            return Ok(Step::DoneThen(json!({ "session": idx }), task));
        }
        let flash = self
            .status_flash
            .as_ref()
            .filter(|(_, at)| Some(*at) != flash_before)
            .map(|(text, _)| text.clone());
        Err(flash.unwrap_or_else(|| "no session was opened".to_owned()))
    }

    /// Types text as a person's paste; with `enter`, presses Enter as its own
    /// write once the Agent has taken the text.
    fn ui_test_type(&mut self, request: &Request) -> Result<Step, String> {
        let idx = request.usize("session")?;
        let text = request.opt_str("text").unwrap_or_default().to_owned();
        self.ui_test_session(idx)?;
        if !text.is_empty() {
            self.inject_text_to_session_pty(idx, &text);
        }
        if !request.flag("enter") {
            return Ok(Step::Done(json!({ "typed": text.chars().count() })));
        }
        let delay = if text.is_empty() {
            Duration::ZERO
        } else {
            crate::scheduled_input_runtime::submit_delay(&text)
        };
        let reply = request.reply.clone();
        Ok(Step::Later(Task::perform(
            tokio::time::sleep(delay),
            move |()| Message::UiTestEnter {
                session: idx,
                reply,
            },
        )))
    }

    pub(crate) fn ui_test_press_enter(&mut self, idx: usize, reply: &Reply) {
        let result = self
            .agent_enter_bytes(idx)
            .map_err(|error| error.to_string())
            .map(|bytes| {
                self.write_user_input_to_session_pty(idx, &bytes);
                json!({ "entered": true })
            });
        reply.send(result);
    }

    /// A key to session `idx`, handled like a keypress in its focused tab.
    fn ui_test_key(&mut self, request: &Request) -> Result<Step, String> {
        let idx = request.usize("session")?;
        let modifiers = modifiers_of(request);
        let (key, text) = iced_key(request.str("key")?, modifiers)?;
        self.ui_test_session(idx)?;
        let (window_id, leaf, position) = self
            .ui_test_tab_of(idx)
            .ok_or_else(|| format!("session {idx} is not in a tab"))?;
        self.focused_window = Some(window_id);
        self.select_tab(window_id, leaf, position);
        let task = self.handle_key_press(
            &key,
            iced_modifiers(modifiers),
            text.as_deref(),
            keyboard::Location::Standard,
        );
        Ok(Step::DoneThen(json!({}), task))
    }

    fn ui_test_close(&mut self, idx: usize) -> Result<Step, String> {
        let (window_id, leaf, position) = self
            .ui_test_tab_of(idx)
            .ok_or_else(|| format!("session {idx} is not in a tab"))?;
        self.close_tab(window_id, leaf, position);
        Ok(Step::Done(json!({})))
    }

    /// The main window as the desktop shows it (the native terminal surface
    /// included); iced's own frame where the platform cannot capture.
    fn ui_test_screenshot(&self, request: &Request) -> Result<Step, String> {
        let main = self.ui_test_main_window()?;
        let max_width = request.opt_u32("max_width").unwrap_or(SCREENSHOT_MAX_WIDTH);
        let reply = request.reply.clone();
        let window_id = window::run(main, |window| {
            window
                .window_handle()
                .map_err(|error| format!("window handle: {error}"))
                .and_then(|handle| ui_input::window_id(handle.as_raw()))
        });
        Ok(Step::Later(window_id.then(move |id| {
            let reply = reply.clone();
            let captured = Task::perform(
                async move {
                    let id = id?;
                    tokio::task::spawn_blocking(move || {
                        let capture = ui_input::capture_client(id)?;
                        screenshot_reply(&capture.rgba, capture.width, capture.height, max_width)
                    })
                    .await
                    .map_err(|error| error.to_string())?
                },
                |result| result,
            );
            captured.then(move |result| {
                let reply = reply.clone();
                match result {
                    Ok(value) => Task::done(Message::UiTestReply(reply, Ok(value))),
                    Err(_) => window::screenshot(main).then(move |shot| {
                        let reply = reply.clone();
                        Task::perform(
                            async move {
                                let (width, height) = (shot.size.width, shot.size.height);
                                tokio::task::spawn_blocking(move || {
                                    screenshot_reply(&shot.rgba, width, height, max_width)
                                })
                                .await
                                .map_err(|error| error.to_string())?
                            },
                            move |result| Message::UiTestReply(reply, result),
                        )
                    }),
                }
            })
        })))
    }

    fn ui_test_window_text(&self, request: &Request) -> Result<Step, String> {
        let main = self.ui_test_main_window()?;
        let text = request.str("text")?.to_owned();
        let reply = request.reply.clone();
        Ok(Step::Later(
            window::run(main, move |window| {
                let raw = window
                    .window_handle()
                    .map_err(|error| format!("window handle: {error}"))?
                    .as_raw();
                ui_input::text(raw, &text)
            })
            .then(move |result| settle(reply.clone(), result)),
        ))
    }

    fn ui_test_window_input(&self, request: &Request, input: WindowInput) -> Result<Step, String> {
        let main = self.ui_test_main_window()?;
        let reply = request.reply.clone();
        let post = window::run(main, move |window| {
            let raw = window
                .window_handle()
                .map_err(|error| format!("window handle: {error}"))?
                .as_raw();
            match input {
                WindowInput::Click {
                    x,
                    y,
                    button,
                    count,
                } => ui_input::click(raw, x, y, button, count),
                WindowInput::Hover { x, y } => ui_input::hover(raw, x, y),
                WindowInput::Scroll { x, y, lines } => ui_input::wheel(raw, x, y, lines),
                WindowInput::Key(key, modifiers) => ui_input::key(raw, key, modifiers),
            }
        });
        let held = match input {
            WindowInput::Key(_, modifiers) if modifiers.any() => Some(modifiers),
            _ => None,
        };
        Ok(Step::Later(post.then(move |result| {
            let reply = reply.clone();
            match (result, held) {
                (result, None) => settle(reply, result),
                (Err(error), Some(_)) => Task::done(Message::UiTestReply(reply, Err(error))),
                (Ok(()), Some(modifiers)) => {
                    Task::perform(tokio::time::sleep(MODIFIER_HOLD), |()| ())
                        .then(move |()| {
                            window::run(main, move |_| ui_input::release_modifiers(modifiers))
                        })
                        .map(move |result| {
                            Message::UiTestReply(reply.clone(), result.map(|()| json!({})))
                        })
                }
            }
        })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_names_become_iced_keys_with_the_text_a_keypress_carries() -> Result<(), String> {
        use keyboard::key::Named;
        let none = ui_input::Modifiers::default();
        let ctrl = ui_input::Modifiers { ctrl: true, ..none };
        let shift = ui_input::Modifiers {
            shift: true,
            ..none
        };
        assert_eq!(
            iced_key("Enter", none)?,
            (keyboard::Key::Named(Named::Enter), None)
        );
        assert_eq!(
            iced_key("space", none)?,
            (keyboard::Key::Named(Named::Space), Some(" ".to_owned()))
        );
        assert_eq!(
            iced_key("c", none)?,
            (keyboard::Key::Character("c".into()), Some("c".to_owned()))
        );
        assert_eq!(
            iced_key("c", ctrl)?,
            (keyboard::Key::Character("c".into()), None)
        );
        assert_eq!(
            iced_key("a", shift)?,
            (keyboard::Key::Character("a".into()), Some("A".to_owned()))
        );
        assert_eq!(iced_key("F5", none)?.0, keyboard::Key::Named(Named::F5));
        assert!(iced_key("ab", none).is_err());
        assert!(iced_key("", none).is_err());
        Ok(())
    }

    #[test]
    fn ssh_targets_report_host_and_remote_path() {
        let target = DockTarget::Ssh {
            host_arg: "carol@vega".to_owned(),
            port: Some(2222),
            project_path: "/git/orchard".to_owned(),
        };
        assert_eq!(
            target_json(&target),
            json!({ "kind": "ssh", "host": "carol@vega", "port": 2222, "path": "/git/orchard" })
        );
        assert_eq!(target_json(&DockTarget::Local), json!({ "kind": "local" }));
    }
}
