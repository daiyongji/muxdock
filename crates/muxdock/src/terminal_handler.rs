use iced::Task;
use muxdock_core::MutexExt;
use muxdock_platform::pty::PtySize;

use crate::{Message, MuxDockApp, NativeOverlayIntent, native_overlay_terminal_event_writes_pty};

/// Delay between the Reformat nudge's shrink and restore. Long enough that the
/// agent observes the shrunk size (a real change → it re-wraps) before the
/// restore, instead of coalescing two near-simultaneous SIGWINCHs into "no
/// change" and skipping the redraw.
const REFORMAT_RESTORE_MS: u64 = 50;
const CODEX_COMPOSER_PREFIX: &str = "› ";

#[derive(Debug, PartialEq, Eq)]
enum ClipboardPastePayload<T> {
    Text(String),
    Image(T),
    None,
}

/// Prefer a non-empty plain-text flavor over an image flavor from the same
/// clipboard snapshot. Rich applications such as WeChat publish both for a
/// copied conversation; the image probe must stay lazy so text wins without
/// decoding a potentially large bitmap.
fn choose_clipboard_paste_payload<T>(
    text: Option<String>,
    image: impl FnOnce() -> Option<T>,
) -> ClipboardPastePayload<T> {
    if let Some(text) = text.filter(|text| !text.is_empty()) {
        return ClipboardPastePayload::Text(text);
    }
    image().map_or(ClipboardPastePayload::None, ClipboardPastePayload::Image)
}

fn selection_edit_bytes(
    plan: muxdock_ui::SelectionEditPlan,
    decckm: bool,
    win32_input_mode: bool,
) -> Vec<u8> {
    if win32_input_mode {
        let mut bytes = Vec::new();
        for _ in 0..plan.move_left {
            // VK_LEFT=0x25, Set-1 scan=0x4B. Arrow keys are enhanced keys.
            push_win32_input_record_with_control_state(&mut bytes, 37, 75, 0, true, 0x0100);
            push_win32_input_record_with_control_state(&mut bytes, 37, 75, 0, false, 0x0100);
        }
        for _ in 0..plan.backspaces {
            // VK_BACK=0x08, Set-1 scan=0x0E, UnicodeChar=BS.
            push_win32_input_record_with_control_state(&mut bytes, 8, 14, 8, true, 0);
            push_win32_input_record_with_control_state(&mut bytes, 8, 14, 8, false, 0);
        }
        return bytes;
    }

    let left: &[u8] = if decckm { b"\x1bOD" } else { b"\x1b[D" };
    let mut bytes = Vec::with_capacity(
        left.len()
            .saturating_mul(plan.move_left)
            .saturating_add(plan.backspaces),
    );
    for _ in 0..plan.move_left {
        bytes.extend_from_slice(left);
    }
    bytes.extend(std::iter::repeat_n(0x7f, plan.backspaces));
    bytes
}

/// Prepare terminal paste bytes with one policy boundary for clipboard,
/// attachment, command-palette, and Test Loop injection.
///
/// CR is removed because LF is the canonical multi-line separator. Agent TUI
/// editors receive spaces instead of HT so pasted TSV rows remain data rather
/// than being interpreted as Tab navigation/completion commands. Native
/// Windows TUIs that enable DEC mode 9001 receive Win32 input records so
/// non-ASCII text is not decoded through the legacy console byte path.
pub fn terminal_paste_bytes(
    text: &str,
    bracketed: bool,
    win32_input_mode: bool,
    normalize_tabs: bool,
) -> Vec<u8> {
    muxdock_core::vt::paste::encode(text, bracketed, win32_input_mode, normalize_tabs)
}

/// Encode user-entered text for the active terminal input mode.
pub fn terminal_text_bytes(text: &str, win32_input_mode: bool) -> Vec<u8> {
    muxdock_core::vt::paste::text_bytes(text, win32_input_mode)
}

/// Encode Escape for the active Windows console input transport.
///
/// Native Windows TUIs and `ssh.exe` under ConPTY enable DEC private mode 9001
/// after startup. In that mode a bare `0x1b` is not a key event; serialize the
/// real `VK_ESCAPE` press/release pair that the console reader expects.
pub fn win32_input_escape_bytes(modifiers: iced::keyboard::Modifiers) -> Vec<u8> {
    // Win32 `dwControlKeyState`: LEFT_ALT_PRESSED=0x2,
    // LEFT_CTRL_PRESSED=0x8, SHIFT_PRESSED=0x10. Iced does not expose the
    // left/right side, so use the conventional left-side bit for Alt/Ctrl.
    let mut control_state = 0_u8;
    if modifiers.alt() {
        control_state |= 0x02;
    }
    if modifiers.control() {
        control_state |= 0x08;
    }
    if modifiers.shift() {
        control_state |= 0x10;
    }
    muxdock_core::vt::input::escape_bytes(true, control_state)
}

