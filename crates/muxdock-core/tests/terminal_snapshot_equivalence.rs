#![allow(clippy::unwrap_used)]

use muxdock_core::vt::{ScreenBuffer, ScreenSize, VtParser};
use muxdock_share_proto::{
    payload::TerminalSeq,
    snapshot::{SNAPSHOT_SCROLLBACK_MAX_ROWS, TerminalBootstrapV1},
    snapshot_codec::{decode_snapshot, encode_snapshot},
};

fn parser(cols: u16, rows: u16) -> VtParser<ScreenBuffer> {
    VtParser::new(ScreenBuffer::new(ScreenSize { cols, rows }))
}

fn codec_joiner(host: &VtParser<ScreenBuffer>) -> VtParser<ScreenBuffer> {
    let expected_seq = TerminalSeq::new(41);
    let bootstrap = host.export_terminal_bootstrap(expected_seq).unwrap();
    let encoded = encode_snapshot(&bootstrap).unwrap();
    let decoded = decode_snapshot(encoded.compressed_bytes(), encoded.descriptor()).unwrap();
    let (base_terminal_seq, joiner) =
        VtParser::<ScreenBuffer>::import_terminal_bootstrap(decoded).unwrap();
    assert_eq!(base_terminal_seq, expected_seq);
    joiner
}

fn projection(parser: &VtParser<ScreenBuffer>) -> TerminalBootstrapV1 {
    parser
        .export_terminal_bootstrap(TerminalSeq::new(99))
        .unwrap()
}

fn assert_equivalent(host: &VtParser<ScreenBuffer>, joiner: &VtParser<ScreenBuffer>) {
    assert_eq!(projection(host), projection(joiner));
}

fn feed_scrolling_rows(parser: &mut VtParser<ScreenBuffer>, count: usize) {
    for index in 0..count {
        let ch = b'a' + u8::try_from(index % 26).unwrap();
        parser.feed(&[ch, b'\r', b'\n']);
    }
}

#[test]
fn snapshot_mid_csi_matches_uninterrupted_parser() {
    let mut host = parser(20, 4);
    host.feed(b"\x1b[31;4");
    let mut joiner = codec_joiner(&host);

    host.feed(b"mred\x1b[0m");
    joiner.feed(b"mred\x1b[0m");

    assert_equivalent(&host, &joiner);
}

#[test]
fn snapshot_mid_osc_matches_uninterrupted_parser() {
    let mut host = parser(20, 4);
    host.feed(b"\x1b]0;shared ses");
    let mut joiner = codec_joiner(&host);

    host.feed(b"sion\x1b\\X");
    joiner.feed(b"sion\x1b\\X");

    assert_equivalent(&host, &joiner);
    assert_eq!(host.sink().title(), "shared session");
}

#[test]
fn snapshot_mid_utf8_matches_uninterrupted_parser() {
    let mut host = parser(8, 2);
    host.feed(&[0xE4, 0xB8]);
    let mut joiner = codec_joiner(&host);

    host.feed(&[0xAD]);
    joiner.feed(&[0xAD]);

    assert_equivalent(&host, &joiner);
    assert_eq!(host.sink().cell(0, 0).ch, '中');
}

#[test]
fn snapshot_then_rep_uses_restored_last_printed_character() {
    let mut host = parser(12, 2);
    host.feed(b"Q");
    let mut joiner = codec_joiner(&host);

    host.feed(b"\x1b[5b");
    joiner.feed(b"\x1b[5b");

    assert_equivalent(&host, &joiner);
    assert_eq!(host.sink().row_text(0), "QQQQQQ");
}

#[test]
fn snapshot_on_alt_screen_restores_primary_after_1049_reset() {
    let mut host = parser(20, 3);
    host.feed(b"primary\x1b[?1049hAlternate");
    let mut joiner = codec_joiner(&host);

    host.feed(b"\x1b[?1049l!");
    joiner.feed(b"\x1b[?1049l!");

    assert_equivalent(&host, &joiner);
    assert!(!host.sink().on_alt_screen());
    assert_eq!(host.sink().row_text(0), "primary!");
}

#[test]
fn snapshot_then_resize_and_output_matches_uninterrupted_parser() {
    let mut host = parser(12, 3);
    host.feed(b"first line\r\nsecond line\r\nthird");
    let mut joiner = codec_joiner(&host);
    let new_size = ScreenSize { cols: 8, rows: 4 };

    host.sink_mut().resize(new_size);
    joiner.sink_mut().resize(new_size);
    host.feed(b"\r\nmore output");
    joiner.feed(b"\r\nmore output");

    assert_equivalent(&host, &joiner);
}

#[test]
fn snapshot_with_truncated_history_preserves_future_live_state() {
    let mut host = parser(3, 1);
    host.sink_mut().set_scrollback_capacity(5000);
    feed_scrolling_rows(&mut host, SNAPSHOT_SCROLLBACK_MAX_ROWS + 120);
    let mut joiner = codec_joiner(&host);

    assert!(host.sink().scrollback_rows() > SNAPSHOT_SCROLLBACK_MAX_ROWS);
    assert_eq!(
        joiner.sink().scrollback_rows(),
        SNAPSHOT_SCROLLBACK_MAX_ROWS
    );

    feed_scrolling_rows(&mut host, 50);
    feed_scrolling_rows(&mut joiner, 50);

    assert_equivalent(&host, &joiner);
}

#[test]
fn snapshot_preserves_app_managed_resize_behavior() {
    let mut host = parser(12, 4);
    host.sink_mut().set_app_managed_screen(true);
    host.feed(b"line-one-aaa\r\nline-two-bbb\r\nline-three");
    let mut joiner = codec_joiner(&host);
    assert!(projection(&joiner).screen.app_managed_screen);
    let new_size = ScreenSize { cols: 6, rows: 4 };

    host.sink_mut().resize(new_size);
    joiner.sink_mut().resize(new_size);
    host.feed(b"\x1b[H\x1b[Jframe1\r\nframe2");
    joiner.feed(b"\x1b[H\x1b[Jframe1\r\nframe2");

    assert_equivalent(&host, &joiner);
}
