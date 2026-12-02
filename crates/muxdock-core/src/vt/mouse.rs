//! Encode mouse events into the byte sequences a terminal application
//! expects when it has enabled one of the X10 / normal / button-event /
//! any-event mouse protocols, with optional SGR (?1006) encoding.
//!
//! Pure functions; no I/O. The host UI translates platform mouse events
//! into a `MouseEvent`, calls [`encode`] with the current [`ModeState`],
//! and writes the returned bytes to the PTY.
//!
//! References: xterm ctlseqs §"Mouse Tracking".

use crate::vt::screen::ModeState;

/// Logical mouse button. `WheelUp` / `WheelDown` are buttons 64 / 65 in
/// the wire format.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
    WheelUp,
    WheelDown,
    /// Motion with no physical button held (`?1003` any-event tracking).
    NoButton,
}

/// What happened to the button.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum MouseAction {
    Press,
    Release,
    /// Pointer motion. With `?1002`, only forwarded when a button is held;
    /// with `?1003`, forwarded on every motion regardless. The caller is
    /// responsible for honouring the held-vs-not distinction — `encode`
    /// only filters based on which mode is on.
    Move,
}

/// One mouse event, in cell coordinates. `row` and `col` are 0-based.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct MouseEvent {
    pub button: MouseButton,
    pub action: MouseAction,
    pub row: u16,
    pub col: u16,
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
}

/// Encode an event into the bytes the running application wants. Returns
/// `None` when no mouse mode is active OR the active mode does not
/// forward this event (e.g. `Move` without `?1002` or `?1003`).
#[must_use]
pub fn encode(ev: &MouseEvent, modes: &ModeState) -> Option<Vec<u8>> {
    let any_mode =
        modes.mouse_x10 || modes.mouse_normal || modes.mouse_button_event || modes.mouse_any_event;
    if !any_mode {
        return None;
    }

    // Filter motion by active mode.
    if ev.action == MouseAction::Move && !(modes.mouse_button_event || modes.mouse_any_event) {
        return None;
    }

    // X10 (?9) only reports press, and only for buttons 0..2. No release,
    // no modifiers, no motion.
    if modes.mouse_x10 && !modes.mouse_normal && !modes.mouse_button_event && !modes.mouse_any_event
    {
        if ev.action != MouseAction::Press {
            return None;
        }
        if !matches!(
            ev.button,
            MouseButton::Left | MouseButton::Middle | MouseButton::Right
        ) {
            return None;
        }
        let cb = button_code(ev.button, ev.action, false)?;
        return Some(legacy_bytes(cb, ev.col, ev.row));
    }

    let is_motion = ev.action == MouseAction::Move;
    let modifiers = modifier_bits(ev.shift, ev.alt, ev.ctrl);
    let cb = button_code(ev.button, ev.action, is_motion)? | modifiers;

    if modes.mouse_sgr_encoding {
        Some(sgr_bytes(cb, ev.col, ev.row, ev.action))
    } else {
        let cb = if ev.action == MouseAction::Release {
            3 | modifiers
        } else {
            cb
        };
        Some(legacy_bytes(cb, ev.col, ev.row))
    }
}

/// Convert one vertical wheel event into alternate-screen cursor input.
///
/// DEC private mode `?1007` is only active in the alternate buffer. The sign
/// follows the UI layer's semantic wheel direction; magnitude is deliberately
/// ignored so one wheel event produces one cursor event.
#[must_use]
pub fn encode_alternate_scroll(
    lines: i32,
    modes: &ModeState,
    on_alt_screen: bool,
) -> Option<Vec<u8>> {
    if !on_alt_screen || !modes.alternate_scroll {
        return None;
    }

    let suffix = match lines.cmp(&0) {
        std::cmp::Ordering::Greater => b'A',
        std::cmp::Ordering::Less => b'B',
        std::cmp::Ordering::Equal => return None,
    };
    let prefix: &[u8] = if modes.cursor_keys_application {
        b"\x1bO"
    } else {
        b"\x1b["
    };
    let mut bytes = Vec::with_capacity(3);
    bytes.extend_from_slice(prefix);
    bytes.push(suffix);
    Some(bytes)
}