/// Encode a Ctrl+character record for a Windows console TUI. Used only to
/// withdraw MuxDock-owned text before a user edit takes ownership.
pub fn win32_input_control_bytes(virtual_key: u16, scan_code: u16, control_state: u16) -> Vec<u8> {
    let mut bytes = Vec::new();
    push_win32_input_record_with_control_state(
        &mut bytes,
        virtual_key,
        scan_code,
        0,
        true,
        control_state,
    );
    push_win32_input_record_with_control_state(
        &mut bytes,
        virtual_key,
        scan_code,
        0,
        false,
        control_state,
    );
    bytes
}

fn push_win32_input_record_with_control_state(
    bytes: &mut Vec<u8>,
    virtual_key: u16,
    scan_code: u16,
    unicode_unit: u16,
    key_down: bool,
    control_state: u16,
) {
    bytes.extend_from_slice(b"\x1b[");
    bytes.extend_from_slice(virtual_key.to_string().as_bytes());
    bytes.push(b';');
    bytes.extend_from_slice(scan_code.to_string().as_bytes());
    bytes.push(b';');
    bytes.extend_from_slice(unicode_unit.to_string().as_bytes());
    bytes.extend_from_slice(if key_down { b";1;" } else { b";0;" });
    bytes.extend_from_slice(control_state.to_string().as_bytes());
    bytes.extend_from_slice(b";1_");
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ContextMenuDismissal {
    None,
    VisibleOnly,
    PendingAndVisible,
}

fn context_menu_dismissal(event: &muxdock_ui::TerminalEvent) -> ContextMenuDismissal {
    use muxdock_ui::TerminalEvent as TE;

    match event {
        TE::Focus => ContextMenuDismissal::VisibleOnly,
        TE::OpenContextMenu { .. }
        | TE::WriteText(_)
        | TE::WriteToPty(_)
        | TE::MouseMotion(_)
        | TE::BoundsChanged { .. } => ContextMenuDismissal::None,
        _ => ContextMenuDismissal::PendingAndVisible,
    }
}

impl MuxDockApp {
    /// Apply the same pane grid to local and controlled project terminals.
    pub(crate) fn resize_session(&mut self, sidx: usize, cols: u16, rows: u16) {
        if let Some(project) = self
            .sessions
            .get(sidx)
            .and_then(Option::as_ref)
            .and_then(|session| session.project_share.as_ref())
        {
            // ProjectTerminal ignores resizes without input control.
            project.resize(cols, rows);
            return;
        }
        let state_handle = self.terminal_states.get(&sidx).cloned();
        // Global order is terminal state -> relay -> screen. The native frame
        // worker uses state -> screen too, so holding this guard makes the
        // reflow and viewport remap atomic without introducing an inverse edge.
        let mut terminal_state = state_handle.as_ref().map(|handle| handle.lock_or_recover());
        let changed = if let Some(Some(session)) = self.sessions.get_mut(sidx) {
            let Some(pty) = session.pty.as_mut() else {
                return;
            };
            let runtime = std::sync::Arc::clone(&session.terminal_runtime);
            if let Some(state) = terminal_state.as_ref() {
                let viewport = state.scrollback_viewport_for_resize();
                let (changed, resized_viewport) =
                    runtime.resize_with_scrollback_view(cols, rows, viewport, || {
                        let _ = pty.resize(PtySize::new(cols, rows));
                    });
                if changed && let Some(state) = terminal_state.as_mut() {
                    let screen = session.screen.lock_or_recover();
                    state.apply_resized_scrollback_view(resized_viewport, &screen);
                }
                changed
            } else {
                runtime.resize_with(cols, rows, || {
                    let _ = pty.resize(PtySize::new(cols, rows));
                })
            }
        } else {
            false
        };
        if changed && let Some(state) = terminal_state.as_mut() {
            state.clear_selection();
        }
    }

    pub(crate) fn handle_terminal_event(
        &mut self,
        sidx: usize,
        ev: &muxdock_ui::TerminalEvent,
    ) -> Task<Message> {
        use muxdock_ui::TerminalEvent as TE;
        // Dismiss the open context menu on deliberate terminal interaction,
        // but NOT on auto-forwarded/passive events. A TUI in motion-reporting
        // mode (?1003) emits `MouseMotion` on every pointer move — including the
        // move from the right-click point toward the menu — and `BoundsChanged`
        // fires on resize; letting those close the menu made it vanish the
        // instant the mouse moved. Menu-item activations (Copy/Paste/…) and
        // the `OpenContextMenu` that just set it are handled below. `Focus` is
        // a physical mouse-press wrapper: it still dismisses an already-visible
        // menu, but its exact sequence-tagged event subscription exclusively
        // owns pending-overlay cancellation so a delayed wrapper cannot cancel
        // a newer gate.
        let visible_context_intent = self.visible_context_menu_intent_for_session(sidx);
        match context_menu_dismissal(ev) {
            ContextMenuDismissal::None => {}
            ContextMenuDismissal::VisibleOnly => {
                if let Some(intent) = visible_context_intent {
                    self.dismiss_visible_native_overlay_slot(intent);
                }
            }
            ContextMenuDismissal::PendingAndVisible => {
                if let Some(intent) = visible_context_intent {
                    self.dismiss_visible_native_overlay_slot(intent);
                } else {
                    self.cancel_pending_native_overlay(|intent| {
                        matches!(intent, NativeOverlayIntent::ContextMenu { .. })
                    });
                }
            }
        }
        if !matches!(ev, TE::WriteText(_))
            && native_overlay_terminal_event_writes_pty(ev)
            && self.native_overlay_input_route_for_session(sidx).is_some()
        {
            // A terminal callback rendered just before the gate began can
            // still deliver an untagged mouse report/paste/injection. Freeze
            // every PTY-writing event here; it must never outlive the overlay
            // sequence and reach the terminal after completion/cancellation.
            return Task::none();
        }
        if native_overlay_terminal_event_writes_pty(ev)
            && self
                .locate_terminal(sidx)
                .is_some_and(|(window, _, _)| self.scheduled_input_overlay_visible_in(window))
        {
            return Task::none();
        }
        match ev {
            TE::Focus => {
                // The terminal shader captures the press before the floating
                // find input sees an outside click, so iced does not blur that
                // text input on its own. Make a terminal-body press an explicit
                // keyboard/IME ownership transfer while leaving Find visible
                // (and its match highlights intact). Retire only the Applied
                // route: a newer Pending route remains owned by its exact
                // sequence-tagged cancellation path.
                if let Some((window, _, _)) = self.locate_terminal(sidx) {
                    self.forget_applied_native_overlay_slot(&NativeOverlayIntent::Find {
                        window,
                        session_idx: sidx,
                    });
                }
                Task::batch([
                    self.focus_session(sidx),
                    iced::advanced::widget::operate(
                        iced::advanced::widget::operation::focusable::unfocus(),
                    ),
                ])
            }
            TE::CopyToClipboard(s) => {
                let consume_selection = s.is_empty();
                let copy_text = if consume_selection {
                    let Some(text) = self.selection_text(sidx) else {
                        return Task::none();
                    };
                    text
                } else {
                    s.clone()
                };
                if !copy_text.is_empty()
                    && let Err(error) = crate::clipboard_text::write_text(&copy_text)
                {
                    // A silent failure left the previous text on the
                    // clipboard, so a paste looked like Copy did nothing
                    // (ADR-0260). Keep the selection for another try.
                    self.flash(format!("copy failed: {error}"));
                    return Task::none();
                }
                if consume_selection {
                    self.clear_selection(sidx);
                }
                Task::none()
            }
            TE::PasteFromClipboard => {
                // 0) File paths on the clipboard (Explorer/Finder "Copy") →
                //    ingest as real paths (highest priority).
                if let muxdock_platform::clipboard::ClipboardFiles::Paths(paths) =
                    muxdock_platform::clipboard::read_file_paths()
                    && !paths.is_empty()
                {
                    let items: Vec<_> = paths
                        .into_iter()
                        .map(crate::ingest::IngestItem::Path)
                        .collect();
                    return self.dispatch_ingest_for_session(sidx, &items);
                }

                // 1) Rich clipboard payloads can expose text and an image at
                //    once. Preserve the complete textual conversation when it
                //    exists; only a clipboard without non-empty text is a raw
                //    screenshot/image attachment.
                let mut cb = match arboard::Clipboard::new() {
                    Ok(cb) => cb,
                    Err(e) => {
                        eprintln!("[muxdock] clipboard open error: {e}");
                        return Task::none();
                    }
                };
                let (text, text_error) = match cb.get_text() {
                    Ok(text) => (Some(text), None),
                    Err(e) => (None, Some(e.to_string())),
                };
                let payload = choose_clipboard_paste_payload(text, || {
                    cb.get_image()
                        .ok()
                        .map(|img| (img.width, img.height, img.bytes.as_ref().to_vec()))
                });

                match payload {
                    ClipboardPastePayload::Text(text) => {
                        self.inject_text_to_session_pty(sidx, &text);
                    }
                    ClipboardPastePayload::Image((width, height, rgba)) => {
                        let seq = self.screenshot_seq;
                        self.screenshot_seq = self.screenshot_seq.wrapping_add(1);
                        let name = crate::ingest::screenshot_name(crate::config::epoch_ms(), seq);
                        match crate::ingest::encode_rgba_png(width, height, &rgba) {
                            Ok(data) => {
                                return self.dispatch_ingest_for_session(
                                    sidx,
                                    &[crate::ingest::IngestItem::Bytes {
                                        data,
                                        suggested_name: name,
                                    }],
                                );
                            }
                            Err(e) => {
                                self.flash(format!("paste image failed: {e}"));
                                return Task::none();
                            }
                        }
                    }
                    ClipboardPastePayload::None => {
                        if let Some(e) = text_error {
                            eprintln!("[muxdock] clipboard get_text error: {e}");
                        }
                    }
                }
                Task::none()
            }
            TE::MouseMotion(bytes) => {
                if let Some(project) = self
                    .sessions
                    .get(sidx)
                    .and_then(Option::as_ref)
                    .and_then(|session| session.project_share.as_ref())
                {
                    project.mouse_motion(bytes);
                } else {
                    self.write_to_session_pty(sidx, bytes);
                }
                Task::none()
            }
            TE::WriteToPty(bytes) => {
                if bytes.as_slice() == [0x03] {
                    // Ctrl+Shift+C is a deliberate user action; unlike the
                    // mouse reports that share this event, it owns the
                    // capacity prompt and must cancel the pending retry.
                    self.write_user_input_to_session_pty(sidx, bytes);
                } else {
                    self.write_to_session_pty(sidx, bytes);
                }
                Task::none()
            }
            TE::WriteText(text) => {
                // IME Commit is normally sequence-tagged by the terminal
                // callback. This catches a callback rendered immediately
                // before the hide gate began; consume it into the same route
                // instead of letting the stale callback reach the PTY.
                if self.route_terminal_ime_commit_to_native_overlay(sidx, text) {
                    return Task::none();
                }
                self.write_text_to_session_pty(sidx, text);
                Task::none()
            }
            TE::InjectText(textbody) => {
                self.inject_text_to_session_pty(sidx, textbody);
                Task::none()
            }
            TE::OpenContextMenu { x, y } => {
                let Some(window) = self.active_window_id() else {
                    return Task::none();
                };
                self.begin_native_overlay_intent(NativeOverlayIntent::ContextMenu {
                    window,
                    session_idx: sidx,
                    x: *x,
                    y: *y,
                })
            }
            TE::SelectAll => {
                self.select_all_in_session(sidx);
                Task::none()
            }
            TE::Reformat => {
                // A tab that can't resize what it shows has nothing to
                // re-wrap, so 重新排版 does what Ctrl+0 does there: back to
                // the unpanned full-grid fit (ADR-0289).
                if self
                    .sessions
                    .get(sidx)
                    .and_then(Option::as_ref)
                    .is_some_and(crate::session::TerminalSession::relay_cannot_resize_source)
                {
                    return self.reset_terminal_zoom(Some(sidx));
                }
                // Read the current grid; the nudge shrinks it one column, then
                // a delayed ReformatRestore puts it back — two SIGWINCHs make
                // the agent + buffer re-wrap at the true width.
                let sz = match self.sessions.get(sidx) {
                    Some(Some(session)) => session.screen.lock_or_recover().size(),
                    _ => return Task::none(),
                };
                let (orig_cols, orig_rows) = (sz.cols, sz.rows);
                let Some((nudge_cols, nudge_rows)) =
                    muxdock_ui::reformat_nudge(orig_cols, orig_rows)
                else {
                    return Task::none();
                };
                // A shared-project tab in control sends the nudge without the
                // settle wait a pane resize gets; the restore then queues
                // behind it, so the Host sees both sizes (ADR-0295).
                if let Some(project) = self
                    .sessions
                    .get(sidx)
                    .and_then(Option::as_ref)
                    .and_then(|session| session.project_share.as_ref())
                {
                    project.resize_now(nudge_cols, nudge_rows);
                } else {
                    self.resize_session(sidx, nudge_cols, nudge_rows);
                }
                Task::perform(
                    async move {
                        let _ = tokio::task::spawn_blocking(move || {
                            std::thread::sleep(std::time::Duration::from_millis(
                                REFORMAT_RESTORE_MS,
                            ));
                        })
                        .await;
                    },
                    move |()| Message::ReformatRestore(sidx, orig_cols, orig_rows),
                )
            }
            TE::OpenFind => {
                // Scope the find overlay to the window that owns this
                // session. This matters for detached windows and context-menu
                // actions while another window is OS-focused.
                let Some((window, _, _)) = self.locate_terminal(sidx) else {
                    return Task::none();
                };
                self.begin_native_overlay_intent(NativeOverlayIntent::Find {
                    window,
                    session_idx: sidx,
                })
            }
            TE::CloseFind => {
                let visible = self
                    .terminal_states
                    .get(&sidx)
                    .is_some_and(|handle| handle.lock_or_recover().find.is_some());
                if visible {
                    if let Some((window, _, _)) = self.locate_terminal(sidx) {
                        self.dismiss_visible_native_overlay_slot(NativeOverlayIntent::Find {
                            window,
                            session_idx: sidx,
                        });
                    }
                } else {
                    self.cancel_pending_native_overlay(|intent| {
                        matches!(
                            intent,
                            NativeOverlayIntent::Find { session_idx, .. } if *session_idx == sidx
                        )
                    });
                }
                Task::none()
            }
            TE::FindQueryChanged(q) => {
                let q = q.clone();
                self.mutate_find_and_recompute(sidx, |find| {
                    find.query = q;
                });
                Task::none()
            }
            TE::FindToggleCase => {
                self.mutate_find_and_recompute(sidx, |find| {
                    find.case_sensitive = !find.case_sensitive;
                });
                Task::none()
            }
            TE::FindToggleRegex => {
                self.mutate_find_and_recompute(sidx, |find| {
                    find.regex = !find.regex;
                });
                Task::none()
            }
            TE::FindNext => {
                if let Some(handle) = self.terminal_states.get(&sidx) {
                    let mut st = handle.lock_or_recover();
                    if let Some(find) = st.find.as_mut()
                        && !find.matches.is_empty()
                    {
                        let cur = find.current.unwrap_or(0);
                        find.current = Some((cur + 1) % find.matches.len());
                        if let Some(i) = find.current {
                            let row = find.matches[i].start.row;
                            if let Some(Some(session)) = self.sessions.get(sidx) {
                                st.scroll_to_buffer_row(&session.screen.lock_or_recover(), row);
                            }
                        }
                    }
                }
                Task::none()
            }
            TE::FindPrev => {
                if let Some(handle) = self.terminal_states.get(&sidx) {
                    let mut st = handle.lock_or_recover();
                    if let Some(find) = st.find.as_mut()
                        && !find.matches.is_empty()
                    {
                        let len = find.matches.len();
                        let cur = find.current.unwrap_or(0);
                        find.current = Some((cur + len - 1) % len);
                        if let Some(i) = find.current {
                            let row = find.matches[i].start.row;
                            if let Some(Some(session)) = self.sessions.get(sidx) {
                                st.scroll_to_buffer_row(&session.screen.lock_or_recover(), row);
                            }
                        }
                    }
                }
                Task::none()
            }
            TE::BoundsChanged { cols, rows } => {
                self.resize_session(sidx, *cols, *rows);
                Task::none()
            }
            TE::Zoom { steps } => self.apply_terminal_zoom(Some(sidx), *steps),
            TE::OpenResolved {
                resolved,
                search,
                anchor,
            } => self.open_resolved(sidx, resolved.clone(), search.clone(), *anchor),
            TE::ShareResolved {
                resolved,
                search,
                anchor,
            } => self.share_resolved(sidx, resolved.clone(), search.clone(), *anchor),
        }
    }

    pub(crate) fn write_text_to_session_pty(&mut self, session_idx: usize, text: &str) {
        let win32_input_mode = self
            .sessions
            .get(session_idx)
            .and_then(Option::as_ref)
            .and_then(|session| {
                session
                    .screen
                    .lock()
                    .ok()
                    .map(|screen| screen.modes().win32_input_mode)
            })
            .unwrap_or(false);
        let bytes = terminal_text_bytes(text, win32_input_mode);
        self.write_user_input_to_session_pty(session_idx, &bytes);
    }

    /// Remove a finalized MuxDock selection from Codex's single-row composer.
    ///
    /// Codex 0.147 does not enable terminal mouse capture or maintain an
    /// editable mouse selection of its own. ADR-0047's highlight relinquish is
    /// therefore insufficient for this tool. Keep the fallback deliberately
    /// narrow: the UI helper proves the selection is on the visible real-cursor
    /// row after Codex's exact prompt prefix, and a mouse-up snapshot must still
    /// agree with the current cells when one exists.
    pub(crate) fn edit_codex_selection(
        &mut self,
        session_idx: usize,
        copy_to_clipboard: bool,
    ) -> bool {
        let (plan, selected_text, decckm, win32_input_mode) = {
            let Some(Some(session)) = self.sessions.get(session_idx) else {
                return false;
            };
            if session.tool != muxdock_core::tool::ToolKind::Codex {
                return false;
            }
            let Some(state_handle) = self.terminal_states.get(&session_idx) else {
                return false;
            };

            let state = state_handle.lock_or_recover();
            let screen = session.screen.lock_or_recover();
            let Some(plan) = muxdock_ui::cursor_adjacent_selection_edit_plan(
                &screen,
                &state,
                CODEX_COMPOSER_PREFIX,
            ) else {
                return false;
            };
            let Some(selection) = state.selection.as_ref() else {
                return false;
            };
            let current_text = muxdock_ui::render_selection_to_string(
                &screen,
                selection,
                session.tool.wysiwyg_copy(),
            );
            if current_text.is_empty()
                || state
                    .selection_snapshot
                    .as_deref()
                    .is_some_and(|snapshot| snapshot != current_text)
            {
                return false;
            }
            let selected_text = state.selection_snapshot.clone().unwrap_or(current_text);
            let decckm = screen.modes().cursor_keys_application;
            let win32_input_mode = screen.modes().win32_input_mode;
            drop(screen);
            drop(state);
            (plan, selected_text, decckm, win32_input_mode)
        };

        // Cut must not become destructive if the system clipboard is
        // temporarily unavailable. Consume the chord but retain the selection.
        if copy_to_clipboard && let Err(error) = crate::clipboard_text::write_text(&selected_text) {
            self.flash(format!("copy failed: {error}"));
            return true;
        }

        let bytes = selection_edit_bytes(plan, decckm, win32_input_mode);
        self.clear_selection(session_idx);
        self.write_user_input_to_session_pty(session_idx, &bytes);
        true
    }

    /// Inject synthetic text through the active terminal's paste transport.
    ///
    /// Attachments must use this path too: writing their `@reference` as raw
    /// bytes makes an agent TUI treat it as character-by-character input and
    /// can leave its `@` file-search controls active. Bracketed-paste and DEC
    /// mode 9001 both let the foreground program recognize one paste burst.
    pub(crate) fn inject_text_to_session_pty(&mut self, session_idx: usize, text: &str) {
        let Some(bytes) = self.encoded_text_for_session(session_idx, text) else {
            return;
        };
        self.write_user_input_to_session_pty(session_idx, &bytes);
    }

    /// Synthetic text for session `session_idx` as one paste: clipboard,
    /// palette, attachment references, scheduled input, Session Connect.
    ///
    /// An Agent on an SSH tab gets a bracketed paste sent as key records: mode
    /// 9001 there belongs to `ssh.exe`, so a plain Win32 key burst reaches the
    /// remote Agent as raw text with every newline an Enter press. In the first
    /// SSH live test of Session Connect (2026-12-03) the remote Claude
    /// submitted a message's header line on its own, then the rest as a second
    /// prompt.
    pub(crate) fn encoded_text_for_session(
        &self,
        session_idx: usize,
        text: &str,
    ) -> Option<Vec<u8>> {
        let session = self.sessions.get(session_idx)?.as_ref()?;
        let modes = session
            .screen
            .lock()
            .map_or_default(|screen| *screen.modes());
        // On a Live Share of an SSH session, DEC mode 9001 belongs to the
        // host's `ssh.exe` just as it does on a local SSH tab (ADR-0287).
        let behind_ssh = matches!(session.dock_target, crate::session::DockTarget::Ssh { .. })
            || session.join_share.as_ref().is_some_and(|join| {
                join.display().metadata.target_kind == muxdock_core::profile::TargetKind::Ssh
            });
        if modes.win32_input_mode
            && behind_ssh
            && session.tool != muxdock_core::tool::ToolKind::Shell
        {
            return Some(muxdock_core::vt::paste::forwarded_bracketed_paste_bytes(
                text,
                session.tool.normalizes_paste_tabs(),
            ));
        }
        Some(terminal_paste_bytes(
            text,
            modes.bracketed_paste,
            modes.win32_input_mode,
            session.tool.normalizes_paste_tabs(),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ClipboardPastePayload, choose_clipboard_paste_payload, selection_edit_bytes,
        terminal_paste_bytes, terminal_text_bytes, win32_input_control_bytes,
        win32_input_escape_bytes,
    };
    use crate::{
        AfterNativeProbe, ContextMenuLocation, MuxDockApp, NativeOverlayInputPhase,
        NativeOverlayIntent,
    };
    use iced::keyboard::Modifiers;
    use std::cell::Cell;

    #[test]
    fn focus_dismisses_visible_context_menu_without_cancelling_pending_overlay() {
        let mut app = MuxDockApp::new_inner();
        let window = app.active_window_id().expect("test app has a window");
        let session_idx = 0;
        let applied_sequence = 40;
        let sequence = 41;
        let applied_intent = NativeOverlayIntent::ContextMenu {
            window,
            session_idx,
            x: 10.0,
            y: 20.0,
        };
        let pending_intent = NativeOverlayIntent::ContextMenu {
            window,
            session_idx,
            x: 30.0,
            y: 40.0,
        };
        app.windows
            .get_mut(&window)
            .expect("active test window exists")
            .context_menu = Some(ContextMenuLocation {
            session_idx,
            x: 10.0,
            y: 20.0,
        });
        app.register_native_overlay_input_route(applied_sequence, applied_intent);
        app.native_overlay_input_routes
            .get_mut(&applied_sequence)
            .expect("applied route exists")
            .phase = NativeOverlayInputPhase::Applied;
        app.native_overlay_applied
            .insert(applied_sequence, applied_intent);
        app.register_native_overlay_input_route(sequence, pending_intent);
        app.native_probe_after = Some(AfterNativeProbe::ApplyOverlay {
            sequence,
            intent: pending_intent,
        });

        drop(app.handle_terminal_event(session_idx, &muxdock_ui::TerminalEvent::Focus));

        assert!(app.windows[&window].context_menu.is_none());
        assert!(
            !app.native_overlay_input_routes
                .contains_key(&applied_sequence)
        );
        assert!(app.native_overlay_input_routes.contains_key(&sequence));
        assert_eq!(
            app.native_overlay_input_routes[&sequence].phase,
            NativeOverlayInputPhase::Pending
        );
        assert_eq!(
            app.pending_native_overlay().map(|(current, _)| current),
            Some(sequence)
        );
    }

    #[test]
    fn focus_returns_find_input_to_terminal_without_closing_find() {
        use muxdock_core::MutexExt;

        let mut app = MuxDockApp::new_inner();
        let window = app.active_window_id().expect("test app has a window");
        let session_idx = 0;
        let win = app
            .windows
            .get_mut(&window)
            .expect("active test window exists");
        let root = win.tree.root();
        win.tree
            .insert_tab(root, 0, crate::session::term_view(session_idx))
            .expect("test terminal inserted");

        let state = muxdock_ui::new_state_handle();
        state.lock_or_recover().find = Some(muxdock_ui::FindState::default());
        app.terminal_states.insert(session_idx, state.clone());

        let sequence = 42;
        let intent = NativeOverlayIntent::Find {
            window,
            session_idx,
        };
        app.register_native_overlay_input_route(sequence, intent);
        app.native_overlay_input_routes
            .get_mut(&sequence)
            .expect("applied route exists")
            .phase = NativeOverlayInputPhase::Applied;
        app.native_overlay_applied.insert(sequence, intent);
        let input_epoch = app.native_overlay_input_epoch_for(window);

        assert!(app.route_terminal_ime_commit_to_native_overlay(session_idx, "查找"));
        assert_eq!(
            state
                .lock_or_recover()
                .find
                .as_ref()
                .map(|find| find.query.as_str()),
            Some("查找")
        );

        drop(app.handle_terminal_event(session_idx, &muxdock_ui::TerminalEvent::Focus));

        assert!(state.lock_or_recover().find.is_some());
        assert!(!app.native_overlay_input_routes.contains_key(&sequence));
        assert!(!app.native_overlay_applied.contains_key(&sequence));
        assert_ne!(app.native_overlay_input_epoch_for(window), input_epoch);
        assert!(!app.route_terminal_ime_commit_to_native_overlay(session_idx, "终端"));
        assert_eq!(
            state
                .lock_or_recover()
                .find
                .as_ref()
                .map(|find| find.query.as_str()),
            Some("查找")
        );
    }

    #[test]
    fn rich_clipboard_text_wins_without_probing_the_image() {
        let image_probed = Cell::new(false);
        let payload = choose_clipboard_paste_payload(Some("完整聊天记录".into()), || {
            image_probed.set(true);
            Some(())
        });

        assert_eq!(payload, ClipboardPastePayload::Text("完整聊天记录".into()));
        assert!(!image_probed.get());
    }

    #[test]
    fn image_is_used_when_clipboard_text_is_missing_or_empty() {
        assert_eq!(
            choose_clipboard_paste_payload(None, || Some("image")),
            ClipboardPastePayload::Image("image")
        );
        assert_eq!(
            choose_clipboard_paste_payload(Some(String::new()), || Some("image")),
            ClipboardPastePayload::Image("image")
        );
    }

    #[test]
    fn agent_tsv_paste_expands_tabs_without_adding_lines() {
        let bytes = terminal_paste_bytes(
            "1\t2026-08-03 16\t1\r\n2\t2026-08-03 18\t1",
            true,
            false,
            true,
        );
        assert_eq!(
            bytes,
            b"\x1b[200~1    2026-08-03 16    1\n2    2026-08-03 18    1\x1b[201~"
        );
    }

    #[test]
    fn attachment_reference_uses_the_mode_aware_paste_transport() {
        let text = crate::ingest::assemble_inject_text(&[r"D:\private\shot.jpg".into()]);

        assert_eq!(
            terminal_paste_bytes(&text, true, false, false),
            b"\x1b[200~ @D:\\private\\shot.jpg \x1b[201~"
        );

        let win32 = terminal_paste_bytes(&text, true, true, false);
        assert_eq!(win32, terminal_text_bytes(&text, true));
        assert_ne!(win32, text.as_bytes());
    }

    #[test]
    fn shell_paste_preserves_literal_tabs() {
        let bytes = terminal_paste_bytes("a\tb\r\n", false, false, false);
        assert_eq!(bytes, b"a\tb\n");
    }

    #[test]
    fn win32_input_paste_preserves_unicode_and_uses_enter_records() {
        let bytes = terminal_paste_bytes("3×\r\n50MB", true, true, false);
        assert_eq!(
            bytes,
            b"\x1b[0;0;51;1;0;1_\x1b[0;0;51;0;0;1_\x1b[0;0;215;1;0;1_\x1b[0;0;215;0;0;1_\x1b[13;28;13;1;0;1_\x1b[13;28;13;0;0;1_\x1b[0;0;53;1;0;1_\x1b[0;0;53;0;0;1_\x1b[0;0;48;1;0;1_\x1b[0;0;48;0;0;1_\x1b[0;0;77;1;0;1_\x1b[0;0;77;0;0;1_\x1b[0;0;66;1;0;1_\x1b[0;0;66;0;0;1_"
        );
        assert!(!bytes.windows(6).any(|window| window == b"\x1b[200~"));
    }

    #[test]
    fn win32_input_paste_separates_repeated_characters_with_key_up() {
        let bytes = terminal_paste_bytes("00", false, true, false);
        assert_eq!(
            bytes,
            b"\x1b[0;0;48;1;0;1_\x1b[0;0;48;0;0;1_\x1b[0;0;48;1;0;1_\x1b[0;0;48;0;0;1_"
        );
    }

    #[test]
    fn win32_input_paste_encodes_non_bmp_text_as_utf16_units() {
        let bytes = terminal_paste_bytes("😀", false, true, false);
        assert_eq!(bytes, b"\x1b[0;0;55357;1;0;1_\x1b[0;0;56832;1;0;1_");
    }

    #[test]
    fn typed_curly_quote_uses_a_unicode_win32_input_record() {
        assert_eq!(
            terminal_text_bytes("“", true),
            b"\x1b[0;0;8220;1;0;1_\x1b[0;0;8220;0;0;1_"
        );
        assert_eq!(terminal_text_bytes("“", false), "“".as_bytes());
    }

    #[test]
    fn escape_uses_a_win32_key_press_and_release_record() {
        assert_eq!(
            win32_input_escape_bytes(Modifiers::empty()),
            b"\x1b[27;1;27;1;0;1_\x1b[27;1;27;0;0;1_"
        );
    }

    #[test]
    fn automatic_retry_cancel_uses_a_win32_ctrl_u_record() {
        assert_eq!(
            win32_input_control_bytes(85, 22, 0x08),
            b"\x1b[85;22;0;1;8;1_\x1b[85;22;0;0;8;1_"
        );
    }

    #[test]
    fn win32_escape_preserves_available_modifier_state() {
        assert_eq!(
            win32_input_escape_bytes(Modifiers::CTRL | Modifiers::SHIFT),
            b"\x1b[27;1;27;1;24;1_\x1b[27;1;27;0;24;1_"
        );
    }

    #[test]
    fn selection_edit_moves_to_the_range_then_backspaces_it() {
        let plan = muxdock_ui::SelectionEditPlan {
            move_left: 2,
            backspaces: 3,
        };

        assert_eq!(
            selection_edit_bytes(plan, false, false),
            b"\x1b[D\x1b[D\x7f\x7f\x7f"
        );
        assert_eq!(
            selection_edit_bytes(plan, true, false),
            b"\x1bOD\x1bOD\x7f\x7f\x7f"
        );
    }

    #[test]
    fn win32_selection_edit_separates_repeated_key_records() {
        let plan = muxdock_ui::SelectionEditPlan {
            move_left: 1,
            backspaces: 2,
        };

        assert_eq!(
            selection_edit_bytes(plan, false, true),
            b"\x1b[37;75;0;1;256;1_\x1b[37;75;0;0;256;1_\x1b[8;14;8;1;0;1_\x1b[8;14;8;0;0;1_\x1b[8;14;8;1;0;1_\x1b[8;14;8;0;0;1_"
        );
    }
}
