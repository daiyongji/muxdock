use iced::Task;
use iced::keyboard;
use muxdock_core::MutexExt;
use muxdock_core::dock::SplitDir;

use crate::{Message, MuxDockApp, NativeOverlayInput, NativeOverlayIntent, SideViewKind, input};

const TERMINAL_FONT_STEP_PT: f32 = 0.5;

/// Pure clamp decision for a relative terminal-font change. Kept free-standing so
/// it is unit-testable without constructing a `MuxDockApp`.
fn next_terminal_font_size(size_pt: f32, delta: i32) -> f32 {
    let delta = i16::try_from(delta).unwrap_or_else(|_| {
        if delta.is_negative() {
            i16::MIN
        } else {
            i16::MAX
        }
    });
    let delta = f32::from(delta) * TERMINAL_FONT_STEP_PT;
    (size_pt + delta).clamp(
        muxdock_core::settings::FONT_SIZE_MIN,
        muxdock_core::settings::FONT_SIZE_MAX,
    )
}

/// Which direction a Tab keystroke should move keyboard focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TabFocus {
    Next,
    Previous,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SelectionEditIntent {
    Delete,
    Cut,
}

fn selection_edit_intent(
    key: &keyboard::Key,
    modifiers: keyboard::Modifiers,
) -> Option<SelectionEditIntent> {
    if modifiers.control()
        && !modifiers.shift()
        && !modifiers.alt()
        && !modifiers.logo()
        && matches!(key, keyboard::Key::Character(value) if value.eq_ignore_ascii_case("x"))
    {
        return Some(SelectionEditIntent::Cut);
    }

    if !modifiers.control()
        && !modifiers.shift()
        && !modifiers.alt()
        && !modifiers.logo()
        && matches!(
            key,
            keyboard::Key::Named(keyboard::key::Named::Backspace | keyboard::key::Named::Delete)
        )
    {
        return Some(SelectionEditIntent::Delete);
    }

    None
}

/// A terminal selection/clipboard chord.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClipboardChord {
    Copy,
    Interrupt,
    Paste,
    SelectAll,
}

/// Resolve the terminal selection/clipboard chords.
///
/// These are agent-host conventions (muxdock is not a generic terminal):
/// Ctrl+C copies the selection and is otherwise a no-op (it never sends ETX —
/// see the SIGINT note in the handler), Ctrl+Shift+C always sends ETX
/// (SIGINT), Ctrl+V / Ctrl+Shift+V paste, Ctrl+Shift+A selects all. Bare Ctrl+A is left for
/// the PTY (readline beginning-of-line). With `command_key_clipboard` (macOS)
/// Cmd+C, Cmd+V and Cmd+A also copy, paste and select all; Ctrl+V stays a
/// paste alias because Claude Code users paste images with it.
fn clipboard_chord(
    key: &keyboard::Key,
    modifiers: keyboard::Modifiers,
    command_key_clipboard: bool,
) -> Option<ClipboardChord> {
    let keyboard::Key::Character(value) = key else {
        return None;
    };
    if modifiers.alt() {
        return None;
    }
    let key = value.to_ascii_lowercase();
    let shift = modifiers.shift();
    if modifiers.control() {
        return match (key.as_str(), shift) {
            ("c", false) => Some(ClipboardChord::Copy),
            ("c", true) => Some(ClipboardChord::Interrupt),
            ("v", _) => Some(ClipboardChord::Paste),
            ("a", true) => Some(ClipboardChord::SelectAll),
            _ => None,
        };
    }
    if command_key_clipboard && modifiers.logo() && !shift {
        return match key.as_str() {
            "c" => Some(ClipboardChord::Copy),
            "v" => Some(ClipboardChord::Paste),
            "a" => Some(ClipboardChord::SelectAll),
            _ => None,
        };
    }
    None
}

/// Whether a Cmd+character press must stay out of the PTY. macOS terminals
/// send nothing for an unbound Cmd shortcut; forwarding its text typed the
/// bare letter (Cmd+V typed "v").
fn command_key_is_swallowed(
    key: &keyboard::Key,
    modifiers: keyboard::Modifiers,
    command_key_clipboard: bool,
) -> bool {
    command_key_clipboard && modifiers.logo() && matches!(key, keyboard::Key::Character(_))
}

/// Pure decision: while a modal dialog is open, Tab cycles focus forward and
/// Shift+Tab backward between its fields (iced has no built-in focus
/// traversal). Returns `None` outside a modal or for any non-Tab key, so the
/// caller falls through to normal key routing (chords, PTY, …) — notably so
/// Tab still reaches the PTY for shell completion when no modal is open.
fn tab_focus(
    key: &keyboard::Key,
    modifiers: keyboard::Modifiers,
    modal_open: bool,
) -> Option<TabFocus> {
    if !modal_open || !matches!(key, keyboard::Key::Named(keyboard::key::Named::Tab)) {
        return None;
    }
    Some(if modifiers.shift() {
        TabFocus::Previous
    } else {
        TabFocus::Next
    })
}

fn terminal_key_bytes(
    key: &keyboard::Key,
    modifiers: keyboard::Modifiers,
    text: Option<&str>,
    decckm: bool,
    win32_input_mode: bool,
    location: keyboard::Location,
) -> Option<Vec<u8>> {
    if win32_input_mode && matches!(key, keyboard::Key::Named(keyboard::key::Named::Escape)) {
        Some(crate::terminal_handler::win32_input_escape_bytes(modifiers))
    } else {
        input::key_to_bytes(key, modifiers, text, decckm, location)
    }
}

/// Codex's mention search owns plain Left/Right for filter selection, even
/// while its caret remains in the draft. Its textarea also accepts Ctrl+B/F
/// for the same non-destructive cursor movement. Only use that alias when
/// the current live screen proves that this exact popup owns the input.
fn codex_mentions_cursor_bytes(
    key: &keyboard::Key,
    modifiers: keyboard::Modifiers,
    text: Option<&str>,
    tool: muxdock_core::tool::ToolKind,
    screen: &muxdock_core::vt::screen::ScreenBuffer,
    state: &muxdock_ui::TerminalState,
) -> Option<Vec<u8>> {
    let (virtual_key, scan_code, control_char) = match key {
        keyboard::Key::Named(keyboard::key::Named::ArrowLeft) => (66, 48, 2),
        keyboard::Key::Named(keyboard::key::Named::ArrowRight) => (70, 33, 6),
        _ => return None,
    };
    if tool != muxdock_core::tool::ToolKind::Codex
        || !modifiers.is_empty()
        // NumLock-on Numpad4/6 may be reported as named arrows with digit
        // text. Preserve that text rather than turning it into navigation.
        || text.is_some_and(|value| !value.is_empty())
        || state.scroll_back != 0
        || state.preedit.is_some()
        || state.find.is_some()
        || !codex_mentions_at_caret(screen)
    {
        return None;
    }
    if screen.modes().win32_input_mode {
        // VK_B/F, Set-1 scan B/F, UnicodeChar Ctrl+B/F, LEFT_CTRL_PRESSED.
        // A release prevents ConPTY from coalescing repeated cursor steps.
        Some(
            format!(
                "\x1b[{virtual_key};{scan_code};{control_char};1;8;1_\x1b[{virtual_key};{scan_code};{control_char};0;8;1_"
            )
            .into_bytes(),
        )
    } else {
        Some(vec![control_char])
    }
}

