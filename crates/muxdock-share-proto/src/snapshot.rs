use crate::{SNAPSHOT_FORMAT_VERSION, payload::TerminalSeq};
use serde::{Deserialize, Serialize};
use std::{error::Error as StdError, fmt};

pub const SNAPSHOT_DIMENSION_MAX: u16 = 4096;
pub const SNAPSHOT_SCROLLBACK_MAX_ROWS: usize = 1000;
pub const SNAPSHOT_SCROLLBACK_CAPACITY_MAX: u32 = 50_000;
pub const SNAPSHOT_HYPERLINK_MAX_ENTRIES: usize = 4096;
pub const SNAPSHOT_PROMPT_MARK_MAX_ENTRIES: usize = 8192;
pub const SNAPSHOT_TEXT_MAX_BYTES: usize = 4096;
pub const PARSER_MAX_PARAMS: usize = 16;
pub const PARSER_MAX_INTERMEDIATES: usize = 2;
pub const PARSER_MAX_OSC_BYTES: usize = 4096;

const ATTR_FLAGS_V1_MASK: u16 = 0x00ff;
const UTF8_ACCUMULATOR_MAX: u32 = 0x1f_ffff;

/// Canonical PTY geometry captured by a terminal bootstrap.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenSizeV1 {
    pub cols: u16,
    pub rows: u16,
}

impl ScreenSizeV1 {
    /// Validate nonzero protocol V1 dimensions.
    ///
    /// # Errors
    ///
    /// Returns [`SnapshotValidationError::InvalidDimensions`] when either
    /// dimension is zero or exceeds [`SNAPSHOT_DIMENSION_MAX`].
    pub fn validate(self) -> Result<(), SnapshotValidationError> {
        if self.cols == 0
            || self.rows == 0
            || self.cols > SNAPSHOT_DIMENSION_MAX
            || self.rows > SNAPSHOT_DIMENSION_MAX
        {
            return Err(SnapshotValidationError::InvalidDimensions);
        }
        Ok(())
    }

    fn cell_count(self) -> Result<usize, SnapshotValidationError> {
        self.validate()?;
        usize::from(self.cols)
            .checked_mul(usize::from(self.rows))
            .ok_or(SnapshotValidationError::InvalidDimensions)
    }
}

/// Protocol V1 terminal color. Declaration order is its postcard discriminant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ColorV1 {
    Default,
    Palette(u8),
    Rgb { red: u8, green: u8, blue: u8 },
}

/// Protocol V1 cell attributes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttrV1 {
    pub flags: u16,
    pub foreground: ColorV1,
    pub background: ColorV1,
}

impl AttrV1 {
    fn validate(self) -> Result<(), SnapshotValidationError> {
        if self.flags & !ATTR_FLAGS_V1_MASK != 0 {
            return Err(SnapshotValidationError::InvalidAttributes);
        }
        Ok(())
    }
}

/// One semantic terminal cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CellV1 {
    pub ch: char,
    pub attr: AttrV1,
    pub link_id: u32,
    pub width: u8,
}

/// Cursor style selected by DECSCUSR.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum CursorStyleV1 {
    BlinkingBlock,
    SteadyBlock,
    BlinkingUnderline,
    SteadyUnderline,
    BlinkingBar,
    SteadyBar,
}

/// Active half of the dual-screen terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ActiveScreenV1 {
    Primary,
    Alternate,
}

/// Saved DECSC/DECRC cursor state for one screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedCursorV1 {
    pub row: u16,
    pub col: u16,
    pub attr: AttrV1,
    pub pending_wrap: bool,
    pub charset_g0: u8,
}

/// Complete state of one live primary or alternate screen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenStateV1 {
    pub cells: Vec<CellV1>,
    pub wrapped_rows: Vec<bool>,
    pub cursor_row: u16,
    pub cursor_col: u16,
    pub pending_wrap: bool,
    pub current_attr: AttrV1,
    pub saved_cursor: SavedCursorV1,
    pub top_margin: u16,
    pub bottom_margin: u16,
    pub charset_g0: u8,
}

