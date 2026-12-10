//! Transcript status and reads over a relay (ADR-0287,
//! `docs/superpowers/specs/2026-12-09-session-connect-relay-tabs-design.md`).
//!
//! A relay tab (a Live Share this `MuxDock` joined, or a shared-project tab)
//! runs its Agent on another machine. Session Connect reads a sender's
//! messages from its transcript, so the machine running the Agent answers
//! [`TranscriptQuery`]s with a [`TranscriptReply`]: the transcript id it is
//! bound to, the Agent's status, the time since anyone typed there, and a
//! byte range. Both relays carry the same exchange; their wire types convert
//! to and from these.
//!
//! [`read_relay_delta`] turns the Session Connect runtime's one 1 MiB read
//! into consecutive range requests, so the runtime's line handling applies
//! unchanged.

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use muxdock_core::agent_dock::StatusHint;

use crate::live_share::JoinShareController;
use crate::session_connect::{DeltaRead, READ_CAP, ReadError, TranscriptLocation};
use crate::shared_project_connection::ProjectConnection;

/// Largest range one Live Share reply carries
/// (`muxdock_share_proto::BULK_CHUNK_MAX_BYTES`).
pub const LIVE_SHARE_CHUNK_BYTES: u32 = 64 * 1024;

/// Largest range one shared-project Host reply carries.
pub const PROJECT_CHUNK_BYTES: u32 = 256 * 1024;

/// What a relay tab's Host is asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TranscriptQuery {
    /// The transcript id the desktop expects; a Host bound to another id
    /// answers [`RelayRead::BindingChanged`] and reads nothing. `None` asks
    /// for whatever the Host is bound to (a status request).
    pub binding: Option<String>,
    pub offset: u64,
    /// 0 asks for status and the file length only.
    pub max_bytes: u32,
}

impl TranscriptQuery {
    /// Status only: binding, Agent status, input time and file length.
    #[must_use]
    pub const fn status() -> Self {
        Self {
            binding: None,
            offset: 0,
            max_bytes: 0,
        }
    }
}

/// The range part of a [`TranscriptReply`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RelayRead {
    /// At most `max_bytes` from the requested offset (empty at or past the
    /// end), and the file's length when it was read.
    Bytes { file_len: u64, bytes: Vec<u8> },
    /// The transcript file does not exist yet.
    Missing,
    /// The Host knows no transcript id for the session.
    Unbound,
    /// The query named another id than the Host's current one.
    BindingChanged,
    /// Anything else, with a short reason.
    Failed(String),
}

/// A Host's answer to a [`TranscriptQuery`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TranscriptReply {
    /// The Host's current transcript id for the session (Claude session id,
    /// Codex thread id).
    pub binding: Option<String>,
    /// The Agent's status at the Host; `None` when the Host cannot tell (a
    /// shared-project Host running Codex).
    pub status: Option<StatusHint>,
    /// Milliseconds since anyone typed into the session at the Host.
    pub input_idle_ms: Option<u64>,
    pub read: RelayRead,
}

/// What the host side of a Live Share needs to answer [`TranscriptQuery`]s
/// for its shared session. The app pushes it into the share controller; the
/// share loop never reaches into app state.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HostTranscriptSource {
    /// The bound transcript id, as Session Connect keys it.
    pub binding: Option<String>,
    /// Where the bound transcript is read.
    pub location: Option<TranscriptLocation>,
    /// The Agent's status as the host's Agent Dock sees it.
    pub status: Option<StatusHint>,
}

/// How often a relay tab's status is asked for while Session Connect needs it.
pub const STATUS_EVERY: Duration = Duration::from_secs(2);

/// A status older than this counts as unknown: delivery waits.
pub const STATUS_STALE: Duration = Duration::from_secs(10);

/// A status request with no answer after this long may be sent again.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

/// Where a relay tab's transcript requests go.
#[derive(Clone)]
pub enum RelaySource {
    LiveShare(JoinShareController),
    Project {
        connection: Arc<ProjectConnection>,
        session_id: String,
        run_id: String,
    },
}

