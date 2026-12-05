//! Window-scoped synthetic input for Claude Code UI tests (ADR-0268).
//!
//! Posts mouse, wheel and keyboard messages to one window of this process.
//! Unlike [`crate::computer_use`], the real cursor does not move, focus is
//! not taken, and other windows covering this one do not matter.
//! Coordinates are physical client pixels.
//!
//! Every function must run on the window's own thread (inside
//! `iced::window::run`): modifier keys are applied to that thread's keyboard
//! state, which is what winit reads when it handles the posted messages.

use raw_window_handle::RawWindowHandle;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Right,
    Middle,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modifiers {
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

impl Modifiers {
    #[must_use]
    pub const fn any(self) -> bool {
        self.ctrl || self.alt || self.shift
    }
}

/// A key as a Windows virtual-key code, and whether it is an extended key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VirtualKey {
    pub code: u16,
    pub extended: bool,
}

/// The key names a test can press: Enter, Escape, Tab, Backspace, Delete,
/// Insert, Space, the arrows, Home, End, `PageUp`, `PageDown`, F1–F24, and
/// single ASCII letters or digits. Case-insensitive.
#[must_use]
pub fn virtual_key(name: &str) -> Option<VirtualKey> {
    let lower = name.trim().to_ascii_lowercase();
    let (code, extended) = match lower.as_str() {
        "enter" | "return" => (0x0D, false),
        "escape" | "esc" => (0x1B, false),
        "tab" => (0x09, false),
        "backspace" => (0x08, false),
        "delete" | "del" => (0x2E, true),
        "insert" => (0x2D, true),
        "space" => (0x20, false),
        "up" | "arrowup" => (0x26, true),
        "down" | "arrowdown" => (0x28, true),
        "left" | "arrowleft" => (0x25, true),
        "right" | "arrowright" => (0x27, true),
        "home" => (0x24, true),
        "end" => (0x23, true),
        "pageup" => (0x21, true),
        "pagedown" => (0x22, true),
        _ => {
            let function = lower
                .strip_prefix('f')
                .and_then(|number| number.parse::<u16>().ok())
                .filter(|number| (1..=24).contains(number));
            if let Some(number) = function {
                (0x70 + number - 1, false)
            } else {
                let mut chars = lower.chars();
                match (chars.next(), chars.next()) {
                    (Some(c), None) if c.is_ascii_alphanumeric() => {
                        (u16::from(c.to_ascii_uppercase() as u8), false)
                    }
                    _ => return None,
                }
            }
        }
    };
    Some(VirtualKey { code, extended })
}

/// Moves the virtual pointer to `(x, y)` and clicks `count` times.
///
/// # Errors
/// Not a Win32 window, a failed post, or an unsupported platform.
pub fn click(
    window: RawWindowHandle,
    x: i32,
    y: i32,
    button: MouseButton,
    count: u32,
) -> Result<(), String> {
    imp::click(window, x, y, button, count)
}

/// Moves the virtual pointer to `(x, y)` (hover).
///
/// # Errors
/// Not a Win32 window, a failed post, or an unsupported platform.
pub fn hover(window: RawWindowHandle, x: i32, y: i32) -> Result<(), String> {
    imp::hover(window, x, y)
}

/// Turns the wheel at `(x, y)` by `lines` notches; positive scrolls up.
///
/// # Errors
/// Not a Win32 window, a failed post, or an unsupported platform.
pub fn wheel(window: RawWindowHandle, x: i32, y: i32, lines: i32) -> Result<(), String> {
    imp::wheel(window, x, y, lines)
}

/// Types `text` into the window's focused widget, one character event per
/// character.
///
/// # Errors
/// Not a Win32 window, a failed post, or an unsupported platform.
pub fn text(window: RawWindowHandle, text: &str) -> Result<(), String> {
    imp::text(window, text)
}

/// Presses and releases `key`. With modifiers, the window thread's keyboard
/// state shows them held until [`release_modifiers`], which the caller runs
/// after the window has handled the key.
///
/// # Errors
/// Not a Win32 window, a failed post, or an unsupported platform.
pub fn key(window: RawWindowHandle, key: VirtualKey, modifiers: Modifiers) -> Result<(), String> {
    imp::key(window, key, modifiers)
}