fn codex_mentions_at_caret(screen: &muxdock_core::vt::screen::ScreenBuffer) -> bool {
    if !screen.cursor_visible() || screen.modes().synchronized_output {
        return false;
    }
    let cursor_row = screen.cursor_row();
    // Codex indents wrapped composer rows by two columns. Walk only a
    // contiguous non-empty indented block back to its prompt; a blank row,
    // transcript row or popup header is a boundary, never guessed editor text.
    let mut prompt_row = cursor_row;
    while !screen
        .row_text(prompt_row)
        .trim_start_matches(' ')
        .starts_with("› ")
    {
        let row = screen.row_text(prompt_row);
        if prompt_row == 0 || !row.starts_with("  ") || row.trim().is_empty() {
            return false;
        }
        prompt_row -= 1;
    }
    let draft = screen.row_text(prompt_row);
    let indentation = draft.chars().take_while(|ch| *ch == ' ').count();
    let minimum_column = if prompt_row == cursor_row {
        indentation + 2
    } else {
        2
    };
    if usize::from(screen.cursor_col()) < minimum_column
        || !(prompt_row..=cursor_row).any(|row| screen.row_text(row).contains('@'))
    {
        return false;
    }
    let has_filters = |row: &str| {
        row.contains("All Results") && row.contains("Filesystem Only") && row.contains("Plugins")
    };
    let normalized = |row: u16| {
        screen
            .row_text(row)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
    };
    let previous_prompt_row = (0..prompt_row)
        .rev()
        .find(|row| screen.row_text(*row).trim_start().starts_with("› "));

    // Codex has shipped several popup layouts. Require the live `Mentions`
    // title and the filter row, but do not depend on the descriptive line or
    // the exact footer wording: a compact three-option popup is still the
    // same editor-owned surface. The contiguous composer block above keeps
    // historical transcript text from authorizing the rewrite.
    if let Some(footer) = (0..prompt_row)
        .rev()
        .find(|row| !screen.row_text(*row).trim().is_empty())
        && let Some(title) = (0..footer)
            .rev()
            .take_while(|row| !screen.row_text(*row).trim_start().starts_with("› "))
            .find(|row| screen.row_text(*row).trim() == "Mentions")
        && previous_prompt_row.is_none_or(|previous| title > previous)
        && (title + 1..=footer).any(|row| has_filters(&screen.row_text(row)))
    {
        return true;
    }

    // Newer Codex places its popup below the composer and combines the
    // instructions and filters in one footer. Do not match another prompt.
    (cursor_row + 1..screen.size().rows)
        .take_while(|row| !screen.row_text(*row).trim_start().starts_with("› "))
        .any(|row| {
            let row = normalized(row);
            row.starts_with("enter insert · esc close · ←/→ switch search modes ")
                && has_filters(&row)
        })
}

/// Direct agents have no parent shell to resume them. Claude uses Ctrl+_
/// for undo (ADR-0170). On a Codex relay, raw Ctrl+Z can suspend the
/// remote TUI and repaint the draft. Send its F7 undo key (ADR-0305, ADR-0310).
fn agent_ctrl_z_bytes(
    key: &keyboard::Key,
    modifiers: keyboard::Modifiers,
    tool: muxdock_core::tool::ToolKind,
    is_relay: bool,
) -> Option<Vec<u8>> {
    use muxdock_core::tool::ToolKind;
    if modifiers != keyboard::Modifiers::CTRL
        || !matches!(key, keyboard::Key::Character(value) if value.eq_ignore_ascii_case("z"))
    {
        return None;
    }
    match tool {
        ToolKind::ClaudeCode => Some(vec![0x1f]),
        ToolKind::Codex if is_relay => input::key_to_bytes(
            &keyboard::Key::Named(keyboard::key::Named::F7),
            keyboard::Modifiers::empty(),
            None,
            false,
            keyboard::Location::Standard,
        ),
        _ => None,
    }
}

fn palette_captures_window(
    palette_window: Option<iced::window::Id>,
    active_window: Option<iced::window::Id>,
) -> bool {
    palette_window.is_some() && palette_window == active_window
}

impl MuxDockApp {
    /// True when a modal with focusable fields is open, so Tab should cycle
    /// focus instead of being forwarded to the (hidden) focused PTY.
    pub(crate) fn modal_captures_tab(&self) -> bool {
        self.location_picker.is_some()
            || self.project_target_picker.is_some()
            || self.project_dialog.is_some()
            || self.ssh_host_dialog.is_some()
            || self.session_history.is_some()
            || self.editing_provider.is_some()
            || self.launch_config.is_some()
            || self.live_share_start.is_some()
            || self.live_share_join.is_some()
            || self
                .active_window_id()
                .is_some_and(|window| self.scheduled_input_overlay_visible_in(window))
            || self.session_connect_dialog_visible_in_active_window()
            || self.close_confirmation_open
    }

    /// The Session Connect dialog is open in the active window (ADR-0267).
    fn session_connect_dialog_visible_in_active_window(&self) -> bool {
        self.active_window_id().is_some_and(|window| {
            self.session_connect_dialog
                .as_ref()
                .is_some_and(|dialog| dialog.window == window)
        })
    }