impl ScreenStateV1 {
    fn validate(
        &self,
        size: ScreenSizeV1,
        hyperlink_count: usize,
    ) -> Result<(), SnapshotValidationError> {
        if self.cells.len() != size.cell_count()? {
            return Err(SnapshotValidationError::InvalidGridLength);
        }
        if self.wrapped_rows.len() != usize::from(size.rows) {
            return Err(SnapshotValidationError::InvalidWrapLength);
        }
        validate_cells(&self.cells, size.cols, hyperlink_count)?;
        validate_cursor(self.cursor_row, self.cursor_col, self.pending_wrap, size)?;
        self.current_attr.validate()?;
        validate_cursor(
            self.saved_cursor.row,
            self.saved_cursor.col,
            self.saved_cursor.pending_wrap,
            size,
        )?;
        self.saved_cursor.attr.validate()?;
        validate_charset(self.saved_cursor.charset_g0)?;
        validate_charset(self.charset_g0)?;
        if self.top_margin > self.bottom_margin {
            return Err(SnapshotValidationError::InvalidMargins);
        }
        if self.bottom_margin >= size.rows {
            return Err(SnapshotValidationError::InvalidMargins);
        }
        Ok(())
    }
}

/// One bounded scrollback ring plus its parallel soft-wrap bits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScrollbackV1 {
    pub rows: Vec<Vec<CellV1>>,
    pub wrapped_rows: Vec<bool>,
}

impl ScrollbackV1 {
    fn validate(&self, cols: u16, hyperlink_count: usize) -> Result<(), SnapshotValidationError> {
        if self.rows.len() > SNAPSHOT_SCROLLBACK_MAX_ROWS {
            return Err(SnapshotValidationError::TooManyScrollbackRows);
        }
        if self.rows.len() != self.wrapped_rows.len() {
            return Err(SnapshotValidationError::InvalidWrapLength);
        }
        for row in &self.rows {
            if row.len() != usize::from(cols) {
                return Err(SnapshotValidationError::InvalidGridLength);
            }
            validate_cells(row, cols, hyperlink_count)?;
        }
        Ok(())
    }
}

/// DEC mode state required by future PTY input and output.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModeStateV1 {
    pub cursor_keys_application: bool,
    pub origin: bool,
    pub auto_wrap: bool,
    pub alternate_scroll: bool,
    pub mouse_x10: bool,
    pub mouse_normal: bool,
    pub mouse_button_event: bool,
    pub mouse_any_event: bool,
    pub focus_events: bool,
    pub mouse_sgr_encoding: bool,
    pub bracketed_paste: bool,
    pub synchronized_output: bool,
    /// Whether the host PTY expects DEC mode 9001 Win32 input records.
    ///
    /// Although this describes the host's local transport, joiners need it to
    /// encode input before relaying already-final PTY bytes to that transport.
    pub win32_input_mode: bool,
}

/// OSC 133 prompt-mark kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PromptMarkKindV1 {
    PromptStart,
    CommandStart,
    OutputStart,
    CommandEnd,
}

/// One bounded OSC 133 prompt mark.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptMarkV1 {
    pub kind: PromptMarkKindV1,
    pub row: u16,
    pub col: u16,
    pub exit_code: Option<i32>,
}

/// Complete semantic `ScreenBuffer` state without runtime callbacks.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenBufferSnapshotV1 {
    pub primary: ScreenStateV1,
    pub alternate: ScreenStateV1,
    pub active_screen: ActiveScreenV1,
    pub primary_scrollback: ScrollbackV1,
    pub alternate_scrollback: ScrollbackV1,
    pub scrollback_capacity: u32,
    pub modes: ModeStateV1,
    pub cursor_visible: bool,
    pub cursor_style: CursorStyleV1,
    pub title: String,
    pub last_printed: char,
    pub tab_stops: Vec<bool>,
    pub current_link_id: u32,
    pub hyperlink_uris: Vec<String>,
    pub prompt_marks: Vec<PromptMarkV1>,
    pub retain_alt_scrollback: bool,
    pub app_managed_screen: bool,
}

