//! Paul Williams DEC ANSI parser, M1-scope.
//!
//! Owns its `VtSink`. One parser per PTY stream. Stateful, single-threaded,
//! preserves state across `feed` calls (so callers can stream partial chunks
//! straight from `read`).

use muxdock_share_proto::snapshot as wire;

/// Consumer of parsed VT events. Default impls are no-ops so callers
/// override only what they need.
pub trait VtSink {
    /// A printable codepoint (post-UTF-8 decode) lands on the screen.
    fn print(&mut self, _cp: char) {}

    /// A C0 control (e.g. CR=0x0D, LF=0x0A, BS=0x08, BEL=0x07, HT=0x09).
    fn execute(&mut self, _c0: u8) {}

    /// `CSI <params> <intermediates> <final>`. `final_byte` is `0x40..=0x7E`.
    fn csi_dispatch(&mut self, _final_byte: u8, _params: &[u16], _intermediates: &[u8]) {}

    /// `ESC <intermediates> <final>`. `final_byte` is `0x30..=0x7E` excluding
    /// CSI / OSC / DCS introducers.
    fn esc_dispatch(&mut self, _final_byte: u8, _intermediates: &[u8]) {}

    /// Complete OSC string (after `ST` or `BEL`). `data` is raw bytes between
    /// `OSC` (`ESC ]` or `0x9D`) and the terminator, neither end included.
    /// Splitting into `;`-separated params is the sink's job.
    fn osc_dispatch(&mut self, _data: &str, _bel_terminated: bool) {}
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
enum State {
    Ground,
    Escape,
    EscapeIntermediate,
    CsiEntry,
    CsiParam,
    CsiIntermediate,
    CsiIgnore,
    OscString,
    OscEscape,
}

const MAX_PARAMS: usize = 16;
const MAX_INTERMEDIATES: usize = 2;
const MAX_OSC_BYTES: usize = 4096;

pub struct VtParser<S: VtSink> {
    sink: S,
    state: State,

    // CSI / ESC collection buffers
    params: [u16; MAX_PARAMS],
    param_count: usize,
    current_param_has_digits: bool,
    current_param: u32,
    intermediates: [u8; MAX_INTERMEDIATES],
    intermediate_count: usize,

    // OSC collection buffer
    osc_buffer: [u8; MAX_OSC_BYTES],
    osc_len: usize,
    osc_overflow: bool,

    // UTF-8 accumulator (Ground state)
    utf8_cp: u32,
    utf8_bytes_remaining: u8,
}

impl<S: VtSink> VtParser<S> {
    /// Build a parser over the given sink. The sink is owned and lives
    /// for the lifetime of the parser.
    pub fn new(sink: S) -> Self {
        Self {
            sink,
            state: State::Ground,
            params: [0; MAX_PARAMS],
            param_count: 0,
            current_param_has_digits: false,
            current_param: 0,
            intermediates: [0; MAX_INTERMEDIATES],
            intermediate_count: 0,
            osc_buffer: [0; MAX_OSC_BYTES],
            osc_len: 0,
            osc_overflow: false,
            utf8_cp: 0,
            utf8_bytes_remaining: 0,
        }
    }

    /// Feed bytes straight from `read`. Safe to call repeatedly with
    /// partial chunks — all state is preserved across calls.
    pub fn feed(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.dispatch_byte(b);
        }
    }

    /// Reset state machine (e.g. after PTY swap). Does NOT touch the sink.
    pub fn reset(&mut self) {
        self.state = State::Ground;
        self.param_count = 0;
        self.current_param_has_digits = false;
        self.current_param = 0;
        self.intermediate_count = 0;
        self.osc_len = 0;
        self.osc_overflow = false;
        self.utf8_cp = 0;
        self.utf8_bytes_remaining = 0;
    }

    /// Borrow the underlying sink (e.g. to query screen state).
    pub fn sink(&self) -> &S {
        &self.sink
    }

    /// Borrow the underlying sink mutably.
    pub fn sink_mut(&mut self) -> &mut S {
        &mut self.sink
    }

    /// Consume the parser and return the sink.
    pub fn into_sink(self) -> S {
        self.sink
    }

