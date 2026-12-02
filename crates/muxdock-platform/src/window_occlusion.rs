//! Conservative native full-window occlusion detection.
//!
//! Windows does not emit winit's `WindowEvent::Occluded`. MuxDock therefore
//! owns a small native query that deliberately prefers false negatives (an
//! extra frame) over false positives (hiding content that may still be seen).

use raw_window_handle::RawWindowHandle;

#[cfg(windows)]
use std::collections::HashMap;
#[cfg(windows)]
use std::sync::{Mutex, OnceLock};

#[cfg(windows)]
static WINDOW_OCCLUSION_CACHE: OnceLock<Mutex<HashMap<usize, bool>>> = OnceLock::new();

#[cfg(windows)]
fn cached_occlusion(hwnd: usize) -> bool {
    WINDOW_OCCLUSION_CACHE
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&hwnd)
        .copied()
        .unwrap_or(false)
}

#[cfg(windows)]
fn store_cached_occlusion(hwnd: usize, occluded: bool) {
    WINDOW_OCCLUSION_CACHE
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(hwnd, occluded);
}

#[cfg(windows)]
fn forget_cached_occlusion(hwnd: usize) {
    WINDOW_OCCLUSION_CACHE
        .get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(&hwnd);
}

/// A stable, thread-safe native target used by the change-only poll.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct WindowOcclusionTarget {
    #[cfg(windows)]
    hwnd: usize,
    #[cfg(not(windows))]
    _unsupported: (),
}

impl WindowOcclusionTarget {
    /// Capture a native window handle for later occlusion queries.
    #[must_use]
    pub fn from_raw(handle: RawWindowHandle) -> Option<Self> {
        #[cfg(windows)]
        {
            let RawWindowHandle::Win32(handle) = handle else {
                return None;
            };
            let raw_hwnd = usize::try_from(handle.hwnd.get()).ok()?;
            Some(Self {
                // ANGLE/winit can expose a render child HWND while focus and
                // desktop Z-order are defined by its top-level root. Walking
                // GW_HWNDPREV from the child reports unrelated sibling/parent
                // windows as covers and can freeze a visible terminal. Cache
                // and query the root consistently for both poll and redraw.
                hwnd: windows_impl::root_window(raw_hwnd)?,
            })
        }
        #[cfg(not(windows))]
        {
            let _ = handle;
            None
        }
    }

