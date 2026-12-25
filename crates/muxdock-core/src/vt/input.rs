//! Portable encoding for input modes negotiated by the terminal host.

/// Encode a logical Escape for the host's active input transport.
///
/// DEC private mode 9001 requires a `VK_ESCAPE` press/release pair even when
/// the viewer is a browser or runs on a different operating system. The
/// control state uses Win32 bits: Alt=0x02, Ctrl=0x08, Shift=0x10.
#[must_use]
pub fn escape_bytes(win32_input_mode: bool, control_state: u8) -> Vec<u8> {
    if win32_input_mode {
        format!("\x1b[27;1;27;1;{control_state};1_\x1b[27;1;27;0;{control_state};1_").into_bytes()
    } else {
        vec![0x1b]
    }
}

/// Encode a browser terminal control using the Host's negotiated modes.
/// Unknown controls fail closed instead of becoming literal command text.
#[must_use]
pub fn named_key_bytes(
    name: &str,
    win32: bool,
    application_cursor: bool,
    control_state: u8,
) -> Option<Vec<u8>> {
    let (vk, scan, character, legacy): (u16, u16, u16, &[u8]) = match name {
        "escape" => return Some(escape_bytes(win32, control_state)),
        "enter" | "terminal-enter" => (13, 28, 13, b"\r"),
        "tab" => (9, 15, 9, b"\t"),
        "backspace" => (8, 14, 8, b"\x7f"),
        "delete" => (46, 83, 0, b"\x1b[3~"),
        "home" => (36, 71, 0, b"\x1b[H"),
        "end" => (35, 79, 0, b"\x1b[F"),
        "page-up" => (33, 73, 0, b"\x1b[5~"),
        "page-down" => (34, 81, 0, b"\x1b[6~"),
        "arrow-up" => (
            38,
            72,
            0,
            if application_cursor {
                b"\x1bOA"
            } else {
                b"\x1b[A"
            },
        ),
        "arrow-down" => (
            40,
            80,
            0,
            if application_cursor {
                b"\x1bOB"
            } else {
                b"\x1b[B"
            },
        ),
        "arrow-left" => (
            37,
            75,
            0,
            if application_cursor {
                b"\x1bOD"
            } else {
                b"\x1b[D"
            },
        ),
        "arrow-right" => (
            39,
            77,
            0,
            if application_cursor {
                b"\x1bOC"
            } else {
                b"\x1b[C"
            },
        ),
        // Ctrl+/ shares the legacy Ctrl+7 (US) byte. In console mode keep
        // the actual slash (VK_OEM_2, scan 0x35) and the Ctrl modifier.
        "ctrl-/" if matches!(control_state, 0 | 8) => {
            return Some(if win32 {
                win32_key_pair(0xbf, 0x35, u16::from(b'/'), 8)
            } else {
                vec![0x1f]
            });
        }
        _ if name.starts_with("ctrl-") && name.len() == 6 => {
            let character = *name.as_bytes().last()?;
            if !character.is_ascii_lowercase() {
                return None;
            }
            let control = character - b'a' + 1;
            if !win32 {
                return Some(vec![control]);
            }
            // The virtual key and control state identify the chord; scan code
            // zero is valid for these synthesized console records.
            let vk = u16::from(character.to_ascii_uppercase());
            return Some(win32_key_pair(vk, 0, u16::from(control), control_state | 8));
        }
        _ => return None,
    };
    if win32 {
        Some(win32_key_pair(vk, scan, character, control_state))
    } else if control_state == 0 || matches!(name, "enter" | "terminal-enter") {
        Some(legacy.to_vec())
    } else if name.starts_with("arrow-") || matches!(name, "home" | "end") {
        let modifier = 1
            + u8::from(control_state & 16 != 0)
            + 2 * u8::from(control_state & 2 != 0)
            + 4 * u8::from(control_state & 8 != 0);
        Some(format!("\x1b[1;{modifier}{}", char::from(*legacy.last()?)).into_bytes())
    } else if name == "tab" && control_state == 16 {
        Some(b"\x1b[Z".to_vec())
    } else {
        None
    }
}

/// True when terminal input carries an Enter key press: a bare CR or LF, a
/// DEC 9001 `VK_RETURN` key-down record, or a kitty-protocol `CSI 13 u`.
/// Text inside a bracketed paste is not a key press.
///
/// A held (exited) pane uses this to turn a remote viewer's Enter into the
/// same relaunch as a local Enter (ADR-0264).
#[must_use]
pub fn submits_enter(bytes: &[u8]) -> bool {
    const PASTE_START: &[u8] = b"\x1b[200~";
    const PASTE_END: &[u8] = b"\x1b[201~";
    let mut i = 0;
    while let Some(&byte) = bytes.get(i) {
        let rest = &bytes[i..];
        if rest.starts_with(PASTE_START) {
            let body = &rest[PASTE_START.len()..];
            let Some(end) = body
                .windows(PASTE_END.len())
                .position(|window| window == PASTE_END)
            else {
                return false;
            };
            i += PASTE_START.len() + end + PASTE_END.len();
            continue;
        }
        match byte {
            b'\r' | b'\n' => return true,
            0x1b if rest.get(1) == Some(&b'[') => {
                let params = &rest[2..];
                let Some(len) = params
                    .iter()
                    .position(|value| (0x40..=0x7e).contains(value))
                else {
                    return false;
                };
                if csi_is_enter_press(&params[..len], params[len]) {
                    return true;
                }
                i += 2 + len + 1;
            }
            _ => i += 1,
        }
    }
    false
}