/// The window's id for [`capture_client`], which runs off the window thread.
///
/// # Errors
/// Not a Win32 window, or an unsupported platform.
pub fn window_id(window: RawWindowHandle) -> Result<isize, String> {
    imp::window_id(window)
}

/// A window's client area as top-down RGBA pixels.
pub struct ClientCapture {
    pub rgba: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// Captures the client area of window `id` as the desktop composes it,
/// including content other APIs render into it (the native terminal surface),
/// even while other windows cover it. Pixels match the coordinates of
/// [`click`] and the other input functions.
///
/// # Errors
/// The capture failed, or an unsupported platform.
pub fn capture_client(id: isize) -> Result<ClientCapture, String> {
    imp::capture_client(id)
}

/// Clears modifiers [`key`] set on this thread's keyboard state.
///
/// # Errors
/// The keyboard state could not be read or written, or an unsupported
/// platform.
pub fn release_modifiers(modifiers: Modifiers) -> Result<(), String> {
    imp::set_modifiers(modifiers, false)
}

#[cfg(windows)]
mod imp {
    use std::sync::atomic::{AtomicIsize, AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    use raw_window_handle::RawWindowHandle;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, ClientToScreen, CreateCompatibleBitmap,
        CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, ReleaseDC,
        SelectObject,
    };
    use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetKeyboardState, MAPVK_VK_TO_VSC, MapVirtualKeyW, SetKeyboardState,
    };
    use windows::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
    use windows::Win32::UI::WindowsAndMessaging::{GetClientRect, GetWindowRect};
    use windows::Win32::UI::WindowsAndMessaging::{
        PostMessageW, WM_CHAR, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN,
        WM_MBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN,
        WM_SYSKEYUP,
    };

    use super::{ClientCapture, Modifiers, MouseButton, VirtualKey};

    const MK_LBUTTON: usize = 0x0001;
    /// Renders DirectComposition and DirectX content too (Windows 8.1+).
    const PW_RENDERFULLCONTENT: u32 = 2;
    const MK_RBUTTON: usize = 0x0002;
    const MK_MBUTTON: usize = 0x0010;
    const WHEEL_DELTA: i32 = 120;
    /// `Win32_UI_Controls` defines it; that feature is not enabled for one
    /// constant.
    const WM_MOUSELEAVE: u32 = 0x02A3;
    const VK_SHIFT: usize = 0x10;
    const VK_CONTROL: usize = 0x11;
    const VK_MENU: usize = 0x12;
    const VK_LSHIFT: usize = 0xA0;
    const VK_LCONTROL: usize = 0xA2;
    const VK_LMENU: usize = 0xA4;
    /// No layout maps it to a character, so `TranslateMessage` adds no
    /// `WM_CHAR` of its own to the one posted after it.
    const VK_NONE: usize = 0xFF;
    /// How long after a synthetic pointer message a `WM_MOUSELEAVE` is
    /// dropped (see [`install_pointer_guard`]).
    const LEAVE_GUARD_MS: u64 = 1_000;
    const SUBCLASS_ID: usize = 0x4D44_5554; // "MDUT"

    static GUARDED_WINDOW: AtomicIsize = AtomicIsize::new(0);
    static LAST_POINTER_MS: AtomicU64 = AtomicU64::new(0);