    pub(crate) fn handle_key_press(
        &mut self,
        key: &keyboard::Key,
        modifiers: keyboard::Modifiers,
        text: Option<&str>,
        location: keyboard::Location,
    ) -> Task<Message> {
        // The app-exit confirmation owns the keyboard. Enter confirms and
        // Escape cancels; no key is forwarded to a terminal behind the modal.
        if self.close_confirmation_open {
            use keyboard::key::{Key, Named};
            return match key {
                Key::Named(Named::Enter) => Task::done(Message::ConfirmAppClose),
                Key::Named(Named::Escape) => Task::done(Message::CancelAppClose),
                _ => Task::none(),
            };
        }

        if self.shared_projects.window.is_some()
            && self.shared_projects.window == self.active_window_id()
        {
            if matches!(key, keyboard::Key::Named(keyboard::key::Named::Escape)) {
                return Task::done(Message::SharedProject(crate::shared_project::Action::Close));
            }
            return match tab_focus(key, modifiers, true) {
                Some(TabFocus::Next) => iced::widget::operation::focus_next(),
                Some(TabFocus::Previous) => iced::widget::operation::focus_previous(),
                None => Task::none(),
            };
        }

        // A subscription replacement can race one already-broadcast ordinary
        // key with a newly-created native hide gate. Re-tag that legacy path
        // against the current exact sequence before any app chord or PTY
        // fallback runs. The normal pending subscription already emits this
        // tagged message directly.
        if let Some((sequence, intent)) = self
            .pending_native_overlay()
            .map(|(sequence, intent)| (sequence, *intent))
        {
            let delivery_window = self.active_window_id().unwrap_or_else(|| intent.window());
            return self.handle_native_overlay_input(
                sequence,
                delivery_window,
                NativeOverlayInput::KeyPressed {
                    key: key.clone(),
                    modifiers,
                    text: text.map(str::to_owned),
                    location,
                },
            );
        }

        // While the palette is open it owns the keyboard: nav keys drive the
        // list, Escape and Ctrl+Shift+P close it, Enter activates the selection,
        // and everything else is swallowed (the focused text_input still receives
        // character input via iced's widget event path, so typing works).
        if palette_captures_window(
            self.palette.as_ref().map(|palette| palette.window),
            self.active_window_id(),
        ) {
            use keyboard::key::{Key, Named};
            if matches!(
                self.shortcut_bindings.chord(key, modifiers, location),
                Some(input::Chord::CommandPalette)
            ) {
                return Task::done(Message::PaletteClose);
            }
            return match key {
                Key::Named(Named::Escape) => Task::done(Message::PaletteClose),
                // Alt+Enter triggers the row's secondary action (open session);
                // plain Enter activates the primary (inject / activate / launch).
                Key::Named(Named::Enter) if modifiers.alt() => {
                    Task::done(Message::PaletteActivateSecondary)
                }
                Key::Named(Named::Enter) => Task::done(Message::PaletteActivate),
                Key::Named(Named::ArrowDown) => Task::done(Message::PaletteMove(true)),
                Key::Named(Named::ArrowUp) => Task::done(Message::PaletteMove(false)),
                _ => Task::none(),
            };
        }

        // Scheduled-input modals own keyboard input only in their source window.
        if let Some(window) = self.active_window_id()
            && self.scheduled_input_overlay_visible_in(window)
        {
            if let Some(message) = self.scheduled_input_shortcut(window, key, modifiers) {
                return Task::done(message);
            }
            return match tab_focus(key, modifiers, true) {
                Some(TabFocus::Next) => iced::widget::operation::focus_next(),
                Some(TabFocus::Previous) => iced::widget::operation::focus_previous(),
                None => Task::none(),
            };
        }

        // The Session Connect dialog owns the keyboard in its window: Escape
        // cancels, Enter applies, and nothing reaches the terminal behind it.
        if self.session_connect_dialog_visible_in_active_window() {
            use keyboard::key::{Key, Named};
            if let Some(dir) = tab_focus(key, modifiers, true) {
                return match dir {
                    TabFocus::Next => iced::widget::operation::focus_next(),
                    TabFocus::Previous => iced::widget::operation::focus_previous(),
                };
            }
            return match key {
                Key::Named(Named::Escape) => Task::done(Message::SessionConnectCancel),
                Key::Named(Named::Enter) => Task::done(Message::SessionConnectApply),
                _ => Task::none(),
            };
        }

        // Provider editor can be opened from inside the full-window Settings
        // page, so it must own input before Settings does. Escape dismisses the
        // topmost dialog and Tab stays within its form.
        if self.editing_provider.is_some() {
            use keyboard::key::{Key, Named};
            if let Some(dir) = tab_focus(key, modifiers, true) {
                return match dir {
                    TabFocus::Next => iced::widget::operation::focus_next(),
                    TabFocus::Previous => iced::widget::operation::focus_previous(),
                };
            }
            return match key {
                Key::Named(Named::Escape) => Task::done(Message::CancelEdit),
                _ => Task::none(),
            };
        }

        // While the Settings overlay is open it owns the keyboard: Ctrl+, closes
        // it, and every other key is swallowed so window chords (zoom, split,
        // focus, new-tab) don't fire behind the modal. The focused text_input still
        // receives character input via iced's widget event path, so typing works.
        // Escape first reverts in-flight drafts, a second Escape closes (combo
        // menus consume their own Escape before this fires).
        if self.settings_overlay.is_some() {
            use keyboard::key::{Key, Named};
            if let Some(id) = self
                .settings_overlay
                .as_ref()
                .and_then(|model| model.state.shortcut_capture)
            {
                return match key {
                    Key::Named(Named::Escape) => Task::done(Message::SettingsShortcutCaptureCancel),
                    Key::Named(Named::Backspace | Named::Delete) => {
                        Task::done(Message::SettingsShortcutDisable(id))
                    }
                    _ => Task::done(Message::SettingsShortcutCaptured(
                        id,
                        input::ShortcutBinding::from_event(key, modifiers, location),
                    )),
                };
            }
            if matches!(
                self.shortcut_bindings.chord(key, modifiers, location),
                Some(input::Chord::OpenSettings)
            ) {
                return Task::done(Message::SettingsClose);
            }
            return match key {
                Key::Named(Named::Escape) => Task::done(Message::SettingsEscape),
                _ => Task::none(),
            };
        }

        // The broker choice must stay inside its modal. In particular, do not
        // forward uncaptured keys to the terminal hidden behind it.
        if self.live_share_start.is_some() {
            use keyboard::key::{Key, Named};
            if let Some(dir) = tab_focus(key, modifiers, true) {
                return match dir {
                    TabFocus::Next => iced::widget::operation::focus_next(),
                    TabFocus::Previous => iced::widget::operation::focus_previous(),
                };
            }
            return match key {
                Key::Named(Named::Escape) => Task::done(Message::LiveShareStartCancel),
                _ => Task::none(),
            };
        }

        // The bearer invite must stay inside its modal. In particular, do not
        // forward uncaptured keys to the terminal hidden behind it.
        if self.live_share_join.is_some() {
            use keyboard::key::{Key, Named};
            if let Some(dir) = tab_focus(key, modifiers, true) {
                return match dir {
                    TabFocus::Next => iced::widget::operation::focus_next(),
                    TabFocus::Previous => iced::widget::operation::focus_previous(),
                };
            }
            return match key {
                Key::Named(Named::Escape) => Task::done(Message::LiveShareJoinCancel),
                _ => Task::none(),
            };
        }

        // The remote location picker is a real modal and owns the keyboard.
        // Character input still reaches the focused text_input through iced's
        // widget path; uncaptured global shortcuts must not fire behind it.
        // On SSH's first step, Up/Down/Enter mirror the command palette. Escape
        // backs out of folder browsing first, then closes the modal.
        if let Some(picker) = self.location_picker.as_ref() {
            use keyboard::key::{Key, Named};
            if let Some(dir) = tab_focus(key, modifiers, true) {
                return match dir {
                    TabFocus::Next => iced::widget::operation::focus_next(),
                    TabFocus::Previous => iced::widget::operation::focus_previous(),
                };
            }
            let ssh_select = picker.kind
                == muxdock_core::agent_dock::location_picker::PickerKind::Ssh
                && picker.step == muxdock_core::agent_dock::location_picker::PickerStep::Select;
            return match key {
                Key::Named(Named::Escape) => Task::done(Message::LocationPickerEscape),
                Key::Named(Named::ArrowDown) if ssh_select => {
                    Task::done(Message::LocationPickerSshMove(true))
                }
                Key::Named(Named::ArrowUp) if ssh_select => {
                    Task::done(Message::LocationPickerSshMove(false))
                }
                Key::Named(Named::Enter) if ssh_select => {
                    Task::done(Message::LocationPickerSshSubmit)
                }
                _ => Task::none(),
            };
        }

        // Catalog/history overlays own uncaptured keyboard events so global
        // split, zoom, new-tab, and settings chords cannot fire behind them.
        if self.project_target_picker.is_some()
            || self.project_dialog.is_some()
            || self.ssh_host_dialog.is_some()
            || self.session_history.is_some()
        {
            use keyboard::key::{Key, Named};
            if let Some(dir) = tab_focus(key, modifiers, true) {
                return match dir {
                    TabFocus::Next => iced::widget::operation::focus_next(),
                    TabFocus::Previous => iced::widget::operation::focus_previous(),
                };
            }
            return match key {
                Key::Named(Named::Escape) if self.project_target_picker.is_some() => {
                    Task::done(Message::ProjectTargetClose)
                }
                Key::Named(Named::Escape) if self.project_dialog.is_some() => {
                    Task::done(Message::ProjectDialogClose)
                }
                Key::Named(Named::Escape) if self.ssh_host_dialog.is_some() => {
                    Task::done(Message::SshHostClose)
                }
                Key::Named(Named::Escape) if self.session_history.is_some() => {
                    Task::done(Message::SessionHistoryClose)
                }
                _ => Task::none(),
            };
        }

        // Read-only overlays own every key while visible. Escape dismisses the
        // exact visible slot; all other keys remain frozen instead of reaching
        // the PTY behind it.
        if self.show_shortcuts {
            if matches!(key, keyboard::Key::Named(keyboard::key::Named::Escape))
                && let Some(window) = self.active_window_id().or(self.main_window)
            {
                self.dismiss_visible_native_overlay_slot(NativeOverlayIntent::Shortcuts { window });
            }
            return Task::none();
        }
        if let Some(menu) = self.launcher.visible_menu().map(|(_, menu)| menu) {
            if matches!(key, keyboard::Key::Named(keyboard::key::Named::Escape))
                && let Some(window) = self.active_window_id().or(self.main_window)
            {
                self.dismiss_visible_native_overlay_slot(NativeOverlayIntent::Launcher {
                    window,
                    menu,
                });
            }
            return Task::none();
        }
        let visible_context_menu = self
            .active_window_id()
            .and_then(|window| self.visible_context_menu_intent_for_window(window));
        if let Some(intent) = visible_context_menu {
            if matches!(key, keyboard::Key::Named(keyboard::key::Named::Escape)) {
                self.dismiss_visible_native_overlay_slot(intent);
            }
            return Task::none();
        }

        // Tab / Shift+Tab cycles focus between a modal's fields. A focused
        // text_input leaves Tab uncaptured, so it arrives here via the global
        // `event::listen()` subscription; without this it would be forwarded
        // to the hidden PTY as 0x09 and focus would never move.
        if let Some(dir) = tab_focus(key, modifiers, self.modal_captures_tab()) {
            return match dir {
                TabFocus::Next => iced::widget::operation::focus_next(),
                TabFocus::Previous => iced::widget::operation::focus_previous(),
            };
        }

        // Window-level chords first.
        if let Some(action) = self.shortcut_bindings.chord(key, modifiers, location) {
            match action {
                input::Chord::SplitHorizontal => self.split_focused(SplitDir::Horizontal),
                input::Chord::SplitVertical => self.split_focused(SplitDir::Vertical),
                input::Chord::CloseFocused => self.close_focused(),
                input::Chord::FocusLeft => {
                    self.focus_neighbour(SplitDir::Horizontal, false);
                }
                input::Chord::FocusRight => {
                    self.focus_neighbour(SplitDir::Horizontal, true);
                }
                input::Chord::FocusUp => self.focus_neighbour(SplitDir::Vertical, false),
                input::Chord::FocusDown => self.focus_neighbour(SplitDir::Vertical, true),
                input::Chord::ToggleSidePanel => {
                    return Task::done(Message::ToggleSidePanel(SideViewKind::Projects));
                }
                input::Chord::FontIncrease => {
                    return self.apply_terminal_zoom(self.focused_session_idx(), 1);
                }
                input::Chord::FontDecrease => {
                    return self.apply_terminal_zoom(self.focused_session_idx(), -1);
                }
                input::Chord::FontReset => {
                    return self.reset_terminal_zoom(self.focused_session_idx());
                }
                input::Chord::NewTab => return Task::done(Message::NewTab),
                input::Chord::CommandPalette => return Task::done(Message::PaletteOpen),
                input::Chord::OpenSettings => return Task::done(Message::SettingsOpen),
            }

            return Task::none();
        }

        // Selection / clipboard chords; see `clipboard_chord`.
        let command_key_clipboard = self.ui_hints.command_key_clipboard;
        if let Some(chord) = clipboard_chord(key, modifiers, command_key_clipboard) {
            let Some(sidx) = self.focused_session_idx() else {
                return Task::none();
            };
            return match chord {
                ClipboardChord::Copy => {
                    if self
                        .terminal_states
                        .get(&sidx)
                        .is_some_and(|handle| handle.lock_or_recover().selection.is_some())
                    {
                        // An empty payload asks the app handler to consume the
                        // finalized selection snapshot, matching menu Copy.
                        Task::done(Message::TerminalEvent(
                            sidx,
                            muxdock_ui::TerminalEvent::CopyToClipboard(String::new()),
                        ))
                    } else {
                        // No selection: no-op. Ctrl+C never sends ETX in
                        // muxdock — that would abort the focused agent.
                        // SIGINT lives on Ctrl+Shift+C.
                        Task::none()
                    }
                }
                ClipboardChord::Interrupt => {
                    self.clear_selection(sidx);
                    self.queue_terminal_view_input(
                        sidx,
                        muxdock_ui::TerminalEvent::WriteToPty(vec![0x03]),
                    )
                }
                ClipboardChord::Paste => self
                    .queue_terminal_view_input(sidx, muxdock_ui::TerminalEvent::PasteFromClipboard),
                ClipboardChord::SelectAll => {
                    self.select_all_in_session(sidx);
                    Task::none()
                }
            };
        }
        let ctrl = modifiers.control();
        let shift = modifiers.shift();
        let alt = modifiers.alt();

        // Ctrl+F → open find bar
        if ctrl
            && !shift
            && !alt
            && let keyboard::Key::Character(s) = key
            && (s.as_str() == "f" || s.as_str() == "F")
        {
            if let Some(sidx) = self.focused_session_idx() {
                return Task::done(Message::TerminalEvent(
                    sidx,
                    muxdock_ui::TerminalEvent::OpenFind,
                ));
            }
            return Task::none();
        }

        // Escape cancels every not-yet-applied native overlay intent. The
        // intent's visible state is still false while its hide barrier is
        // pending, so this must happen before the normal PTY fallback.
        if matches!(key, keyboard::Key::Named(keyboard::key::Named::Escape)) {
            if self.pending_native_overlay().is_some() {
                // The sequence-tagged event subscription performs the cancel;
                // consume this parallel key path so Escape never reaches PTY.
                return Task::none();
            }
            // Otherwise close the visible find bar, or forward Escape to PTY.
            if let Some(sidx) = self.focused_session_idx() {
                let find_open = self
                    .terminal_states
                    .get(&sidx)
                    .and_then(|h| h.lock().ok().map(|st| st.find.is_some()))
                    .unwrap_or(false);
                if find_open {
                    return Task::done(Message::TerminalEvent(
                        sidx,
                        muxdock_ui::TerminalEvent::CloseFind,
                    ));
                }
            }
        }

        // A held (exited) agent session forwards nothing to its dead PTY:
        // Enter relaunches it in place; every other PTY-bound key is swallowed.
        // Scroll / select / copy / find handled above still work on the frozen
        // output (they ride the widget mouse path or the chord layer).
        if let Some(sidx) = self.focused_session_idx()
            && let Some(Some(session)) = self.sessions.get(sidx)
            && session.exit_state.is_some()
        {
            if matches!(key, keyboard::Key::Named(keyboard::key::Named::Enter)) {
                return Task::done(Message::RelaunchSession(sidx));
            }
            return Task::none();
        }

        // A shared-project tab whose run is over (the session stopped on the
        // Host, or the Host now runs a newer run of it): Enter continues it
        // in this same tab, never a new one (ADR-0278). Other keys could not
        // reach a run that is over, so they are swallowed.
        if let Some(sidx) = self.focused_session_idx()
            && let Some(Some(session)) = self.sessions.get(sidx)
            && let Some(project) = session.project_share.as_ref()
            && project.revive_plan().is_some()
        {
            if matches!(key, keyboard::Key::Named(keyboard::key::Named::Enter)) {
                return Task::done(Message::SharedProject(
                    crate::shared_project::Action::Revive(sidx),
                ));
            }
            return Task::none();
        }

        // A shared-project tab whose connection is down: Enter retries now
        // with the saved credential instead of waiting for the next attempt
        // (ADR-0230). A connected tab that may not type: Enter asks for its
        // screen back before requesting control (ADR-0235, ADR-0302).
        if let Some(sidx) = self.focused_session_idx()
            && let Some(Some(session)) = self.sessions.get(sidx)
            && let Some(project) = session.project_share.as_ref()
            && !project.can_input()
        {
            if matches!(key, keyboard::Key::Named(keyboard::key::Named::Enter)) {
                project.retry_now();
            }
            return Task::none();
        }

        // Otherwise forward to the focused PTY.
        // While the focused pane is composing via IME, do not forward
        // raw keystrokes to the PTY — the OS owns these keys until it
        // emits a Commit. The widget already captures keyboard events,
        // but this guard catches subscription-path events that arrive
        // before the widget gets a chance.
        if let Some(sidx) = self.focused_session_idx()
            && let Some(handle) = self.terminal_states.get(&sidx)
            && let Ok(st) = handle.lock()
            && st.preedit.is_some()
        {
            return Task::none();
        }
        if let Some(intent) = selection_edit_intent(key, modifiers)
            && let Some(sidx) = self.focused_session_idx()
            && self.edit_codex_selection(sidx, matches!(intent, SelectionEditIntent::Cut))
        {
            return Task::none();
        }
        // Windows-native TUIs that enable DEC mode 9001 cannot reliably decode
        // non-ASCII keyboard text from the legacy console byte path. Preserve
        // control/Alt shortcuts, but route ordinary Unicode through the same
        // mode-aware encoder used for IME commits and paste.
        if !modifiers.control()
            && !modifiers.alt()
            && !modifiers.logo()
            && let Some(text) = text.filter(|value| !value.is_empty() && !value.is_ascii())
            && let Some(idx) = self.focused_session_idx()
        {
            self.write_text_to_session_pty(idx, text);
            return Task::none();
        }
        if command_key_is_swallowed(key, modifiers, command_key_clipboard) {
            return Task::none();
        }
        // Read terminal-controlled input modes. Arrow keys follow DECCKM. A
        // Windows-native TUI (or Windows OpenSSH under ConPTY) that has enabled
        // DEC mode 9001 needs Escape as a serialized Win32 key record: a bare
        // `0x1b` is ignored once that mode becomes active.
        let (decckm, win32_input_mode) = self.focused_key_modes();
        let (tool, is_relay) = self
            .focused_session_idx()
            .and_then(|idx| self.sessions.get(idx))
            .and_then(Option::as_ref)
            .map_or((muxdock_core::tool::ToolKind::Shell, false), |session| {
                (session.tool, session.is_relay())
            });
        let mention_cursor_bytes = self.focused_session_idx().and_then(|idx| {
            if !matches!(
                key,
                keyboard::Key::Named(
                    keyboard::key::Named::ArrowLeft | keyboard::key::Named::ArrowRight
                )
            ) {
                return None;
            }
            let session = self.sessions.get(idx)?.as_ref()?;
            // This compatibility path is for an owned local Codex process;
            // a relayed or remote screen cannot authorize a local rewrite.
            if !matches!(session.dock_target, crate::session::DockTarget::Local)
                || session.pty.is_none()
            {
                return None;
            }
            let state = self.terminal_states.get(&idx)?.lock_or_recover();
            let screen = session.screen.lock_or_recover();
            codex_mentions_cursor_bytes(key, modifiers, text, tool, &screen, &state)
        });
        let bytes = mention_cursor_bytes
            .or_else(|| agent_ctrl_z_bytes(key, modifiers, tool, is_relay))
            .or_else(|| {
                terminal_key_bytes(key, modifiers, text, decckm, win32_input_mode, location)
            });
        if let Some(bytes) = bytes
            && let Some(idx) = self.focused_session_idx()
        {
            self.predict_remote_typing(idx, key, modifiers, text, location);
            self.write_user_input_to_session_pty(idx, &bytes);
        }
        Task::none()
    }