    /// Whether the entire client area is conservatively known to be hidden.
    #[must_use]
    pub fn is_fully_occluded(self) -> bool {
        #[cfg(windows)]
        {
            windows_impl::is_fully_occluded(self.hwnd)
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    /// Last generation-validated result published for redraw paths. Unknown
    /// handles fail open so iced never performs a Z-order/DWM walk on its UI
    /// thread.
    #[must_use]
    pub fn cached_fully_occluded(self) -> bool {
        #[cfg(windows)]
        {
            cached_occlusion(self.hwnd)
        }
        #[cfg(not(windows))]
        {
            false
        }
    }

    /// Publish a generation-validated background sample for redraw paths.
    pub fn set_cached_fully_occluded(self, occluded: bool) {
        #[cfg(windows)]
        store_cached_occlusion(self.hwnd, occluded);
        #[cfg(not(windows))]
        let _ = (self, occluded);
    }

    /// Make a focus transition immediately renderable before the next poll.
    pub fn mark_visible(self) {
        self.set_cached_fully_occluded(false);
    }

    /// Drop cache state before Windows can reuse a destroyed HWND value.
    pub fn forget(self) {
        #[cfg(windows)]
        forget_cached_occlusion(self.hwnd);
        #[cfg(not(windows))]
        let _ = self;
    }
}

/// Read the background query's cached result. iced_winit calls this from
/// redraw paths, where a native Z-order/DWM walk would add UI-thread latency.
#[must_use]
pub fn window_fully_occluded(handle: RawWindowHandle) -> bool {
    WindowOcclusionTarget::from_raw(handle)
        .is_some_and(WindowOcclusionTarget::cached_fully_occluded)
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

#[cfg(any(windows, test))]
impl Rect {
    fn is_empty(self) -> bool {
        self.left >= self.right || self.top >= self.bottom
    }

    fn contains(self, other: Self) -> bool {
        !self.is_empty()
            && !other.is_empty()
            && self.left <= other.left
            && self.top <= other.top
            && self.right >= other.right
            && self.bottom >= other.bottom
    }

    fn inset(self, amount: i32) -> Option<Self> {
        let inset = Self {
            left: self.left.checked_add(amount)?,
            top: self.top.checked_add(amount)?,
            right: self.right.checked_sub(amount)?,
            bottom: self.bottom.checked_sub(amount)?,
        };
        (!inset.is_empty()).then_some(inset)
    }
}

#[cfg(any(windows, test))]
fn cover_safely_contains(cover: Rect, target: Rect, maximized: bool) -> bool {
    const ROUNDED_CORNER_MARGIN: i32 = 24;

    if maximized {
        cover.contains(target)
    } else {
        cover
            .inset(ROUNDED_CORNER_MARGIN)
            .is_some_and(|interior| interior.contains(target))
    }
}

#[cfg(any(windows, test))]
const COVER_VISIBLE: u8 = 1 << 0;
#[cfg(any(windows, test))]
const COVER_MINIMIZED: u8 = 1 << 1;
#[cfg(any(windows, test))]
const COVER_CLOAKED: u8 = 1 << 2;
#[cfg(any(windows, test))]
const COVER_LAYERED: u8 = 1 << 3;
#[cfg(any(windows, test))]
const COVER_TRANSPARENT: u8 = 1 << 4;

#[cfg(any(windows, test))]
const fn ordinary_opaque_cover(attributes: u8) -> bool {
    attributes == COVER_VISIBLE
}

#[cfg(windows)]
mod windows_impl {
    use core::ffi::c_void;
    use std::mem::size_of;

    use windows::Win32::Foundation::{GetLastError, HWND, POINT, RECT, SetLastError, WIN32_ERROR};
    use windows::Win32::Graphics::Dwm::{
        DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DWMWA_SYSTEMBACKDROP_TYPE,
        DwmGetWindowAttribute,
    };
    use windows::Win32::Graphics::Gdi::{
        ClientToScreen, CreateRectRgn, DeleteObject, GetWindowRgn, HGDIOBJ,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        GA_ROOT, GW_HWNDPREV, GWL_EXSTYLE, GetAncestor, GetClientRect, GetForegroundWindow,
        GetWindow, GetWindowLongW, GetWindowRect, IsIconic, IsWindow, IsWindowVisible, IsZoomed,
        WS_EX_LAYERED, WS_EX_TRANSPARENT,
    };

    use super::{
        COVER_CLOAKED, COVER_LAYERED, COVER_MINIMIZED, COVER_TRANSPARENT, COVER_VISIBLE, Rect,
        cover_safely_contains, ordinary_opaque_cover,
    };

    #[allow(unsafe_code)]
    pub fn root_window(raw_hwnd: usize) -> Option<usize> {
        let hwnd = HWND(raw_hwnd as *mut c_void);
        if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
            return None;
        }
        let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
        if root.0.is_null() {
            // GetAncestor has no useful extended error contract. A valid raw
            // HWND still fails open through the pre-existing query path.
            Some(raw_hwnd)
        } else {
            Some(root.0.addr())
        }
    }

    #[allow(unsafe_code)]
    pub fn is_fully_occluded(raw_hwnd: usize) -> bool {
        let hwnd = HWND(raw_hwnd as *mut c_void);
        if !unsafe { IsWindow(Some(hwnd)) }.as_bool() {
            return false;
        }
        // A focused window must stay renderable. This also rejects a stale
        // background-poll result during focus restoration.
        if unsafe { GetForegroundWindow() } == hwnd {
            return false;
        }
        if unsafe { IsIconic(hwnd) }.as_bool() {
            return true;
        }
        if !unsafe { IsWindowVisible(hwnd) }.as_bool() {
            return true;
        }
        match is_cloaked(hwnd) {
            Some(true) => return true,
            Some(false) => {}
            None => return false,
        }

        let Some(target) = client_rect_on_screen(hwnd) else {
            return false;
        };
        let mut current = unsafe { GetWindow(hwnd, GW_HWNDPREV) }.ok();
        for _ in 0..1024 {
            let Some(above) = current else {
                return false;
            };
            if is_opaque_cover_candidate(above)
                && let Some(cover) = visible_frame_rect(above)
                && cover_safely_contains(cover, target, unsafe { IsZoomed(above) }.as_bool())
            {
                return true;
            }
            current = unsafe { GetWindow(above, GW_HWNDPREV) }.ok();
        }
        // A racing or corrupt Z-order walk fails open.
        false
    }

    #[allow(unsafe_code)]
    fn client_rect_on_screen(hwnd: HWND) -> Option<Rect> {
        let mut client = RECT::default();
        unsafe { GetClientRect(hwnd, &raw mut client) }.ok()?;
        let mut top_left = POINT {
            x: client.left,
            y: client.top,
        };
        let mut bottom_right = POINT {
            x: client.right,
            y: client.bottom,
        };
        if !unsafe { ClientToScreen(hwnd, &raw mut top_left) }.as_bool()
            || !unsafe { ClientToScreen(hwnd, &raw mut bottom_right) }.as_bool()
        {
            return None;
        }
        let rect = Rect {
            left: top_left.x,
            top: top_left.y,
            right: bottom_right.x,
            bottom: bottom_right.y,
        };
        (!rect.is_empty()).then_some(rect)
    }

    #[allow(unsafe_code)]
    fn visible_frame_rect(hwnd: HWND) -> Option<Rect> {
        let mut native = RECT::default();
        if unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_EXTENDED_FRAME_BOUNDS,
                (&raw mut native).cast::<c_void>(),
                u32::try_from(size_of::<RECT>()).unwrap_or(u32::MAX),
            )
        }
        .is_err()
        {
            unsafe { GetWindowRect(hwnd, &raw mut native) }.ok()?;
        }
        let rect = Rect {
            left: native.left,
            top: native.top,
            right: native.right,
            bottom: native.bottom,
        };
        (!rect.is_empty()).then_some(rect)
    }

