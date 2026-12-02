//! Send only what changed in the SSH Claude status tick (ADR-0256).
//!
//! `config::remote_session_status` runs every `remote_status_secs` for each
//! SSH Claude pane. It used to ship the last 256 KiB of the session's
//! transcript, `~/.claude/settings.json` and the project's transcript listing
//! on every tick, changed or not: about 270 KB per pane per tick, which on a
//! host behind a slow, lossy uplink competed with the agents' own API traffic.
//!
//! The client now keeps what it last received, per host, and the probe script
//! tells it what changed:
//!
//! - A transcript tail is held as `(size, last window bytes)`. The script gets
//!   the size the client holds and answers with one frame per file:
//!   `S` (same size, no payload), `D` (only the bytes appended since), or `W`
//!   (a fresh window: nothing held, the file shrank, more than a window was
//!   appended, or the copy is due its periodic refresh).
//! - `settings.json` and the listing are held with their `cksum` line. The
//!   script answers [`SAME_MARK`] instead of the text when the sum matches.
//!
//! A frame is `<FRAME_PREFIX><name>===<kind> <from> <to>\n`, then for `D`/`W`
//! exactly `to - from` payload bytes and the `\n` of the script's `echo`. The
//! payload length comes from the header, so transcript text that contains a
//! sentinel cannot end a frame early, and a payload cut short (the file was
//! truncated between `wc` and `tail`) is detected and dropped.

use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Header-line prefix of one transcript frame.
pub const FRAME_PREFIX: &str = "===MUXDOCK-TXDELTA:";

/// Answer to a conditionally sent block whose `cksum` matched the client's.
pub const SAME_MARK: &str = "===MUXDOCK-SAME===";

/// Prefix of the line carrying a conditionally sent block's `cksum`.
pub const CKSUM_PREFIX: &str = "===MUXDOCK-CK:";

/// Any MuxDock sentinel line starts with this; used to check what follows a
/// payload and to resynchronise after a damaged frame.
const SENTINEL_START: &[u8] = b"===MUXDOCK-";

/// A held transcript copy older than this is not offered to the script, so
/// the script sends a fresh window. Bounds how long a copy that went wrong
/// unnoticed (a file rewritten in place to a larger size) can stay wrong.
pub const TAIL_REFRESH: Duration = Duration::from_secs(600);

/// Transcript copies kept across all hosts. Least recently used goes first.
const MAX_TAILS: usize = 64;

/// Held sizes offered per probe; bounds the length of the script.
pub const MAX_OFFERED: usize = 16;

/// Settings and listing copies kept across all hosts.
const MAX_BLOCKS: usize = 256;

/// What the script answered for one transcript.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FrameKind {
    /// The file still has the size the client holds; no payload.
    Same,
    /// Bytes `from..to`, appended after the size the client holds.
    Delta,
    /// A fresh window: bytes `from..to`, ending at the file's size.
    Window,
}

/// One transcript frame of the probe reply.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame<'a> {
    /// The transcript's basename (`<id>.jsonl`).
    pub name: &'a str,
    pub kind: FrameKind,
    pub from: u64,
    pub to: u64,
    pub payload: &'a [u8],
    /// False when the payload did not have the length the header announced.
    pub intact: bool,
}

/// Parse the frames at the start of `block`. Stops at the first line that is
/// not a frame header and returns the frames and that line's offset.
pub fn parse_frames(block: &[u8]) -> (Vec<Frame<'_>>, usize) {
    let mut frames = Vec::new();
    let mut pos = 0;
    while block[pos..].starts_with(FRAME_PREFIX.as_bytes()) {
        let Some(newline) = find(&block[pos..], b"\n") else {
            break;
        };
        let header = &block[pos + FRAME_PREFIX.len()..pos + newline];
        let body = pos + newline + 1;
        let Some((name, kind, from, to)) = parse_header(header) else {
            pos = resync(block, body);
            continue;
        };
        if kind == FrameKind::Same {
            frames.push(Frame {
                name,
                kind,
                from,
                to,
                payload: &[],
                intact: from == to,
            });
            pos = body;
            continue;
        }
        // The payload is complete when the announced length ends at the
        // script's `echo` newline and the next line is a sentinel (or the
        // reply ends there).
        let end = usize::try_from(to - from)
            .ok()
            .and_then(|len| body.checked_add(len))
            .filter(|&end| {
                block.get(end) == Some(&b'\n')
                    && (end + 1 == block.len() || block[end + 1..].starts_with(SENTINEL_START))
            });
        let (payload_end, next, intact) = end.map_or_else(
            || {
                let next = resync(block, body);
                (next.saturating_sub(1).max(body), next, false)
            },
            |end| (end, end + 1, true),
        );
        frames.push(Frame {
            name,
            kind,
            from,
            to,
            payload: &block[body..payload_end],
            intact,
        });
        pos = next;
    }
    (frames, pos)
}