    pub(crate) fn export_snapshot_state(
        &self,
    ) -> Result<wire::ParserSnapshotV1, wire::SnapshotValidationError> {
        let snapshot = wire::ParserSnapshotV1 {
            state: export_parser_state(self.state),
            params: self.params[..self.param_count].to_vec(),
            current_param_has_digits: self.current_param_has_digits,
            current_param: self.current_param,
            intermediates: self.intermediates[..self.intermediate_count].to_vec(),
            osc_buffer: self.osc_buffer[..self.osc_len].to_vec(),
            osc_overflow: self.osc_overflow,
            utf8_codepoint: self.utf8_cp,
            utf8_bytes_remaining: self.utf8_bytes_remaining,
        };
        snapshot.validate()?;
        Ok(snapshot)
    }

    pub(crate) fn import_snapshot_state(
        sink: S,
        snapshot: wire::ParserSnapshotV1,
    ) -> Result<Self, wire::SnapshotValidationError> {
        snapshot.validate()?;
        let wire::ParserSnapshotV1 {
            state,
            params: snapshot_params,
            current_param_has_digits,
            current_param,
            intermediates: snapshot_intermediates,
            osc_buffer: snapshot_osc,
            osc_overflow,
            utf8_codepoint,
            utf8_bytes_remaining,
        } = snapshot;
        let mut params = [0; MAX_PARAMS];
        params[..snapshot_params.len()].copy_from_slice(&snapshot_params);
        let mut intermediates = [0; MAX_INTERMEDIATES];
        intermediates[..snapshot_intermediates.len()].copy_from_slice(&snapshot_intermediates);
        let mut osc_buffer = [0; MAX_OSC_BYTES];
        osc_buffer[..snapshot_osc.len()].copy_from_slice(&snapshot_osc);

        Ok(Self {
            sink,
            state: import_parser_state(state),
            params,
            param_count: snapshot_params.len(),
            current_param_has_digits,
            current_param,
            intermediates,
            intermediate_count: snapshot_intermediates.len(),
            osc_buffer,
            osc_len: snapshot_osc.len(),
            osc_overflow,
            utf8_cp: utf8_codepoint,
            utf8_bytes_remaining,
        })
    }

    fn dispatch_byte(&mut self, b: u8) {
        // CAN and SUB abort any in-progress sequence and return to Ground.
        if b == 0x18 || b == 0x1A {
            self.reset();
            return;
        }

        // ESC restarts a sequence from anywhere except inside OSC, where
        // ESC may be the first half of ST (ESC \). Translated from
        // src/term/vt_parser.cpp at 0ae5368, lines 101-110.
        if b == 0x1B && !matches!(self.state, State::OscString | State::OscEscape) {
            self.param_count = 0;
            self.intermediate_count = 0;
            self.current_param = 0;
            self.current_param_has_digits = false;
            self.state = State::Escape;
            return;
        }

        match self.state {
            State::Ground => self.ground_byte(b),
            State::Escape => self.escape_byte(b),
            State::EscapeIntermediate => self.escape_intermediate_byte(b),
            State::CsiEntry => self.csi_entry_byte(b),
            State::CsiParam => self.csi_param_byte(b),
            State::CsiIntermediate => self.csi_intermediate_byte(b),
            State::CsiIgnore => self.csi_ignore_byte(b),
            State::OscString => self.osc_string_byte(b),
            State::OscEscape => self.osc_escape_byte(b),
        }
    }

    fn finish_param_if_needed(&mut self) {
        if (self.current_param_has_digits || self.param_count > 0) && self.param_count < MAX_PARAMS
        {
            self.params[self.param_count] =
                u16::try_from(self.current_param.min(u32::from(u16::MAX))).unwrap_or(u16::MAX);
            self.param_count += 1;
        }
        self.current_param = 0;
        self.current_param_has_digits = false;
    }

    fn escape_byte(&mut self, b: u8) {
        match b {
            0x18 | 0x1A => {
                // CAN / SUB — abort, return to ground
                self.state = State::Ground;
                self.sink.execute(b);
            }
            0x1B => {
                // ESC ESC — restart escape
                self.state = State::Escape;
                self.intermediate_count = 0;
            }
            b'[' => {
                self.state = State::CsiEntry;
                self.param_count = 0;
                self.current_param = 0;
                self.current_param_has_digits = false;
                self.intermediate_count = 0;
            }
            b']' => {
                self.state = State::OscString;
                self.osc_len = 0;
                self.osc_overflow = false;
            }
            0x20..=0x2F => {
                // Intermediate
                if self.intermediate_count < MAX_INTERMEDIATES {
                    self.intermediates[self.intermediate_count] = b;
                    self.intermediate_count += 1;
                }
                self.state = State::EscapeIntermediate;
            }
            0x30..=0x7E => {
                // ESC dispatch
                self.sink
                    .esc_dispatch(b, &self.intermediates[..self.intermediate_count]);
                self.state = State::Ground;
            }
            _ => {
                self.state = State::Ground;
            }
        }
    }