impl ScreenBufferSnapshotV1 {
    /// Validate every screen, history, hyperlink, and interaction invariant.
    ///
    /// # Errors
    ///
    /// Returns [`SnapshotValidationError`] when any field cannot safely form a
    /// protocol V1 terminal screen.
    pub fn validate(&self, size: ScreenSizeV1) -> Result<(), SnapshotValidationError> {
        size.validate()?;
        if self.scrollback_capacity > SNAPSHOT_SCROLLBACK_CAPACITY_MAX {
            return Err(SnapshotValidationError::InvalidScrollbackCapacity);
        }
        if self.hyperlink_uris.len() > SNAPSHOT_HYPERLINK_MAX_ENTRIES
            || self
                .hyperlink_uris
                .iter()
                .any(|uri| uri.len() > SNAPSHOT_TEXT_MAX_BYTES)
        {
            return Err(SnapshotValidationError::InvalidHyperlink);
        }
        let hyperlink_count = self.hyperlink_uris.len();
        self.primary.validate(size, hyperlink_count)?;
        self.alternate.validate(size, hyperlink_count)?;
        self.primary_scrollback
            .validate(size.cols, hyperlink_count)?;
        self.alternate_scrollback
            .validate(size.cols, hyperlink_count)?;
        let scrollback_capacity = usize::try_from(self.scrollback_capacity)
            .map_err(|_| SnapshotValidationError::InvalidScrollbackCapacity)?;
        if self.primary_scrollback.rows.len() > scrollback_capacity
            || self.alternate_scrollback.rows.len() > scrollback_capacity
        {
            return Err(SnapshotValidationError::InvalidScrollbackCapacity);
        }
        if self.title.len() > SNAPSHOT_TEXT_MAX_BYTES {
            return Err(SnapshotValidationError::InvalidText);
        }
        if self.tab_stops.len() != usize::from(size.cols) {
            return Err(SnapshotValidationError::InvalidTabStops);
        }
        if usize::try_from(self.current_link_id).map_or(true, |link_id| link_id > hyperlink_count) {
            return Err(SnapshotValidationError::InvalidHyperlink);
        }
        if self.prompt_marks.len() > SNAPSHOT_PROMPT_MARK_MAX_ENTRIES {
            return Err(SnapshotValidationError::InvalidPromptMark);
        }
        for mark in &self.prompt_marks {
            if mark.row >= size.rows
                || mark.col >= size.cols
                || (!matches!(mark.kind, PromptMarkKindV1::CommandEnd) && mark.exit_code.is_some())
            {
                return Err(SnapshotValidationError::InvalidPromptMark);
            }
        }
        Ok(())
    }
}

/// Internal parser state. Declaration order is protocol V1 wire state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ParserStateV1 {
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

/// Complete effective `VtParser` state at an arbitrary PTY read boundary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParserSnapshotV1 {
    pub state: ParserStateV1,
    pub params: Vec<u16>,
    pub current_param_has_digits: bool,
    pub current_param: u32,
    pub intermediates: Vec<u8>,
    pub osc_buffer: Vec<u8>,
    pub osc_overflow: bool,
    pub utf8_codepoint: u32,
    pub utf8_bytes_remaining: u8,
}

impl ParserSnapshotV1 {
    /// Validate fixed parser buffer bounds and reachable state combinations.
    ///
    /// # Errors
    ///
    /// Returns [`SnapshotValidationError::InvalidParserState`] or
    /// [`SnapshotValidationError::ParserBufferTooLarge`] for unsafe state.
    pub fn validate(&self) -> Result<(), SnapshotValidationError> {
        if self.params.len() > PARSER_MAX_PARAMS
            || self.intermediates.len() > PARSER_MAX_INTERMEDIATES
            || self.osc_buffer.len() > PARSER_MAX_OSC_BYTES
        {
            return Err(SnapshotValidationError::ParserBufferTooLarge);
        }
        if self.current_param > u32::from(u16::MAX)
            || (!self.current_param_has_digits && self.current_param != 0)
            || self.utf8_bytes_remaining > 3
            || self.utf8_codepoint > UTF8_ACCUMULATOR_MAX
            || self
                .intermediates
                .iter()
                .any(|byte| !is_parser_intermediate(*byte))
        {
            return Err(SnapshotValidationError::InvalidParserState);
        }

        let in_osc = matches!(
            self.state,
            ParserStateV1::OscString | ParserStateV1::OscEscape
        );
        if (!in_osc && (!self.osc_buffer.is_empty() || self.osc_overflow))
            || (self.osc_overflow && self.osc_buffer.len() != PARSER_MAX_OSC_BYTES)
        {
            return Err(SnapshotValidationError::InvalidParserState);
        }

        match self.state {
            ParserStateV1::Escape | ParserStateV1::CsiEntry => {
                if !self.params.is_empty()
                    || self.current_param_has_digits
                    || !self.intermediates.is_empty()
                {
                    return Err(SnapshotValidationError::InvalidParserState);
                }
            }
            ParserStateV1::EscapeIntermediate => {
                if !self.params.is_empty()
                    || self.current_param_has_digits
                    || self.intermediates.is_empty()
                    || self
                        .intermediates
                        .iter()
                        .any(|byte| !(0x20..=0x2f).contains(byte))
                {
                    return Err(SnapshotValidationError::InvalidParserState);
                }
            }
            ParserStateV1::CsiIntermediate if self.intermediates.is_empty() => {
                return Err(SnapshotValidationError::InvalidParserState);
            }
            ParserStateV1::Ground
            | ParserStateV1::CsiParam
            | ParserStateV1::CsiIntermediate
            | ParserStateV1::CsiIgnore
            | ParserStateV1::OscString
            | ParserStateV1::OscEscape => {}
        }
        Ok(())
    }
}

