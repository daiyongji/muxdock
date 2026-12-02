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
}