    #[allow(unsafe_code)]
    fn is_cloaked(hwnd: HWND) -> Option<bool> {
        let mut cloaked = 0_u32;
        unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_CLOAKED,
                (&raw mut cloaked).cast::<c_void>(),
                u32::try_from(size_of::<u32>()).unwrap_or(u32::MAX),
            )
        }
        .ok()?;
        Some(cloaked != 0)
    }

    #[allow(unsafe_code)]
    fn is_opaque_cover_candidate(hwnd: HWND) -> bool {
        let Some(cloaked) = is_cloaked(hwnd) else {
            return false;
        };
        let Some(ex_style) = window_ex_style(hwnd) else {
            return false;
        };
        let Some(translucent_backdrop) = has_translucent_system_backdrop(hwnd) else {
            return false;
        };
        if has_custom_window_region(hwnd) || translucent_backdrop {
            return false;
        }
        let mut attributes = 0;
        if unsafe { IsWindowVisible(hwnd) }.as_bool() {
            attributes |= COVER_VISIBLE;
        }
        if unsafe { IsIconic(hwnd) }.as_bool() {
            attributes |= COVER_MINIMIZED;
        }
        if cloaked {
            attributes |= COVER_CLOAKED;
        }
        if ex_style & WS_EX_LAYERED.0 != 0 {
            attributes |= COVER_LAYERED;
        }
        if ex_style & WS_EX_TRANSPARENT.0 != 0 {
            attributes |= COVER_TRANSPARENT;
        }
        ordinary_opaque_cover(attributes)
    }

    #[allow(unsafe_code)]
    fn window_ex_style(hwnd: HWND) -> Option<u32> {
        unsafe { SetLastError(WIN32_ERROR(0)) };
        let style = unsafe { GetWindowLongW(hwnd, GWL_EXSTYLE) };
        if style == 0 && unsafe { GetLastError() } != WIN32_ERROR(0) {
            None
        } else {
            Some(u32::from_ne_bytes(style.to_ne_bytes()))
        }
    }

    #[allow(unsafe_code)]
    fn has_custom_window_region(hwnd: HWND) -> bool {
        let region = unsafe { CreateRectRgn(0, 0, 0, 0) };
        if region.0.is_null() {
            return true;
        }
        let kind = unsafe { GetWindowRgn(hwnd, region) };
        let deleted = unsafe { DeleteObject(HGDIOBJ(region.0)) }.as_bool();
        !deleted || kind.0 != 0
    }

    #[allow(unsafe_code)]
    fn has_translucent_system_backdrop(hwnd: HWND) -> Option<bool> {
        let mut backdrop = 0_i32;
        unsafe {
            DwmGetWindowAttribute(
                hwnd,
                DWMWA_SYSTEMBACKDROP_TYPE,
                (&raw mut backdrop).cast::<c_void>(),
                u32::try_from(size_of::<i32>()).unwrap_or(u32::MAX),
            )
        }
        .ok()?;
        Some(backdrop > 1)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        COVER_CLOAKED, COVER_LAYERED, COVER_MINIMIZED, COVER_TRANSPARENT, COVER_VISIBLE, Rect,
        cover_safely_contains, ordinary_opaque_cover,
    };

    const TARGET: Rect = Rect {
        left: 10,
        top: 10,
        right: 100,
        bottom: 100,
    };

    #[test]
    fn equal_or_larger_rect_fully_covers_target() {
        assert!(TARGET.contains(TARGET));
        assert!(
            Rect {
                left: 0,
                top: 0,
                right: 200,
                bottom: 200,
            }
            .contains(TARGET)
        );
    }

    #[test]
    fn one_visible_pixel_on_any_edge_prevents_full_cover() {
        for cover in [
            Rect { left: 11, ..TARGET },
            Rect { top: 11, ..TARGET },
            Rect {
                right: 99,
                ..TARGET
            },
            Rect {
                bottom: 99,
                ..TARGET
            },
        ] {
            assert!(!cover.contains(TARGET));
        }
    }

    #[test]
    fn rounded_non_maximized_cover_requires_an_interior_margin() {
        assert!(cover_safely_contains(TARGET, TARGET, true));
        assert!(!cover_safely_contains(TARGET, TARGET, false));
        assert!(cover_safely_contains(
            Rect {
                left: -20,
                top: -20,
                right: 130,
                bottom: 130,
            },
            TARGET,
            false,
        ));
    }

    #[test]
    fn only_ordinary_opaque_windows_are_cover_candidates() {
        assert!(ordinary_opaque_cover(COVER_VISIBLE));
        assert!(!ordinary_opaque_cover(0));
        assert!(!ordinary_opaque_cover(COVER_VISIBLE | COVER_MINIMIZED));
        assert!(!ordinary_opaque_cover(COVER_VISIBLE | COVER_CLOAKED));
        assert!(!ordinary_opaque_cover(COVER_VISIBLE | COVER_LAYERED));
        assert!(!ordinary_opaque_cover(COVER_VISIBLE | COVER_TRANSPARENT));
    }

    #[cfg(windows)]
    #[test]
    fn redraw_cache_defaults_open_and_focus_clears_a_hidden_result() {
        let target = super::WindowOcclusionTarget {
            hwnd: usize::MAX - 91,
        };
        target.forget();
        assert!(!target.cached_fully_occluded());
        target.set_cached_fully_occluded(true);
        assert!(target.cached_fully_occluded());
        target.mark_visible();
        assert!(!target.cached_fully_occluded());
        target.forget();
    }
}