/// Versioned semantic terminal bootstrap.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalBootstrapV1 {
    pub format_version: u16,
    pub base_terminal_seq: TerminalSeq,
    pub canonical_size: ScreenSizeV1,
    pub screen: ScreenBufferSnapshotV1,
    pub parser: ParserSnapshotV1,
}

impl TerminalBootstrapV1 {
    /// Build and validate a protocol V1 terminal bootstrap.
    ///
    /// # Errors
    ///
    /// Returns [`SnapshotValidationError`] when screen or parser state violates
    /// a protocol invariant.
    pub fn new(
        base_terminal_seq: TerminalSeq,
        canonical_size: ScreenSizeV1,
        screen: ScreenBufferSnapshotV1,
        parser: ParserSnapshotV1,
    ) -> Result<Self, SnapshotValidationError> {
        let snapshot = Self {
            format_version: SNAPSHOT_FORMAT_VERSION,
            base_terminal_seq,
            canonical_size,
            screen,
            parser,
        };
        snapshot.validate()?;
        Ok(snapshot)
    }

    /// Validate version, geometry, screen, and parser state.
    ///
    /// # Errors
    ///
    /// Returns [`SnapshotValidationError`] for an unsupported format version
    /// or any unsafe terminal/parser invariant.
    pub fn validate(&self) -> Result<(), SnapshotValidationError> {
        if self.format_version != SNAPSHOT_FORMAT_VERSION {
            return Err(SnapshotValidationError::UnsupportedVersion);
        }
        self.canonical_size.validate()?;
        self.screen.validate(self.canonical_size)?;
        self.parser.validate()
    }
}

/// Invalid untrusted terminal bootstrap state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotValidationError {
    UnsupportedVersion,
    InvalidDimensions,
    InvalidGridLength,
    InvalidWrapLength,
    InvalidCellWidth,
    InvalidWideCell,
    InvalidAttributes,
    InvalidCursor,
    InvalidMargins,
    InvalidCharset,
    TooManyScrollbackRows,
    InvalidScrollbackCapacity,
    InvalidTabStops,
    InvalidHyperlink,
    InvalidPromptMark,
    InvalidText,
    ParserBufferTooLarge,
    InvalidParserState,
}

impl fmt::Display for SnapshotValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedVersion => {
                f.write_str("terminal snapshot format version is unsupported")
            }
            Self::InvalidDimensions => f.write_str("terminal snapshot dimensions are invalid"),
            Self::InvalidGridLength => f.write_str("terminal snapshot grid length is invalid"),
            Self::InvalidWrapLength => {
                f.write_str("terminal snapshot wrap-vector length is invalid")
            }
            Self::InvalidCellWidth => f.write_str("terminal snapshot cell width is invalid"),
            Self::InvalidWideCell => f.write_str("terminal snapshot wide-cell pair is invalid"),
            Self::InvalidAttributes => f.write_str("terminal snapshot attributes are invalid"),
            Self::InvalidCursor => f.write_str("terminal snapshot cursor is invalid"),
            Self::InvalidMargins => f.write_str("terminal snapshot margins are invalid"),
            Self::InvalidCharset => f.write_str("terminal snapshot charset is invalid"),
            Self::TooManyScrollbackRows => {
                f.write_str("terminal snapshot contains too much scrollback")
            }
            Self::InvalidScrollbackCapacity => {
                f.write_str("terminal snapshot scrollback capacity is invalid")
            }
            Self::InvalidTabStops => f.write_str("terminal snapshot tab stops are invalid"),
            Self::InvalidHyperlink => f.write_str("terminal snapshot hyperlink state is invalid"),
            Self::InvalidPromptMark => f.write_str("terminal snapshot prompt mark is invalid"),
            Self::InvalidText => f.write_str("terminal snapshot text field is too large"),
            Self::ParserBufferTooLarge => {
                f.write_str("terminal snapshot parser buffer exceeds its fixed limit")
            }
            Self::InvalidParserState => f.write_str("terminal snapshot parser state is invalid"),
        }
    }
}

