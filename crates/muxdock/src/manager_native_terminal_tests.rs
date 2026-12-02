//! App parser/render tests, separate from native Agent and GUI acceptance.
use super::*;
use muxdock_core::MutexExt;
use muxdock_core::vt::shared_screen::SharedScreen;
use muxdock_core::vt::{ScreenBuffer, ScreenSize, VtParser};
use muxdock_platform::manager_native_terminal::NativeTerminalOutput;
use std::sync::{Arc, Mutex};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn parser() -> VtParser<SharedScreen> {
    VtParser::new(SharedScreen::new(Arc::new(Mutex::new(ScreenBuffer::new(
        ScreenSize { cols: 30, rows: 4 },
    )))))
}

#[test]
fn manager_native_terminal_app_transfer_preserves_every_utf8_csi_osc_split() {
    let bytes = "\x1b[31m前🙂\x1b[?2004h\x1b]0;Manager 青\x07\x1b[0m tail".as_bytes();
    let mut expected = parser();
    expected.feed(bytes);
    let expected_screen = expected.sink().screen();
    let expected_screen = expected_screen.lock_or_recover();
    for split in 0..=bytes.len() {
        let mut native = parser();
        let original_screen = native.sink().screen();
        native.feed(&bytes[..split]);
        let runtime = manager_terminal_runtime(native);
        assert!(Arc::ptr_eq(&original_screen, &runtime.screen()));
        NativeTerminalOutput::feed_output(runtime.as_ref(), &bytes[split..]);
        let actual = original_screen.lock_or_recover();
        assert_eq!(actual.title(), expected_screen.title(), "split {split}");
        assert_eq!(actual.modes(), expected_screen.modes(), "split {split}");
        assert_eq!(
            (actual.cursor_row(), actual.cursor_col()),
            (expected_screen.cursor_row(), expected_screen.cursor_col())
        );
        for row in 0..4 {
            for col in 0..30 {
                assert_eq!(
                    actual.cell(row, col),
                    expected_screen.cell(row, col),
                    "split {split}"
                );
            }
        }
    }
}

#[test]
fn manager_native_terminal_app_transfer_preserves_reply_writer_without_replay() {
    let mut native = parser();
    let replies = Arc::new(Mutex::new(String::new()));
    let capture = Arc::clone(&replies);
    native
        .sink()
        .screen()
        .lock_or_recover()
        .set_reply_writer(move |reply| {
            capture.lock_or_recover().push_str(reply);
        });
    native.feed(b"\x1b[2;4H\x1b[6n");
    assert_eq!(*replies.lock_or_recover(), "\x1b[2;4R");
    let runtime = manager_terminal_runtime(native);
    assert_eq!(
        *replies.lock_or_recover(),
        "\x1b[2;4R",
        "mount cannot replay a DSR"
    );
    NativeTerminalOutput::feed_output(runtime.as_ref(), b"\x1b[3;6H\x1b[6n");
    assert_eq!(*replies.lock_or_recover(), "\x1b[2;4R\x1b[3;6R");
}

#[test]
fn manager_native_terminal_app_failed_resize_has_no_screen_or_relay_commit() -> TestResult {
    let runtime = manager_terminal_runtime(parser());
    let (sender, mut receiver) = tokio::sync::mpsc::channel(4);
    runtime.attach_host_share(sender)?;
    let original = runtime.screen().lock_or_recover().size();
    let size = ScreenSize { cols: 40, rows: 5 };
    assert!(
        NativeTerminalOutput::resize(runtime.as_ref(), size, &mut || Err(io::Error::other(
            "synthetic OS resize failure"
        )))
        .is_err()
    );
    assert_eq!(runtime.screen().lock_or_recover().size(), original);
    assert!(receiver.try_recv().is_err());
    let mut native_calls = 0;
    assert!(!NativeTerminalOutput::resize(
        runtime.as_ref(),
        original,
        &mut || {
            native_calls += 1;
            Ok(())
        }
    )?);
    assert_eq!(
        native_calls, 1,
        "same-size explicit request reconciles the PTY"
    );
    assert!(receiver.try_recv().is_err());
    assert!(NativeTerminalOutput::resize(
        runtime.as_ref(),
        size,
        &mut || Ok(())
    )?);
    assert!(matches!(
        receiver.try_recv()?,
        crate::live_share::HostTerminalOutbound::Resize {
            cols: 40,
            rows: 5,
            ..
        }
    ));
    assert_eq!(runtime.screen().lock_or_recover().size(), size);
    assert!(receiver.try_recv().is_err());
    Ok(())
}