/// Wire-format button code, without modifier bits and without the
/// motion bit. Returns `None` for combinations the protocol can't
/// express (e.g. `Release` for a wheel button — wheels don't release).
fn button_code(button: MouseButton, action: MouseAction, motion: bool) -> Option<u8> {
    let base: u8 = match button {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
        MouseButton::WheelUp => 64,
        MouseButton::WheelDown => 65,
        MouseButton::NoButton => 3,
    };
    if button == MouseButton::NoButton && action != MouseAction::Move {
        return None;
    }
    // Wheels don't release.
    if matches!(button, MouseButton::WheelUp | MouseButton::WheelDown)
        && action == MouseAction::Release
    {
        return None;
    }
    // Release in legacy form uses button code 3 (any button) — SGR sends
    // the original button code instead, distinguished by the trailing
    // 'm' vs 'M'. button_code returns the original code; sgr_bytes /
    // legacy_bytes handle the format-specific tweak.
    let mut code = base;
    if motion {
        code |= 32;
    }
    Some(code)
}

fn modifier_bits(shift: bool, alt: bool, ctrl: bool) -> u8 {
    let mut m = 0u8;
    if shift {
        m |= 4;
    }
    if alt {
        m |= 8;
    }
    if ctrl {
        m |= 16;
    }
    m
}

fn sgr_bytes(cb: u8, col: u16, row: u16, action: MouseAction) -> Vec<u8> {
    // SGR (?1006) format: ESC [ < cb ; col+1 ; row+1 (M|m)
    // Release uses 'm', everything else 'M'.
    let suffix = if action == MouseAction::Release {
        'm'
    } else {
        'M'
    };
    format!("\x1b[<{cb};{};{}{suffix}", col + 1, row + 1).into_bytes()
}