/// One CSI sequence (parameters, final byte) that encodes an Enter press.
fn csi_is_enter_press(params: &[u8], final_byte: u8) -> bool {
    let Ok(params) = std::str::from_utf8(params) else {
        return false;
    };
    let mut fields = params.split(';');
    match final_byte {
        // DEC 9001: Vk;Scan;Unicode;Down;State;Repeat
        b'_' => {
            let virtual_key = fields.next();
            let _scan_code = fields.next();
            let unicode = fields.next();
            let key_down = fields.next();
            key_down == Some("1") && (virtual_key == Some("13") || unicode == Some("13"))
        }
        // Kitty keyboard protocol: 13[;modifiers[:event]]u, 3 = release.
        b'u' => {
            fields.next().and_then(|key| key.split(':').next()) == Some("13")
                && !fields.next().is_some_and(|mods| mods.ends_with(":3"))
        }
        _ => false,
    }
}

fn win32_key_pair(vk: u16, scan: u16, character: u16, controls: u8) -> Vec<u8> {
    format!(
        "\x1b[{vk};{scan};{character};1;{controls};1_\x1b[{vk};{scan};{character};0;{controls};1_"
    )
    .into_bytes()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn ctrl_slash_is_a_single_control_or_a_console_slash_with_ctrl() {
        // The edit bar sends the key name alone, the keyboard includes Ctrl.
        for state in [0, 8] {
            assert_eq!(
                named_key_bytes("ctrl-/", false, true, state).unwrap(),
                b"\x1f"
            );
            assert_eq!(
                named_key_bytes("ctrl-/", true, false, state).unwrap(),
                b"\x1b[191;53;47;1;8;1_\x1b[191;53;47;0;8;1_"
            );
        }
        assert!(named_key_bytes("ctrl-/", false, false, 10).is_none());
        assert!(named_key_bytes("ctrl-?", false, false, 8).is_none());
    }

    #[test]
    fn named_keys_follow_application_cursor_and_console_modes() {
        assert_eq!(
            named_key_bytes("arrow-up", false, false, 0).unwrap(),
            b"\x1b[A"
        );
        assert_eq!(
            named_key_bytes("arrow-up", false, true, 0).unwrap(),
            b"\x1bOA"
        );
        assert_eq!(
            named_key_bytes("arrow-down", true, true, 0).unwrap(),
            b"\x1b[40;80;0;1;0;1_\x1b[40;80;0;0;0;1_"
        );
        assert_eq!(
            named_key_bytes("enter", true, false, 0).unwrap(),
            b"\x1b[13;28;13;1;0;1_\x1b[13;28;13;0;0;1_"
        );
        assert_eq!(
            named_key_bytes("ctrl-c", true, false, 0).unwrap(),
            b"\x1b[67;0;3;1;8;1_\x1b[67;0;3;0;8;1_"
        );
        assert_eq!(
            named_key_bytes("arrow-left", false, true, 24).unwrap(),
            b"\x1b[1;6D"
        );
        assert!(named_key_bytes("/resume", false, false, 0).is_none());
    }

    #[test]
    fn enter_presses_are_recognised_in_every_input_mode() {
        assert!(submits_enter(b"\r"));
        assert!(submits_enter(b"\n"));
        assert!(submits_enter(b"abc\r"));
        assert!(submits_enter(b"\x1b\r"), "Alt+Enter");
        assert!(submits_enter(
            &named_key_bytes("enter", true, false, 0).unwrap()
        ));
        assert!(submits_enter(b"\x1b[13u"));
        assert!(submits_enter(b"\x1b[13;5u"));
    }

    #[test]
    fn other_input_is_not_an_enter_press() {
        assert!(!submits_enter(b""));
        assert!(!submits_enter(b"abc"));
        assert!(!submits_enter(b"\x1b[A"));
        assert!(!submits_enter(
            &named_key_bytes("arrow-up", true, false, 0).unwrap()
        ));
        assert!(!submits_enter(&escape_bytes(true, 0)));
        // Key-up half of the Win32 Enter pair alone.
        assert!(!submits_enter(b"\x1b[13;28;13;0;0;1_"));
        assert!(!submits_enter(b"\x1b[13;1:3u"), "kitty release");
        assert!(!submits_enter(b"\x1b[1"), "truncated CSI");
    }

    #[test]
    fn a_bracketed_paste_is_not_an_enter_press() {
        assert!(!submits_enter(b"\x1b[200~line one\rline two\x1b[201~"));
        assert!(submits_enter(b"\x1b[200~text\x1b[201~\r"));
        assert!(!submits_enter(b"\x1b[200~unterminated\r"));
    }
}
