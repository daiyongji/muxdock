//! Pure ordering and catch-up state for one host terminal stream.

use std::{collections::VecDeque, error::Error as StdError, fmt};

use crate::{
    BOOTSTRAP_BUFFER_MAX_BYTES, BOOTSTRAP_BUFFER_MAX_FRAMES, control::JoinerPhase,
    error::BootstrapFailureReason, payload::TerminalSeq,
};

/// One ordered event kind in the host-authoritative terminal stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalEventKind {
    HostOutput,
    TerminalResize,
}

/// Sequence and kind assigned to one host terminal event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SequencedTerminalEvent {
    terminal_seq: TerminalSeq,
    kind: TerminalEventKind,
}

impl SequencedTerminalEvent {
    #[must_use]
    pub const fn new(terminal_seq: TerminalSeq, kind: TerminalEventKind) -> Self {
        Self { terminal_seq, kind }
    }

    #[must_use]
    pub const fn terminal_seq(self) -> TerminalSeq {
        self.terminal_seq
    }

    #[must_use]
    pub const fn kind(self) -> TerminalEventKind {
        self.kind
    }
}

/// Exact terminal stream boundary represented by a semantic snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SnapshotBoundary {
    base_terminal_seq: TerminalSeq,
}

impl SnapshotBoundary {
    #[must_use]
    pub const fn new(base_terminal_seq: TerminalSeq) -> Self {
        Self { base_terminal_seq }
    }

    #[must_use]
    pub const fn base_terminal_seq(self) -> TerminalSeq {
        self.base_terminal_seq
    }
}

/// Host-side allocator shared by terminal output and resize events.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct HostTerminalSequencer {
    last_terminal_seq: TerminalSeq,
}

impl HostTerminalSequencer {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            last_terminal_seq: TerminalSeq::ZERO,
        }
    }

    #[must_use]
    pub const fn from_last_terminal_seq(last_terminal_seq: TerminalSeq) -> Self {
        Self { last_terminal_seq }
    }

    #[must_use]
    pub const fn last_terminal_seq(&self) -> TerminalSeq {
        self.last_terminal_seq
    }

    /// Allocate the next sequence for one output event.
    ///
    /// # Errors
    ///
    /// Returns [`TerminalSequenceError::Exhausted`] instead of wrapping.
    pub fn next_output(&mut self) -> Result<SequencedTerminalEvent, TerminalSequenceError> {
        self.next(TerminalEventKind::HostOutput)
    }

    /// Allocate the next sequence for one canonical terminal resize.
    ///
    /// # Errors
    ///
    /// Returns [`TerminalSequenceError::Exhausted`] instead of wrapping.
    pub fn next_resize(&mut self) -> Result<SequencedTerminalEvent, TerminalSequenceError> {
        self.next(TerminalEventKind::TerminalResize)
    }

    /// Record the last event applied at the exact semantic snapshot cut.
    #[must_use]
    pub const fn snapshot_cut(&self) -> SnapshotBoundary {
        SnapshotBoundary::new(self.last_terminal_seq)
    }

    fn next(
        &mut self,
        kind: TerminalEventKind,
    ) -> Result<SequencedTerminalEvent, TerminalSequenceError> {
        let terminal_seq = next_after(self.last_terminal_seq)?;
        self.last_terminal_seq = terminal_seq;
        Ok(SequencedTerminalEvent::new(terminal_seq, kind))
    }
}

/// Failure to advance or consume the global terminal event stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TerminalSequenceError {
    Exhausted,
    Unexpected {
        expected: TerminalSeq,
        received: TerminalSeq,
    },
}

impl fmt::Display for TerminalSequenceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Exhausted => f.write_str("terminal event sequence is exhausted"),
            Self::Unexpected { expected, received } => write!(
                f,
                "unexpected terminal sequence (expected {}, received {})",
                expected.get(),
                received.get()
            ),
        }
    }
}

impl StdError for TerminalSequenceError {}

fn next_after(last: TerminalSeq) -> Result<TerminalSeq, TerminalSequenceError> {
    last.checked_next()
        .map_err(|_| TerminalSequenceError::Exhausted)
}

/// Independent count and byte caps for one joining client's catch-up buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BootstrapLimits {
    max_frames: usize,
    max_bytes: usize,
}

impl BootstrapLimits {
    pub const PROTOCOL: Self = Self {
        max_frames: BOOTSTRAP_BUFFER_MAX_FRAMES,
        max_bytes: BOOTSTRAP_BUFFER_MAX_BYTES,
    };