fn legacy_bytes(cb: u8, col: u16, row: u16) -> Vec<u8> {
    // Legacy format: ESC [ M Cb Cx Cy, each byte = value + 32, capped
    // at 223 (so the coord byte stays in printable ASCII range).
    let cb_byte = cb.saturating_add(32);
    let cx = (col.saturating_add(1).min(223)) as u8 + 32;
    let cy = (row.saturating_add(1).min(223)) as u8 + 32;
    vec![0x1b, b'[', b'M', cb_byte, cx, cy]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vt::screen::ModeState;

    fn modes(set: &[u16]) -> ModeState {
        let mut m = ModeState::default();
        for &n in set {
            match n {
                9 => m.mouse_x10 = true,
                1000 => m.mouse_normal = true,
                1002 => m.mouse_button_event = true,
                1003 => m.mouse_any_event = true,
                1006 => m.mouse_sgr_encoding = true,
                _ => unreachable!(),
            }
        }
        m
    }

    fn ev(button: MouseButton, action: MouseAction, col: u16, row: u16) -> MouseEvent {
        MouseEvent {
            button,
            action,
            row,
            col,
            shift: false,
            ctrl: false,
            alt: false,
        }
    }

    #[test]
    fn no_mode_returns_none() {
        let m = ModeState::default();
        assert!(encode(&ev(MouseButton::Left, MouseAction::Press, 0, 0), &m).is_none());
    }

    #[test]
    fn normal_press_left_legacy() {
        let m = modes(&[1000]);
        #[allow(clippy::unwrap_used)]
        let out = encode(&ev(MouseButton::Left, MouseAction::Press, 0, 0), &m).unwrap();
        // cb=0, col=1, row=1 → bytes [ESC, '[', 'M', 32, 33, 33]
        assert_eq!(out, vec![0x1b, b'[', b'M', 32, 33, 33]);
    }

    #[test]
    fn normal_release_legacy_uses_button_code_three() {
        let m = modes(&[1000]);
        #[allow(clippy::unwrap_used)]
        let out = encode(&ev(MouseButton::Left, MouseAction::Release, 0, 0), &m).unwrap();
        assert_eq!(out, vec![0x1b, b'[', b'M', 35, 33, 33]);
    }

    #[test]
    fn sgr_press_right_at_origin() {
        let m = modes(&[1000, 1006]);
        #[allow(clippy::unwrap_used)]
        let out = encode(&ev(MouseButton::Right, MouseAction::Press, 0, 0), &m).unwrap();
        assert_eq!(out, b"\x1b[<2;1;1M".to_vec());
    }

    #[test]
    fn sgr_release_uses_lowercase_m() {
        let m = modes(&[1000, 1006]);
        #[allow(clippy::unwrap_used)]
        let out = encode(&ev(MouseButton::Left, MouseAction::Release, 4, 7), &m).unwrap();
        assert_eq!(out, b"\x1b[<0;5;8m".to_vec());
    }

    #[test]
    fn motion_requires_1002_or_1003() {
        let m1000 = modes(&[1000]);
        assert!(encode(&ev(MouseButton::Left, MouseAction::Move, 0, 0), &m1000).is_none());
        let m1002 = modes(&[1002, 1006]);
        #[allow(clippy::unwrap_used)]
        let out = encode(&ev(MouseButton::Left, MouseAction::Move, 4, 4), &m1002).unwrap();
        // button 0 + motion bit 32 = 32
        assert_eq!(out, b"\x1b[<32;5;5M".to_vec());
    }

    #[test]
    fn any_event_motion_without_button_uses_button_code_three() {
        let m = modes(&[1003, 1006]);
        #[allow(clippy::unwrap_used)]
        let out = encode(&ev(MouseButton::NoButton, MouseAction::Move, 4, 4), &m).unwrap();
        assert_eq!(out, b"\x1b[<35;5;5M".to_vec());
    }

    #[test]
    fn wheel_up_button_64() {
        let m = modes(&[1000, 1006]);
        #[allow(clippy::unwrap_used)]
        let out = encode(&ev(MouseButton::WheelUp, MouseAction::Press, 0, 0), &m).unwrap();
        assert_eq!(out, b"\x1b[<64;1;1M".to_vec());
    }

    #[test]
    fn wheel_release_returns_none() {
        let m = modes(&[1000, 1006]);
        assert!(encode(&ev(MouseButton::WheelDown, MouseAction::Release, 0, 0), &m).is_none());
    }

    #[test]
    fn modifiers_or_into_button_code() {
        let m = modes(&[1000, 1006]);
        let mut e = ev(MouseButton::Left, MouseAction::Press, 0, 0);
        e.shift = true;
        e.ctrl = true;
        // cb = 0 | shift(4) | ctrl(16) = 20
        #[allow(clippy::unwrap_used)]
        let out = encode(&e, &m).unwrap();
        assert_eq!(out, b"\x1b[<20;1;1M".to_vec());
    }

    #[test]
    fn legacy_coordinate_clamped_at_223() {
        let m = modes(&[1000]);
        #[allow(clippy::unwrap_used)]
        let out = encode(&ev(MouseButton::Left, MouseAction::Press, 300, 300), &m).unwrap();
        // col+1=301 capped to 223 → +32 = 255
        assert_eq!(out[3], 32); // cb
        assert_eq!(out[4], 255);
        assert_eq!(out[5], 255);
    }

    #[test]
    fn x10_drops_release_and_motion() {
        let m = modes(&[9]);
        let press = encode(&ev(MouseButton::Left, MouseAction::Press, 0, 0), &m);
        let rel = encode(&ev(MouseButton::Left, MouseAction::Release, 0, 0), &m);
        let mv = encode(&ev(MouseButton::Left, MouseAction::Move, 0, 0), &m);
        let wheel = encode(&ev(MouseButton::WheelUp, MouseAction::Press, 0, 0), &m);
        assert!(press.is_some());
        assert!(rel.is_none());
        assert!(mv.is_none());
        assert!(wheel.is_none());
    }

    #[test]
    fn alternate_scroll_emits_one_cursor_sequence_in_alt_screen() {
        let m = ModeState::default();
        assert_eq!(
            encode_alternate_scroll(3, &m, true),
            Some(b"\x1b[A".to_vec())
        );
        assert_eq!(
            encode_alternate_scroll(-3, &m, true),
            Some(b"\x1b[B".to_vec())
        );
        assert_eq!(encode_alternate_scroll(0, &m, true), None);
    }

    #[test]
    fn alternate_scroll_honors_decckm_and_mode_guards() {
        let mut m = ModeState {
            cursor_keys_application: true,
            ..ModeState::default()
        };
        assert_eq!(
            encode_alternate_scroll(1, &m, true),
            Some(b"\x1bOA".to_vec())
        );
        assert_eq!(
            encode_alternate_scroll(-1, &m, true),
            Some(b"\x1bOB".to_vec())
        );
        assert_eq!(encode_alternate_scroll(1, &m, false), None);

        m.alternate_scroll = false;
        assert_eq!(encode_alternate_scroll(1, &m, true), None);
    }
}