    fn escape_intermediate_byte(&mut self, b: u8) {
        match b {
            0x20..=0x2F => {
                if self.intermediate_count < MAX_INTERMEDIATES {
                    self.intermediates[self.intermediate_count] = b;
                    self.intermediate_count += 1;
                }
            }
            0x30..=0x7E => {
                self.sink
                    .esc_dispatch(b, &self.intermediates[..self.intermediate_count]);
                self.state = State::Ground;
            }
            _ => {
                self.state = State::Ground;
            }
        }
    }

    #[allow(clippy::cognitive_complexity)]
    // translated from src/term/vt_parser.cpp at 0ae5368, lines 163-201
    fn csi_entry_byte(&mut self, b: u8) {
        match b {
            0x30..=0x3F => {
                // Private markers: ?, <, =, > (0x3C..=0x3F) or digits (0x30..=0x39)
                if b.is_ascii_digit() {
                    self.current_param = u32::from(b - b'0');
                    self.current_param_has_digits = true;
                } else if b == b';' || b == b':' {
                    // Empty leading param counts as 0.
                    if self.param_count < MAX_PARAMS {
                        self.params[self.param_count] = 0;
                        self.param_count += 1;
                    }
                } else {
                    // Private markers: ?, <, =, >. Treat as intermediate collectors.
                    if self.intermediate_count < MAX_INTERMEDIATES {
                        self.intermediates[self.intermediate_count] = b;
                        self.intermediate_count += 1;
                    }
                }
                self.state = State::CsiParam;
            }
            0x20..=0x2F => {
                // Intermediate
                if self.intermediate_count < MAX_INTERMEDIATES {
                    self.intermediates[self.intermediate_count] = b;
                    self.intermediate_count += 1;
                }
                self.state = State::CsiIntermediate;
            }
            0x40..=0x7E => {
                // Final byte
                self.finish_param_if_needed();
                self.sink.csi_dispatch(
                    b,
                    &self.params[..self.param_count],
                    &self.intermediates[..self.intermediate_count],
                );
                self.state = State::Ground;
            }
            0x00..=0x1F => {
                // C0 control
                self.sink.execute(b);
            }
            _ => {
                self.state = State::CsiIgnore;
            }
        }
    }

    #[allow(clippy::cognitive_complexity)]
    // translated from src/term/vt_parser.cpp at 0ae5368, lines 203-237
    fn csi_param_byte(&mut self, b: u8) {
        match b {
            b'0'..=b'9' => {
                self.current_param = self.current_param * 10 + u32::from(b - b'0');
                if self.current_param > 0xFFFF {
                    self.current_param = 0xFFFF;
                }
                self.current_param_has_digits = true;
            }
            b';' | b':' => {
                if self.param_count < MAX_PARAMS {
                    self.params[self.param_count] = if self.current_param_has_digits {
                        u16::try_from(self.current_param).unwrap_or(u16::MAX)
                    } else {
                        0
                    };
                    self.param_count += 1;
                }
                self.current_param = 0;
                self.current_param_has_digits = false;
            }
            0x20..=0x2F => {
                // Intermediate
                self.finish_param_if_needed();
                if self.intermediate_count < MAX_INTERMEDIATES {
                    self.intermediates[self.intermediate_count] = b;
                    self.intermediate_count += 1;
                }
                self.state = State::CsiIntermediate;
            }
            0x40..=0x7E => {
                // Final byte
                self.finish_param_if_needed();
                self.sink.csi_dispatch(
                    b,
                    &self.params[..self.param_count],
                    &self.intermediates[..self.intermediate_count],
                );
                self.state = State::Ground;
            }
            0x00..=0x1F => {
                // C0 control
                self.sink.execute(b);
            }
            _ => {
                self.state = State::CsiIgnore;
            }
        }
    }

