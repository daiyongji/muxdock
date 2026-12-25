use muxdock_share_proto::{
    payload::TerminalSeq,
    snapshot::{SnapshotValidationError, TerminalBootstrapV1},
};

use super::{ScreenBuffer, VtParser, VtSink};

impl<S: VtSink> VtParser<S> {
    /// Export a semantic bootstrap when the parser forwards into a separately
    /// shared screen.
    ///
    /// The caller must hold its terminal ordering lock so neither parser input
    /// nor screen resize can interleave with this export.
    ///
    /// # Errors
    ///
    /// Returns [`SnapshotValidationError`] if parser or screen state cannot be
    /// represented by the bounded V1 schema.
    pub fn export_terminal_bootstrap_with_screen(
        &self,
        screen: &ScreenBuffer,
        base_terminal_seq: TerminalSeq,
    ) -> Result<TerminalBootstrapV1, SnapshotValidationError> {
        let size = screen.size();
        TerminalBootstrapV1::new(
            base_terminal_seq,
            muxdock_share_proto::snapshot::ScreenSizeV1 {
                cols: size.cols,
                rows: size.rows,
            },
            screen.export_snapshot_state()?,
            self.export_snapshot_state()?,
        )
    }

    /// Import a validated terminal bootstrap while adapting its restored screen
    /// into a caller-owned sink.
    ///
    /// This is the inverse of [`Self::export_terminal_bootstrap_with_screen`]
    /// for runtimes that keep the renderable [`ScreenBuffer`] behind a shared
    /// lock instead of storing it directly inside the parser.
    ///
    /// # Errors
    ///
    /// Returns [`SnapshotValidationError`] for unsupported, malformed, or
    /// internally inconsistent snapshot state.
    pub fn import_terminal_bootstrap_with_screen_sink(
        snapshot: TerminalBootstrapV1,
        make_sink: impl FnOnce(ScreenBuffer) -> S,
    ) -> Result<(TerminalSeq, Self), SnapshotValidationError> {
        snapshot.validate()?;
        let base_terminal_seq = snapshot.base_terminal_seq;
        let screen = ScreenBuffer::import_snapshot_state(snapshot.canonical_size, snapshot.screen)?;
        let parser = Self::import_snapshot_state(make_sink(screen), snapshot.parser)?;
        Ok((base_terminal_seq, parser))
    }
}

impl VtParser<ScreenBuffer> {
    /// Export a validated semantic terminal bootstrap at an ordered output cut.
    ///
    /// Runtime reply, clipboard, and bell callbacks are deliberately excluded.
    ///
    /// # Errors
    ///
    /// Returns [`SnapshotValidationError`] if internal state cannot be
    /// represented safely by the bounded V1 wire schema.
    pub fn export_terminal_bootstrap(
        &self,
        base_terminal_seq: TerminalSeq,
    ) -> Result<TerminalBootstrapV1, SnapshotValidationError> {
        self.export_terminal_bootstrap_with_screen(self.sink(), base_terminal_seq)
    }