impl RelaySource {
    /// The largest range one reply of this relay carries.
    #[must_use]
    pub const fn chunk_bytes(&self) -> u32 {
        match self {
            Self::LiveShare(_) => LIVE_SHARE_CHUNK_BYTES,
            Self::Project { .. } => PROJECT_CHUNK_BYTES,
        }
    }

    /// Ask the Host once, giving up after [`REQUEST_TIMEOUT`].
    ///
    /// # Errors
    ///
    /// The relay refused the request, closed, or did not answer in time.
    pub async fn request(&self, query: TranscriptQuery) -> Result<TranscriptReply, String> {
        let reply = async {
            match self {
                Self::LiveShare(controller) => controller
                    .request_transcript(query)?
                    .await
                    .map_err(|_| "the Live Share relay closed".to_owned())?,
                Self::Project {
                    connection,
                    session_id,
                    run_id,
                } => connection.read_transcript(session_id, run_id, query).await,
            }
        };
        tokio::time::timeout(REQUEST_TIMEOUT, reply)
            .await
            .map_err(|_| "the Host did not answer in time".to_owned())?
    }
}

/// What the desktop last heard from a relay tab's Host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelayView {
    /// The Host's transcript id from its last answer. Kept through relay
    /// hiccups, so a reconnect does not look like `/clear`.
    pub binding: Option<String>,
    /// The Agent's status, if the last answer is fresh.
    pub status: Option<StatusHint>,
    /// Time since anyone typed at the Host, if the last answer is fresh.
    pub input_idle_ms: Option<u64>,
    /// The Host has answered at least once.
    pub answered: bool,
}

#[derive(Clone, Debug)]
struct StatusEntry {
    /// The tab the entry belongs to; a reused slot starts over.
    started_at: SystemTime,
    binding: Option<String>,
    last: Option<(Instant, Option<StatusHint>, Option<u64>)>,
    asked_at: Option<Instant>,
    inflight: bool,
}

/// The last status of each relay tab Session Connect follows (spec 3).
#[derive(Debug, Default)]
pub struct RelayStatusBook {
    entries: BTreeMap<usize, StatusEntry>,
}

impl RelayStatusBook {
    fn entry(&mut self, idx: usize, started_at: SystemTime) -> &mut StatusEntry {
        let entry = self.entries.entry(idx).or_insert_with(|| StatusEntry {
            started_at,
            binding: None,
            last: None,
            asked_at: None,
            inflight: false,
        });
        if entry.started_at != started_at {
            *entry = StatusEntry {
                started_at,
                binding: None,
                last: None,
                asked_at: None,
                inflight: false,
            };
        }
        entry
    }

    /// Whether to ask tab `idx` for its status now; marks the request sent.
    pub fn take_due(&mut self, idx: usize, started_at: SystemTime, now: Instant) -> bool {
        let entry = self.entry(idx, started_at);
        let since = |at: Option<Instant>, wait: Duration| {
            at.is_none_or(|at| now.saturating_duration_since(at) >= wait)
        };
        let due = if entry.inflight {
            since(entry.asked_at, REQUEST_TIMEOUT)
        } else {
            since(entry.asked_at, STATUS_EVERY)
        };
        if due {
            entry.inflight = true;
            entry.asked_at = Some(now);
        }
        due
    }

    /// A status request for tab `idx` answered.
    pub fn record(
        &mut self,
        idx: usize,
        started_at: SystemTime,
        now: Instant,
        result: Result<TranscriptReply, String>,
    ) {
        let Some(entry) = self.entries.get_mut(&idx) else {
            return;
        };
        if entry.started_at != started_at {
            return;
        }
        entry.inflight = false;
        if let Ok(reply) = result {
            entry.binding = reply.binding;
            entry.last = Some((now, reply.status, reply.input_idle_ms));
        }
    }