    #[must_use]
    pub const fn new(max_frames: usize, max_bytes: usize) -> Self {
        Self {
            max_frames,
            max_bytes,
        }
    }

    #[must_use]
    pub const fn max_frames(self) -> usize {
        self.max_frames
    }

    #[must_use]
    pub const fn max_bytes(self) -> usize {
        self.max_bytes
    }
}

impl Default for BootstrapLimits {
    fn default() -> Self {
        Self::PROTOCOL
    }
}

/// The cap exceeded by one bootstrapping joiner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootstrapLimitKind {
    Frames,
    Bytes,
}

/// One opaque complete sealed frame retained during bootstrap.
pub struct BufferedTerminalFrame<T> {
    event: SequencedTerminalEvent,
    encoded_len: usize,
    frame: T,
}

impl<T> BufferedTerminalFrame<T> {
    #[must_use]
    pub const fn event(&self) -> SequencedTerminalEvent {
        self.event
    }

    #[must_use]
    pub const fn encoded_len(&self) -> usize {
        self.encoded_len
    }

    #[must_use]
    pub fn into_parts(self) -> (SequencedTerminalEvent, usize, T) {
        (self.event, self.encoded_len, self.frame)
    }
}

impl<T> fmt::Debug for BufferedTerminalFrame<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BufferedTerminalFrame")
            .field("event", &self.event)
            .field("encoded_len", &self.encoded_len)
            .field("frame", &"<opaque>")
            .finish()
    }
}

/// Per-joiner bounded buffer while a semantic snapshot is in flight.
///
/// `initial_terminal_seq` is the room's last accepted sequence when the broker
/// creates this join attempt. Every subsequent output and resize frame must be
/// pushed exactly once in sequence order.
pub struct BootstrapWindow<T> {
    limits: BootstrapLimits,
    initial_terminal_seq: TerminalSeq,
    last_terminal_seq: TerminalSeq,
    buffered_bytes: usize,
    frames: VecDeque<BufferedTerminalFrame<T>>,
    failure: Option<BootstrapFailureReason>,
}

impl<T> BootstrapWindow<T> {
    #[must_use]
    pub fn new(initial_terminal_seq: TerminalSeq, limits: BootstrapLimits) -> Self {
        Self {
            limits,
            initial_terminal_seq,
            last_terminal_seq: initial_terminal_seq,
            buffered_bytes: 0,
            frames: VecDeque::new(),
            failure: None,
        }
    }

    #[must_use]
    pub fn with_protocol_limits(initial_terminal_seq: TerminalSeq) -> Self {
        Self::new(initial_terminal_seq, BootstrapLimits::PROTOCOL)
    }

    #[must_use]
    pub const fn phase(&self) -> JoinerPhase {
        JoinerPhase::Bootstrapping
    }

    #[must_use]
    pub const fn limits(&self) -> BootstrapLimits {
        self.limits
    }

    #[must_use]
    pub const fn initial_terminal_seq(&self) -> TerminalSeq {
        self.initial_terminal_seq
    }

    #[must_use]
    pub const fn last_terminal_seq(&self) -> TerminalSeq {
        self.last_terminal_seq
    }

    #[must_use]
    pub fn buffered_frames(&self) -> usize {
        self.frames.len()
    }

    #[must_use]
    pub const fn buffered_bytes(&self) -> usize {
        self.buffered_bytes
    }

    #[must_use]
    pub const fn failure_reason(&self) -> Option<BootstrapFailureReason> {
        self.failure
    }