    /// A remote tab shows a typed character at once instead of after the
    /// host's echo, a network round trip later (ADR-0252). Backspace takes
    /// back the last one not yet echoed. Only plain typing at a visible
    /// cursor is drawn; a remote shell's full-screen program (vim, less) and
    /// any chord are left alone.
    fn predict_remote_typing(
        &self,
        idx: usize,
        key: &keyboard::Key,
        modifiers: keyboard::Modifiers,
        text: Option<&str>,
        location: keyboard::Location,
    ) {
        if modifiers.control() || modifiers.alt() || modifiers.logo() {
            return;
        }
        let Some(session) = self.sessions.get(idx).and_then(Option::as_ref) else {
            return;
        };
        let remote = session
            .join_share
            .as_ref()
            .is_some_and(|join| join.phase() == crate::live_share::JoinSharePhase::Active)
            || session
                .project_share
                .as_ref()
                .is_some_and(|project| !project.offline() && project.can_input());
        if !remote {
            return;
        }
        let Some(handle) = self.terminal_states.get(&idx) else {
            return;
        };
        if matches!(key, keyboard::Key::Named(keyboard::key::Named::Backspace)) {
            // A deleted character should vanish at once; deleting felt the
            // slowest of all (2026-11-30).
            let mut state = handle.lock_or_recover();
            let screen = session.screen.lock_or_recover();
            let full_screen_shell =
                session.tool == muxdock_core::tool::ToolKind::Shell && screen.on_alt_screen();
            if !full_screen_shell && screen.cursor_visible() {
                state.predict_erase(&screen, std::time::Instant::now());
            }
            drop(screen);
            drop(state);
            return;
        }
        let typing = match key {
            keyboard::Key::Character(_) | keyboard::Key::Named(keyboard::key::Named::Space) => true,
            // NumLock digits arrive as navigation keys carrying their text.
            keyboard::Key::Named(_) => location == keyboard::Location::Numpad,
            keyboard::Key::Unidentified => false,
        };
        let Some(text) =
            text.filter(|text| typing && !text.is_empty() && !text.chars().any(char::is_control))
        else {
            return;
        };
        // State before screen, the order the renderer takes them.
        let mut state = handle.lock_or_recover();
        let screen = session.screen.lock_or_recover();
        let full_screen_shell =
            session.tool == muxdock_core::tool::ToolKind::Shell && screen.on_alt_screen();
        if full_screen_shell || !screen.cursor_visible() {
            return;
        }
        state.predict_typed(
            text,
            (screen.cursor_row(), screen.cursor_col()),
            screen.revision().visual_revision(),
            std::time::Instant::now(),
        );
    }