impl StdError for SnapshotValidationError {}

fn validate_cells(
    cells: &[CellV1],
    cols: u16,
    hyperlink_count: usize,
) -> Result<(), SnapshotValidationError> {
    for cell in cells {
        cell.attr.validate()?;
        if cell.width > 2 {
            return Err(SnapshotValidationError::InvalidCellWidth);
        }
        match usize::try_from(cell.link_id) {
            Ok(id) if id <= hyperlink_count => {}
            Ok(_) | Err(_) => return Err(SnapshotValidationError::InvalidHyperlink),
        }
    }

    for (index, cell) in cells.iter().enumerate() {
        let col = index % usize::from(cols);
        match cell.width {
            0 => {
                let Some(previous) = index.checked_sub(1).and_then(|i| cells.get(i)) else {
                    return Err(SnapshotValidationError::InvalidWideCell);
                };
                if col == 0
                    || cell.ch != '\0'
                    || cell.link_id != 0
                    || previous.width != 2
                    || previous.attr != cell.attr
                {
                    return Err(SnapshotValidationError::InvalidWideCell);
                }
            }
            1 => {
                if cell.ch == '\0' {
                    return Err(SnapshotValidationError::InvalidWideCell);
                }
            }
            2 => {
                let Some(continuation) = cells.get(index + 1) else {
                    return Err(SnapshotValidationError::InvalidWideCell);
                };
                if col + 1 >= usize::from(cols)
                    || cell.ch == '\0'
                    || continuation.width != 0
                    || continuation.ch != '\0'
                    || continuation.link_id != 0
                    || continuation.attr != cell.attr
                {
                    return Err(SnapshotValidationError::InvalidWideCell);
                }
            }
            _ => return Err(SnapshotValidationError::InvalidCellWidth),
        }
    }
    Ok(())
}

fn validate_cursor(
    row: u16,
    col: u16,
    pending_wrap: bool,
    size: ScreenSizeV1,
) -> Result<(), SnapshotValidationError> {
    if row >= size.rows || col >= size.cols || (pending_wrap && col + 1 != size.cols) {
        return Err(SnapshotValidationError::InvalidCursor);
    }
    Ok(())
}

fn validate_charset(charset_g0: u8) -> Result<(), SnapshotValidationError> {
    if charset_g0 > 1 {
        return Err(SnapshotValidationError::InvalidCharset);
    }
    Ok(())
}

const fn is_parser_intermediate(byte: u8) -> bool {
    matches!(byte, 0x20..=0x2f | 0x3c..=0x3f)
}

#[cfg(test)]
pub(crate) mod tests {
    #![allow(clippy::unwrap_used)]

    use super::{
        ActiveScreenV1, AttrV1, CellV1, ColorV1, CursorStyleV1, ModeStateV1, PARSER_MAX_OSC_BYTES,
        ParserSnapshotV1, ParserStateV1, PromptMarkKindV1, PromptMarkV1, SavedCursorV1,
        ScreenBufferSnapshotV1, ScreenSizeV1, ScreenStateV1, ScrollbackV1, SnapshotValidationError,
        TerminalBootstrapV1,
    };
    use crate::{SNAPSHOT_FORMAT_VERSION, payload::TerminalSeq};

    fn attr() -> AttrV1 {
        AttrV1 {
            flags: 0,
            foreground: ColorV1::Default,
            background: ColorV1::Default,
        }
    }

    fn cell(ch: char) -> CellV1 {
        CellV1 {
            ch,
            attr: attr(),
            link_id: 0,
            width: 1,
        }
    }

