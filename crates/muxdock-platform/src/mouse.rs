//! Per-platform mouse-input conventions.

/// Return the operating system's current state for its logical left event.
///
/// Windows maps this to the configured primary mouse button, matching the
/// `WM_LBUTTON` events that winit reports as `MouseButton::Left`; this remains
/// correct when the user swaps buttons. Tier-1 platforms expose a
/// process-independent state query. The Linux development build returns
/// `None`; callers must retain the normal event-driven fallback there.
#[must_use]
pub fn event_left_button_down() -> Option<bool> {
    #[cfg(windows)]
    #[allow(unsafe_code)] // State/metric queries have no pointer preconditions.
    {
        use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
        use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_SWAPBUTTON};

        let buttons_swapped = unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0;
        let state = unsafe { GetAsyncKeyState(windows_event_left_virtual_key(buttons_swapped)) };
        Some((state.cast_unsigned() & 0x8000) != 0)
    }
    #[cfg(target_os = "macos")]
    {
        use objc2_app_kit::NSEvent;

        Some((NSEvent::pressedMouseButtons() & 1) != 0)
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        None
    }
}

#[cfg(windows)]
fn windows_event_left_virtual_key(buttons_swapped: bool) -> i32 {
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_LBUTTON, VK_RBUTTON};

    let key = if buttons_swapped {
        VK_RBUTTON
    } else {
        VK_LBUTTON
    };
    i32::from(key.0)
}

/// Number of scrollback lines to advance per wheel notch (one
/// `ScrollDelta::Lines` unit). winit forwards one line per notch, but
/// Windows users expect the system "wheel scroll lines" setting (default
/// 3, configurable in Control Panel; the same value Windows Terminal and
/// web browsers honour). We multiply winit's per-notch delta by this.
///
/// On Windows: reads `SPI_GETWHEELSCROLLLINES`. The special value
/// `WHEEL_PAGESCROLL` (`u32::MAX`, "scroll one page per notch") is clamped
/// to a large-but-finite line count so a single notch does not jump an
/// unbounded distance.
///
/// On non-Windows: returns 1 — trackpads send pixel/line deltas that
/// already feel right, and X11/libinput line deltas are per-notch.
#[must_use]
pub fn wheel_scroll_lines() -> u32 {
    #[cfg(windows)]
    #[allow(unsafe_code)] // Single FFI call into SystemParametersInfoW.
    {
        use windows::Win32::UI::WindowsAndMessaging::{
            SPI_GETWHEELSCROLLLINES, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
        };

        let mut lines: u32 = 0;
        let ok = unsafe {
            SystemParametersInfoW(
                SPI_GETWHEELSCROLLLINES,
                0,
                Some(std::ptr::from_mut(&mut lines).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
        };
        // On failure, or the "page scroll" sentinel (u32::MAX), or 0
        // ("no scrolling"), fall back to the Windows default of 3.
        if ok.is_err() || lines == 0 || lines == u32::MAX {
            3
        } else {
            // Clamp to a sane ceiling in case of an unusual setting.
            lines.min(100)
        }
    }
    #[cfg(not(windows))]
    {
        1
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::windows_event_left_virtual_key;
    use windows::Win32::UI::Input::KeyboardAndMouse::{VK_LBUTTON, VK_RBUTTON};

    #[test]
    fn event_left_key_follows_the_swapped_button_setting() {
        assert_eq!(
            windows_event_left_virtual_key(false),
            i32::from(VK_LBUTTON.0)
        );
        assert_eq!(
            windows_event_left_virtual_key(true),
            i32::from(VK_RBUTTON.0)
        );
    }
}