    /// What tab `idx` looks like at `now`.
    #[must_use]
    pub fn view(&self, idx: usize, started_at: SystemTime, now: Instant) -> RelayView {
        let Some(entry) = self
            .entries
            .get(&idx)
            .filter(|entry| entry.started_at == started_at)
        else {
            return RelayView {
                binding: None,
                status: None,
                input_idle_ms: None,
                answered: false,
            };
        };
        let fresh = entry
            .last
            .filter(|(at, _, _)| now.saturating_duration_since(*at) <= STATUS_STALE);
        RelayView {
            binding: entry.binding.clone(),
            status: fresh.and_then(|(_, status, _)| status),
            input_idle_ms: fresh.and_then(|(at, _, idle)| {
                let age = u64::try_from(now.saturating_duration_since(at).as_millis())
                    .unwrap_or(u64::MAX);
                idle.map(|idle| idle.saturating_add(age))
            }),
            answered: entry.last.is_some(),
        }
    }

    /// Forget every tab `keep` rejects.
    pub fn retain(&mut self, mut keep: impl FnMut(usize) -> bool) {
        self.entries.retain(|&idx, _| keep(idx));
    }
}

/// The length probe of the Session Connect runtime, as a status request that
/// names the binding the cursor follows.
///
/// # Errors
///
/// [`ReadError::Missing`] for a transcript that does not exist yet, else
/// [`ReadError::Failed`] (relay down, binding moved, Host failure).
pub async fn probe_relay_length<F, Fut>(binding: &str, mut request: F) -> Result<u64, ReadError>
where
    F: FnMut(TranscriptQuery) -> Fut,
    Fut: Future<Output = Result<TranscriptReply, String>>,
{
    let reply = request(TranscriptQuery {
        binding: Some(binding.to_owned()),
        offset: 0,
        max_bytes: 0,
    })
    .await
    .map_err(ReadError::Failed)?;
    match reply.read {
        RelayRead::Bytes { file_len, .. } => Ok(file_len),
        other => Err(read_error(other)),
    }
}

/// At most [`READ_CAP`] bytes from `offset`, asked for in `chunk`-sized
/// ranges until the cap or the end of the file. A failure after some bytes
/// arrived returns those bytes; the rest is read at the next turn end.
///
/// # Errors
///
/// As [`probe_relay_length`], when the first range fails.
pub async fn read_relay_delta<F, Fut>(
    binding: &str,
    offset: u64,
    chunk: u32,
    mut request: F,
) -> Result<DeltaRead, ReadError>
where
    F: FnMut(TranscriptQuery) -> Fut,
    Fut: Future<Output = Result<TranscriptReply, String>>,
{
    let chunk = usize::try_from(chunk.max(1)).unwrap_or(READ_CAP);
    let mut bytes: Vec<u8> = Vec::new();
    let mut file_len: Option<u64> = None;
    while bytes.len() < READ_CAP {
        let want = chunk.min(READ_CAP - bytes.len());
        let at = offset + bytes.len() as u64;
        let reply = request(TranscriptQuery {
            binding: Some(binding.to_owned()),
            offset: at,
            max_bytes: u32::try_from(want).unwrap_or(u32::MAX),
        })
        .await;
        let read = match reply {
            Ok(reply) => reply.read,
            Err(error) => RelayRead::Failed(error),
        };
        match read {
            RelayRead::Bytes {
                file_len: len,
                bytes: mut piece,
            } => {
                piece.truncate(want);
                let got = piece.len();
                bytes.append(&mut piece);
                file_len = Some(len);
                if got == 0 || offset + bytes.len() as u64 >= len {
                    break;
                }
            }
            other => {
                if let Some(file_len) = file_len {
                    return Ok(DeltaRead { bytes, file_len });
                }
                return Err(read_error(other));
            }
        }
    }
    Ok(DeltaRead {
        bytes,
        file_len: file_len.unwrap_or(offset),
    })
}