    #[allow(clippy::cognitive_complexity)]
    // translated from src/term/vt_parser.cpp at 0ae5368, lines 239-254
    fn csi_intermediate_byte(&mut self, b: u8) {
        match b {
            0x20..=0x2F => {
                if self.intermediate_count < MAX_INTERMEDIATES {
                    self.intermediates[self.intermediate_count] = b;
                    self.intermediate_count += 1;
                }
            }
            0x40..=0x7E => {
                // Final byte
                self.sink.csi_dispatch(
                    b,
                    &self.params[..self.param_count],
                    &self.intermediates[..self.intermediate_count],
                );
                self.state = State::Ground;
            }
            0x00..=0x1F => {
                // C0 control
                self.sink.execute(b);
            }
            _ => {
                self.state = State::CsiIgnore;
            }
        }
    }

    fn csi_ignore_byte(&mut self, b: u8) {
        if (0x40..=0x7E).contains(&b) {
            // Final byte
            self.state = State::Ground;
        }
    }

    fn osc_string_byte(&mut self, b: u8) {
        match b {
            0x07 => {
                // BEL terminator
                self.dispatch_osc(true);
            }
            0x1B => {
                self.state = State::OscEscape;
            }
            0x18 | 0x1A => {
                // CAN / SUB abort
                self.state = State::Ground;
                self.osc_len = 0;
                self.osc_overflow = false;
            }
            _ => {
                if self.osc_len < MAX_OSC_BYTES {
                    self.osc_buffer[self.osc_len] = b;
                    self.osc_len += 1;
                } else {
                    self.osc_overflow = true;
                }
            }
        }
    }

    fn osc_escape_byte(&mut self, b: u8) {
        if b == b'\\' {
            // ST terminator
            self.dispatch_osc(false);
        } else {
            // Aborted; treat as ground after dropping
            self.state = State::Ground;
            self.osc_len = 0;
            self.osc_overflow = false;
        }
    }

    fn dispatch_osc(&mut self, bel: bool) {
        if !self.osc_overflow {
            let payload = String::from_utf8_lossy(&self.osc_buffer[..self.osc_len]);
            self.sink.osc_dispatch(&payload, bel);
        }
        self.state = State::Ground;
        self.osc_len = 0;
        self.osc_overflow = false;
    }

    fn ground_byte(&mut self, b: u8) {
        // Continuation byte? (10xxxxxx pattern)
        if (b & 0xC0) == 0x80 {
            if self.utf8_bytes_remaining == 0 {
                // Stray continuation — emit replacement and drop.
                self.sink.print('\u{FFFD}');
                return;
            }
            self.utf8_cp = (self.utf8_cp << 6) | u32::from(b & 0x3F);
            self.utf8_bytes_remaining -= 1;
            if self.utf8_bytes_remaining == 0 {
                let cp = char::from_u32(self.utf8_cp).unwrap_or('\u{FFFD}');
                self.sink.print(cp);
            }
            return;
        }

        // Mid-sequence interruption: a non-continuation byte arrived while we
        // were collecting a multi-byte sequence. Emit replacement for what we
        // had so far, then re-classify b as a fresh start.
        if self.utf8_bytes_remaining > 0 {
            self.sink.print('\u{FFFD}');
            self.utf8_bytes_remaining = 0;
            self.utf8_cp = 0;
        }

        // Now b is a non-continuation byte at the start of a sequence (or ASCII).
        if b < 0x80 {
            // ASCII fast path. ESC is handled by the global intercept in
            // dispatch_byte; we never see it here.
            if b < 0x20 || b == 0x7F {
                self.sink.execute(b);
            } else {
                self.sink.print(b as char);
            }
        } else if (b & 0xE0) == 0xC0 {
            // 2-byte lead: 110xxxxx
            self.utf8_bytes_remaining = 1;
            self.utf8_cp = u32::from(b & 0x1F);
        } else if (b & 0xF0) == 0xE0 {
            // 3-byte lead: 1110xxxx
            self.utf8_bytes_remaining = 2;
            self.utf8_cp = u32::from(b & 0x0F);
        } else if (b & 0xF8) == 0xF0 {
            // 4-byte lead: 11110xxx
            self.utf8_bytes_remaining = 3;
            self.utf8_cp = u32::from(b & 0x07);
        } else {
            // 0xC0 / 0xC1 / 0xF5..0xFF: invalid lead bytes — emit replacement.
            self.sink.print('\u{FFFD}');
        }
    }
}

const fn export_parser_state(state: State) -> wire::ParserStateV1 {
    match state {
        State::Ground => wire::ParserStateV1::Ground,
        State::Escape => wire::ParserStateV1::Escape,
        State::EscapeIntermediate => wire::ParserStateV1::EscapeIntermediate,
        State::CsiEntry => wire::ParserStateV1::CsiEntry,
        State::CsiParam => wire::ParserStateV1::CsiParam,
        State::CsiIntermediate => wire::ParserStateV1::CsiIntermediate,
        State::CsiIgnore => wire::ParserStateV1::CsiIgnore,
        State::OscString => wire::ParserStateV1::OscString,
        State::OscEscape => wire::ParserStateV1::OscEscape,
    }
}