/// `<name>===<S|D|W> <from> <to>`.
fn parse_header(header: &[u8]) -> Option<(&str, FrameKind, u64, u64)> {
    let header = std::str::from_utf8(header).ok()?;
    let (name, spec) = header.rsplit_once("===")?;
    let mut parts = spec.split(' ');
    let kind = match parts.next()? {
        "S" => FrameKind::Same,
        "D" => FrameKind::Delta,
        "W" => FrameKind::Window,
        _ => return None,
    };
    let from = parts.next()?.parse().ok()?;
    let to = parts.next()?.parse().ok()?;
    (parts.next().is_none() && !name.is_empty() && from <= to).then_some((name, kind, from, to))
}

/// Offset of the next sentinel line at or after `from`, or the end of `block`.
fn resync(block: &[u8], from: usize) -> usize {
    let mut needle = Vec::with_capacity(SENTINEL_START.len() + 1);
    needle.push(b'\n');
    needle.extend_from_slice(SENTINEL_START);
    if block[from..].starts_with(SENTINEL_START) {
        return from;
    }
    find(&block[from..], &needle).map_or(block.len(), |i| from + i + 1)
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// A settings or listing copy and the `cksum` line it was sent with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldBlock {
    pub token: String,
    pub text: String,
}

/// Whether `token` looks like a `cksum` line (`<crc> <size>`), so it can be
/// put into the script inside double quotes as is.
pub fn is_cksum_token(token: &str) -> bool {
    let mut parts = token.split(' ');
    let digits =
        |p: Option<&str>| p.is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
    digits(parts.next()) && digits(parts.next()) && parts.next().is_none()
}

struct TailEntry {
    /// The file size the held bytes end at.
    size: u64,
    /// The last `window` bytes of the file up to `size` (fewer for a short file).
    bytes: Vec<u8>,
    refreshed: Instant,
    used: Instant,
}

/// What the client holds of each host's transcripts, settings and listings.
pub struct ProbeCache {
    window: usize,
    tails: HashMap<(String, String), TailEntry>,
    blocks: HashMap<(String, String), HeldBlock>,
}

impl ProbeCache {
    pub fn new(window: u64) -> Self {
        Self {
            window: usize::try_from(window).unwrap_or(usize::MAX),
            tails: HashMap::new(),
            blocks: HashMap::new(),
        }
    }

    /// Sizes held for the transcripts under `dir` on `host`, newest use
    /// first, leaving out copies due a refresh. `dir` is the encoded project
    /// directory; the returned names are basenames.
    pub fn held_sizes(&self, host: &str, dir: &str, now: Instant) -> Vec<(String, u64)> {
        let prefix = format!("{dir}/");
        let mut held: Vec<(&str, &TailEntry)> = self
            .tails
            .iter()
            .filter(|((h, _), e)| h == host && now.duration_since(e.refreshed) < TAIL_REFRESH)
            .filter_map(|((_, path), e)| Some((path.strip_prefix(&prefix)?, e)))
            .filter(|(name, _)| !name.contains('/'))
            .collect();
        held.sort_by_key(|(_, e)| std::cmp::Reverse(e.used));
        held.into_iter()
            .take(MAX_OFFERED)
            .map(|(name, e)| (name.to_owned(), e.size))
            .collect()
    }

    /// Fold one frame for `dir/<frame.name>` on `host` into the held copy and
    /// return the window to parse this tick. `None` when nothing usable is
    /// held (the frame was damaged, or a delta does not join the held copy);
    /// the next tick then asks for a fresh window.
    pub fn apply(
        &mut self,
        host: &str,
        dir: &str,
        frame: &Frame<'_>,
        now: Instant,
    ) -> Option<Vec<u8>> {
        let key = (host.to_owned(), format!("{dir}/{}", frame.name));
        if !frame.intact {
            self.tails.remove(&key);
            return None;
        }
        match frame.kind {
            FrameKind::Window => {
                let mut bytes = frame.payload.to_vec();
                trim_front(&mut bytes, self.window);
                self.tails.insert(
                    key,
                    TailEntry {
                        size: frame.to,
                        bytes: bytes.clone(),
                        refreshed: now,
                        used: now,
                    },
                );
                self.evict();
                Some(bytes)
            }
            FrameKind::Delta | FrameKind::Same => {
                let window = self.window;
                let entry = self.tails.get_mut(&key)?;
                // Another pane's tick may have moved the copy since this
                // probe's script was built. Take what joins; drop a gap.
                if entry.size < frame.from {
                    self.tails.remove(&key);
                    return None;
                }
                if entry.size < frame.to {
                    let skip = usize::try_from(entry.size - frame.from).unwrap_or(usize::MAX);
                    entry
                        .bytes
                        .extend_from_slice(frame.payload.get(skip..).unwrap_or_default());
                    trim_front(&mut entry.bytes, window);
                    entry.size = frame.to;
                }
                entry.used = now;
                Some(entry.bytes.clone())
            }
        }
    }

