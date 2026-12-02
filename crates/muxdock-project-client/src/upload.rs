//! Send one file into the Host's project upload directory.
//!
//! `UploadBegin`, then the file in ordered chunks, then `UploadFinish` with
//! its SHA-256. A failure aborts the upload on the Host, which also deletes
//! it on its own when this connection closes.
//!
//! An upload leaves most of the link to everyone else (ADR-0246). On
//! 2026-11-28 a full-speed upload over a shared, thin site link reset other
//! users' Claude connections (ECONNRESET). Packets always leave at line
//! speed, so a bandwidth share means short bursts with gaps:
//!
//! - one chunk is in flight at a time, sized to about [`BURST`] of line time
//!   (the round trip is subtracted when measuring), growing at most twice
//!   per chunk;
//! - after each ack the upload pauses so the chunk's line time is at most
//!   [`LINK_SHARE_PERCENT`] of every cycle. The wait for the ack carries no
//!   upload bytes, so it counts toward the idle part (2026-12-01: counting
//!   it as busy left a far link at about 7% and 500 KB took 1–2 minutes).

use crate::{ClientHandle, unavailable};
use muxdock_project_proto::{
    api::{ApiError, ApiResult, Command, ErrorCode},
    crypto::random_secret,
    upload::{UPLOAD_CHUNK_MAX_BYTES, UploadDigest, encode_chunk},
};
use std::time::Duration;
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    sync::oneshot,
    time::{Instant, timeout},
};

/// The first chunk, and every chunk on a link too slow for more: about
/// 4 KB on the wire once encoded twice for the relay, 0.2 s at 20 KB/s.
pub const MIN_CHUNK: usize = 2 * 1024;

/// The most of the link an upload may keep busy. A chunk that held the line
/// for `L` starts a cycle of `L × 100 / share`; the wait for its ack and the
/// pause after it fill the rest.
pub const LINK_SHARE_PERCENT: u32 = 30;

/// A chunk is sized to about this much line time, so a burst never holds the
/// link longer than this (2026-11-29: half-second bursts were too long).
pub const BURST: Duration = Duration::from_millis(100);

/// No pause is longer than this, well inside the Host's two-minute idle
/// limit for an upload.
const PAUSE_MAX: Duration = Duration::from_secs(60);

/// The pause after a chunk that held the line for `line` and took `busy`
/// from send to ack (`line` plus the round trip). Rounded up, so the share
/// never exceeds [`LINK_SHARE_PERCENT`].
#[must_use]
pub fn pause_after(line: Duration, busy: Duration) -> Duration {
    let cycle_nanos = line
        .as_nanos()
        .saturating_mul(100)
        .div_ceil(u128::from(LINK_SHARE_PERCENT));
    let cycle = Duration::from_nanos(u64::try_from(cycle_nanos).unwrap_or(u64::MAX));
    cycle.saturating_sub(busy).min(PAUSE_MAX)
}

/// Sizes the next chunk from the line rate the Host's acks show.
#[derive(Debug)]
pub(crate) struct Pacer {
    /// Line rate in bytes per second, the round trip left out; `None`
    /// before the first ack.
    rate: Option<u64>,
    /// The shortest round trip seen: the `UploadBegin` exchange or a chunk.
    round_trip: Option<Duration>,
    last_chunk: usize,
}

impl Pacer {
    pub(crate) const fn new() -> Self {
        Self {
            rate: None,
            round_trip: None,
            last_chunk: 0,
        }
    }

    /// A small request's send-to-reply time, a bound on the round trip.
    pub(crate) fn round_trip(&mut self, sample: Duration) {
        self.round_trip = Some(self.round_trip.map_or(sample, |known| known.min(sample)));
    }

    /// The size of the next chunk: about [`BURST`] of line time, at most
    /// twice the last chunk.
    pub(crate) fn chunk(&self) -> usize {
        let Some(rate) = self.rate else {
            return MIN_CHUNK;
        };
        usize::try_from(rate.saturating_mul(duration_ms(BURST)) / 1000)
            .unwrap_or(UPLOAD_CHUNK_MAX_BYTES)
            .min(self.last_chunk.saturating_mul(2))
            .clamp(MIN_CHUNK, UPLOAD_CHUNK_MAX_BYTES)
    }

    /// Record that `bytes` took `busy` from send to ack, and return the
    /// pause before the next chunk. Without a known round trip the whole
    /// time counts as line time, the cautious reading. The round trip is the
    /// shortest exchange seen, so the line time is never underestimated.
    pub(crate) fn acknowledged(&mut self, bytes: usize, busy: Duration) -> Duration {
        self.last_chunk = bytes;
        let line = busy.saturating_sub(self.round_trip.unwrap_or_default());
        let sample = (bytes as u64).saturating_mul(1000) / duration_ms(line).max(1);
        self.rate = Some(self.rate.map_or(sample, |rate| rate / 2 + sample / 2));
        self.round_trip(busy);
        pause_after(line, busy)
    }
}

