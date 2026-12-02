//! Native custom-frame move/resize gestures.
//!
//! MuxDock draws its own title bar and resize border. On Windows, routing
//! those gestures through winit's `drag_window` / `drag_resize_window` can
//! permanently poison winit's private drag latch when Windows rejects a
//! gesture before entering the native move/size loop. This module owns the
//! platform boundary instead: Windows posts one non-client gesture without
//! winit's private latch and posts the matching client-button release after
//! the physical button rises; other platforms keep using winit's portable
//! actions.

use std::io;

use raw_window_handle::RawWindowHandle;

/// Whether [`begin_window_frame_action`] should replace the portable winit
/// move/resize actions on this platform.
pub const NATIVE_WINDOW_FRAME_ACTIONS: bool = cfg!(windows);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowFrameAction {
    Move,
    Resize(WindowFrameEdge),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WindowFrameEdge {
    North,
    South,
    East,
    West,
    NorthEast,
    NorthWest,
    SouthEast,
    SouthWest,
}

/// Begin one native custom-frame move or resize gesture.
///
/// The caller must invoke this on the UI thread while handling the initiating
/// left-button press. `iced::window::run` provides that contract.
pub fn begin_window_frame_action(
    handle: RawWindowHandle,
    action: WindowFrameAction,
) -> io::Result<()> {
    #[cfg(windows)]
    {
        windows_impl::begin(handle, action)
    }
    #[cfg(not(windows))]
    {
        let _ = (handle, action);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "native window-frame actions are not used on this platform",
        ))
    }
}

#[cfg(windows)]
mod windows_impl {
    use std::io;

    use raw_window_handle::RawWindowHandle;
    use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, ReleaseCapture, VK_LBUTTON,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTLEFT, HTRIGHT, HTTOP,
        HTTOPLEFT, HTTOPRIGHT, PostMessageW, WM_LBUTTONUP, WM_NCLBUTTONDOWN,
    };

    use super::{WindowFrameAction, WindowFrameEdge};

    pub fn begin(handle: RawWindowHandle, action: WindowFrameAction) -> io::Result<()> {
        let RawWindowHandle::Win32(handle) = handle else {
            return Err(io::Error::other(
                "window-frame action: not a Win32 window handle",
            ));
        };
        let hwnd = HWND(handle.hwnd.get() as *mut core::ffi::c_void);
        let hit_test = match action {
            WindowFrameAction::Move => HTCAPTION,
            WindowFrameAction::Resize(edge) => match edge {
                WindowFrameEdge::North => HTTOP,
                WindowFrameEdge::South => HTBOTTOM,
                WindowFrameEdge::East => HTRIGHT,
                WindowFrameEdge::West => HTLEFT,
                WindowFrameEdge::NorthEast => HTTOPRIGHT,
                WindowFrameEdge::NorthWest => HTTOPLEFT,
                WindowFrameEdge::SouthEast => HTBOTTOMRIGHT,
                WindowFrameEdge::SouthWest => HTBOTTOMLEFT,
            },
        };

        let mut cursor = POINT::default();
        // SAFETY: `cursor` points to initialized writable storage.
        #[allow(unsafe_code)]
        unsafe {
            GetCursorPos(&raw mut cursor).map_err(|error| to_io(&error))?;
        }
        let lparam = point_lparam(cursor);

        // Post the non-client gesture without touching winit's private drag
        // latch. A synchronous SendMessage blocks iced's event-loop callback
        // inside the native sizing loop: shrinking looks smooth because DWM
        // can clip the old surface, but expansion cannot render fresh pixels
        // until mouse-up and then visibly snaps. PostMessage lets winit keep
        // delivering resize/redraw events while Windows owns the gesture.
        //
        // Because winit did not set its latch, its WM_EXITSIZEMOVE branch will
        // not synthesize the client WM_LBUTTONUP that clears iced's pressed
        // state. A short-lived watcher supplies that release after the real
        // left button rises. It also covers a gesture Windows rejects before
        // entering the sizing loop.
        let release_watcher = spawn_release_watcher(hwnd)?;

        // SAFETY: `hwnd` is a live top-level window owned by this process and
        // this function is called on its UI thread.
        #[allow(unsafe_code)]
        unsafe {
            let _ = ReleaseCapture();
            PostMessageW(
                Some(hwnd),
                WM_NCLBUTTONDOWN,
                WPARAM(hit_test as usize),
                lparam,
            )
            .map_err(|error| to_io(&error))?;
        }
        drop(release_watcher);
        Ok(())
    }

    fn spawn_release_watcher(hwnd: HWND) -> io::Result<std::thread::JoinHandle<()>> {
        let hwnd_bits = hwnd.0 as usize;
        std::thread::Builder::new()
            .name("muxdock-frame-release".into())
            .spawn(move || {
                loop {
                    // SAFETY: GetAsyncKeyState has no pointer preconditions.
                    #[allow(unsafe_code)]
                    let state = unsafe { GetAsyncKeyState(i32::from(VK_LBUTTON.0)) };
                    if (state.cast_unsigned() & 0x8000) == 0 {
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(8));
                }

                let hwnd = HWND(hwnd_bits as *mut core::ffi::c_void);
                // SAFETY: posting to a destroyed window simply fails. The
                // cleanup is best-effort because the gesture itself is over.
                #[allow(unsafe_code)]
                unsafe {
                    let _ = PostMessageW(Some(hwnd), WM_LBUTTONUP, WPARAM(0), LPARAM(0));
                }
            })
            .map_err(|error| io::Error::other(format!("window-frame release watcher: {error}")))
    }

    fn point_lparam(point: POINT) -> LPARAM {
        let x = point.x.to_le_bytes();
        let y = point.y.to_le_bytes();
        let packed = i32::from_le_bytes([x[0], x[1], y[0], y[1]]);
        LPARAM(packed as isize)
    }

    fn to_io(error: &windows::core::Error) -> io::Error {
        io::Error::other(format!("native window-frame action: {error}"))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn point_lparam_preserves_negative_screen_coordinates() {
            let packed = point_lparam(POINT { x: -20, y: 300 });
            let bits = packed.0.to_le_bytes();

            assert_eq!(i16::from_le_bytes([bits[0], bits[1]]), -20);
            assert_eq!(i16::from_le_bytes([bits[2], bits[3]]), 300);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_action_types_are_stable() {
        assert_eq!(
            WindowFrameAction::Resize(WindowFrameEdge::North),
            WindowFrameAction::Resize(WindowFrameEdge::North)
        );
        assert_ne!(
            WindowFrameAction::Move,
            WindowFrameAction::Resize(WindowFrameEdge::North)
        );
    }
}