fn read_error(read: RelayRead) -> ReadError {
    match read {
        RelayRead::Missing => ReadError::Missing,
        RelayRead::Unbound => {
            ReadError::Failed("the Host has no transcript for this session".into())
        }
        RelayRead::BindingChanged => {
            ReadError::Failed("the session's transcript changed at the Host".into())
        }
        RelayRead::Failed(reason) => ReadError::Failed(reason),
        RelayRead::Bytes { .. } => ReadError::Failed("unexpected transcript bytes".into()),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// A Host serving `file` with `binding`, recording every query.
    struct FakeHost {
        binding: Option<String>,
        file: Option<Vec<u8>>,
        fail_after: Option<usize>,
        queries: RefCell<Vec<TranscriptQuery>>,
    }

    impl FakeHost {
        fn new(file: Vec<u8>) -> Self {
            Self {
                binding: Some("abc".into()),
                file: Some(file),
                fail_after: None,
                queries: RefCell::new(Vec::new()),
            }
        }

        fn answer(&self, query: &TranscriptQuery) -> Result<TranscriptReply, String> {
            let served = self.queries.borrow().len();
            self.queries.borrow_mut().push(query.clone());
            if self.fail_after.is_some_and(|after| served >= after) {
                return Err("relay is disconnected".into());
            }
            let read = match (&self.binding, &self.file) {
                (None, _) => RelayRead::Unbound,
                (Some(bound), _) if query.binding.as_ref().is_some_and(|want| want != bound) => {
                    RelayRead::BindingChanged
                }
                (Some(_), None) => RelayRead::Missing,
                (Some(_), Some(file)) => {
                    let start = usize::try_from(query.offset).unwrap().min(file.len());
                    let end = (start + query.max_bytes as usize).min(file.len());
                    RelayRead::Bytes {
                        file_len: file.len() as u64,
                        bytes: file[start..end].to_vec(),
                    }
                }
            };
            Ok(TranscriptReply {
                binding: self.binding.clone(),
                status: Some(StatusHint::Idle),
                input_idle_ms: Some(10_000),
                read,
            })
        }
    }

    fn block_on<T>(future: impl Future<Output = T>) -> T {
        tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("runtime")
            .block_on(future)
    }

    #[test]
    fn a_probe_asks_for_status_of_the_followed_binding() {
        let host = FakeHost::new(vec![b'x'; 300]);
        let len = block_on(probe_relay_length("abc", |q| {
            std::future::ready(host.answer(&q))
        }));
        assert_eq!(len, Ok(300));
        let queries = host.queries.borrow();
        assert_eq!(queries.len(), 1);
        assert_eq!(queries[0].max_bytes, 0);
        assert_eq!(queries[0].binding.as_deref(), Some("abc"));
    }

    #[test]
    fn a_read_is_assembled_from_ranges_up_to_the_end() {
        let file: Vec<u8> = (0..1000_u32).map(|n| (n % 251) as u8).collect();
        let host = FakeHost::new(file.clone());
        let read = block_on(read_relay_delta("abc", 100, 256, |q| {
            std::future::ready(host.answer(&q))
        }))
        .expect("read");
        assert_eq!(read.bytes, file[100..]);
        assert_eq!(read.file_len, 1000);
        let offsets: Vec<u64> = host.queries.borrow().iter().map(|q| q.offset).collect();
        assert_eq!(offsets, vec![100, 356, 612, 868]);
    }

    #[test]
    fn a_read_stops_at_the_cap() {
        let host = FakeHost::new(vec![b'a'; READ_CAP + 5000]);
        let read = block_on(read_relay_delta("abc", 0, PROJECT_CHUNK_BYTES, |q| {
            std::future::ready(host.answer(&q))
        }))
        .expect("read");
        assert_eq!(read.bytes.len(), READ_CAP);
        assert_eq!(host.queries.borrow().len(), 4);
    }

    #[test]
    fn a_read_at_the_end_returns_nothing() {
        let host = FakeHost::new(vec![b'a'; 10]);
        let read = block_on(read_relay_delta("abc", 10, 64, |q| {
            std::future::ready(host.answer(&q))
        }))
        .expect("read");
        assert!(read.bytes.is_empty());
        assert_eq!(read.file_len, 10);
    }

    #[test]
    fn a_moved_binding_fails_the_read() {
        let mut host = FakeHost::new(vec![b'a'; 10]);
        host.binding = Some("other".into());
        let read = block_on(read_relay_delta("abc", 0, 64, |q| {
            std::future::ready(host.answer(&q))
        }));
        assert!(matches!(read, Err(ReadError::Failed(_))));
    }

    #[test]
    fn a_missing_file_reads_as_missing() {
        let mut host = FakeHost::new(Vec::new());
        host.file = None;
        let probe = block_on(probe_relay_length("abc", |q| {
            std::future::ready(host.answer(&q))
        }));
        assert_eq!(probe, Err(ReadError::Missing));
    }

    #[test]
    fn a_failure_after_some_ranges_keeps_what_arrived() {
        let mut host = FakeHost::new(vec![b'a'; 1000]);
        host.fail_after = Some(2);
        let read = block_on(read_relay_delta("abc", 0, 256, |q| {
            std::future::ready(host.answer(&q))
        }))
        .expect("partial read");
        assert_eq!(read.bytes.len(), 512);
        assert_eq!(read.file_len, 1000);
    }

    fn reply(binding: Option<&str>, status: StatusHint, idle: u64) -> TranscriptReply {
        TranscriptReply {
            binding: binding.map(str::to_owned),
            status: Some(status),
            input_idle_ms: Some(idle),
            read: RelayRead::Bytes {
                file_len: 0,
                bytes: Vec::new(),
            },
        }
    }

    #[test]
    fn status_is_asked_every_two_seconds_and_again_after_a_lost_request() {
        let mut book = RelayStatusBook::default();
        let tab = SystemTime::UNIX_EPOCH;
        let t0 = Instant::now();
        assert!(book.take_due(3, tab, t0));
        // In flight: not again until it answers or times out.
        assert!(!book.take_due(3, tab, t0 + STATUS_EVERY));
        assert!(book.take_due(3, tab, t0 + REQUEST_TIMEOUT));
        book.record(
            3,
            tab,
            t0 + REQUEST_TIMEOUT,
            Ok(reply(Some("a"), StatusHint::Idle, 0)),
        );
        assert!(!book.take_due(3, tab, t0 + REQUEST_TIMEOUT + Duration::from_secs(1)));
        assert!(book.take_due(3, tab, t0 + REQUEST_TIMEOUT + STATUS_EVERY));
    }

    #[test]
    fn a_stale_status_is_unknown_but_the_binding_stays() {
        let mut book = RelayStatusBook::default();
        let tab = SystemTime::UNIX_EPOCH;
        let t0 = Instant::now();
        assert!(book.take_due(1, tab, t0));
        book.record(1, tab, t0, Ok(reply(Some("abc"), StatusHint::Idle, 5000)));
        let view = book.view(1, tab, t0 + Duration::from_secs(1));
        assert_eq!(view.status, Some(StatusHint::Idle));
        assert_eq!(view.input_idle_ms, Some(6000));
        assert!(book.take_due(1, tab, t0 + STATUS_EVERY));
        book.record(1, tab, t0 + STATUS_EVERY, Err("relay down".into()));
        let stale = book.view(1, tab, t0 + STATUS_STALE + Duration::from_secs(1));
        assert_eq!(stale.status, None);
        assert_eq!(stale.input_idle_ms, None);
        assert_eq!(stale.binding.as_deref(), Some("abc"));
        assert!(stale.answered);
    }

    #[test]
    fn a_reused_slot_starts_over() {
        let mut book = RelayStatusBook::default();
        let first = SystemTime::UNIX_EPOCH;
        let second = first + Duration::from_secs(60);
        let t0 = Instant::now();
        assert!(book.take_due(0, first, t0));
        book.record(0, first, t0, Ok(reply(Some("abc"), StatusHint::Idle, 0)));
        // An answer for the old tab after the slot was reused is dropped.
        assert!(book.take_due(0, second, t0));
        book.record(0, first, t0, Ok(reply(Some("old"), StatusHint::Idle, 0)));
        let view = book.view(0, second, t0);
        assert_eq!(view.binding, None);
        assert!(!view.answered);
    }

    #[test]
    fn a_failed_first_range_is_an_error() {
        let mut host = FakeHost::new(vec![b'a'; 1000]);
        host.fail_after = Some(0);
        let read = block_on(read_relay_delta("abc", 0, 256, |q| {
            std::future::ready(host.answer(&q))
        }));
        assert_eq!(read, Err(ReadError::Failed("relay is disconnected".into())));
    }
}