    fn now_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |elapsed| {
                u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
            })
    }

    fn hwnd(window: RawWindowHandle) -> Result<HWND, String> {
        let RawWindowHandle::Win32(handle) = window else {
            return Err("not a Win32 window".to_owned());
        };
        Ok(HWND(handle.hwnd.get() as *mut core::ffi::c_void))
    }

    pub fn window_id(window: RawWindowHandle) -> Result<isize, String> {
        Ok(hwnd(window)?.0 as isize)
    }

    #[allow(unsafe_code)] // Win32 FFI: GDI capture of this process's own window.
    pub fn capture_client(id: isize) -> Result<ClientCapture, String> {
        let hwnd = HWND(id as *mut core::ffi::c_void);
        let mut window = RECT::default();
        let mut client = RECT::default();
        let mut origin = POINT { x: 0, y: 0 };
        unsafe {
            GetWindowRect(hwnd, &raw mut window)
                .map_err(|error| format!("GetWindowRect: {error}"))?;
            GetClientRect(hwnd, &raw mut client)
                .map_err(|error| format!("GetClientRect: {error}"))?;
            let _ = ClientToScreen(hwnd, &raw mut origin);
        }
        let (full_w, full_h) = (window.right - window.left, window.bottom - window.top);
        let (left, top) = (origin.x - window.left, origin.y - window.top);
        let (width, height) = (
            client.right.min(full_w - left),
            client.bottom.min(full_h - top),
        );
        if full_w <= 0 || full_h <= 0 || width <= 0 || height <= 0 || left < 0 || top < 0 {
            return Err("the window has no visible client area".to_owned());
        }
        let mut pixels = vec![0u8; usize::try_from(full_w * full_h * 4).unwrap_or(0)];
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: u32::try_from(std::mem::size_of::<BITMAPINFOHEADER>()).unwrap_or(40),
                biWidth: full_w,
                // Negative: top-down rows.
                biHeight: -full_h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let copied = unsafe {
            let screen = GetDC(None);
            let memory = CreateCompatibleDC(Some(screen));
            let bitmap = CreateCompatibleBitmap(screen, full_w, full_h);
            let previous = SelectObject(memory, bitmap.into());
            let printed = PrintWindow(hwnd, memory, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT));
            SelectObject(memory, previous);
            let lines = if printed.as_bool() {
                GetDIBits(
                    memory,
                    bitmap,
                    0,
                    full_h.cast_unsigned(),
                    Some(pixels.as_mut_ptr().cast()),
                    &raw mut info,
                    DIB_RGB_COLORS,
                )
            } else {
                0
            };
            let _ = DeleteObject(bitmap.into());
            let _ = DeleteDC(memory);
            ReleaseDC(None, screen);
            lines
        };
        if copied != full_h {
            return Err("PrintWindow could not capture the window".to_owned());
        }
        let size = |value: i32| usize::try_from(value).unwrap_or(0);
        let (full_w, left, top) = (size(full_w), size(left), size(top));
        let (width, height) = (size(width), size(height));
        let mut rgba = Vec::with_capacity(width * height * 4);
        for row in top..top + height {
            let start = (row * full_w + left) * 4;
            for bgra in pixels[start..start + width * 4].as_chunks::<4>().0 {
                rgba.extend([bgra[2], bgra[1], bgra[0], 255]);
            }
        }
        Ok(ClientCapture {
            rgba,
            width: u32::try_from(width).unwrap_or(0),
            height: u32::try_from(height).unwrap_or(0),
        })
    }

    #[allow(unsafe_code)] // Win32 FFI: post a message to a window of this thread.
    fn post(hwnd: HWND, message: u32, wparam: usize, lparam: isize) -> Result<(), String> {
        unsafe { PostMessageW(Some(hwnd), message, WPARAM(wparam), LPARAM(lparam)) }
            .map_err(|error| format!("PostMessageW: {error}"))
    }

    /// Client coordinates packed as a mouse message's `lParam`.
    fn point_lparam(x: i32, y: i32) -> isize {
        let x = (x & 0xFFFF).cast_unsigned();
        let y = (y & 0xFFFF).cast_unsigned();
        ((y << 16) | x).cast_signed() as isize
    }

    /// A posted move into the window while the real cursor is elsewhere makes
    /// winit call `TrackMouseEvent`, which posts `WM_MOUSELEAVE` at once
    /// because the real cursor is not over the window. iced handles the whole
    /// batch with the final cursor, so the click would land on no widget.
    /// Drop leave messages shortly after synthetic pointer input.
    #[allow(unsafe_code)] // Win32 FFI: subclass this process's own window.
    fn install_pointer_guard(hwnd: HWND) {
        let raw = hwnd.0 as isize;
        if GUARDED_WINDOW.swap(raw, Ordering::Relaxed) == raw {
            return;
        }
        unsafe {
            let _ = SetWindowSubclass(hwnd, Some(pointer_guard), SUBCLASS_ID, 0);
        }
    }

    #[allow(unsafe_code)] // Win32 subclass procedure.
    unsafe extern "system" fn pointer_guard(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _id: usize,
        _data: usize,
    ) -> LRESULT {
        if message == WM_MOUSELEAVE
            && now_ms().saturating_sub(LAST_POINTER_MS.load(Ordering::Relaxed)) < LEAVE_GUARD_MS
        {
            return LRESULT(0);
        }
        unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
    }

    fn pointer(window: RawWindowHandle) -> Result<HWND, String> {
        let hwnd = hwnd(window)?;
        install_pointer_guard(hwnd);
        LAST_POINTER_MS.store(now_ms(), Ordering::Relaxed);
        Ok(hwnd)
    }

    pub fn hover(window: RawWindowHandle, x: i32, y: i32) -> Result<(), String> {
        let hwnd = pointer(window)?;
        post(hwnd, WM_MOUSEMOVE, 0, point_lparam(x, y))
    }

    pub fn click(
        window: RawWindowHandle,
        x: i32,
        y: i32,
        button: MouseButton,
        count: u32,
    ) -> Result<(), String> {
        let hwnd = pointer(window)?;
        let at = point_lparam(x, y);
        let (down, up, held) = match button {
            MouseButton::Left => (WM_LBUTTONDOWN, WM_LBUTTONUP, MK_LBUTTON),
            MouseButton::Right => (WM_RBUTTONDOWN, WM_RBUTTONUP, MK_RBUTTON),
            MouseButton::Middle => (WM_MBUTTONDOWN, WM_MBUTTONUP, MK_MBUTTON),
        };
        post(hwnd, WM_MOUSEMOVE, 0, at)?;
        for _ in 0..count.max(1) {
            post(hwnd, down, held, at)?;
            post(hwnd, up, 0, at)?;
        }
        Ok(())
    }

    #[allow(unsafe_code)] // Win32 FFI: client to screen coordinates.
    pub fn wheel(window: RawWindowHandle, x: i32, y: i32, lines: i32) -> Result<(), String> {
        let hwnd = pointer(window)?;
        post(hwnd, WM_MOUSEMOVE, 0, point_lparam(x, y))?;
        let mut screen = POINT { x, y };
        let _ = unsafe { ClientToScreen(hwnd, &raw mut screen) };
        let delta = (lines.saturating_mul(WHEEL_DELTA) & 0xFFFF).cast_unsigned();
        post(
            hwnd,
            WM_MOUSEWHEEL,
            (delta << 16) as usize,
            point_lparam(screen.x, screen.y),
        )
    }

    pub fn text(window: RawWindowHandle, text: &str) -> Result<(), String> {
        let hwnd = hwnd(window)?;
        let mut units = [0u16; 2];
        for ch in text.chars() {
            // winit turns a key-down followed by `WM_CHAR` into one key
            // event with that text; a `WM_CHAR` on its own is taken for IME
            // output and dropped.
            post(hwnd, WM_KEYDOWN, VK_NONE, 1)?;
            for unit in ch.encode_utf16(&mut units) {
                post(hwnd, WM_CHAR, usize::from(*unit), 1)?;
            }
            post(hwnd, WM_KEYUP, VK_NONE, key_lparam(0, false, false, true))?;
        }
        Ok(())
    }

    fn key_lparam(scan: u32, extended: bool, alt: bool, up: bool) -> isize {
        let mut value: u32 = 1 | ((scan & 0xFF) << 16);
        if extended {
            value |= 1 << 24;
        }
        if alt {
            value |= 1 << 29;
        }
        if up {
            value |= (1 << 30) | (1 << 31);
        }
        value.cast_signed() as isize
    }

    #[allow(unsafe_code)] // Win32 FFI: scan code lookup.
    pub fn key(
        window: RawWindowHandle,
        key: VirtualKey,
        modifiers: Modifiers,
    ) -> Result<(), String> {
        let hwnd = hwnd(window)?;
        if modifiers.any() {
            set_modifiers(modifiers, true)?;
        }
        let scan = unsafe { MapVirtualKeyW(u32::from(key.code), MAPVK_VK_TO_VSC) };
        let (down, up) = if modifiers.alt {
            (WM_SYSKEYDOWN, WM_SYSKEYUP)
        } else {
            (WM_KEYDOWN, WM_KEYUP)
        };
        let code = usize::from(key.code);
        post(
            hwnd,
            down,
            code,
            key_lparam(scan, key.extended, modifiers.alt, false),
        )?;
        post(
            hwnd,
            up,
            code,
            key_lparam(scan, key.extended, modifiers.alt, true),
        )
    }

    #[allow(unsafe_code)] // Win32 FFI: this thread's keyboard state.
    pub fn set_modifiers(modifiers: Modifiers, down: bool) -> Result<(), String> {
        let mut state = [0u8; 256];
        unsafe { GetKeyboardState(&mut state) }
            .map_err(|error| format!("GetKeyboardState: {error}"))?;
        let value = if down { 0x80 } else { 0 };
        for (held, keys) in [
            (modifiers.ctrl, [VK_CONTROL, VK_LCONTROL]),
            (modifiers.alt, [VK_MENU, VK_LMENU]),
            (modifiers.shift, [VK_SHIFT, VK_LSHIFT]),
        ] {
            if held {
                for key in keys {
                    state[key] = value;
                }
            }
        }
        unsafe { SetKeyboardState(&state) }.map_err(|error| format!("SetKeyboardState: {error}"))
    }
}

