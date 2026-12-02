use super::screen::{PromptMark, PromptMarkKind, ScreenBuffer};
use super::sgr::palette_256;

/// Decode a standard Base64 string. `=` padding optional; whitespace tolerated.
/// Returns `None` on any byte that isn't `[A-Za-z0-9+/=]` or whitespace.
fn base64_decode(input: &str) -> Option<String> {
    /// Map a Base64 byte to its 6-bit value. `Some(0..64)` = valid digit;
    /// `None` = whitespace OR invalid; the caller separates the two by also
    /// checking against the whitespace set.
    const fn lookup(c: u8) -> Option<u8> {
        match c {
            b'A'..=b'Z' => Some(c - b'A'),
            b'a'..=b'z' => Some(c - b'a' + 26),
            b'0'..=b'9' => Some(c - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    const fn is_ws(c: u8) -> bool {
        matches!(c, b' ' | b'\t' | b'\r' | b'\n')
    }
    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    for c in input.bytes() {
        if c == b'=' || is_ws(c) {
            continue;
        }
        let v = lookup(c)?;
        buf = (buf << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            // The shifted-out byte is by construction in 0..=255.
            #[allow(clippy::cast_possible_truncation)]
            out.push((buf >> bits) as u8);
            buf &= (1u32 << bits) - 1;
        }
    }
    String::from_utf8(out).ok()
}

impl ScreenBuffer {
    /// OSC 8 — `<params>;<uri>`. Empty URI closes the active link. `id=N`
    /// param dedups against existing entries; otherwise a fresh id is minted.
    pub(crate) fn osc8_hyperlink(&mut self, payload: &str) {
        // Cap to keep memory bounded over long-running agent sessions
        // (Claude Code emits OSC 8 for every clickable file path; without
        // a cap a multi-hour session can grow `hyperlink_uris` to GBs).
        // Cells minted after this point render with no hyperlink — old
        // cells keep working until their rows scroll out.
        const HYPERLINK_TABLE_CAP: usize = 4096;

        let Some(sub) = payload.find(';') else {
            self.current_link_id = 0;
            return;
        };
        let params = &payload[..sub];
        let uri = &payload[sub + 1..];
        if uri.is_empty() {
            self.current_link_id = 0;
            return;
        }
        // Parse `key=value:key=value` for `id=...`.
        let mut id_value: &str = "";
        for kv in params.split(':') {
            if let Some(rest) = kv.strip_prefix("id=") {
                id_value = rest;
                break;
            }
        }
        if id_value.is_empty() {
            if self.hyperlink_uris.len() >= HYPERLINK_TABLE_CAP {
                self.current_link_id = 0;
                return;
            }
            self.hyperlink_uris.push(uri.to_string());
        } else {
            // Dedup against existing keyed entries.
            for (k, entry) in self.hyperlink_uris.iter().enumerate() {
                if let Some(soh) = entry.find('\x01')
                    && &entry[..soh] == id_value
                {
                    self.current_link_id = u32::try_from(k + 1).unwrap_or(0);
                    return;
                }
            }
            if self.hyperlink_uris.len() >= HYPERLINK_TABLE_CAP {
                self.current_link_id = 0;
                return;
            }
            let mut keyed = String::with_capacity(id_value.len() + 1 + uri.len());
            keyed.push_str(id_value);
            keyed.push('\x01');
            keyed.push_str(uri);
            self.hyperlink_uris.push(keyed);
        }
        self.current_link_id = u32::try_from(self.hyperlink_uris.len()).unwrap_or(0);
    }

    /// OSC 52 — `<selection>;<base64-or-?>`. `?` triggers an empty reply
    /// (paranoid-off per ADR-0002 — never leak clipboard contents). Otherwise
    /// decode base64 and push to the clipboard writer.
    pub(crate) fn osc52_clipboard(&self, payload: &str) {
        let Some(sub) = payload.find(';') else {
            return;
        };
        let b64 = &payload[sub + 1..];
        if b64 == "?" {
            self.reply("\x1b]52;;\x1b\\");
            return;
        }
        if let Some(decoded) = base64_decode(b64) {
            self.clipboard(&decoded);
        }
    }

    /// OSC 10/11/12 — query default fg / bg / cursor colour. Reply only
    /// when the payload contains `?`. Set form is silently ignored — palette
    /// writes are out of scope for v1.
    pub(crate) fn osc_fg_bg_cursor_query(&self, code: u32, payload: &str) {
        if !payload.contains('?') {
            return;
        }
        let rgb = match code {
            10 => self.reported_colors.foreground,
            11 => self.reported_colors.background,
            12 => self.reported_colors.cursor,
            _ => return,
        };
        let [r, g, b] = rgb;
        self.reply(&format!(
            "\x1b]{code};rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}\x1b\\"
        ));
    }

    /// OSC 4 — `<index>;<spec>` pairs (one or more). When `<spec>` is `?`,
    /// reply with the xterm-style palette entry as `rgb:RRRR/GGGG/BBBB`.
    /// Set form is ignored. Multiple `idx;?` pairs each emit a separate reply.
    pub(crate) fn osc4_palette_query(&self, payload: &str) {
        if payload.is_empty() {
            return;
        }
        let bytes = payload.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            // Parse the index.
            let idx_start = i;
            let mut idx: u32 = 0;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                idx = idx * 10 + u32::from(bytes[i] - b'0');
                i += 1;
            }
            if i == idx_start || i >= bytes.len() || bytes[i] != b';' {
                return;
            }
            if idx > 255 {
                return;
            }
            i += 1; // past ';'
            // Find spec end (next ';' or EOF).
            let spec_end = bytes[i..]
                .iter()
                .position(|&b| b == b';')
                .map_or(bytes.len(), |p| i + p);
            let spec = &payload[i..spec_end];
            if spec == "?" {
                let idx_u8 = u8::try_from(idx).unwrap_or(0);
                let [r, g, b] = if idx_u8 < 16 {
                    self.reported_colors.ansi[usize::from(idx_u8)]
                } else {
                    palette_256(idx_u8).into()
                };
                self.reply(&format!(
                    "\x1b]4;{idx};rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}\x1b\\"
                ));
            }
            // Set form ignored; advance past ';' if any.
            if spec_end == bytes.len() {
                break;
            }
            i = spec_end + 1;
        }
    }

    /// OSC 133 — `<kind>[;k=v...]`. Records the active screen's cursor
    /// position at emission time. `D;<exit>` parses the exit code from a
    /// bare integer (negative allowed); other sub-payloads ignored.
    pub(crate) fn osc133_prompt_mark(&mut self, payload: &str) {
        let mut chars = payload.chars();
        let kind = match chars.next() {
            Some('A') => PromptMarkKind::PromptStart,
            Some('B') => PromptMarkKind::CommandStart,
            Some('C') => PromptMarkKind::OutputStart,
            Some('D') => PromptMarkKind::CommandEnd,
            _ => return,
        };
        let row = self.active().cur_row;
        let col = self.active().cur_col;
        let mut exit_code: Option<i32> = None;
        if matches!(kind, PromptMarkKind::CommandEnd) && payload.len() > 1 {
            // Expect `D;<integer>[;...]`.
            let bytes = payload.as_bytes();
            if bytes[1] == b';' {
                let rest = &payload[2..];
                let num_end = rest.find(';').unwrap_or(rest.len());
                let num = &rest[..num_end];
                if !num.is_empty()
                    && let Ok(n) = num.parse::<i32>()
                {
                    exit_code = Some(n);
                }
            }
        }
        self.prompt_marks.push(PromptMark {
            kind,
            row,
            col,
            exit_code,
        });
    }
}