    fn screen(cols: u16, rows: u16, fill: char) -> ScreenStateV1 {
        ScreenStateV1 {
            cells: vec![cell(fill); usize::from(cols) * usize::from(rows)],
            wrapped_rows: vec![false; usize::from(rows)],
            cursor_row: 0,
            cursor_col: 0,
            pending_wrap: false,
            current_attr: attr(),
            saved_cursor: SavedCursorV1 {
                row: 0,
                col: 0,
                attr: attr(),
                pending_wrap: false,
                charset_g0: 0,
            },
            top_margin: 0,
            bottom_margin: rows - 1,
            charset_g0: 0,
        }
    }

    fn modes() -> ModeStateV1 {
        ModeStateV1 {
            cursor_keys_application: false,
            origin: false,
            auto_wrap: true,
            alternate_scroll: true,
            mouse_x10: false,
            mouse_normal: false,
            mouse_button_event: false,
            mouse_any_event: false,
            focus_events: false,
            mouse_sgr_encoding: false,
            bracketed_paste: false,
            synchronized_output: false,
            win32_input_mode: false,
        }
    }

    pub fn minimal_snapshot() -> TerminalBootstrapV1 {
        TerminalBootstrapV1::new(
            TerminalSeq::new(7),
            ScreenSizeV1 { cols: 2, rows: 2 },
            ScreenBufferSnapshotV1 {
                primary: screen(2, 2, ' '),
                alternate: screen(2, 2, ' '),
                active_screen: ActiveScreenV1::Primary,
                primary_scrollback: ScrollbackV1 {
                    rows: Vec::new(),
                    wrapped_rows: Vec::new(),
                },
                alternate_scrollback: ScrollbackV1 {
                    rows: Vec::new(),
                    wrapped_rows: Vec::new(),
                },
                scrollback_capacity: 10_000,
                modes: modes(),
                cursor_visible: true,
                cursor_style: CursorStyleV1::BlinkingBar,
                title: String::new(),
                last_printed: '\0',
                tab_stops: vec![false; 2],
                current_link_id: 0,
                hyperlink_uris: Vec::new(),
                prompt_marks: Vec::new(),
                retain_alt_scrollback: true,
                app_managed_screen: false,
            },
            ParserSnapshotV1 {
                state: ParserStateV1::Ground,
                params: Vec::new(),
                current_param_has_digits: false,
                current_param: 0,
                intermediates: Vec::new(),
                osc_buffer: Vec::new(),
                osc_overflow: false,
                utf8_codepoint: 0,
                utf8_bytes_remaining: 0,
            },
        )
        .unwrap()
    }

    #[test]
    fn minimal_terminal_bootstrap_round_trips() {
        let snapshot = minimal_snapshot();
        let encoded = postcard::to_stdvec(&snapshot).unwrap();
        let (decoded, trailing) =
            postcard::take_from_bytes::<TerminalBootstrapV1>(&encoded).unwrap();
        assert!(trailing.is_empty());
        decoded.validate().unwrap();
        assert_eq!(decoded, snapshot);
    }

    #[test]
    fn both_screens_and_scrollback_round_trip() {
        let mut snapshot = minimal_snapshot();
        snapshot.screen.primary.cells[0] = cell('P');
        snapshot.screen.alternate.cells[0] = cell('A');
        snapshot.screen.active_screen = ActiveScreenV1::Alternate;
        snapshot.screen.primary_scrollback = ScrollbackV1 {
            rows: vec![vec![cell('p'), cell('1')]],
            wrapped_rows: vec![true],
        };
        snapshot.screen.alternate_scrollback = ScrollbackV1 {
            rows: vec![vec![cell('a'), cell('1')]],
            wrapped_rows: vec![false],
        };
        snapshot.screen.hyperlink_uris = vec!["https://example.com".into()];
        snapshot.screen.current_link_id = 1;
        snapshot.screen.primary.cells[1].link_id = 1;
        snapshot.screen.prompt_marks = vec![PromptMarkV1 {
            kind: PromptMarkKindV1::CommandEnd,
            row: 1,
            col: 1,
            exit_code: Some(0),
        }];
        snapshot.validate().unwrap();

        let encoded = postcard::to_stdvec(&snapshot).unwrap();
        let decoded: TerminalBootstrapV1 = postcard::from_bytes(&encoded).unwrap();
        assert_eq!(decoded, snapshot);

        snapshot.screen.scrollback_capacity = 0;
        assert!(matches!(
            snapshot.validate(),
            Err(SnapshotValidationError::InvalidScrollbackCapacity)
        ));
    }