    /// Apply an absolute terminal font size without changing iced's interface
    /// scale. Rebuilds the shared terminal glyph system, resizes PTYs, and
    /// persists `[font].size`.
    pub(crate) fn apply_terminal_font_size(&mut self, size_pt: f32) -> Task<Message> {
        let previous = self.font_config.size_pt;
        let size_pt = size_pt.clamp(
            muxdock_core::settings::FONT_SIZE_MIN,
            muxdock_core::settings::FONT_SIZE_MAX,
        );
        self.font_config.size_pt = size_pt;
        if (size_pt - previous).abs() <= f32::EPSILON {
            return Task::none();
        }
        if self.rebuild_font_system() {
            let size = self.win().window_size;
            // TODO(N10): best-effort window id; replace once iced tags untagged
            // events with the originating window::Id (see spec 2026-05-26-window-routing-design).
            if let Some(id) = self
                .main_window
                .or_else(|| self.windows.keys().next().copied())
            {
                self.handle_window_resize_for(id, size);
            }
            let settings = muxdock_platform::FileSettings::new();
            if let Err(error) = settings.write_field(
                muxdock_core::settings::FieldId::FontSize,
                &muxdock_core::settings::FieldValue::Float(f64::from(size_pt)),
            ) {
                eprintln!("[muxdock] terminal font size persistence failed: {error}");
            }
        } else {
            self.font_config.size_pt = previous;
        }
        Task::none()
    }

    /// Apply a relative terminal font change. One keyboard chord or wheel
    /// notch is a 0.5 pt step; multi-notch wheel events pass larger deltas.
    pub(crate) fn apply_terminal_font_delta(&mut self, delta: i32) -> Task<Message> {
        self.apply_terminal_font_size(next_terminal_font_size(self.font_config.size_pt, delta))
    }

    /// Ctrl+wheel or Ctrl+=/- over a pane. A Live Share relay pane zooms only
    /// itself; any other pane changes the global terminal font. Routing a
    /// relay zoom to the global font let a capped relay pane silently grow
    /// every local pane (ADR-0216).
    pub(crate) fn apply_terminal_zoom(
        &mut self,
        session_idx: Option<usize>,
        steps: i32,
    ) -> Task<Message> {
        if let Some(state) = self.relay_terminal_state(session_idx) {
            state.lock_or_recover().zoom_relay(steps);
            return Task::none();
        }
        self.apply_terminal_font_delta(steps)
    }

    /// Ctrl+0 over a pane: a relay pane returns to its unpanned full-grid
    /// fit; any other pane resets the global terminal font.
    pub(crate) fn reset_terminal_zoom(&mut self, session_idx: Option<usize>) -> Task<Message> {
        if let Some(state) = self.relay_terminal_state(session_idx) {
            state.lock_or_recover().reset_relay_view();
            return Task::none();
        }
        self.apply_terminal_font_size(muxdock_render::FontConfig::default().size_pt)
    }

    fn relay_terminal_state(
        &self,
        session_idx: Option<usize>,
    ) -> Option<muxdock_ui::TerminalStateHandle> {
        let idx = session_idx?;
        let session = self.sessions.get(idx)?.as_ref()?;
        if !session.is_relay() {
            return None;
        }
        self.terminal_states.get(&idx).cloned()
    }
}

#[cfg(test)]
mod tests {
    use iced::keyboard::{self, key::Named};

    use super::{
        ClipboardChord, SelectionEditIntent, TabFocus, agent_ctrl_z_bytes, clipboard_chord,
        codex_mentions_at_caret, codex_mentions_cursor_bytes, command_key_is_swallowed,
        next_terminal_font_size, palette_captures_window, selection_edit_intent, tab_focus,
        terminal_key_bytes,
    };
    use muxdock_core::settings::{FONT_SIZE_MAX, FONT_SIZE_MIN};
    use muxdock_core::tool::ToolKind;
    use muxdock_core::vt::{ScreenBuffer, ScreenSize, VtParser};

    fn relay_terminal(screen: ScreenBuffer) -> crate::session::TerminalSession {
        use std::sync::{Arc, Mutex, atomic::AtomicBool};
        let screen = Arc::new(Mutex::new(screen));
        crate::session::TerminalSession {
            terminal_runtime: crate::session::TerminalRuntime::new(Arc::clone(&screen)),
            screen,
            writer: Arc::new(Mutex::new(Box::new(std::io::sink()))),
            profile_id: String::new(),
            profile_name: "relay".into(),
            tool: ToolKind::ClaudeCode,
            cwd: String::new(),
            program: String::new(),
            adapter: Arc::new(Mutex::new(muxdock_core::agent::AgentAdapter::Shell)),
            pty: None,
            exited: Arc::new(AtomicBool::new(false)),
            exit_watch_armed: true,
            session_entry_id: None,
            dock_target: crate::dock_target_from_project(None),
            started_at: std::time::SystemTime::UNIX_EPOCH,
            activity: Arc::new(crate::session::SessionActivity::default()),
            exit_state: None,
            relaunch: None,
            live_share: None,
            live_share_connecting: false,
            join_share: Some(crate::live_share::JoinShareController::detached_for_test()),
            project_share: None,
        }
    }

