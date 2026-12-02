use super::*;
use crate::manager_native_terminal::test_support::TestTerminal;
use muxdock_core::MutexExt;
use std::cell::Cell;
use std::sync::atomic::Ordering;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn manager_native_terminal_transfer_retains_partial_parser_screen_and_output_count() -> TestResult {
    let mut terminal = TerminalState::new(ScreenBuffer::new(ScreenSize { cols: 40, rows: 4 }));
    let head = b"owned: \xf0\x9f";
    let tail = b"\x8c\x90\x1b[?2004h";
    terminal.feed_output(head);
    let host = terminal.mount(TestTerminal::new)?;
    assert!(Arc::ptr_eq(&terminal.screen, &host.screen));
    terminal.feed_output(tail);
    assert_eq!(terminal.output_bytes, (head.len() + tail.len()) as u64);
    assert_eq!(host.feeds.load(Ordering::Relaxed), 1);
    let screen = host.screen.lock_or_recover();
    assert_eq!(screen.row_text(0).trim_end(), "owned: 🌐");
    assert!(screen.modes().bracketed_paste);
    drop(screen);
    let called = Cell::new(false);
    assert!(
        terminal
            .mount(|parser| {
                called.set(true);
                TestTerminal::new(parser)
            })
            .is_err()
    );
    assert!(!called.get());
    terminal.feed_output(b"!");
    assert_eq!(host.feeds.load(Ordering::Relaxed), 2);
    Ok(())
}

#[test]
fn manager_native_terminal_failed_reader_cannot_mount_or_reset_parser() {
    let mut terminal = TerminalState::new(ScreenBuffer::new(ScreenSize { cols: 40, rows: 4 }));
    terminal.feed_output(b"\x1b]0;original");
    terminal.reader_error = Some("synthetic reader lost".into());
    let called = Cell::new(false);
    assert!(
        terminal
            .mount(|parser| {
                called.set(true);
                TestTerminal::new(parser)
            })
            .is_err()
    );
    assert!(!called.get());
    assert!(matches!(terminal.output, OutputOwner::Native(_)));
    // Only a fixture directly finishes the original parser; no production
    // recovery operation clears reader errors or recreates a parser.
    terminal.feed_output(b" title\x07");
    assert_eq!(terminal.screen.lock_or_recover().title(), "original title");
}

#[test]
fn manager_native_terminal_resize_failure_preserves_screen_and_same_size_reaches_pty() -> TestResult
{
    for mounted in [false, true] {
        let size = ScreenSize { cols: 40, rows: 4 };
        let mut terminal = TerminalState::new(ScreenBuffer::new(size));
        if mounted {
            terminal.mount(TestTerminal::new)?;
        }
        let changed = ScreenSize { cols: 50, rows: 5 };
        assert!(
            terminal
                .resize(changed, &mut || Err(io::Error::other(
                    "synthetic partial resize"
                )))
                .is_err()
        );
        assert_eq!(terminal.screen.lock_or_recover().size(), size);
        let called = Cell::new(false);
        assert!(!terminal.resize(size, &mut || {
            called.set(true);
            Ok(())
        })?);
        assert!(
            called.get(),
            "same screen size must still reconcile the owned PTY"
        );
        assert!(terminal.resize(changed, &mut || Ok(()))?);
        assert_eq!(terminal.screen.lock_or_recover().size(), changed);
    }
    Ok(())
}