    /// Buffer one complete opaque sealed output or resize frame.
    ///
    /// `encoded_len` accounts for the complete binary sealed frame retained by
    /// the broker, not its decrypted payload length.
    ///
    /// # Errors
    ///
    /// Returns a typed ordering error without mutating the buffer. Exceeding
    /// either bootstrap cap fails only this window and immediately drops all
    /// frames it retained.
    pub fn push(
        &mut self,
        event: SequencedTerminalEvent,
        encoded_len: usize,
        frame: T,
    ) -> Result<(), BootstrapError> {
        if let Some(reason) = self.failure {
            return Err(BootstrapError::Failed(reason));
        }

        let expected = next_after(self.last_terminal_seq)?;
        if event.terminal_seq != expected {
            return Err(BootstrapError::TerminalSequence(
                TerminalSequenceError::Unexpected {
                    expected,
                    received: event.terminal_seq,
                },
            ));
        }

        let next_frames = self.frames.len().checked_add(1);
        if next_frames.is_none_or(|count| count > self.limits.max_frames) {
            self.fail(BootstrapFailureReason::BufferOverflow);
            return Err(BootstrapError::BufferOverflow {
                limit: BootstrapLimitKind::Frames,
            });
        }

        let Some(next_bytes) = self.buffered_bytes.checked_add(encoded_len) else {
            self.fail(BootstrapFailureReason::BufferOverflow);
            return Err(BootstrapError::BufferOverflow {
                limit: BootstrapLimitKind::Bytes,
            });
        };
        if next_bytes > self.limits.max_bytes {
            self.fail(BootstrapFailureReason::BufferOverflow);
            return Err(BootstrapError::BufferOverflow {
                limit: BootstrapLimitKind::Bytes,
            });
        }

        self.last_terminal_seq = event.terminal_seq;
        self.buffered_bytes = next_bytes;
        self.frames.push_back(BufferedTerminalFrame {
            event,
            encoded_len,
            frame,
        });
        Ok(())
    }

    /// Abort this one bootstrap and release every retained frame.
    pub fn fail(&mut self, reason: BootstrapFailureReason) {
        if self.failure.is_none() {
            self.frames.clear();
            self.buffered_bytes = 0;
            self.failure = Some(reason);
        }
    }

    /// Validate a snapshot boundary and build its ordered catch-up queue.
    ///
    /// The returned state remains [`JoinerPhase::Bootstrapping`] until every
    /// retained frame has been flushed and [`BootstrapCatchUp::finish`] is
    /// called.
    ///
    /// # Errors
    ///
    /// Returns a typed failure if this window already failed or if the
    /// snapshot boundary predates the join buffer or claims unseen events.
    pub fn acknowledge_snapshot(
        self,
        boundary: SnapshotBoundary,
    ) -> Result<BootstrapCatchUp<T>, BootstrapError> {
        if let Some(reason) = self.failure {
            return Err(BootstrapError::Failed(reason));
        }

        let received = boundary.base_terminal_seq;
        if received < self.initial_terminal_seq || received > self.last_terminal_seq {
            return Err(BootstrapError::InvalidSnapshotBoundary {
                earliest: self.initial_terminal_seq,
                latest: self.last_terminal_seq,
                received,
            });
        }

        let mut pending_bytes = 0usize;
        let pending = self
            .frames
            .into_iter()
            .filter(|frame| frame.event.terminal_seq > received)
            .inspect(|frame| {
                pending_bytes = pending_bytes.saturating_add(frame.encoded_len);
            })
            .collect();
        Ok(BootstrapCatchUp {
            base_terminal_seq: received,
            last_terminal_seq: self.last_terminal_seq,
            pending_bytes,
            pending,
        })
    }
}

impl<T> fmt::Debug for BootstrapWindow<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BootstrapWindow")
            .field("limits", &self.limits)
            .field("initial_terminal_seq", &self.initial_terminal_seq)
            .field("last_terminal_seq", &self.last_terminal_seq)
            .field("buffered_frames", &self.frames.len())
            .field("buffered_bytes", &self.buffered_bytes)
            .field("failure", &self.failure)
            .finish()
    }
}

/// Ordered frames that must flush before one joiner becomes active.
pub struct BootstrapCatchUp<T> {
    base_terminal_seq: TerminalSeq,
    last_terminal_seq: TerminalSeq,
    pending_bytes: usize,
    pending: VecDeque<BufferedTerminalFrame<T>>,
}

impl<T> BootstrapCatchUp<T> {
    #[must_use]
    pub const fn phase(&self) -> JoinerPhase {
        JoinerPhase::Bootstrapping
    }

    #[must_use]
    pub const fn base_terminal_seq(&self) -> TerminalSeq {
        self.base_terminal_seq
    }

    #[must_use]
    pub const fn last_terminal_seq(&self) -> TerminalSeq {
        self.last_terminal_seq
    }

    #[must_use]
    pub fn pending_frames(&self) -> usize {
        self.pending.len()
    }

    #[must_use]
    pub const fn pending_bytes(&self) -> usize {
        self.pending_bytes
    }

    /// Take the next catch-up frame in terminal sequence order.
    pub fn pop_next(&mut self) -> Option<BufferedTerminalFrame<T>> {
        let frame = self.pending.pop_front()?;
        self.pending_bytes = self.pending_bytes.saturating_sub(frame.encoded_len);
        Some(frame)
    }