    struct Capture(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    #[allow(clippy::unwrap_used)]
    impl std::io::Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// A focused tab at a "> " prompt whose writer records what is sent.
    #[allow(clippy::unwrap_used)]
    fn typing_tab(
        relay: bool,
        host: &str,
    ) -> (
        crate::MuxDockApp,
        muxdock_ui::TerminalStateHandle,
        std::sync::Arc<std::sync::Mutex<Vec<u8>>>,
    ) {
        use std::sync::{Arc, Mutex};
        let mut app = crate::MuxDockApp::new_inner();
        let idx = app.sessions.len();
        let mut parser = VtParser::new(ScreenBuffer::new(ScreenSize { cols: 80, rows: 24 }));
        parser.feed(host.as_bytes());
        let mut session = relay_terminal(parser.into_sink());
        if !relay {
            session.join_share = None;
        }
        let sent = Arc::new(Mutex::new(Vec::new()));
        session.writer = Arc::new(Mutex::new(Box::new(Capture(Arc::clone(&sent)))));
        app.sessions.push(Some(session));
        let window = app.active_window_id().unwrap();
        let win = app.windows.get_mut(&window).unwrap();
        let root = win.tree.root();
        win.tree
            .insert_tab(root, 0, crate::session::term_view(idx))
            .unwrap();
        let state: muxdock_ui::TerminalStateHandle = Arc::default();
        app.terminal_states.insert(idx, Arc::clone(&state));
        (app, state, sent)
    }

    #[allow(clippy::needless_pass_by_value)]
    fn type_key(app: &mut crate::MuxDockApp, key: keyboard::Key, text: Option<&str>) {
        drop(app.handle_key_press(
            &key,
            keyboard::Modifiers::empty(),
            text,
            keyboard::Location::Standard,
        ));
    }

    /// 2026-11-30: typing into a remote tab waited a network round trip per
    /// letter. Every key still goes to the host at once, and the character
    /// is drawn at the cursor until its echo arrives (ADR-0252).
    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_remote_tab_draws_typed_keys_at_once_and_still_sends_them() {
        use muxdock_core::MutexExt;
        let (mut app, state, sent) = typing_tab(true, "> ");
        for c in ["h", "i"] {
            type_key(&mut app, keyboard::Key::Character(c.into()), Some(c));
        }
        assert_eq!(*sent.lock().unwrap(), b"hi", "no key waits for anything");
        let drawn = |state: &muxdock_ui::TerminalStateHandle| {
            state
                .lock_or_recover()
                .pending_commit
                .as_ref()
                .map(|pending| pending.text.clone())
        };
        assert_eq!(drawn(&state).as_deref(), Some("hi"));
        type_key(&mut app, keyboard::Key::Named(Named::Backspace), None);
        assert_eq!(drawn(&state).as_deref(), Some("h"));
        assert_eq!(
            sent.lock().unwrap().len(),
            3,
            "Backspace still reaches the host"
        );
    }

    /// 2026-11-30: deleting felt slowest of all. An echoed character
    /// vanishes at once on Backspace, and the key still reaches the host.
    #[test]
    #[allow(clippy::unwrap_used)]
    fn backspace_in_a_remote_tab_hides_an_echoed_character_at_once() {
        use muxdock_core::MutexExt;
        let (mut app, state, sent) = typing_tab(true, "> oracle");
        type_key(&mut app, keyboard::Key::Named(Named::Backspace), None);
        assert_eq!(sent.lock().unwrap().len(), 1, "the key still goes out");
        let erase = state.lock_or_recover().pending_erase.clone();
        assert_eq!(
            erase.map(|erase| (erase.col_end, erase.cells)),
            Some((8, 1))
        );
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn a_local_tab_draws_nothing_ahead_of_its_echo() {
        use muxdock_core::MutexExt;
        let (mut app, state, sent) = typing_tab(false, "> ");
        type_key(&mut app, keyboard::Key::Character("h".into()), Some("h"));
        assert_eq!(*sent.lock().unwrap(), b"h");
        assert!(state.lock_or_recover().pending_commit.is_none());
    }

    /// The bug behind ADR-0216: Ctrl+wheel and the font chords in a relay
    /// pane changed the global terminal font, so a relay pane at its cap
    /// silently grew every local pane.
    #[test]
    fn relay_zoom_changes_only_the_relay_pane() {
        use muxdock_core::MutexExt;
        let mut app = crate::MuxDockApp::new_inner();
        let font_before = app.font_config.size_pt;
        let idx = app.sessions.len();
        app.sessions
            .push(Some(relay_terminal(ScreenBuffer::new(ScreenSize {
                cols: 120,
                rows: 40,
            }))));
        let state: muxdock_ui::TerminalStateHandle = std::sync::Arc::default();
        app.terminal_states
            .insert(idx, std::sync::Arc::clone(&state));

        let _ = app.apply_terminal_zoom(Some(idx), 6);
        assert_eq!(state.lock_or_recover().relay_zoom_steps(), 6);
        let _ = app.apply_terminal_zoom(Some(idx), -2);
        assert_eq!(state.lock_or_recover().relay_zoom_steps(), 4);
        assert!((app.font_config.size_pt - font_before).abs() < f32::EPSILON);

        state.lock_or_recover().pan_relay(12, 40);
        let _ = app.reset_terminal_zoom(Some(idx));
        assert_eq!(state.lock_or_recover().relay_zoom_steps(), 0);
        assert_eq!(state.lock_or_recover().relay_pan_col(), 0);
        assert!((app.font_config.size_pt - font_before).abs() < f32::EPSILON);
    }

    /// T37: 重新排版 did nothing in a relay tab (it nudged a PTY the tab
    /// doesn't own); there it now resets the view like Ctrl+0 (ADR-0289).
    #[test]
    #[allow(clippy::unwrap_used)]
    fn reformat_in_a_relay_tab_resets_the_view() {
        use muxdock_core::MutexExt;
        let mut app = crate::MuxDockApp::new_inner();
        let font_before = app.font_config.size_pt;
        let idx = app.sessions.len();
        app.sessions
            .push(Some(relay_terminal(ScreenBuffer::new(ScreenSize {
                cols: 120,
                rows: 40,
            }))));
        let state: muxdock_ui::TerminalStateHandle = std::sync::Arc::default();
        app.terminal_states
            .insert(idx, std::sync::Arc::clone(&state));
        let _ = app.apply_terminal_zoom(Some(idx), 4);
        state.lock_or_recover().pan_relay(12, 40);

        let _ = app.handle_terminal_event(idx, &muxdock_ui::TerminalEvent::Reformat);

        assert_eq!(state.lock_or_recover().relay_zoom_steps(), 0);
        assert_eq!(state.lock_or_recover().relay_pan_col(), 0);
        let session = app.sessions[idx].as_ref().unwrap();
        let size = session.screen.lock_or_recover().size();
        assert_eq!((size.cols, size.rows), (120, 40));
        assert!((app.font_config.size_pt - font_before).abs() < f32::EPSILON);
    }

    #[test]
    fn only_relay_sessions_take_the_pane_local_zoom() {
        let mut app = crate::MuxDockApp::new_inner();
        let idx = app.sessions.len();
        let mut owned = relay_terminal(ScreenBuffer::new(ScreenSize { cols: 80, rows: 24 }));
        owned.join_share = None;
        app.sessions.push(Some(owned));
        app.terminal_states.insert(idx, std::sync::Arc::default());
        assert!(app.relay_terminal_state(Some(idx)).is_none());
        assert!(app.relay_terminal_state(None).is_none());
        assert!(app.relay_terminal_state(Some(idx + 1)).is_none());
    }

    fn codex_mentions_screen() -> VtParser<ScreenBuffer> {
        let mut parser = VtParser::new(ScreenBuffer::new(ScreenSize {
            cols: 120,
            rows: 18,
        }));
        parser.feed(
            concat!(
                "Earlier reply\r\n\r\n",
                "  Mentions\r\n",
                "  Files, directories, plugins, skills and tasks\r\n\r\n",
                "  All Results    Filesystem Only    Plugins\r\n\r\n",
                "  D:\\tools\\图片.png\r\n\r\n",
                "  no matches\r\n\r\n\r\n",
                "  enter/tab insert · esc close · ↑/↓ select · ←/→ filter\r\n\r\n",
                "› 请检查 @D:\\tools\\图片.png",
            )
            .as_bytes(),
        );
        parser
    }

    #[test]
    fn codex_mentions_arrows_move_caret_without_dismissing_or_replacing_text() {
        let parser = codex_mentions_screen();
        let screen = parser.sink();
        let state = muxdock_ui::TerminalState::default();
        let draft_before = screen.row_text(screen.cursor_row());
        for (key, expected) in [(Named::ArrowLeft, 0x02), (Named::ArrowRight, 0x06)] {
            assert_eq!(
                codex_mentions_cursor_bytes(
                    &keyboard::Key::Named(key),
                    keyboard::Modifiers::empty(),
                    None,
                    ToolKind::Codex,
                    screen,
                    &state,
                ),
                Some(vec![expected]),
                "one cursor alias, with no Escape, paste, clear or submit",
            );
        }
        assert_eq!(screen.row_text(screen.cursor_row()), draft_before);
    }

    #[test]
    fn codex_mentions_win32_arrows_use_control_key_press_and_release() {
        let mut parser = codex_mentions_screen();
        parser.feed(b"\x1b[?9001h");
        for (key, expected) in [
            (
                Named::ArrowLeft,
                b"\x1b[66;48;2;1;8;1_\x1b[66;48;2;0;8;1_".as_slice(),
            ),
            (
                Named::ArrowRight,
                b"\x1b[70;33;6;1;8;1_\x1b[70;33;6;0;8;1_".as_slice(),
            ),
        ] {
            assert_eq!(
                codex_mentions_cursor_bytes(
                    &keyboard::Key::Named(key),
                    keyboard::Modifiers::empty(),
                    None,
                    ToolKind::Codex,
                    parser.sink(),
                    &muxdock_ui::TerminalState::default(),
                )
                .as_deref(),
                Some(expected),
            );
        }
    }

    #[test]
    fn codex_mentions_other_tools_modified_keys_and_numlock_text_are_unchanged() {
        let parser = codex_mentions_screen();
        let state = muxdock_ui::TerminalState::default();
        let left = keyboard::Key::Named(Named::ArrowLeft);
        for tool in [ToolKind::ClaudeCode, ToolKind::OpenCode, ToolKind::Shell] {
            assert_eq!(
                codex_mentions_cursor_bytes(
                    &left,
                    keyboard::Modifiers::empty(),
                    None,
                    tool,
                    parser.sink(),
                    &state
                ),
                None
            );
        }
        for modifiers in [
            keyboard::Modifiers::CTRL,
            keyboard::Modifiers::SHIFT,
            keyboard::Modifiers::ALT,
            keyboard::Modifiers::LOGO,
        ] {
            assert_eq!(
                codex_mentions_cursor_bytes(
                    &left,
                    modifiers,
                    None,
                    ToolKind::Codex,
                    parser.sink(),
                    &state
                ),
                None
            );
        }
        assert_eq!(
            codex_mentions_cursor_bytes(
                &left,
                keyboard::Modifiers::empty(),
                Some("4"),
                ToolKind::Codex,
                parser.sink(),
                &state
            ),
            None
        );
        assert_eq!(
            codex_mentions_cursor_bytes(
                &keyboard::Key::Named(Named::ArrowUp),
                keyboard::Modifiers::empty(),
                None,
                ToolKind::Codex,
                parser.sink(),
                &state
            ),
            None
        );
    }

    #[test]
    fn codex_mentions_history_and_incomplete_frames_cannot_rewrite_keys() {
        let mut parser = codex_mentions_screen();
        let mut state = muxdock_ui::TerminalState::default();
        state.scroll_back = 1;
        assert_eq!(
            codex_mentions_cursor_bytes(
                &keyboard::Key::Named(Named::ArrowLeft),
                keyboard::Modifiers::empty(),
                None,
                ToolKind::Codex,
                parser.sink(),
                &state
            ),
            None
        );
        parser.feed(b"\x1b[?25l");
        assert!(!codex_mentions_at_caret(parser.sink()));
        parser.feed(b"\x1b[?25h\x1b[?2026h");
        assert!(!codex_mentions_at_caret(parser.sink()));
        parser.feed(b"\x1b[?2026l");
        assert!(codex_mentions_at_caret(parser.sink()));
    }

    #[test]
    fn codex_mentions_previous_popup_does_not_match_new_plain_prompt() {
        let mut parser = codex_mentions_screen();
        parser.feed("\r\n\r\n› 另一个 @文件.txt".as_bytes());
        assert!(!codex_mentions_at_caret(parser.sink()));
    }

    #[test]
    fn codex_mentions_wrapped_draft_requires_contiguous_indented_rows() {
        let mut parser = codex_mentions_screen();
        parser.feed("\r\n  continuation-图片.png".as_bytes());
        assert!(codex_mentions_at_caret(parser.sink()));
        parser.feed(b"\r\n  more-words");
        assert!(codex_mentions_at_caret(parser.sink()));
        parser.feed("\r\n\r\n  transcript outside the editor".as_bytes());
        assert!(
            !codex_mentions_at_caret(parser.sink()),
            "blank separator ends proven editor block"
        );
    }

    #[test]
    fn codex_mentions_requires_live_prompt_caret_and_complete_popup_identity() {
        let mut parser = codex_mentions_screen();
        parser.feed(b"\x1b[15;1H");
        assert!(
            !codex_mentions_at_caret(parser.sink()),
            "caret in protected prompt prefix"
        );
        parser.feed(b"\x1b[15;12H\x1b[3;1H\x1b[2K\x1b[15;12H");
        assert!(
            !codex_mentions_at_caret(parser.sink()),
            "missing exact Mentions title"
        );
        parser.feed(b"\x1b[3;1HMentions\x1b[6;1H\x1b[2KAll Results\x1b[15;12H");
        assert!(
            !codex_mentions_at_caret(parser.sink()),
            "missing filter choices"
        );
    }

    #[test]
    fn codex_mentions_combined_footer_below_composer_is_supported() {
        let mut parser = VtParser::new(ScreenBuffer::new(ScreenSize {
            cols: 130,
            rows: 12,
        }));
        parser.feed(concat!(
            "\r\n› @sa\r\n\r\n",
            "  Sample Plugin  Plugin with skills and an MCP server\r\n\r\n\r\n",
            "  enter insert · esc close · ←/→ switch search modes    [All Results]   Filesystem Only    Plugins",
            "\x1b[2;6H",
        ).as_bytes());
        assert!(codex_mentions_at_caret(parser.sink()));
        parser.feed("\x1b[5;1H› 别的输入 @x\x1b[2;6H".as_bytes());
        assert!(
            !codex_mentions_at_caret(parser.sink()),
            "never cross a second composer"
        );
    }

    #[test]
    fn codex_mentions_compact_three_option_popup_is_supported() {
        let mut parser = VtParser::new(ScreenBuffer::new(ScreenSize {
            cols: 100,
            rows: 10,
        }));
        parser.feed(
            concat!(
                "  Mentions\r\n",
                "  All Results    Filesystem Only    Plugins\r\n",
                "\r\n",
                "› @D:\\tools\\图片.png",
                "\x1b[4;20H",
            )
            .as_bytes(),
        );
        assert!(codex_mentions_at_caret(parser.sink()));
    }

    fn assert_font_size(actual: f32, expected: f32) {
        assert!((actual - expected).abs() <= f32::EPSILON);
    }

    fn character(value: &str) -> keyboard::Key {
        keyboard::Key::Character(value.into())
    }

    #[test]
    fn ctrl_clipboard_chords_hold_on_every_platform() {
        let ctrl = keyboard::Modifiers::CTRL;
        let ctrl_shift = keyboard::Modifiers::CTRL | keyboard::Modifiers::SHIFT;
        for command_key_clipboard in [false, true] {
            let chord =
                |key: &str, mods| clipboard_chord(&character(key), mods, command_key_clipboard);
            assert_eq!(chord("c", ctrl), Some(ClipboardChord::Copy));
            assert_eq!(chord("C", ctrl_shift), Some(ClipboardChord::Interrupt));
            assert_eq!(chord("v", ctrl), Some(ClipboardChord::Paste));
            assert_eq!(chord("V", ctrl_shift), Some(ClipboardChord::Paste));
            assert_eq!(chord("A", ctrl_shift), Some(ClipboardChord::SelectAll));
            // Bare Ctrl+A stays readline beginning-of-line.
            assert_eq!(chord("a", ctrl), None);
            assert_eq!(chord("v", ctrl | keyboard::Modifiers::ALT), None);
        }
    }

    #[test]
    fn command_clipboard_chords_follow_the_platform() {
        let cmd = keyboard::Modifiers::LOGO;
        assert_eq!(
            clipboard_chord(&character("v"), cmd, true),
            Some(ClipboardChord::Paste)
        );
        assert_eq!(
            clipboard_chord(&character("c"), cmd, true),
            Some(ClipboardChord::Copy)
        );
        assert_eq!(
            clipboard_chord(&character("a"), cmd, true),
            Some(ClipboardChord::SelectAll)
        );
        assert_eq!(clipboard_chord(&character("v"), cmd, false), None);
        assert_eq!(
            clipboard_chord(&character("v"), cmd | keyboard::Modifiers::SHIFT, true),
            None
        );
    }

    #[test]
    fn unbound_command_letters_never_type_on_macos() {
        let cmd = keyboard::Modifiers::LOGO;
        assert!(command_key_is_swallowed(&character("w"), cmd, true));
        assert!(!command_key_is_swallowed(&character("w"), cmd, false));
        assert!(!command_key_is_swallowed(
            &character("w"),
            keyboard::Modifiers::empty(),
            true
        ));
        assert!(!command_key_is_swallowed(
            &keyboard::Key::Named(Named::ArrowLeft),
            cmd,
            true
        ));
    }

    #[test]
    fn tab_in_modal_focuses_next() {
        let tab = keyboard::Key::Named(Named::Tab);
        assert_eq!(
            tab_focus(&tab, keyboard::Modifiers::empty(), true),
            Some(TabFocus::Next)
        );
    }

    #[test]
    fn shift_tab_in_modal_focuses_previous() {
        let tab = keyboard::Key::Named(Named::Tab);
        assert_eq!(
            tab_focus(&tab, keyboard::Modifiers::SHIFT, true),
            Some(TabFocus::Previous)
        );
    }

    #[test]
    fn tab_without_modal_is_ignored() {
        let tab = keyboard::Key::Named(Named::Tab);
        assert_eq!(tab_focus(&tab, keyboard::Modifiers::empty(), false), None);
    }

    #[test]
    fn non_tab_key_in_modal_is_ignored() {
        let enter = keyboard::Key::Named(Named::Enter);
        assert_eq!(tab_focus(&enter, keyboard::Modifiers::empty(), true), None);
        let a = keyboard::Key::Character("a".into());
        assert_eq!(tab_focus(&a, keyboard::Modifiers::empty(), true), None);
    }

    #[test]
    fn palette_captures_only_its_active_source_window() {
        let palette = iced::window::Id::unique();
        let other = iced::window::Id::unique();

        assert!(palette_captures_window(Some(palette), Some(palette)));
        assert!(!palette_captures_window(Some(palette), Some(other)));
        assert!(!palette_captures_window(Some(palette), None));
        assert!(!palette_captures_window(None, Some(other)));
    }

    #[test]
    fn plain_backspace_and_delete_request_a_selection_delete() {
        for key in [
            keyboard::Key::Named(Named::Backspace),
            keyboard::Key::Named(Named::Delete),
        ] {
            assert_eq!(
                selection_edit_intent(&key, keyboard::Modifiers::empty()),
                Some(SelectionEditIntent::Delete)
            );
        }
    }

    #[test]
    fn ctrl_x_requests_a_selection_cut() {
        let x = keyboard::Key::Character("x".into());
        let upper_x = keyboard::Key::Character("X".into());
        assert_eq!(
            selection_edit_intent(&x, keyboard::Modifiers::CTRL),
            Some(SelectionEditIntent::Cut)
        );
        assert_eq!(
            selection_edit_intent(&upper_x, keyboard::Modifiers::CTRL),
            Some(SelectionEditIntent::Cut)
        );
    }

    #[test]
    fn modified_delete_keys_fall_through_to_the_terminal() {
        let backspace = keyboard::Key::Named(Named::Backspace);
        let x = keyboard::Key::Character("x".into());
        assert_eq!(
            selection_edit_intent(&backspace, keyboard::Modifiers::ALT),
            None
        );
        assert_eq!(
            selection_edit_intent(&x, keyboard::Modifiers::CTRL | keyboard::Modifiers::SHIFT),
            None
        );
    }

    #[test]
    fn ctrl_g_uses_production_bel_even_in_win32_mode() {
        let key = keyboard::Key::Character("g".into());
        for win32_input_mode in [false, true] {
            for decckm in [false, true] {
                assert_eq!(
                    terminal_key_bytes(
                        &key,
                        keyboard::Modifiers::CTRL,
                        Some("\x07"),
                        decckm,
                        win32_input_mode,
                        keyboard::Location::Standard,
                    ),
                    Some(vec![0x07]),
                );
            }
        }
    }

    #[test]
    fn claude_ctrl_z_uses_input_undo_in_a_direct_agent_pty() {
        let z = character("z");
        assert_eq!(
            agent_ctrl_z_bytes(&z, keyboard::Modifiers::CTRL, ToolKind::ClaudeCode, false),
            Some(vec![0x1f]),
            "a direct Claude PTY has no parent shell for fg; Ctrl+_ is Claude's undo byte"
        );
        assert_eq!(
            agent_ctrl_z_bytes(&z, keyboard::Modifiers::CTRL, ToolKind::Shell, false),
            None,
            "shell tabs retain native Ctrl+Z job control"
        );
    }

    #[test]
    #[allow(clippy::unwrap_used)]
    fn joined_codex_ctrl_z_after_paste_sends_one_undo_per_press() {
        let (mut app, _, sent) = typing_tab(true, "\x1b[?2004h› ");
        let idx = app.focused_session_idx().unwrap();
        app.sessions[idx].as_mut().unwrap().tool = ToolKind::Codex;
        let draft = "示例段落\n".repeat(100);
        let paste = crate::terminal_handler::terminal_paste_bytes(&draft, true, false, true);
        app.write_user_input_to_session_pty(idx, &paste);
        for _ in 0..3 {
            drop(app.handle_key_press(
                &character("z"),
                keyboard::Modifiers::CTRL,
                Some("\x1a"),
                keyboard::Location::Standard,
            ));
        }
        let bytes = sent.lock().unwrap();
        assert!(bytes.starts_with(&paste));
        assert_eq!(&bytes[paste.len()..], b"\x1b[18~\x1b[18~\x1b[18~");
    }

    #[test]
    fn only_relayed_codex_maps_ctrl_z_to_plain_f7() {
        let ctrl = keyboard::Modifiers::CTRL;
        for z in [character("z"), character("Z")] {
            assert_eq!(
                agent_ctrl_z_bytes(&z, ctrl, ToolKind::Codex, true).as_deref(),
                Some(b"\x1b[18~".as_slice())
            );
            assert_eq!(agent_ctrl_z_bytes(&z, ctrl, ToolKind::Codex, false), None);
            assert_eq!(agent_ctrl_z_bytes(&z, ctrl, ToolKind::OpenCode, true), None);
            assert_eq!(agent_ctrl_z_bytes(&z, ctrl, ToolKind::Shell, true), None);
            assert_eq!(
                agent_ctrl_z_bytes(&z, ctrl, ToolKind::ClaudeCode, true),
                Some(vec![0x1f])
            );
        }
        assert_eq!(
            agent_ctrl_z_bytes(&character("x"), ctrl, ToolKind::Codex, true),
            None
        );
    }

    #[test]
    fn shifted_or_modified_ctrl_z_is_not_rewritten() {
        let z = character("z");
        for modifiers in [
            keyboard::Modifiers::empty(),
            keyboard::Modifiers::ALT,
            keyboard::Modifiers::CTRL | keyboard::Modifiers::SHIFT,
            keyboard::Modifiers::CTRL | keyboard::Modifiers::ALT,
            keyboard::Modifiers::CTRL | keyboard::Modifiers::LOGO,
        ] {
            assert_eq!(
                agent_ctrl_z_bytes(&z, modifiers, ToolKind::ClaudeCode, false),
                None
            );
            assert_eq!(
                agent_ctrl_z_bytes(&z, modifiers, ToolKind::Codex, true),
                None
            );
        }
    }

    #[test]
    fn escape_switches_to_win32_records_only_after_mode_9001() {
        let escape = keyboard::Key::Named(Named::Escape);
        let legacy = terminal_key_bytes(
            &escape,
            keyboard::Modifiers::empty(),
            None,
            false,
            false,
            keyboard::Location::Standard,
        )
        .expect("legacy Escape must encode");
        let win32 = terminal_key_bytes(
            &escape,
            keyboard::Modifiers::empty(),
            None,
            false,
            true,
            keyboard::Location::Standard,
        )
        .expect("Win32-mode Escape must encode");

        assert_eq!(legacy, b"\x1b");
        assert_eq!(win32, b"\x1b[27;1;27;1;0;1_\x1b[27;1;27;0;0;1_");
    }

    #[test]
    fn terminal_font_increments_within_range() {
        assert_font_size(next_terminal_font_size(14.0, 1), 14.5);
        assert_font_size(next_terminal_font_size(14.0, -2), 13.0);
    }

    #[test]
    fn terminal_font_clamps_at_max() {
        assert_font_size(next_terminal_font_size(FONT_SIZE_MAX, 1), FONT_SIZE_MAX);
        assert_font_size(
            next_terminal_font_size(FONT_SIZE_MAX - 0.5, 5),
            FONT_SIZE_MAX,
        );
    }

    #[test]
    fn terminal_font_clamps_at_min() {
        assert_font_size(next_terminal_font_size(FONT_SIZE_MIN, -1), FONT_SIZE_MIN);
        assert_font_size(
            next_terminal_font_size(FONT_SIZE_MIN + 0.5, -5),
            FONT_SIZE_MIN,
        );
    }

    #[test]
    fn terminal_font_multi_notch_delta_lands_correctly() {
        assert_font_size(next_terminal_font_size(14.0, 3), 15.5);
        assert_font_size(next_terminal_font_size(14.0, -5), 11.5);
    }
}