    #[test]
    fn parser_partial_state_round_trips() {
        for parser in [
            ParserSnapshotV1 {
                state: ParserStateV1::CsiParam,
                params: vec![31],
                current_param_has_digits: true,
                current_param: 4,
                intermediates: vec![b'?'],
                osc_buffer: Vec::new(),
                osc_overflow: false,
                utf8_codepoint: 0,
                utf8_bytes_remaining: 0,
            },
            ParserSnapshotV1 {
                state: ParserStateV1::OscEscape,
                params: Vec::new(),
                current_param_has_digits: false,
                current_param: 0,
                intermediates: Vec::new(),
                osc_buffer: b"8;;https://example.com".to_vec(),
                osc_overflow: false,
                utf8_codepoint: 0,
                utf8_bytes_remaining: 0,
            },
            ParserSnapshotV1 {
                state: ParserStateV1::Ground,
                params: Vec::new(),
                current_param_has_digits: false,
                current_param: 0,
                intermediates: Vec::new(),
                osc_buffer: Vec::new(),
                osc_overflow: false,
                utf8_codepoint: 0b1110,
                utf8_bytes_remaining: 2,
            },
        ] {
            parser.validate().unwrap();
            let encoded = postcard::to_stdvec(&parser).unwrap();
            assert_eq!(
                postcard::from_bytes::<ParserSnapshotV1>(&encoded).unwrap(),
                parser
            );
        }

        let overflow = ParserSnapshotV1 {
            state: ParserStateV1::OscString,
            params: Vec::new(),
            current_param_has_digits: false,
            current_param: 0,
            intermediates: Vec::new(),
            osc_buffer: vec![b'x'; PARSER_MAX_OSC_BYTES],
            osc_overflow: true,
            utf8_codepoint: 0,
            utf8_bytes_remaining: 0,
        };
        overflow.validate().unwrap();
    }

    #[test]
    fn unknown_snapshot_version_is_rejected() {
        let mut snapshot = minimal_snapshot();
        snapshot.format_version = SNAPSHOT_FORMAT_VERSION + 1;
        assert!(matches!(
            snapshot.validate(),
            Err(SnapshotValidationError::UnsupportedVersion)
        ));
    }

    #[test]
    fn invalid_cell_width_and_grid_lengths_are_rejected() {
        let mut snapshot = minimal_snapshot();
        snapshot.screen.primary.cells.pop();
        assert!(matches!(
            snapshot.validate(),
            Err(SnapshotValidationError::InvalidGridLength)
        ));

        let mut snapshot = minimal_snapshot();
        snapshot.screen.primary.cells[0].width = 2;
        assert!(matches!(
            snapshot.validate(),
            Err(SnapshotValidationError::InvalidWideCell)
        ));

        snapshot.screen.primary.cells[1] = CellV1 {
            ch: '\0',
            attr: attr(),
            link_id: 0,
            width: 0,
        };
        snapshot.validate().unwrap();

        snapshot.screen.primary.cells[1].width = 3;
        assert!(matches!(
            snapshot.validate(),
            Err(SnapshotValidationError::InvalidCellWidth)
        ));
    }

    #[test]
    fn cursor_margin_and_wrap_invariants_are_checked() {
        let mut snapshot = minimal_snapshot();
        snapshot.screen.primary.cursor_col = 2;
        assert!(matches!(
            snapshot.validate(),
            Err(SnapshotValidationError::InvalidCursor)
        ));

        let mut snapshot = minimal_snapshot();
        snapshot.screen.primary.pending_wrap = true;
        assert!(matches!(
            snapshot.validate(),
            Err(SnapshotValidationError::InvalidCursor)
        ));

        let mut snapshot = minimal_snapshot();
        snapshot.screen.primary.top_margin = 1;
        snapshot.screen.primary.bottom_margin = 0;
        assert!(matches!(
            snapshot.validate(),
            Err(SnapshotValidationError::InvalidMargins)
        ));

        let mut snapshot = minimal_snapshot();
        snapshot.screen.primary.wrapped_rows.pop();
        assert!(matches!(
            snapshot.validate(),
            Err(SnapshotValidationError::InvalidWrapLength)
        ));
    }
}