    /// Complete catch-up and transition the joiner to active fan-out.
    ///
    /// # Errors
    ///
    /// Returns [`BootstrapError::CatchUpPending`] if frames have not all been
    /// flushed. The consumed pending frames are dropped so a caller cannot
    /// accidentally activate and later replay them.
    pub fn finish(self) -> Result<ActiveTerminalStream, BootstrapError> {
        if !self.pending.is_empty() {
            return Err(BootstrapError::CatchUpPending {
                remaining_frames: self.pending.len(),
                remaining_bytes: self.pending_bytes,
            });
        }
        Ok(ActiveTerminalStream {
            last_terminal_seq: self.last_terminal_seq,
        })
    }
}

impl<T> fmt::Debug for BootstrapCatchUp<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BootstrapCatchUp")
            .field("base_terminal_seq", &self.base_terminal_seq)
            .field("last_terminal_seq", &self.last_terminal_seq)
            .field("pending_frames", &self.pending.len())
            .field("pending_bytes", &self.pending_bytes)
            .finish()
    }
}

/// Active joiner-side ordering cursor after bootstrap catch-up completes.
#[derive(Debug, PartialEq, Eq)]
pub struct ActiveTerminalStream {
    last_terminal_seq: TerminalSeq,
}

impl ActiveTerminalStream {
    /// Start a joiner-side ordering cursor at the exact semantic snapshot cut.
    ///
    /// The broker withholds catch-up frames until the joiner acknowledges this
    /// boundary, so the first accepted event must be exactly one position above
    /// it.
    #[must_use]
    pub const fn from_snapshot_boundary(boundary: SnapshotBoundary) -> Self {
        Self {
            last_terminal_seq: boundary.base_terminal_seq,
        }
    }

    #[must_use]
    pub const fn phase(&self) -> JoinerPhase {
        JoinerPhase::Active
    }

    #[must_use]
    pub const fn last_terminal_seq(&self) -> TerminalSeq {
        self.last_terminal_seq
    }

    /// Accept the next live output or resize event in exact order.
    ///
    /// # Errors
    ///
    /// Returns a typed gap, duplicate, or exhaustion error without advancing.
    pub fn accept(&mut self, event: SequencedTerminalEvent) -> Result<(), TerminalSequenceError> {
        let expected = next_after(self.last_terminal_seq)?;
        if event.terminal_seq != expected {
            return Err(TerminalSequenceError::Unexpected {
                expected,
                received: event.terminal_seq,
            });
        }
        self.last_terminal_seq = event.terminal_seq;
        Ok(())
    }
}

/// Failure in one joiner's terminal bootstrap model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootstrapError {
    TerminalSequence(TerminalSequenceError),
    BufferOverflow {
        limit: BootstrapLimitKind,
    },
    InvalidSnapshotBoundary {
        earliest: TerminalSeq,
        latest: TerminalSeq,
        received: TerminalSeq,
    },
    CatchUpPending {
        remaining_frames: usize,
        remaining_bytes: usize,
    },
    Failed(BootstrapFailureReason),
}

impl From<TerminalSequenceError> for BootstrapError {
    fn from(value: TerminalSequenceError) -> Self {
        Self::TerminalSequence(value)
    }
}

impl fmt::Display for BootstrapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TerminalSequence(error) => error.fmt(f),
            Self::BufferOverflow { limit } => {
                write!(f, "terminal bootstrap exceeded its {limit:?} limit")
            }
            Self::InvalidSnapshotBoundary {
                earliest,
                latest,
                received,
            } => write!(
                f,
                "invalid snapshot boundary {} (valid range {}..={})",
                received.get(),
                earliest.get(),
                latest.get()
            ),
            Self::CatchUpPending {
                remaining_frames,
                remaining_bytes,
            } => write!(
                f,
                "terminal bootstrap still has {remaining_frames} frames ({remaining_bytes} bytes)"
            ),
            Self::Failed(reason) => write!(f, "terminal bootstrap already failed: {reason:?}"),
        }
    }
}