fn duration_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// The session whose input control authorizes the upload.
#[derive(Debug, Clone)]
pub struct UploadTarget {
    pub session_id: String,
    pub run_id: String,
    pub control_generation: u64,
}

type Reply = oneshot::Receiver<Result<ApiResult, ApiError>>;

/// Upload `size` bytes from `reader` as `name` (already made safe with
/// `upload_name_for`). `progress` gets the bytes the Host has acknowledged.
/// Returns the project-relative path the Host saved the file under.
/// # Errors
/// Host refusals, a reader that does not yield exactly `size` bytes, and
/// lost or timed-out connections. Nothing is saved on the Host then.
pub async fn send_file<R: AsyncRead + Unpin>(
    handle: &ClientHandle,
    target: &UploadTarget,
    name: &str,
    size: u64,
    reader: &mut R,
    progress: &mut (dyn FnMut(u64) + Send),
) -> Result<String, ApiError> {
    let upload_id = random_secret().map_err(|_| unavailable("upload randomness unavailable"))?;
    let result = send(handle, target, &upload_id, name, size, reader, progress).await;
    if result.is_err() && !handle.is_closed() {
        let handle = handle.clone();
        tokio::spawn(async move {
            let _ = handle.request(Command::UploadAbort { upload_id }).await;
        });
    }
    result
}

async fn send<R: AsyncRead + Unpin>(
    handle: &ClientHandle,
    target: &UploadTarget,
    upload_id: &str,
    name: &str,
    size: u64,
    reader: &mut R,
    progress: &mut (dyn FnMut(u64) + Send),
) -> Result<String, ApiError> {
    let mut pacer = Pacer::new();
    let begin_sent = Instant::now();
    expect_ok(
        &handle
            .request(Command::UploadBegin {
                session_id: target.session_id.clone(),
                run_id: target.run_id.clone(),
                control_generation: target.control_generation,
                upload_id: upload_id.into(),
                name: name.into(),
                size,
            })
            .await?,
    )?;
    pacer.round_trip(begin_sent.elapsed());
    let mut digest = UploadDigest::default();
    let mut buffer = vec![0_u8; UPLOAD_CHUNK_MAX_BYTES];
    let mut sent = 0_u64;
    while sent < size {
        let len = usize::try_from(size - sent)
            .unwrap_or(UPLOAD_CHUNK_MAX_BYTES)
            .min(pacer.chunk());
        let piece = &mut buffer[..len];
        reader.read_exact(piece).await.map_err(|error| {
            if error.kind() == std::io::ErrorKind::UnexpectedEof {
                changed()
            } else {
                invalid("could not read the file")
            }
        })?;
        digest.update(piece);
        let sent_at = Instant::now();
        let reply = handle
            .enqueue(Command::UploadChunk {
                upload_id: upload_id.into(),
                offset: sent,
                data: encode_chunk(piece),
            })
            .await?;
        expect_ok(&wait(handle, reply).await?)?;
        let pause = pacer.acknowledged(len, sent_at.elapsed());
        sent += len as u64;
        progress(sent);
        if sent < size {
            tokio::time::sleep(pause).await;
        }
    }
    if reader
        .read(&mut [0_u8; 1])
        .await
        .map_err(|_| invalid("could not read the file"))?
        != 0
    {
        return Err(changed());
    }
    match handle
        .request(Command::UploadFinish {
            upload_id: upload_id.into(),
            sha256: digest.finish(),
        })
        .await?
    {
        ApiResult::Uploaded { path } => Ok(path),
        _ => Err(unavailable("unexpected upload response")),
    }
}

async fn wait(handle: &ClientHandle, reply: Reply) -> Result<ApiResult, ApiError> {
    timeout(handle.request_timeout, reply)
        .await
        .map_err(|_| unavailable("upload timed out"))?
        .map_err(|_| unavailable("shared project connection closed"))?
}

fn expect_ok(result: &ApiResult) -> Result<(), ApiError> {
    match result {
        ApiResult::Ok => Ok(()),
        _ => Err(unavailable("unexpected upload response")),
    }
}

fn changed() -> ApiError {
    invalid("the file changed while it was being uploaded")
}

fn invalid(message: &str) -> ApiError {
    ApiError {
        code: ErrorCode::InvalidRequest,
        message: message.into(),
    }
}

#[cfg(test)]
mod pacer_tests {
    use super::{BURST, LINK_SHARE_PERCENT, MIN_CHUNK, PAUSE_MAX, Pacer, pause_after};
    use muxdock_project_proto::upload::UPLOAD_CHUNK_MAX_BYTES;
    use std::time::Duration;

    /// One simulated upload: `chunks` chunks over a link of `capacity`
    /// wire bytes per second and round trip `rtt`; a chunk costs about
    /// twice its size on the wire. Returns each chunk's size and burst, and
    /// the share of the elapsed time the link spent on the upload.
    fn simulate(capacity: u64, rtt: Duration, chunks: usize) -> (Vec<usize>, Vec<Duration>, f64) {
        let mut pacer = Pacer::new();
        pacer.round_trip(rtt);
        let (mut sizes, mut bursts) = (Vec::new(), Vec::new());
        let (mut on_wire, mut elapsed) = (Duration::ZERO, Duration::ZERO);
        for _ in 0..chunks {
            let size = pacer.chunk();
            let burst = Duration::from_micros(size as u64 * 2 * 1_000_000 / capacity);
            let busy = rtt + burst;
            let pause = pacer.acknowledged(size, busy);
            sizes.push(size);
            bursts.push(burst);
            on_wire += burst;
            elapsed += busy + pause;
        }
        (sizes, bursts, on_wire.as_secs_f64() / elapsed.as_secs_f64())
    }

