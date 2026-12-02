//! Text transformation shared by paste encoding and exact native observation.

#[must_use]
pub fn normalize_text(text: &str, normalize_tabs: bool) -> String {
    let mut cleaned = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\r' => {}
            '\t' if normalize_tabs => cleaned.push_str("    "),
            _ => cleaned.push(ch),
        }
    }
    cleaned
}

/// Production paste encoding shared by terminal input and native observers.
#[must_use]
pub fn encode(
    text: &str,
    bracketed: bool,
    win32_input_mode: bool,
    normalize_tabs: bool,
) -> Vec<u8> {
    let cleaned = normalize_text(text, normalize_tabs);

    if win32_input_mode {
        return text_bytes(&cleaned, true);
    }

    if !bracketed {
        return cleaned.into_bytes();
    }
    let mut bytes = Vec::with_capacity(cleaned.len() + 12);
    bytes.extend_from_slice(b"\x1b[200~");
    bytes.extend_from_slice(cleaned.as_bytes());
    bytes.extend_from_slice(b"\x1b[201~");
    bytes
}

/// Encode user-entered text for the active terminal input mode.
///
/// Windows-native TUIs that enable DEC mode 9001 require Win32 input records
/// for Unicode characters. Other terminals continue receiving UTF-8 bytes.
#[must_use]
pub fn text_bytes(text: &str, win32_input_mode: bool) -> Vec<u8> {
    if win32_input_mode {
        win32_input_text_bytes(text)
    } else {
        text.as_bytes().to_vec()
    }
}

fn win32_input_text_bytes(text: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(text.len().saturating_mul(36));
    for ch in text.chars() {
        if ch == '\n' {
            // VK_RETURN=13, scan code=28, UnicodeChar=CR. Codex's Windows
            // paste-burst detector retains rapid Enter events as newlines.
            push_win32_input_record(&mut bytes, 13, 28, 13, true);
            push_win32_input_record(&mut bytes, 13, 28, 13, false);
            continue;
        }
        let mut utf16 = [0_u16; 2];
        let units = ch.encode_utf16(&mut utf16);
        for &unit in units.iter() {
            push_win32_input_record(&mut bytes, 0, 0, unit, true);
        }
        if let [unit] = units {
            // ConPTY coalesces adjacent identical key-down records by raising
            // wRepeatCount, while Crossterm 0.29 ignores that count. A release
            // separates repeated BMP characters (including spaces) without
            // adding composer input because Codex ignores key-up events.
            push_win32_input_record(&mut bytes, 0, 0, *unit, false);
        }
    }
    bytes
}

fn push_win32_input_record(
    bytes: &mut Vec<u8>,
    virtual_key: u16,
    scan_code: u16,
    unicode_unit: u16,
    key_down: bool,
) {
    push_win32_input_record_with_control_state(
        bytes,
        virtual_key,
        scan_code,
        unicode_unit,
        key_down,
        0,
    );
}

fn push_win32_input_record_with_control_state(
    bytes: &mut Vec<u8>,
    virtual_key: u16,
    scan_code: u16,
    unicode_unit: u16,
    key_down: bool,
    control_state: u16,
) {
    bytes.extend_from_slice(b"\x1b[");
    bytes.extend_from_slice(virtual_key.to_string().as_bytes());
    bytes.push(b';');
    bytes.extend_from_slice(scan_code.to_string().as_bytes());
    bytes.push(b';');
    bytes.extend_from_slice(unicode_unit.to_string().as_bytes());
    bytes.extend_from_slice(if key_down { b";1;" } else { b";0;" });
    bytes.extend_from_slice(control_state.to_string().as_bytes());
    bytes.extend_from_slice(b";1_");
}