    /// The copy held for a conditionally sent block.
    pub fn held_block(&self, host: &str, label: &str) -> Option<HeldBlock> {
        self.blocks
            .get(&(host.to_owned(), label.to_owned()))
            .cloned()
    }

    /// Resolve a conditionally sent block: [`SAME_MARK`] means `held` is still
    /// current; a [`CKSUM_PREFIX`] line is followed by the new text, which is
    /// kept. Anything else is taken as the text itself and not kept. Leading
    /// blank lines before the marker are passed over: a block that opens the
    /// reply (the Codex git block before a rollout is found) keeps the newline
    /// its sentinel split leaves in front.
    pub fn resolve_block(
        &mut self,
        host: &str,
        label: &str,
        held: Option<&HeldBlock>,
        block: &str,
    ) -> String {
        let marked = block.trim_start_matches(['\r', '\n']);
        if marked.trim() == SAME_MARK {
            return held.map_or_else(String::new, |h| h.text.clone());
        }
        let Some(rest) = marked.strip_prefix(CKSUM_PREFIX) else {
            return block.to_owned();
        };
        let (token, text) = rest.split_once('\n').unwrap_or((rest, ""));
        let key = (host.to_owned(), label.to_owned());
        if is_cksum_token(token) {
            if self.blocks.len() >= MAX_BLOCKS && !self.blocks.contains_key(&key) {
                self.blocks.clear();
            }
            self.blocks.insert(
                key,
                HeldBlock {
                    token: token.to_owned(),
                    text: text.to_owned(),
                },
            );
        } else {
            self.blocks.remove(&key);
        }
        text.to_owned()
    }

    fn evict(&mut self) {
        while self.tails.len() > MAX_TAILS {
            let Some(oldest) = self
                .tails
                .iter()
                .min_by_key(|(_, e)| e.used)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            self.tails.remove(&oldest);
        }
    }
}

