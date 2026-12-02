//! Native computer-use: screen capture + synthetic input, backing muxdock's own
//! stdio MCP server (`muxdock --computer-use-mcp`) for the Test Loop.
//!
//! Capture via `xcap`, input via `enigo` (real foreground `SendInput` on
//! Windows — required because muxdock is a GPU/canvas window with no
//! UI-Automation tree). Windows is the Tier-1 backend; macOS is deferred.
//! Coordinates are **physical pixels** (match `screenshot`/`screen_size`).
//! See `docs/superpowers/specs/2026-06-20-native-computer-use-design.md`.

use enigo::{Axis, Button, Direction, Enigo, Key, Keyboard, Mouse, Settings};

/// One visible top-level window.
#[derive(Debug, Clone, serde::Serialize)]
pub struct WindowInfo {
    /// Platform window id (HWND as u32 on Windows).
    pub id: u32,
    pub title: String,
    pub app: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

/// PNG screenshot of the primary monitor.
///
/// # Errors
/// Capture or PNG-encode failure.
pub fn screenshot_primary() -> Result<Vec<u8>, String> {
    let m = primary_monitor()?;
    let img = m.capture_image().map_err(|e| e.to_string())?;
    encode_png(&img)
}

/// PNG screenshot of a single window by id.
///
/// # Errors
/// Window not found, or capture/encode failure.
pub fn screenshot_window(id: u32) -> Result<Vec<u8>, String> {
    let windows = xcap::Window::all().map_err(|e| e.to_string())?;
    for w in windows {
        if w.id().map_err(|e| e.to_string())? == id {
            let img = w.capture_image().map_err(|e| e.to_string())?;
            return encode_png(&img);
        }
    }
    Err(format!("window {id} not found"))
}

fn primary_monitor() -> Result<xcap::Monitor, String> {
    let monitors = xcap::Monitor::all().map_err(|e| e.to_string())?;
    monitors
        .into_iter()
        .next()
        .ok_or_else(|| "no monitor found".to_string())
}

fn encode_png(img: &xcap::image::RgbaImage) -> Result<Vec<u8>, String> {
    let mut buf = std::io::Cursor::new(Vec::new());
    img.write_to(&mut buf, xcap::image::ImageFormat::Png)
        .map_err(|e| e.to_string())?;
    Ok(buf.into_inner())
}

/// Primary monitor size in physical pixels.
///
/// # Errors
/// Monitor enumeration failure.
pub fn screen_size() -> Result<(u32, u32), String> {
    let m = primary_monitor()?;
    Ok((
        m.width().map_err(|e| e.to_string())?,
        m.height().map_err(|e| e.to_string())?,
    ))
}

/// All visible top-level windows.
///
/// # Errors
/// Window enumeration failure.
pub fn list_windows() -> Result<Vec<WindowInfo>, String> {
    let windows = xcap::Window::all().map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for w in windows {
        let Ok(id) = w.id() else { continue };
        out.push(WindowInfo {
            id,
            title: w.title().unwrap_or_default(),
            app: w.app_name().unwrap_or_default(),
            x: w.x().unwrap_or(0),
            y: w.y().unwrap_or(0),
            width: w.width().unwrap_or(0),
            height: w.height().unwrap_or(0),
        });
    }
    Ok(out)
}

/// Make this process per-monitor DPI-aware (v2) so synthetic input and screen
/// metrics use **physical** pixels — matching the coordinates `screenshot` and
/// `screen_size` report.
///
/// The headless MCP process (`muxdock --computer-use-mcp`) exits before winit —
/// the normal source of DPI awareness — ever runs, so without this it is
/// DPI-*unaware*: `enigo` treats coordinates as *logical*, clamping them to the
/// logical desktop. On a scaled display (e.g. 150%) an agent that screenshots
/// at physical resolution then clicks those coordinates lands ~1/scale off and
/// misses everything past the logical bounds. Call this once, before the first
/// input or metrics call.
///
/// Idempotent and best-effort: a second call (or an app manifest that already
/// set awareness) returns `ACCESS_DENIED`, which is ignored.
#[cfg(windows)]
pub fn ensure_dpi_aware() {
    use windows::Win32::UI::HiDpi::{
        DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext,
    };
    #[allow(unsafe_code)] // Win32 FFI: set process DPI awareness once at startup.
    unsafe {
        // Err == awareness already set (manifest or prior call) — fine to ignore.
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

/// No-op on non-Windows: awareness is a Windows concept and macOS is deferred.
#[cfg(not(windows))]
pub fn ensure_dpi_aware() {}

fn new_enigo() -> Result<Enigo, String> {
    Enigo::new(&Settings::default()).map_err(|e| e.to_string())
}

/// Set the cursor to absolute **physical** pixels via Win32. `SetPhysicalCursorPos`
/// honors physical coordinates regardless of process DPI awareness — unlike
/// `enigo`'s absolute move, whose 0..65535 `SendInput` normalization is itself
/// scaled by the display's DPI factor, so on a non-100% display it lands
/// `commanded / scale` off-target (clamped to the logical desktop when
/// DPI-unaware). Verified on a 150% display: enigo abs missed; this lands exact.
#[cfg(windows)]
fn set_cursor_physical(x: i32, y: i32) -> Result<(), String> {
    use windows::Win32::UI::WindowsAndMessaging::SetPhysicalCursorPos;
    #[allow(unsafe_code)] // Win32 FFI: set cursor to absolute physical pixels.
    unsafe {
        SetPhysicalCursorPos(x, y).map_err(|e| e.to_string())
    }
}

/// Move the cursor to absolute physical pixels.
///
/// # Errors
/// Input backend failure.
#[cfg(windows)]
pub fn move_mouse(x: i32, y: i32) -> Result<(), String> {
    set_cursor_physical(x, y)
}

/// Move the cursor to absolute physical pixels.
///
/// # Errors
/// Input backend failure.
#[cfg(not(windows))]
pub fn move_mouse(x: i32, y: i32) -> Result<(), String> {
    new_enigo()?
        .move_mouse(x, y, enigo::Coordinate::Abs)
        .map_err(|e| e.to_string())
}

/// Move to `(x, y)` then click `button` (`left`/`right`/`middle`) `count` times.
///
/// # Errors
/// Input backend failure.
pub fn click(x: i32, y: i32, button: &str, count: u32) -> Result<(), String> {
    // Move via the platform-correct path (physical pixels on Windows), then
    // click at the current cursor (button events carry no coordinates).
    move_mouse(x, y)?;
    let mut e = new_enigo()?;
    let b = match button {
        "right" => Button::Right,
        "middle" => Button::Middle,
        _ => Button::Left,
    };
    for _ in 0..count.max(1) {
        e.button(b, Direction::Click).map_err(|er| er.to_string())?;
    }
    Ok(())
}

/// Vertical scroll; positive `dy` scrolls down.
///
/// # Errors
/// Input backend failure.
pub fn scroll(dy: i32) -> Result<(), String> {
    new_enigo()?
        .scroll(dy, Axis::Vertical)
        .map_err(|e| e.to_string())
}

/// Type unicode text at the current focus.
///
/// # Errors
/// Input backend failure.
pub fn type_text(text: &str) -> Result<(), String> {
    new_enigo()?.text(text).map_err(|e| e.to_string())
}

/// Press a key chord like `ctrl+shift+t`, `enter`, `esc`.
///
/// # Errors
/// Unparseable chord, or input backend failure.
pub fn key(chord: &str) -> Result<(), String> {
    let (modifiers, k) = parse_chord(chord).ok_or_else(|| format!("bad chord: {chord}"))?;
    let mut e = new_enigo()?;
    for m in &modifiers {
        e.key(*m, Direction::Press).map_err(|er| er.to_string())?;
    }
    let res = e.key(k, Direction::Click).map_err(|er| er.to_string());
    // Always release modifiers, even if the key press failed.
    for m in modifiers.iter().rev() {
        let _ = e.key(*m, Direction::Release);
    }
    res
}

/// Bring a window (by `list_windows` id) to the foreground. Required before
/// driving muxdock's canvas window, which ignores background input.
///
/// Robust against the Windows **foreground-lock** restriction: a plain
/// `SetForegroundWindow` from a background process (our short-lived MCP server,
/// which never had focus) is silently denied and returns false — this is what
/// made it fail on UWP / "Application Frame Host" windows (e.g. Calculator).
/// The documented bypass is to attach our input queue to the current foreground
/// thread for the duration of the call; we also un-minimize, raise z-order, and
/// — crucially — judge success by `GetForegroundWindow` afterwards rather than
/// trusting `SetForegroundWindow`'s return.
///
/// # Errors
/// The window could not be made foreground (verified after the attempt), or
/// non-Windows (deferred).
#[cfg(windows)]
pub fn foreground_window(id: u32) -> Result<(), String> {
    use core::ffi::c_void;

    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, GetForegroundWindow, GetWindowThreadProcessId, HWND_NOTOPMOST,
        HWND_TOPMOST, IsIconic, SPI_GETFOREGROUNDLOCKTIMEOUT, SPI_SETFOREGROUNDLOCKTIMEOUT,
        SPIF_SENDCHANGE, SW_MINIMIZE, SW_RESTORE, SW_SHOW, SWP_NOMOVE, SWP_NOSIZE,
        SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SetForegroundWindow, SetWindowPos, ShowWindow,
        SystemParametersInfoW,
    };
    let hwnd = HWND(id as usize as *mut c_void);

    #[allow(unsafe_code)] // Win32 FFI: raise a window to the foreground.
    unsafe {
        if GetForegroundWindow() == hwnd {
            return Ok(());
        }
        // Un-minimize so activation actually surfaces the window.
        let _ = ShowWindow(
            hwnd,
            if IsIconic(hwnd).as_bool() {
                SW_RESTORE
            } else {
                SW_SHOW
            },
        );

        // Drop the foreground-lock timeout to 0 so SetForegroundWindow from this
        // background process (the short-lived MCP server, never focused) is
        // honored rather than silently demoted to a taskbar flash; restore it
        // afterward. Paired with attaching our input queue to the current
        // foreground thread — the two documented bypasses, together.
        let mut prev_timeout: u32 = 0;
        let saved = SystemParametersInfoW(
            SPI_GETFOREGROUNDLOCKTIMEOUT,
            0,
            Some(core::ptr::addr_of_mut!(prev_timeout).cast::<c_void>()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok();
        let _ = SystemParametersInfoW(
            SPI_SETFOREGROUNDLOCKTIMEOUT,
            0,
            Some(core::ptr::null_mut()),
            SPIF_SENDCHANGE,
        );

        let our_tid = GetCurrentThreadId();
        let fg = GetForegroundWindow();
        let fg_tid = if fg.0.is_null() {
            0
        } else {
            GetWindowThreadProcessId(fg, None)
        };
        let attached =
            fg_tid != 0 && fg_tid != our_tid && AttachThreadInput(fg_tid, our_tid, true).as_bool();

        let _ = BringWindowToTop(hwnd);
        let _ = SetForegroundWindow(hwnd);
        // Stubborn z-order: briefly pin topmost to force the window up, release.
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE,
        );
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_NOTOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE,
        );
        let _ = SetForegroundWindow(hwnd);

        // Forceful fallback when a tenacious holder (e.g. a UWP app) keeps
        // foreground: minimize then restore reliably re-activates the window —
        // `ShowWindow` is not subject to the foreground-lock the way
        // `SetForegroundWindow` is, and restoring a just-minimized window
        // activates it. Only runs if the gentle path above didn't take.
        if GetForegroundWindow() != hwnd {
            let _ = ShowWindow(hwnd, SW_MINIMIZE);
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = SetForegroundWindow(hwnd);
        }

        if attached {
            let _ = AttachThreadInput(fg_tid, our_tid, false);
        }
        if saved {
            let _ = SystemParametersInfoW(
                SPI_SETFOREGROUNDLOCKTIMEOUT,
                0,
                Some(prev_timeout as usize as *mut c_void),
                SPIF_SENDCHANGE,
            );
        }

        if GetForegroundWindow() == hwnd {
            Ok(())
        } else {
            Err("could not bring window to foreground".to_string())
        }
    }
}

#[cfg(not(windows))]
pub fn foreground_window(_id: u32) -> Result<(), String> {
    Err("foreground_window not implemented on this platform".to_string())
}

fn modifier_key(s: &str) -> Option<Key> {
    match s.to_ascii_lowercase().as_str() {
        "ctrl" | "control" => Some(Key::Control),
        "shift" => Some(Key::Shift),
        "alt" | "option" => Some(Key::Alt),
        "cmd" | "meta" | "super" | "win" => Some(Key::Meta),
        _ => None,
    }
}

fn named_key(s: &str) -> Option<Key> {
    Some(match s.to_ascii_lowercase().as_str() {
        "enter" | "return" => Key::Return,
        "tab" => Key::Tab,
        "esc" | "escape" => Key::Escape,
        "backspace" => Key::Backspace,
        "delete" | "del" => Key::Delete,
        "space" => Key::Space,
        "up" => Key::UpArrow,
        "down" => Key::DownArrow,
        "left" => Key::LeftArrow,
        "right" => Key::RightArrow,
        "home" => Key::Home,
        "end" => Key::End,
        "pageup" => Key::PageUp,
        "pagedown" => Key::PageDown,
        _ => return None,
    })
}

/// Parse `ctrl+shift+t` → (modifiers, final key). `None` if a modifier is
/// unknown or there's no single final key.
fn parse_chord(chord: &str) -> Option<(Vec<Key>, Key)> {
    let parts: Vec<&str> = chord
        .split('+')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let (last, mods) = parts.split_last()?;
    let mut modifiers = Vec::with_capacity(mods.len());
    for m in mods {
        modifiers.push(modifier_key(m)?);
    }
    let key = named_key(last).or_else(|| {
        let mut chars = last.chars();
        let c = chars.next()?;
        chars.next().is_none().then_some(Key::Unicode(c))
    })?;
    Some((modifiers, key))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::expect_used)]
    use super::*;

    #[test]
    fn parse_chord_single_letter() {
        let (mods, k) = parse_chord("a").expect("parse");
        assert!(mods.is_empty());
        assert_eq!(k, Key::Unicode('a'));
    }

    #[test]
    fn parse_chord_with_modifiers() {
        let (mods, k) = parse_chord("ctrl+shift+t").expect("parse");
        assert_eq!(mods, vec![Key::Control, Key::Shift]);
        assert_eq!(k, Key::Unicode('t'));
    }

    #[test]
    fn parse_chord_named_key() {
        let (mods, k) = parse_chord("Enter").expect("parse");
        assert!(mods.is_empty());
        assert_eq!(k, Key::Return);
        assert_eq!(parse_chord("ctrl+ESC").expect("parse").1, Key::Escape);
    }

    #[test]
    fn parse_chord_rejects_unknown_modifier() {
        assert!(parse_chord("hyper+x").is_none());
        assert!(parse_chord("ctrl+ab").is_none()); // multi-char non-named final
        assert!(parse_chord("").is_none());
    }
}