    /// Import a validated terminal bootstrap into a fresh parser and screen.
    ///
    /// The returned sequence is the exact output boundary represented by the
    /// imported state. Runtime callbacks remain unset until the caller installs
    /// its local policy.
    ///
    /// # Errors
    ///
    /// Returns [`SnapshotValidationError`] for unsupported, malformed, or
    /// internally inconsistent snapshot state.
    pub fn import_terminal_bootstrap(
        snapshot: TerminalBootstrapV1,
    ) -> Result<(TerminalSeq, Self), SnapshotValidationError> {
        Self::import_terminal_bootstrap_with_screen_sink(snapshot, std::convert::identity)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    use muxdock_share_proto::{
        payload::TerminalSeq,
        snapshot::{
            ActiveScreenV1, ParserStateV1, PromptMarkKindV1, SNAPSHOT_SCROLLBACK_MAX_ROWS,
            SnapshotValidationError,
        },
    };

    use super::*;
    use crate::vt::{PromptMark, PromptMarkKind, ScreenSize};

    fn parser(cols: u16, rows: u16) -> VtParser<ScreenBuffer> {
        VtParser::new(ScreenBuffer::new(ScreenSize { cols, rows }))
    }

    fn bootstrap(parser: &VtParser<ScreenBuffer>) -> TerminalBootstrapV1 {
        parser
            .export_terminal_bootstrap(TerminalSeq::new(17))
            .unwrap()
    }

    fn restored(parser: &VtParser<ScreenBuffer>) -> VtParser<ScreenBuffer> {
        let expected = bootstrap(parser);
        let (base_terminal_seq, restored) =
            VtParser::<ScreenBuffer>::import_terminal_bootstrap(expected).unwrap();
        assert_eq!(base_terminal_seq, TerminalSeq::new(17));
        restored
    }

    fn assert_same_state(left: &VtParser<ScreenBuffer>, right: &VtParser<ScreenBuffer>) {
        assert_eq!(bootstrap(left), bootstrap(right));
    }

    fn feed_scrolling_rows(parser: &mut VtParser<ScreenBuffer>, count: usize) {
        for index in 0..count {
            let ch = b'a' + u8::try_from(index % 26).unwrap();
            parser.feed(&[ch, b'\r', b'\n']);
        }
    }

    #[test]
    fn screen_snapshot_round_trips_primary_and_alt() {
        let mut host = parser(12, 3);
        host.feed(b"primary");
        host.feed(b"\x1b[?1049h");
        host.feed(b"alternate");
        let snapshot = bootstrap(&host);
        assert_eq!(snapshot.screen.active_screen, ActiveScreenV1::Alternate);
        assert_eq!(snapshot.screen.primary.cells[0].ch, 'p');
        assert_eq!(snapshot.screen.alternate.cells[0].ch, 'a');

        let joiner = restored(&host);
        assert_same_state(&host, &joiner);
    }

    #[test]
    fn screen_snapshot_preserves_saved_cursor_modes_and_margins() {
        let mut host = parser(10, 5);
        host.feed(b"\x1b[2;4r\x1b[2;3H\x1b[1;38;5;42m\x1b7");
        host.feed(b"\x1b[?1h\x1b[?6h\x1b[?7l\x1b[?1000h\x1b[?1004h\x1b[?2004h\x1b[?9001h");
        host.feed(b"\x1b[4 q");
        let snapshot = bootstrap(&host);
        assert_eq!(snapshot.screen.primary.saved_cursor.row, 1);
        assert_eq!(snapshot.screen.primary.saved_cursor.col, 2);
        assert_eq!(snapshot.screen.primary.top_margin, 1);
        assert_eq!(snapshot.screen.primary.bottom_margin, 3);
        assert!(snapshot.screen.modes.cursor_keys_application);
        assert!(snapshot.screen.modes.origin);
        assert!(!snapshot.screen.modes.auto_wrap);
        assert!(snapshot.screen.modes.win32_input_mode);

        let joiner = restored(&host);
        assert!(joiner.sink().modes().win32_input_mode);
        assert_same_state(&host, &joiner);
    }

    #[test]
    fn screen_snapshot_after_shrink_clamps_saved_cursor() {
        let mut host = parser(10, 5);
        host.feed(b"\x1b[5;10H\x1b7");
        host.sink_mut().resize(ScreenSize { cols: 4, rows: 2 });

        let snapshot = bootstrap(&host);
        assert_eq!(snapshot.screen.primary.saved_cursor.row, 1);
        assert_eq!(snapshot.screen.primary.saved_cursor.col, 3);
        assert!(!snapshot.screen.primary.saved_cursor.pending_wrap);
        assert_same_state(&host, &restored(&host));
    }

    #[test]
    fn screen_snapshot_after_width_growth_clears_saved_pending_wrap() {
        let mut host = parser(4, 2);
        host.feed(b"ABCD\x1b7");
        host.sink_mut().resize(ScreenSize { cols: 6, rows: 2 });

        let snapshot = bootstrap(&host);
        assert_eq!(snapshot.screen.primary.saved_cursor.col, 3);
        assert!(!snapshot.screen.primary.saved_cursor.pending_wrap);
        assert_same_state(&host, &restored(&host));
    }

    #[test]
    fn screen_snapshot_after_tui_shrink_repairs_clipped_wide_cell() {
        let mut host = parser(4, 2);
        host.sink_mut().set_app_managed_screen(true);
        host.feed(b"\x1b[1;3H");
        host.feed("中".as_bytes());
        host.sink_mut().resize(ScreenSize { cols: 3, rows: 2 });

        let snapshot = bootstrap(&host);
        assert_eq!(snapshot.screen.primary.cells[2].ch, '中');
        assert_eq!(snapshot.screen.primary.cells[2].width, 1);
        assert_same_state(&host, &restored(&host));
    }

    #[test]
    fn bootstrap_after_partial_wide_repaint_preserves_other_cells_and_history() {
        let mut host = parser(8, 2);
        host.feed("甲乙丙".as_bytes());
        host.feed(b"\rX\x1b[1;4HY");
        let live = bootstrap(&host);
        let cells = &live.screen.primary.cells;
        assert_eq!(
            (cells[0].ch, cells[1].ch, cells[2].ch, cells[3].ch),
            ('X', ' ', '乙', 'Y')
        );
        assert_eq!((cells[2].width, cells[4].width, cells[5].width), (1, 2, 0));
        host.feed(b"\r\nnext\r\nmore");
        let mut peer = restored(&host);
        assert_eq!(
            bootstrap(&peer).screen.primary_scrollback.rows[0],
            cells[..8]
        );
        for parser in [&mut host, &mut peer] {
            parser.feed(b"!");
        }
        assert_same_state(&host, &peer);
    }

    #[test]
    fn bootstrap_after_alt_history_resizes_keeps_grid_and_cursor() {
        let mut host = parser(6, 2);
        host.feed("\x1b[?1049hAB中CD\r\nnext\r\nmore".as_bytes());
        for cols in [3, 9] {
            host.sink_mut().resize(ScreenSize { cols, rows: 2 });
            let snapshot = bootstrap(&host);
            let row = &snapshot.screen.alternate_scrollback.rows[0];
            assert_eq!(row.len(), usize::from(cols));
            assert_eq!(row[2].ch, '中');
            assert_eq!(row[2].width, if cols == 3 { 1 } else { 2 });
            assert_same_state(&host, &restored(&host));
        }
    }

    #[test]
    fn screen_snapshot_preserves_hyperlinks_wrap_bits_and_wide_cells() {
        let mut host = parser(4, 2);
        host.feed(b"\x1b]8;;https://example.com\x07");
        host.feed("A中B".as_bytes());
        host.feed(b"\x1b]8;;\x07C\r\nD");
        let snapshot = bootstrap(&host);
        assert_eq!(snapshot.screen.hyperlink_uris, ["https://example.com"]);
        assert_eq!(snapshot.screen.primary_scrollback.rows.len(), 1);
        assert!(snapshot.screen.primary_scrollback.wrapped_rows[0]);
        let row = &snapshot.screen.primary_scrollback.rows[0];
        assert_eq!(row[1].ch, '中');
        assert_eq!(row[1].width, 2);
        assert_eq!(row[2].ch, '\0');
        assert_eq!(row[2].width, 0);
        assert_eq!(row[1].link_id, 1);

        let joiner = restored(&host);
        assert_same_state(&host, &joiner);
    }

    #[test]
    fn screen_snapshot_preserves_title_cursor_visibility_last_printed_and_tabs() {
        let mut host = parser(12, 3);
        host.feed(b"\x1b]0;shared title\x07\x1b[?25l\x1b[6 qZ");
        let snapshot = bootstrap(&host);
        assert_eq!(snapshot.screen.title, "shared title");
        assert!(!snapshot.screen.cursor_visible);
        assert_eq!(snapshot.screen.last_printed, 'Z');
        assert!(snapshot.screen.tab_stops[8]);

        let joiner = restored(&host);
        assert_same_state(&host, &joiner);
    }

    #[test]
    fn screen_snapshot_preserves_active_link_and_alt_scrollback_policy() {
        let mut host = parser(8, 2);
        host.sink_mut().set_retain_alt_scrollback(false);
        host.feed(b"\x1b]8;;https://example.com/live\x07");
        host.feed(b"\x1b[?1049hA");
        let snapshot = bootstrap(&host);
        assert_eq!(snapshot.screen.current_link_id, 1);
        assert!(!snapshot.screen.retain_alt_scrollback);
        assert_eq!(snapshot.screen.active_screen, ActiveScreenV1::Alternate);

        let joiner = restored(&host);
        assert_same_state(&host, &joiner);
    }

    #[test]
    fn screen_snapshot_caps_each_scrollback_ring() {
        let mut host = parser(2, 1);
        host.sink_mut().set_scrollback_capacity(5000);
        feed_scrolling_rows(&mut host, SNAPSHOT_SCROLLBACK_MAX_ROWS + 73);
        host.feed(b"\x1b[?1049h");
        feed_scrolling_rows(&mut host, SNAPSHOT_SCROLLBACK_MAX_ROWS + 91);

        let snapshot = bootstrap(&host);
        assert_eq!(
            snapshot.screen.primary_scrollback.rows.len(),
            SNAPSHOT_SCROLLBACK_MAX_ROWS
        );
        assert_eq!(
            snapshot.screen.alternate_scrollback.rows.len(),
            SNAPSHOT_SCROLLBACK_MAX_ROWS
        );
        let joiner = restored(&host);
        assert_same_state(&host, &joiner);
    }

    #[test]
    fn screen_snapshot_rebases_or_drops_out_of_range_prompt_marks() {
        let mut host = parser(8, 2);
        host.sink_mut().prompt_marks = vec![
            PromptMark {
                kind: PromptMarkKind::PromptStart,
                row: 1,
                col: 2,
                exit_code: None,
            },
            PromptMark {
                kind: PromptMarkKind::CommandStart,
                row: 9,
                col: 0,
                exit_code: None,
            },
            PromptMark {
                kind: PromptMarkKind::OutputStart,
                row: 0,
                col: 99,
                exit_code: None,
            },
        ];

        let snapshot = bootstrap(&host);
        assert_eq!(snapshot.screen.prompt_marks.len(), 1);
        assert_eq!(
            snapshot.screen.prompt_marks[0].kind,
            PromptMarkKindV1::PromptStart
        );
        assert_eq!(snapshot.screen.prompt_marks[0].row, 1);
        assert_eq!(snapshot.screen.prompt_marks[0].col, 2);
    }

    #[test]
    fn screen_import_rejects_invalid_dimensions_and_parallel_vectors() {
        let host = parser(4, 2);
        let mut invalid_size = bootstrap(&host);
        invalid_size.canonical_size.rows = 0;
        assert!(matches!(
            VtParser::<ScreenBuffer>::import_terminal_bootstrap(invalid_size),
            Err(SnapshotValidationError::InvalidDimensions)
        ));

        let mut invalid_wraps = bootstrap(&host);
        invalid_wraps.screen.primary.wrapped_rows.pop();
        assert!(matches!(
            VtParser::<ScreenBuffer>::import_terminal_bootstrap(invalid_wraps),
            Err(SnapshotValidationError::InvalidWrapLength)
        ));
    }

    #[test]
    fn screen_import_installs_no_runtime_callbacks() {
        let callback_count = Arc::new(AtomicUsize::new(0));
        let mut host = parser(8, 2);
        let count = Arc::clone(&callback_count);
        host.sink_mut().set_reply_writer(move |_| {
            count.fetch_add(1, Ordering::Relaxed);
        });
        let count = Arc::clone(&callback_count);
        host.sink_mut().set_clipboard_writer(move |_| {
            count.fetch_add(1, Ordering::Relaxed);
        });
        let count = Arc::clone(&callback_count);
        host.sink_mut().set_bell_notifier(move || {
            count.fetch_add(1, Ordering::Relaxed);
        });

        let mut joiner = restored(&host);
        assert!(joiner.sink().is_dirty());
        joiner.feed(b"\x07\x1b[6n\x1b]52;c;aGVsbG8=\x07");
        assert_eq!(callback_count.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn app_managed_screen_survives_snapshot_round_trip() {
        let mut host = parser(8, 3);
        host.sink_mut().set_app_managed_screen(true);
        let snapshot = bootstrap(&host);
        assert!(snapshot.screen.app_managed_screen);

        let joiner = restored(&host);
        assert_same_state(&host, &joiner);
    }

    #[test]
    fn parser_snapshot_round_trips_ground_state() {
        let mut host = parser(8, 2);
        host.feed(b"abc");
        let snapshot = bootstrap(&host);
        assert_eq!(snapshot.parser.state, ParserStateV1::Ground);

        let joiner = restored(&host);
        assert_same_state(&host, &joiner);
    }

    #[test]
    fn parser_snapshot_round_trips_partial_csi() {
        let mut host = parser(8, 3);
        host.feed(b"\x1b[12;3");
        let snapshot = bootstrap(&host);
        assert_eq!(snapshot.parser.state, ParserStateV1::CsiParam);
        assert_eq!(snapshot.parser.params, [12]);
        assert_eq!(snapshot.parser.current_param, 3);

        let mut joiner = restored(&host);
        host.feed(b"4H");
        joiner.feed(b"4H");
        assert_same_state(&host, &joiner);
    }

    #[test]
    fn parser_snapshot_round_trips_partial_osc_and_escape() {
        let mut osc_host = parser(12, 2);
        osc_host.feed(b"\x1b]0;partial");
        assert_eq!(bootstrap(&osc_host).parser.state, ParserStateV1::OscString);
        let mut osc_joiner = restored(&osc_host);
        osc_host.feed(b" title\x07");
        osc_joiner.feed(b" title\x07");
        assert_same_state(&osc_host, &osc_joiner);

        let mut escape_host = parser(12, 2);
        escape_host.feed(b"\x1b(");
        assert_eq!(
            bootstrap(&escape_host).parser.state,
            ParserStateV1::EscapeIntermediate
        );
        let mut escape_joiner = restored(&escape_host);
        escape_host.feed(b"0q");
        escape_joiner.feed(b"0q");
        assert_same_state(&escape_host, &escape_joiner);
    }

    #[test]
    fn parser_snapshot_round_trips_osc_overflow() {
        let mut host = parser(8, 2);
        host.feed(b"\x1b]");
        host.feed(&vec![
            b'x';
            muxdock_share_proto::snapshot::PARSER_MAX_OSC_BYTES + 1
        ]);
        let snapshot = bootstrap(&host);
        assert_eq!(snapshot.parser.state, ParserStateV1::OscString);
        assert!(snapshot.parser.osc_overflow);
        assert_eq!(
            snapshot.parser.osc_buffer.len(),
            muxdock_share_proto::snapshot::PARSER_MAX_OSC_BYTES
        );

        let mut joiner = restored(&host);
        host.feed(b"\x07");
        joiner.feed(b"\x07");
        assert_same_state(&host, &joiner);
    }

    #[test]
    fn parser_snapshot_round_trips_partial_utf8() {
        let mut host = parser(8, 2);
        host.feed(&[0xE4, 0xB8]);
        let snapshot = bootstrap(&host);
        assert_eq!(snapshot.parser.utf8_bytes_remaining, 1);

        let mut joiner = restored(&host);
        host.feed(&[0xAD]);
        joiner.feed(&[0xAD]);
        assert_same_state(&host, &joiner);
        assert_eq!(host.sink().cell(0, 0).ch, '中');
    }

    #[test]
    fn parser_import_rejects_invalid_counts_and_state_combinations() {
        let host = parser(8, 2);
        let mut too_many_params = bootstrap(&host);
        too_many_params.parser.params =
            vec![0; muxdock_share_proto::snapshot::PARSER_MAX_PARAMS + 1];
        assert!(matches!(
            VtParser::<ScreenBuffer>::import_terminal_bootstrap(too_many_params),
            Err(SnapshotValidationError::ParserBufferTooLarge)
        ));

        let mut impossible_ground = bootstrap(&host);
        impossible_ground.parser.osc_buffer = b"stale".to_vec();
        assert!(matches!(
            VtParser::<ScreenBuffer>::import_terminal_bootstrap(impossible_ground),
            Err(SnapshotValidationError::InvalidParserState)
        ));
    }
}
