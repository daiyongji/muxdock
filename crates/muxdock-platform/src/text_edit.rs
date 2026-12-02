//! Native platform affordances for MuxDock-owned text editing widgets.
//!
//! The editable surface remains owned by iced. On Windows, only the transient
//! context menu is native; no child `HWND` is created for the input itself.

/// An editing command selected from a platform text-input context menu.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextEditCommand {
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    Delete,
    SelectAll,
}

/// Enabled state for the standard text-edit context-menu commands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // Each bool maps to one independent Win32 menu item.
pub struct TextEditMenuState {
    pub can_undo: bool,
    pub can_redo: bool,
    pub can_cut: bool,
    pub can_copy: bool,
    pub can_paste: bool,
    pub can_delete: bool,
    pub can_select_all: bool,
}

/// Localized labels supplied by the UI layer.
#[derive(Debug, Clone, Copy)]
pub struct TextEditMenuLabels<'a> {
    pub undo: &'a str,
    pub redo: &'a str,
    pub cut: &'a str,
    pub copy: &'a str,
    pub paste: &'a str,
    pub delete: &'a str,
    pub select_all: &'a str,
}

/// Whether this platform provides the native text-edit context menu.
#[must_use]
pub const fn native_text_edit_context_menu_available() -> bool {
    imp::AVAILABLE
}

/// Whether classic Windows editing aliases such as Shift+Insert should apply.
#[must_use]
pub const fn windows_text_edit_shortcuts() -> bool {
    imp::AVAILABLE
}

/// Show the platform text-edit menu at the current pointer position.
///
/// Returns `None` when the menu is cancelled, unavailable, or cannot be shown.
#[must_use]
pub fn show_text_edit_context_menu(
    state: TextEditMenuState,
    labels: TextEditMenuLabels<'_>,
) -> Option<TextEditCommand> {
    imp::show(state, labels)
}

// Only the Windows menu reports command ids.
#[cfg_attr(not(windows), allow(dead_code))]
fn command_from_id(id: i32) -> Option<TextEditCommand> {
    match id {
        1 => Some(TextEditCommand::Undo),
        2 => Some(TextEditCommand::Redo),
        3 => Some(TextEditCommand::Cut),
        4 => Some(TextEditCommand::Copy),
        5 => Some(TextEditCommand::Paste),
        6 => Some(TextEditCommand::Delete),
        7 => Some(TextEditCommand::SelectAll),
        _ => None,
    }
}

#[cfg(windows)]
mod imp {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::{
        AppendMenuW, CreatePopupMenu, DestroyMenu, GetCursorPos, GetForegroundWindow, HMENU,
        MF_GRAYED, MF_SEPARATOR, MF_STRING, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON,
        TrackPopupMenuEx,
    };
    use windows::core::PCWSTR;

    use super::{TextEditCommand, TextEditMenuLabels, TextEditMenuState, command_from_id};

    pub const AVAILABLE: bool = true;

    struct MenuGuard(HMENU);

    impl Drop for MenuGuard {
        #[allow(unsafe_code)] // Win32 owns the HMENU; destruction is the matching FFI release.
        fn drop(&mut self) {
            let _ = unsafe { DestroyMenu(self.0) };
        }
    }

    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(std::iter::once(0)).collect()
    }

    #[allow(unsafe_code)] // Native popup-menu construction and tracking are Win32 FFI calls.
    fn append_item(menu: HMENU, id: usize, label: &str, shortcut: &str, enabled: bool) -> bool {
        let label = if shortcut.is_empty() {
            label.to_owned()
        } else {
            format!("{label}\t{shortcut}")
        };
        let label = wide(&label);
        let flags = if enabled {
            MF_STRING
        } else {
            MF_STRING | MF_GRAYED
        };
        unsafe { AppendMenuW(menu, flags, id, PCWSTR(label.as_ptr())) }.is_ok()
    }

    #[allow(unsafe_code)] // Native popup-menu construction and tracking are Win32 FFI calls.
    fn append_separator(menu: HMENU) -> bool {
        unsafe { AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()) }.is_ok()
    }

    #[allow(unsafe_code)] // The iced event thread synchronously owns this short-lived Win32 menu.
    pub fn show(
        state: TextEditMenuState,
        labels: TextEditMenuLabels<'_>,
    ) -> Option<TextEditCommand> {
        let owner = unsafe { GetForegroundWindow() };
        if owner.0.is_null() {
            return None;
        }

        let mut point = POINT::default();
        if unsafe { GetCursorPos(&raw mut point) }.is_err() {
            return None;
        }

        let menu = MenuGuard(unsafe { CreatePopupMenu() }.ok()?);
        let built = append_item(menu.0, 1, labels.undo, "Ctrl+Z", state.can_undo)
            && append_item(menu.0, 2, labels.redo, "Ctrl+Y", state.can_redo)
            && append_separator(menu.0)
            && append_item(menu.0, 3, labels.cut, "Ctrl+X", state.can_cut)
            && append_item(menu.0, 4, labels.copy, "Ctrl+C", state.can_copy)
            && append_item(menu.0, 5, labels.paste, "Ctrl+V", state.can_paste)
            && append_item(menu.0, 6, labels.delete, "Del", state.can_delete)
            && append_separator(menu.0)
            && append_item(menu.0, 7, labels.select_all, "Ctrl+A", state.can_select_all);
        if !built {
            return None;
        }

        let flags = (TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY).0;
        let command = unsafe { TrackPopupMenuEx(menu.0, flags, point.x, point.y, owner, None) };
        command_from_id(command.0)
    }
}

#[cfg(not(windows))]
mod imp {
    use super::{TextEditCommand, TextEditMenuLabels, TextEditMenuState};

    pub const AVAILABLE: bool = false;

    pub fn show(
        _state: TextEditMenuState,
        _labels: TextEditMenuLabels<'_>,
    ) -> Option<TextEditCommand> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_command_ids_are_bounded() {
        assert_eq!(command_from_id(1), Some(TextEditCommand::Undo));
        assert_eq!(command_from_id(7), Some(TextEditCommand::SelectAll));
        assert_eq!(command_from_id(0), None);
        assert_eq!(command_from_id(8), None);
    }
}