    /// How long `bytes` take over the same simulated link, and the share of
    /// that time the link spent on them.
    fn upload_time(capacity: u64, rtt: Duration, bytes: usize) -> (Duration, f64) {
        let mut pacer = Pacer::new();
        pacer.round_trip(rtt);
        let (mut sent, mut on_wire, mut elapsed) = (0, Duration::ZERO, Duration::ZERO);
        while sent < bytes {
            let size = pacer.chunk().min(bytes - sent);
            let burst = Duration::from_micros(size as u64 * 2 * 1_000_000 / capacity);
            let busy = rtt + burst;
            let pause = pacer.acknowledged(size, busy);
            sent += size;
            on_wire += burst;
            elapsed += busy;
            if sent < bytes {
                elapsed += pause;
            }
        }
        (elapsed, on_wire.as_secs_f64() / elapsed.as_secs_f64())
    }

    #[test]
    fn an_unmeasured_link_starts_with_the_smallest_chunk() {
        assert_eq!(Pacer::new().chunk(), MIN_CHUNK);
    }

    /// The rule since 2026-11-29: limit bandwidth, not just time. On a slow
    /// shared link (20 KB/s, 0.2 s round trip) each burst stays near 0.2 s and
    /// the link carries the upload 30% of the time: the share the user set,
    /// no longer about half of it.
    #[test]
    fn a_slow_shared_link_gets_short_bursts_and_thirty_percent() {
        let (sizes, bursts, share) = simulate(20_000, Duration::from_millis(200), 40);
        assert!(share >= 0.29, "{share}");
        assert!(sizes.iter().all(|&size| size == MIN_CHUNK), "{sizes:?}");
        assert!(
            bursts
                .iter()
                .all(|&burst| burst <= Duration::from_millis(250))
        );
        assert!(share <= 0.30, "{share}");
    }

    #[test]
    fn a_fast_far_link_still_grows_to_full_chunks_with_short_bursts() {
        let (sizes, bursts, share) = simulate(10_000_000, Duration::from_millis(200), 20);
        assert_eq!(sizes.last(), Some(&UPLOAD_CHUNK_MAX_BYTES));
        assert!(bursts.iter().all(|&burst| burst <= BURST));
        assert!(share <= 0.30, "{share}");
        // Doubling from 2 KiB reaches 128 KiB on the seventh chunk.
        assert_eq!(
            sizes
                .iter()
                .position(|&size| size == UPLOAD_CHUNK_MAX_BYTES),
            Some(6)
        );
    }

    #[test]
    fn one_absurdly_fast_sample_at_most_doubles_the_next_chunk() {
        let mut pacer = Pacer::new();
        pacer.round_trip(Duration::from_millis(200));
        pacer.acknowledged(MIN_CHUNK, Duration::from_millis(200));
        assert_eq!(pacer.chunk(), 2 * MIN_CHUNK);
    }

    #[test]
    fn without_a_known_round_trip_the_whole_wait_counts_as_line_time() {
        let mut pacer = Pacer::new();
        // 2 KiB in one second reads as 2 KiB/s: about 200 bytes per burst.
        pacer.acknowledged(MIN_CHUNK, Duration::from_secs(1));
        assert_eq!(pacer.chunk(), MIN_CHUNK);
    }

    /// 2026-12-01: "传个500k的，要1-2分钟". With a 0.3 s round trip the wait
    /// for each ack was paused for again, so the upload used about 7% of a
    /// 100 KB/s link. The wait now counts as idle time: about 40 s, still
    /// under 30% of the link.
    #[test]
    fn a_far_link_is_not_slowed_by_its_round_trip() {
        let (elapsed, share) = upload_time(100_000, Duration::from_millis(300), 500 * 1024);
        assert!(elapsed < Duration::from_mins(1), "{elapsed:?}");
        assert!(share <= 0.30, "{share}");
    }

    #[test]
    fn each_chunk_is_followed_by_a_pause_that_leaves_seventy_percent() {
        assert_eq!(LINK_SHARE_PERCENT, 30);
        let secs = Duration::from_secs;
        // Line time alone, as with an unknown round trip.
        assert_eq!(pause_after(secs(3), secs(3)), secs(7));
        // The ack's round trip is part of the idle 70%.
        assert_eq!(
            pause_after(secs(1), secs(3)),
            Duration::from_nanos(333_333_334)
        );
        assert_eq!(pause_after(secs(1), secs(5)), Duration::ZERO);
        assert_eq!(pause_after(secs(600), secs(600)), PAUSE_MAX);
    }
}
