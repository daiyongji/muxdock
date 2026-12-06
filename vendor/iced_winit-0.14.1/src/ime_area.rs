//! doyen patch (ADR-0281): where a Windows input method places its windows.
//!
//! winit 0.30 gives the IME the caret cell as a candidate exclusion rectangle
//! and puts the composition point at the cell's *bottom* edge. TSF input
//! methods such as Microsoft Pinyin reach a winit window through the IMM32
//! compatibility layer, which ignores the exclusion and takes the composition
//! point and the composition font as the text's extent. Near the bottom of the
//! screen the candidate window does not fit below, so the IME puts it above
//! that point, over the caret row (MuxDock, 2026-12-06). With the point at the
//! cell's top and a composition font as tall as the cell, the extent is the
//! caret cell itself: the candidates sit right under the row, or right above
//! it when there is no room below.
#![allow(unsafe_code)]

use crate::core::Rectangle;
use crate::runtime::window::raw_window_handle::{
    HasWindowHandle as _, RawWindowHandle,
};

use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::{DEFAULT_CHARSET, LOGFONTW};
use windows_sys::Win32::UI::Input::Ime::{
    CFS_POINT, COMPOSITIONFORM, ImmGetContext, ImmReleaseContext,
    ImmSetCompositionFontW, ImmSetCompositionWindow,
};

/// The caret cell in physical window pixels, rounded the way winit rounds
/// its own IME area.
#[allow(clippy::cast_possible_truncation)]
fn physical_cell(cursor: Rectangle, scale_factor: f64) -> RECT {
    let px = |logical: f32| (f64::from(logical) * scale_factor).round() as i32;
    let (left, top) = (px(cursor.x), px(cursor.y));
    RECT {
        left,
        top,
        right: left + px(cursor.width).max(1),
        bottom: top + px(cursor.height).max(1),
    }
}

/// Re-anchor the composition at the top of the caret cell, after winit's
/// `set_ime_cursor_area` has run on this (the window's) thread.
pub(crate) fn align_to_caret_cell(
    window: &winit::window::Window,
    cursor: Rectangle,
) {
    let Ok(handle) = window.window_handle() else {
        return;
    };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return;
    };
    let hwnd: HWND = handle.hwnd.get();
    let cell = physical_cell(cursor, window.scale_factor());
    let font = LOGFONTW {
        lfHeight: cell.bottom - cell.top,
        lfWidth: 0,
        lfEscapement: 0,
        lfOrientation: 0,
        lfWeight: 0,
        lfItalic: 0,
        lfUnderline: 0,
        lfStrikeOut: 0,
        lfCharSet: DEFAULT_CHARSET,
        lfOutPrecision: 0,
        lfClipPrecision: 0,
        lfQuality: 0,
        lfPitchAndFamily: 0,
        lfFaceName: [0; 32],
    };
    let form = COMPOSITIONFORM {
        dwStyle: CFS_POINT,
        ptCurrentPos: POINT {
            x: cell.left,
            y: cell.top,
        },
        rcArea: cell,
    };
    // SAFETY: `hwnd` is this live window's handle, the context is released
    // before returning, and both structures outlive the calls.
    unsafe {
        let himc = ImmGetContext(hwnd);
        if himc == 0 {
            return;
        }
        let _ = ImmSetCompositionFontW(himc, &font);
        let _ = ImmSetCompositionWindow(himc, &form);
        let _ = ImmReleaseContext(hwnd, himc);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_caret_cell_scales_and_rounds_like_winit() {
        let cell = physical_cell(Rectangle::new((10.2, 20.0).into(), (8.0, 16.0).into()), 1.5);
        assert_eq!((cell.left, cell.top, cell.right, cell.bottom), (15, 30, 27, 54));
    }
}