#[cfg(not(windows))]
mod imp {
    use raw_window_handle::RawWindowHandle;

    use super::{ClientCapture, Modifiers, MouseButton, VirtualKey};

    const UNSUPPORTED: &str = "window input is only available on Windows";

    pub fn window_id(_window: RawWindowHandle) -> Result<isize, String> {
        Err(UNSUPPORTED.to_owned())
    }

    pub fn capture_client(_id: isize) -> Result<ClientCapture, String> {
        Err(UNSUPPORTED.to_owned())
    }

    pub fn hover(_window: RawWindowHandle, _x: i32, _y: i32) -> Result<(), String> {
        Err(UNSUPPORTED.to_owned())
    }

    pub fn click(
        _window: RawWindowHandle,
        _x: i32,
        _y: i32,
        _button: MouseButton,
        _count: u32,
    ) -> Result<(), String> {
        Err(UNSUPPORTED.to_owned())
    }

    pub fn wheel(_window: RawWindowHandle, _x: i32, _y: i32, _lines: i32) -> Result<(), String> {
        Err(UNSUPPORTED.to_owned())
    }

    pub fn text(_window: RawWindowHandle, _text: &str) -> Result<(), String> {
        Err(UNSUPPORTED.to_owned())
    }

    pub fn key(
        _window: RawWindowHandle,
        _key: VirtualKey,
        _modifiers: Modifiers,
    ) -> Result<(), String> {
        Err(UNSUPPORTED.to_owned())
    }

    pub fn set_modifiers(_modifiers: Modifiers, _down: bool) -> Result<(), String> {
        Err(UNSUPPORTED.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_names_map_to_virtual_keys() {
        let key = |name| virtual_key(name).map(|key| (key.code, key.extended));
        assert_eq!(key("Enter"), Some((0x0D, false)));
        assert_eq!(key("esc"), Some((0x1B, false)));
        assert_eq!(key("ArrowUp"), Some((0x26, true)));
        assert_eq!(key("pagedown"), Some((0x22, true)));
        assert_eq!(key("F1"), Some((0x70, false)));
        assert_eq!(key("f12"), Some((0x7B, false)));
        assert_eq!(key("f"), Some((u16::from(b'F'), false)));
        assert_eq!(key("v"), Some((u16::from(b'V'), false)));
        assert_eq!(key("7"), Some((u16::from(b'7'), false)));
        for unknown in ["", "f0", "f25", "ctrl", "ab", "é", "-"] {
            assert_eq!(key(unknown), None, "{unknown}");
        }
    }
}
