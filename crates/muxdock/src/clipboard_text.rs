//! Text written to the system clipboard (ADR-0260).
//!
//! Windows lets one program open the clipboard at a time. Clipboard history
//! tools, dictionary look-up pop-ups and remote-control clients open it right
//! after every change, and arboard gives up after about 25 ms with
//! `ClipboardOccupied`. Such a copy used to fail without a word, so the
//! clipboard kept the previous text (2026-12-01: "Ctrl+C 出来的都是上次的").
//! A copy now tries a few times and reports the failure that remains.

use std::time::Duration;

/// Tries in all, each one being arboard's own five quick attempts.
const ATTEMPTS: u32 = 3;
/// The wait before trying again, long enough for a clipboard watcher to
/// read the new content and close the clipboard.
const RETRY_GAP: Duration = Duration::from_millis(50);

/// The message a copy gives when another program kept the clipboard.
pub const CLIPBOARD_IN_USE: &str = "the clipboard is in use by another program";

/// Put `text` on the system clipboard.
/// # Errors
/// The clipboard stayed in use by another program, or the platform refused.
pub fn write_text(text: &str) -> Result<(), String> {
    write_with(
        text,
        |text| arboard::Clipboard::new()?.set_text(text),
        std::thread::sleep,
    )
}

fn write_with(
    text: &str,
    mut set: impl FnMut(&str) -> Result<(), arboard::Error>,
    mut sleep: impl FnMut(Duration),
) -> Result<(), String> {
    for attempt in 1..=ATTEMPTS {
        match set(text) {
            Ok(()) => return Ok(()),
            Err(arboard::Error::ClipboardOccupied) if attempt < ATTEMPTS => sleep(RETRY_GAP),
            Err(arboard::Error::ClipboardOccupied) => break,
            Err(error) => return Err(error.to_string()),
        }
    }
    Err(CLIPBOARD_IN_USE.to_owned())
}

#[cfg(test)]
mod tests {
    use super::{ATTEMPTS, CLIPBOARD_IN_USE, RETRY_GAP, write_with};
    use std::time::Duration;

    #[test]
    fn a_clipboard_held_briefly_by_another_program_still_takes_the_copy() {
        let mut tries = 0;
        let mut waits = Vec::new();
        let result = write_with(
            "copied",
            |text| {
                assert_eq!(text, "copied");
                tries += 1;
                if tries < ATTEMPTS {
                    Err(arboard::Error::ClipboardOccupied)
                } else {
                    Ok(())
                }
            },
            |wait| waits.push(wait),
        );
        assert_eq!(result, Ok(()));
        assert_eq!(waits, vec![RETRY_GAP; ATTEMPTS as usize - 1]);
    }

    #[test]
    fn a_clipboard_that_stays_in_use_is_reported() {
        let mut tries = 0;
        let result = write_with(
            "copied",
            |_| {
                tries += 1;
                Err(arboard::Error::ClipboardOccupied)
            },
            |_: Duration| {},
        );
        assert_eq!(result, Err(CLIPBOARD_IN_USE.to_owned()));
        assert_eq!(tries, ATTEMPTS);
    }

    #[test]
    fn other_clipboard_errors_are_not_retried() {
        let mut tries = 0;
        let result = write_with(
            "copied",
            |_| {
                tries += 1;
                Err(arboard::Error::ClipboardNotSupported)
            },
            |_: Duration| {},
        );
        assert!(result.is_err());
        assert_eq!(tries, 1);
    }
}