const fn import_parser_state(state: wire::ParserStateV1) -> State {
    match state {
        wire::ParserStateV1::Ground => State::Ground,
        wire::ParserStateV1::Escape => State::Escape,
        wire::ParserStateV1::EscapeIntermediate => State::EscapeIntermediate,
        wire::ParserStateV1::CsiEntry => State::CsiEntry,
        wire::ParserStateV1::CsiParam => State::CsiParam,
        wire::ParserStateV1::CsiIntermediate => State::CsiIntermediate,
        wire::ParserStateV1::CsiIgnore => State::CsiIgnore,
        wire::ParserStateV1::OscString => State::OscString,
        wire::ParserStateV1::OscEscape => State::OscEscape,
    }
}

#[cfg(test)]
pub mod test_helpers {
    use super::*;

    #[derive(Default)]
    pub struct RecordingSink {
        pub printed: String,
        pub c0: Vec<u8>,
        pub csi: Vec<RecordedCsi>,
        pub esc: Vec<RecordedEsc>,
        pub osc: Vec<RecordedOsc>,
    }

    pub struct RecordedCsi {
        pub final_byte: u8,
        pub params: Vec<u16>,
        pub intermediates: Vec<u8>,
    }
    pub struct RecordedEsc {
        pub final_byte: u8,
        pub intermediates: Vec<u8>,
    }
    pub struct RecordedOsc {
        pub data: String,
        pub bel: bool,
    }

    impl VtSink for RecordingSink {
        fn print(&mut self, cp: char) {
            self.printed.push(cp);
        }
        fn execute(&mut self, c0: u8) {
            self.c0.push(c0);
        }
        fn csi_dispatch(&mut self, final_byte: u8, p: &[u16], i: &[u8]) {
            self.csi.push(RecordedCsi {
                final_byte,
                params: p.to_vec(),
                intermediates: i.to_vec(),
            });
        }
        fn esc_dispatch(&mut self, final_byte: u8, i: &[u8]) {
            self.esc.push(RecordedEsc {
                final_byte,
                intermediates: i.to_vec(),
            });
        }
        fn osc_dispatch(&mut self, data: &str, bel: bool) {
            self.osc.push(RecordedOsc {
                data: data.to_string(),
                bel,
            });
        }
    }