fn trim_front(bytes: &mut Vec<u8>, window: usize) {
    if bytes.len() > window {
        bytes.drain(..bytes.len() - window);
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn frame_bytes(name: &str, kind: char, from: u64, to: u64, payload: &[u8]) -> Vec<u8> {
        let mut out = format!("{FRAME_PREFIX}{name}==={kind} {from} {to}\n").into_bytes();
        if kind != 'S' {
            out.extend_from_slice(payload);
            out.push(b'\n');
        }
        out
    }

    #[test]
    fn frames_are_read_by_length_not_by_sentinel() {
        // The payload quotes a frame header and the git sentinel; reading by
        // length keeps them inside the payload.
        let tricky = format!("{{\"text\":\"x\"}}\n{FRAME_PREFIX}fake===W 0 1\n===MUXDOCK-GIT===\n");
        let mut block = frame_bytes("a.jsonl", 'W', 0, tricky.len() as u64, tricky.as_bytes());
        block.extend(frame_bytes("b.jsonl", 'S', 9, 9, b""));
        block.extend_from_slice(b"===MUXDOCK-GIT===\nrest");
        let (frames, end) = parse_frames(&block);
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].name, "a.jsonl");
        assert_eq!(frames[0].payload, tricky.as_bytes());
        assert!(frames[0].intact);
        assert_eq!(
            (frames[1].kind, frames[1].from, frames[1].to),
            (FrameKind::Same, 9, 9)
        );
        assert_eq!(&block[end..], b"===MUXDOCK-GIT===\nrest");
    }

    #[test]
    fn a_payload_cut_short_is_marked_and_parsing_resumes() {
        // Header says 10 bytes; the file shrank and only 4 came.
        let mut block = format!("{FRAME_PREFIX}a.jsonl===W 0 10\nabcd\n").into_bytes();
        block.extend(frame_bytes("b.jsonl", 'D', 3, 5, b"xy"));
        block.extend_from_slice(b"===MUXDOCK-SETTINGS===\n");
        let (frames, end) = parse_frames(&block);
        assert_eq!(frames.len(), 2);
        assert!(!frames[0].intact);
        assert!(frames[1].intact);
        assert_eq!(frames[1].payload, b"xy");
        assert_eq!(&block[end..], b"===MUXDOCK-SETTINGS===\n");
    }

    #[test]
    fn an_empty_window_is_a_frame() {
        let mut block = frame_bytes("a.jsonl", 'W', 0, 0, b"");
        block.extend_from_slice(b"===MUXDOCK-GIT===\n");
        let (frames, _) = parse_frames(&block);
        assert_eq!(frames.len(), 1);
        assert!(frames[0].intact);
        assert!(frames[0].payload.is_empty());
    }

    #[test]
    fn a_frame_at_the_very_end_is_complete() {
        let block = frame_bytes("a.jsonl", 'D', 0, 2, b"hi");
        let (frames, end) = parse_frames(&block);
        assert!(frames[0].intact);
        assert_eq!(end, block.len());
    }

    fn frame(
        name: &str,
        kind: FrameKind,
        from: u64,
        to: u64,
        payload: &'static [u8],
    ) -> Frame<'static> {
        // Leak the name only in tests; frames borrow from the reply normally.
        let name: &'static str = Box::leak(name.to_owned().into_boxed_str());
        Frame {
            name,
            kind,
            from,
            to,
            payload,
            intact: true,
        }
    }

    #[test]
    fn deltas_extend_the_held_window_and_keep_its_size() {
        let mut cache = ProbeCache::new(8);
        let now = Instant::now();
        let got = cache.apply(
            "host#0",
            "-git-p",
            &frame("s.jsonl", FrameKind::Window, 0, 6, b"abcdef"),
            now,
        );
        assert_eq!(got.as_deref(), Some(&b"abcdef"[..]));
        assert_eq!(
            cache.held_sizes("host#0", "-git-p", now),
            vec![("s.jsonl".to_owned(), 6)]
        );

        let got = cache.apply(
            "host#0",
            "-git-p",
            &frame("s.jsonl", FrameKind::Delta, 6, 10, b"ghij"),
            now,
        );
        // Window is 8 bytes: the oldest two fall off the front.
        assert_eq!(got.as_deref(), Some(&b"cdefghij"[..]));
        let got = cache.apply(
            "host#0",
            "-git-p",
            &frame("s.jsonl", FrameKind::Same, 10, 10, b""),
            now,
        );
        assert_eq!(got.as_deref(), Some(&b"cdefghij"[..]));
        assert_eq!(
            cache.held_sizes("host#0", "-git-p", now),
            vec![("s.jsonl".to_owned(), 10)]
        );
    }

    #[test]
    fn a_long_window_is_cut_to_the_window_size() {
        let mut cache = ProbeCache::new(4);
        let got = cache.apply(
            "h#0",
            "d",
            &frame("s.jsonl", FrameKind::Window, 0, 6, b"abcdef"),
            Instant::now(),
        );
        assert_eq!(got.as_deref(), Some(&b"cdef"[..]));
    }

    #[test]
    fn a_delta_that_does_not_join_is_dropped_and_forgets_the_copy() {
        let mut cache = ProbeCache::new(64);
        let now = Instant::now();
        cache.apply(
            "h#0",
            "d",
            &frame("s.jsonl", FrameKind::Window, 0, 3, b"abc"),
            now,
        );
        // The copy ends at 3; a delta from 5 leaves a gap.
        assert_eq!(
            cache.apply(
                "h#0",
                "d",
                &frame("s.jsonl", FrameKind::Delta, 5, 7, b"fg"),
                now
            ),
            None
        );
        assert!(cache.held_sizes("h#0", "d", now).is_empty());
        // Without a copy a delta or same-size answer gives nothing.
        assert_eq!(
            cache.apply(
                "h#0",
                "d",
                &frame("s.jsonl", FrameKind::Same, 3, 3, b""),
                now
            ),
            None
        );
    }

    #[test]
    fn a_delta_overlapping_a_newer_copy_appends_only_the_new_part() {
        // Two panes' ticks both asked from 3; the first already moved the copy to 5.
        let mut cache = ProbeCache::new(64);
        let now = Instant::now();
        cache.apply(
            "h#0",
            "d",
            &frame("s.jsonl", FrameKind::Window, 0, 3, b"abc"),
            now,
        );
        cache.apply(
            "h#0",
            "d",
            &frame("s.jsonl", FrameKind::Delta, 3, 5, b"de"),
            now,
        );
        let got = cache.apply(
            "h#0",
            "d",
            &frame("s.jsonl", FrameKind::Delta, 3, 6, b"def"),
            now,
        );
        assert_eq!(got.as_deref(), Some(&b"abcdef"[..]));
        // An older answer than the copy keeps the copy.
        let got = cache.apply(
            "h#0",
            "d",
            &frame("s.jsonl", FrameKind::Same, 4, 4, b""),
            now,
        );
        assert_eq!(got.as_deref(), Some(&b"abcdef"[..]));
    }

    #[test]
    fn a_damaged_frame_forgets_the_copy() {
        let mut cache = ProbeCache::new(64);
        let now = Instant::now();
        cache.apply(
            "h#0",
            "d",
            &frame("s.jsonl", FrameKind::Window, 0, 3, b"abc"),
            now,
        );
        let mut damaged = frame("s.jsonl", FrameKind::Delta, 3, 9, b"de");
        damaged.intact = false;
        assert_eq!(cache.apply("h#0", "d", &damaged, now), None);
        assert!(cache.held_sizes("h#0", "d", now).is_empty());
    }

    #[test]
    fn copies_due_a_refresh_are_not_offered() {
        let mut cache = ProbeCache::new(64);
        let then = Instant::now();
        cache.apply(
            "h#0",
            "d",
            &frame("s.jsonl", FrameKind::Window, 0, 3, b"abc"),
            then,
        );
        assert_eq!(cache.held_sizes("h#0", "d", then + TAIL_REFRESH).len(), 0);
        // Other hosts and directories are never offered.
        assert!(cache.held_sizes("h#22", "d", then).is_empty());
        assert!(cache.held_sizes("h#0", "-git-other", then).is_empty());
    }

    #[test]
    fn the_least_recently_used_copy_goes_first() {
        let mut cache = ProbeCache::new(4);
        let start = Instant::now();
        for i in 0..=MAX_TAILS {
            let at = start + Duration::from_millis(i as u64);
            cache.apply(
                "h#0",
                "d",
                &frame(&format!("{i}.jsonl"), FrameKind::Window, 0, 1, b"x"),
                at,
            );
        }
        let held = cache.held_sizes("h#0", "d", start + Duration::from_secs(1));
        assert_eq!(held.len(), MAX_OFFERED);
        assert_eq!(cache.tails.len(), MAX_TAILS);
        assert!(
            !cache
                .tails
                .contains_key(&("h#0".to_owned(), "d/0.jsonl".to_owned()))
        );
    }

    #[test]
    fn blocks_are_kept_by_cksum_and_reused_when_same() {
        let mut cache = ProbeCache::new(64);
        let text = cache.resolve_block(
            "h#0",
            "settings",
            None,
            &format!("{CKSUM_PREFIX}123 45\n{{\"a\":1}}\n"),
        );
        assert_eq!(text, "{\"a\":1}\n");
        let held = cache.held_block("h#0", "settings").unwrap();
        assert_eq!(held.token, "123 45");
        let text = cache.resolve_block("h#0", "settings", Some(&held), SAME_MARK);
        assert_eq!(text, "{\"a\":1}\n");
        // A block without the marker is used as is and not kept.
        assert_eq!(cache.resolve_block("h#0", "other", None, "plain"), "plain");
        assert!(cache.held_block("h#0", "other").is_none());
    }

    #[test]
    fn a_marker_after_a_leading_newline_is_still_read() {
        let mut cache = ProbeCache::new(64);
        let text = cache.resolve_block("h#0", "git:/p", None, &format!("\n{CKSUM_PREFIX}7 8\nx"));
        assert_eq!(text, "x");
        let held = cache.held_block("h#0", "git:/p").unwrap();
        assert_eq!(held.token, "7 8");
        let same = format!("\n{SAME_MARK}\n");
        assert_eq!(
            cache.resolve_block("h#0", "git:/p", Some(&held), &same),
            "x"
        );
        // A plain block keeps its leading newline.
        assert_eq!(
            cache.resolve_block("h#0", "ls:d", None, "\nplain"),
            "\nplain"
        );
    }

    #[test]
    fn only_cksum_shaped_tokens_are_kept() {
        assert!(is_cksum_token("4294967295 0"));
        assert!(!is_cksum_token(""));
        assert!(!is_cksum_token("12 3 4"));
        assert!(!is_cksum_token("12 \"; rm"));
        let mut cache = ProbeCache::new(64);
        cache.resolve_block("h#0", "settings", None, &format!("{CKSUM_PREFIX}\n"));
        assert!(cache.held_block("h#0", "settings").is_none());
    }
}