impl StdError for BootstrapError {
    fn source(&self) -> Option<&(dyn StdError + 'static)> {
        match self {
            Self::TerminalSequence(error) => Some(error),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    fn event(sequence: u64, kind: TerminalEventKind) -> SequencedTerminalEvent {
        SequencedTerminalEvent::new(TerminalSeq::new(sequence), kind)
    }

    fn output(sequence: u64) -> SequencedTerminalEvent {
        event(sequence, TerminalEventKind::HostOutput)
    }

    #[test]
    fn output_and_resize_share_one_terminal_sequence() {
        let mut sequencer = HostTerminalSequencer::new();
        let output = sequencer.next_output().unwrap();
        let resize = sequencer.next_resize().unwrap();
        let next_output = sequencer.next_output().unwrap();

        assert_eq!(output.terminal_seq(), TerminalSeq::new(1));
        assert_eq!(output.kind(), TerminalEventKind::HostOutput);
        assert_eq!(resize.terminal_seq(), TerminalSeq::new(2));
        assert_eq!(resize.kind(), TerminalEventKind::TerminalResize);
        assert_eq!(next_output.terminal_seq(), TerminalSeq::new(3));
    }

    #[test]
    fn snapshot_cut_records_last_applied_sequence() {
        let mut sequencer = HostTerminalSequencer::new();
        sequencer.next_output().unwrap();
        sequencer.next_resize().unwrap();

        assert_eq!(
            sequencer.snapshot_cut().base_terminal_seq(),
            TerminalSeq::new(2)
        );
    }

    #[test]
    fn active_stream_starts_immediately_after_snapshot_boundary() {
        let boundary = SnapshotBoundary::new(TerminalSeq::new(41));
        let mut stream = ActiveTerminalStream::from_snapshot_boundary(boundary);

        assert_eq!(stream.last_terminal_seq(), TerminalSeq::new(41));
        stream.accept(output(42)).unwrap();
        assert_eq!(stream.last_terminal_seq(), TerminalSeq::new(42));
        assert!(matches!(
            stream.accept(output(44)),
            Err(TerminalSequenceError::Unexpected {
                expected,
                received,
            }) if expected == TerminalSeq::new(43) && received == TerminalSeq::new(44)
        ));
    }

    #[test]
    fn events_above_snapshot_boundary_flush_in_order() {
        let mut window = BootstrapWindow::with_protocol_limits(TerminalSeq::ZERO);
        window.push(output(1), 3, "one").unwrap();
        window
            .push(event(2, TerminalEventKind::TerminalResize), 6, "resize")
            .unwrap();
        window.push(output(3), 5, "three").unwrap();

        let mut catch_up = window
            .acknowledge_snapshot(SnapshotBoundary::new(TerminalSeq::new(1)))
            .unwrap();
        assert_eq!(catch_up.phase(), JoinerPhase::Bootstrapping);
        assert_eq!(catch_up.pending_frames(), 2);
        assert_eq!(catch_up.pending_bytes(), 11);

        let (first, _, first_payload) = catch_up.pop_next().unwrap().into_parts();
        let (second, _, second_payload) = catch_up.pop_next().unwrap().into_parts();
        assert_eq!(first.terminal_seq(), TerminalSeq::new(2));
        assert_eq!(first.kind(), TerminalEventKind::TerminalResize);
        assert_eq!(first_payload, "resize");
        assert_eq!(second.terminal_seq(), TerminalSeq::new(3));
        assert_eq!(second_payload, "three");
        assert_eq!(catch_up.pending_bytes(), 0);

        let mut active = catch_up.finish().unwrap();
        assert_eq!(active.phase(), JoinerPhase::Active);
        assert_eq!(active.last_terminal_seq(), TerminalSeq::new(3));
        active.accept(output(4)).unwrap();
        assert_eq!(active.last_terminal_seq(), TerminalSeq::new(4));
    }

    #[test]
    fn events_at_or_below_boundary_are_discarded() {
        let mut window = BootstrapWindow::with_protocol_limits(TerminalSeq::ZERO);
        window.push(output(1), 3, "one").unwrap();
        window.push(output(2), 3, "two").unwrap();
        window.push(output(3), 5, "three").unwrap();

        let mut catch_up = window
            .acknowledge_snapshot(SnapshotBoundary::new(TerminalSeq::new(2)))
            .unwrap();
        assert_eq!(catch_up.base_terminal_seq(), TerminalSeq::new(2));
        assert_eq!(catch_up.pending_frames(), 1);
        let (frame, _, payload) = catch_up.pop_next().unwrap().into_parts();
        assert_eq!(frame.terminal_seq(), TerminalSeq::new(3));
        assert_eq!(payload, "three");
        catch_up.finish().unwrap();
    }

    #[test]
    fn gap_or_duplicate_terminal_sequence_is_rejected() {
        let mut window = BootstrapWindow::with_protocol_limits(TerminalSeq::new(5));
        window.push(output(6), 1, "six").unwrap();

        for received in [6, 8] {
            assert!(matches!(
                window.push(output(received), 1, "bad"),
                Err(BootstrapError::TerminalSequence(
                    TerminalSequenceError::Unexpected {
                        expected,
                        received: actual,
                    }
                )) if expected == TerminalSeq::new(7)
                    && actual == TerminalSeq::new(received)
            ));
        }
        assert_eq!(window.buffered_frames(), 1);
        assert_eq!(window.last_terminal_seq(), TerminalSeq::new(6));
        window.push(output(7), 1, "seven").unwrap();
    }

    #[test]
    fn terminal_sequence_overflow_is_typed() {
        let mut sequencer =
            HostTerminalSequencer::from_last_terminal_seq(TerminalSeq::new(u64::MAX));
        assert_eq!(
            sequencer.next_output(),
            Err(TerminalSequenceError::Exhausted)
        );
        assert_eq!(sequencer.last_terminal_seq(), TerminalSeq::new(u64::MAX));
    }

    #[test]
    fn bootstrap_overflow_affects_only_joining_client_model() {
        let byte_limits = BootstrapLimits::new(8, 4);
        let mut affected = BootstrapWindow::new(TerminalSeq::ZERO, byte_limits);
        let mut healthy = BootstrapWindow::new(TerminalSeq::ZERO, byte_limits);
        affected.push(output(1), 4, "full").unwrap();
        healthy.push(output(1), 1, "ok").unwrap();

        assert_eq!(
            affected.push(output(2), 1, "overflow"),
            Err(BootstrapError::BufferOverflow {
                limit: BootstrapLimitKind::Bytes
            })
        );
        assert_eq!(
            affected.failure_reason(),
            Some(BootstrapFailureReason::BufferOverflow)
        );
        assert_eq!(affected.buffered_frames(), 0);
        assert_eq!(affected.buffered_bytes(), 0);
        assert_eq!(healthy.failure_reason(), None);
        assert_eq!(healthy.buffered_frames(), 1);
        healthy.push(output(2), 1, "still healthy").unwrap();

        let mut frame_limited =
            BootstrapWindow::new(TerminalSeq::ZERO, BootstrapLimits::new(1, 100));
        frame_limited.push(output(1), 1, "one").unwrap();
        assert_eq!(
            frame_limited.push(output(2), 1, "two"),
            Err(BootstrapError::BufferOverflow {
                limit: BootstrapLimitKind::Frames
            })
        );
    }

    #[test]
    fn snapshot_boundary_must_cover_the_complete_buffer_start() {
        let mut stale = BootstrapWindow::with_protocol_limits(TerminalSeq::new(5));
        stale.push(output(6), 1, "six").unwrap();
        assert!(matches!(
            stale.acknowledge_snapshot(SnapshotBoundary::new(TerminalSeq::new(4))),
            Err(BootstrapError::InvalidSnapshotBoundary {
                earliest,
                latest,
                received,
            }) if earliest == TerminalSeq::new(5)
                && latest == TerminalSeq::new(6)
                && received == TerminalSeq::new(4)
        ));

        let mut ahead = BootstrapWindow::with_protocol_limits(TerminalSeq::new(5));
        ahead.push(output(6), 1, "six").unwrap();
        assert!(matches!(
            ahead.acknowledge_snapshot(SnapshotBoundary::new(TerminalSeq::new(7))),
            Err(BootstrapError::InvalidSnapshotBoundary { .. })
        ));
    }

    #[test]
    fn bootstrap_abort_releases_buffer_and_rejects_more_frames() {
        let mut window = BootstrapWindow::with_protocol_limits(TerminalSeq::ZERO);
        window.push(output(1), 32, "one").unwrap();
        window.fail(BootstrapFailureReason::Timeout);

        assert_eq!(window.buffered_frames(), 0);
        assert_eq!(window.buffered_bytes(), 0);
        assert_eq!(
            window.push(output(2), 1, "late"),
            Err(BootstrapError::Failed(BootstrapFailureReason::Timeout))
        );
    }

    #[test]
    fn catch_up_must_flush_before_activation() {
        let mut window = BootstrapWindow::with_protocol_limits(TerminalSeq::ZERO);
        window.push(output(1), 3, "one").unwrap();
        let catch_up = window
            .acknowledge_snapshot(SnapshotBoundary::new(TerminalSeq::ZERO))
            .unwrap();

        assert_eq!(
            catch_up.finish(),
            Err(BootstrapError::CatchUpPending {
                remaining_frames: 1,
                remaining_bytes: 3
            })
        );
    }
}