    pub fn feed_str<S: VtSink>(p: &mut VtParser<S>, s: &str) {
        p.feed(s.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::test_helpers::{RecordingSink, feed_str};
    use super::*;

    #[test]
    fn ground_prints_ascii_and_executes_c0() {
        let mut p = VtParser::new(RecordingSink::default());
        feed_str(&mut p, "ab\r\nc");
        let s = p.sink();
        assert_eq!(s.printed, "abc");
        assert_eq!(s.c0, vec![b'\r', b'\n']);
    }

    #[test]
    fn empty_feed_is_noop() {
        let mut p = VtParser::new(RecordingSink::default());
        p.feed(&[]);
        assert!(p.sink().printed.is_empty());
        assert!(p.sink().c0.is_empty());
    }

    #[test]
    fn utf8_multibyte_decodes_to_codepoint() {
        let mut p = VtParser::new(RecordingSink::default());
        feed_str(&mut p, "中文");
        assert_eq!(p.sink().printed, "中文");
    }

    #[test]
    fn utf8_partial_byte_split_across_feeds_resumes_correctly() {
        // 中 = E4 B8 AD  (3 bytes)
        let mut p = VtParser::new(RecordingSink::default());
        p.feed(&[0xE4]);
        assert_eq!(p.sink().printed, "");
        p.feed(&[0xB8]);
        assert_eq!(p.sink().printed, "");
        p.feed(&[0xAD]);
        assert_eq!(p.sink().printed, "中");
    }

    #[test]
    fn malformed_utf8_emits_replacement() {
        // Stray continuation byte (0xA9 alone) → U+FFFD
        let mut p = VtParser::new(RecordingSink::default());
        p.feed(&[0xA9]);
        assert_eq!(p.sink().printed, "\u{FFFD}");
    }

    #[test]
    fn csi_with_two_parameters_dispatches_correctly() {
        let mut p = VtParser::new(RecordingSink::default());
        feed_str(&mut p, "\x1b[12;34H");
        let csi = &p.sink().csi;
        assert_eq!(csi.len(), 1);
        assert_eq!(csi[0].final_byte, b'H');
        assert_eq!(csi[0].params, vec![12, 34]);
        assert!(csi[0].intermediates.is_empty());
    }

    #[test]
    fn csi_with_no_parameters_yields_empty_param_list() {
        let mut p = VtParser::new(RecordingSink::default());
        feed_str(&mut p, "\x1b[H");
        let csi = &p.sink().csi;
        assert_eq!(csi.len(), 1);
        assert!(csi[0].params.is_empty());
    }

    #[test]
    fn csi_private_marker_question_is_collected_as_intermediate() {
        let mut p = VtParser::new(RecordingSink::default());
        feed_str(&mut p, "\x1b[?25h");
        let csi = &p.sink().csi;
        assert_eq!(csi.len(), 1);
        assert_eq!(csi[0].final_byte, b'h');
        assert_eq!(csi[0].params, vec![25]);
        assert_eq!(csi[0].intermediates, vec![b'?']);
    }

    #[test]
    fn osc8_hyperlink_with_bel_terminator() {
        let mut p = VtParser::new(RecordingSink::default());
        feed_str(&mut p, "\x1b]8;;https://example.com\x07");
        let osc = &p.sink().osc;
        assert_eq!(osc.len(), 1);
        assert_eq!(osc[0].data, "8;;https://example.com");
        assert!(osc[0].bel);
    }

    #[test]
    fn osc_terminated_by_st() {
        let mut p = VtParser::new(RecordingSink::default());
        feed_str(&mut p, "\x1b]0;title\x1b\\");
        let osc = &p.sink().osc;
        assert_eq!(osc.len(), 1);
        assert_eq!(osc[0].data, "0;title");
        assert!(!osc[0].bel);
    }

    #[test]
    fn esc_dispatch_with_no_intermediates() {
        let mut p = VtParser::new(RecordingSink::default());
        feed_str(&mut p, "\x1bM"); // RI
        let esc = &p.sink().esc;
        assert_eq!(esc.len(), 1);
        assert_eq!(esc[0].final_byte, b'M');
        assert!(esc[0].intermediates.is_empty());
    }

    #[test]
    fn can_aborts_an_in_progress_csi() {
        let mut p = VtParser::new(RecordingSink::default());
        feed_str(&mut p, "\x1b[12");
        p.feed(&[0x18]); // CAN
        feed_str(&mut p, "x");
        // CSI was aborted; the trailing x should print as ground.
        assert!(p.sink().csi.is_empty());
        assert_eq!(p.sink().printed, "x");
    }

    #[test]
    fn reset_clears_state_mid_sequence() {
        let mut p = VtParser::new(RecordingSink::default());
        feed_str(&mut p, "\x1b[12");
        p.reset();
        feed_str(&mut p, "x");
        // After reset, the CSI prefix is gone; x prints normally.
        assert!(p.sink().csi.is_empty());
        assert_eq!(p.sink().printed, "x");
    }

    #[test]
    fn esc_mid_csi_restarts_the_sequence() {
        // C++ vt_parser.cpp:101-110 — ESC outside OSC restarts the sequence.
        // The first CSI prefix `[12;34` is dropped when a fresh ESC arrives;
        // the second CSI `[5H` dispatches normally.
        let mut p = VtParser::new(RecordingSink::default());
        feed_str(&mut p, "\x1b[12;34\x1b[5H");
        let csi = &p.sink().csi;
        assert_eq!(csi.len(), 1, "only the second CSI should dispatch");
        assert_eq!(csi[0].final_byte, b'H');
        assert_eq!(csi[0].params, vec![5]);
    }

    #[test]
    fn esc_inside_osc_does_not_abort_unless_followed_by_st() {
        // ESC inside OSC may be the first half of ST (ESC \). A bare ESC
        // followed by a non-`\` byte aborts the OSC (per osc_escape_byte).
        // ESC followed by `\` completes the OSC normally.
        let mut p = VtParser::new(RecordingSink::default());
        feed_str(&mut p, "\x1b]0;hello\x1b\\");
        let osc = &p.sink().osc;
        assert_eq!(osc.len(), 1);
        assert_eq!(osc[0].data, "0;hello");
        assert!(!osc[0].bel);
    }
}
