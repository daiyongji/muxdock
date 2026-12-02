//! Cross-thread wakeup signal for the iced UI.
//!
//! Bridges PTY reader threads (which call [`notify`]) to the iced
//! subscription thread (whose stream is built by [`stream`]). Capacity-1
//! channel + `try_send` drop-on-full models the same coalescing primitive
//! as Windows Terminal's `atomic<bool> _redraw`: many notifies between
//! consumer wake-ups collapse to one delivered wakeup.

use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use iced::futures::{Stream, StreamExt, channel::mpsc};

/// Sender protected by a Mutex so that `try_send` operates on a single,
/// persistent `Sender` instance. The `futures::mpsc` bounded sender tracks
/// its own park state; cloning it resets that state and would allow more
/// than `buffer` messages through, breaking the coalescing guarantee.
///
/// `OnceLock` provides the zero-cost lazy-init wrapper. Once set (by the
/// first `stream()` call), the `Mutex<Sender>` lives for the process
/// lifetime.
static CHANNEL: OnceLock<Mutex<WakeChannel>> = OnceLock::new();
static PENDING_REASONS: AtomicU8 = AtomicU8::new(0);
static TERMINAL_FRAME_INTERVAL_MICROS: AtomicU64 = AtomicU64::new(0);
static ROUTINE_LIMITER: OnceLock<Option<Arc<RoutineWakeLimiter>>> = OnceLock::new();

const VISUAL_REASON: u8 = 1 << 0;
const SEMANTIC_REASON: u8 = 1 << 1;

/// Work class carried by one coalesced repaint wake.
///
/// The bitset is intentionally closed over the two current reasons so a
/// capacity-one wake token can retain an urgent semantic transition even when
/// routine terminal output already filled the channel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RedrawReason(u8);

impl RedrawReason {
    const VISUAL: Self = Self(VISUAL_REASON);
    const SEMANTIC: Self = Self(SEMANTIC_REASON);

    #[must_use]
    pub fn includes_visual(self) -> bool {
        self.0 & VISUAL_REASON != 0
    }

    #[must_use]
    pub fn includes_semantic(self) -> bool {
        self.0 & SEMANTIC_REASON != 0
    }

    fn merged(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    fn is_empty(self) -> bool {
        self.0 == 0
    }
}

struct WakeChannel {
    sender: Option<mpsc::Sender<()>>,
    token_armed: bool,
}

impl WakeChannel {
    fn new() -> Self {
        Self {
            sender: None,
            token_armed: false,
        }
    }
}

fn wake_channel() -> &'static Mutex<WakeChannel> {
    CHANNEL.get_or_init(|| Mutex::new(WakeChannel::new()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RoutineWakeAction {
    SendNow(RedrawReason),
    Schedule,
    Coalesce,
}

#[derive(Default)]
struct RoutineWakeState {
    last_sent: Option<Instant>,
    deadline: Option<Instant>,
    pending_reason: RedrawReason,
}

impl RoutineWakeState {
    fn on_notify(
        &mut self,
        now: Instant,
        interval: Duration,
        reason: RedrawReason,
    ) -> RoutineWakeAction {
        let Some(last_sent) = self.last_sent else {
            self.last_sent = Some(now);
            self.deadline = None;
            let reason = std::mem::take(&mut self.pending_reason).merged(reason);
            return RoutineWakeAction::SendNow(reason);
        };
        if now.saturating_duration_since(last_sent) >= interval {
            self.last_sent = Some(now);
            self.deadline = None;
            let reason = std::mem::take(&mut self.pending_reason).merged(reason);
            return RoutineWakeAction::SendNow(reason);
        }
        self.pending_reason = self.pending_reason.merged(reason);
        if self.deadline.is_none() {
            self.deadline = Some(last_sent + interval);
            RoutineWakeAction::Schedule
        } else {
            RoutineWakeAction::Coalesce
        }
    }

    fn on_deadline(&mut self, now: Instant) -> Option<RedrawReason> {
        if self.deadline.is_none_or(|deadline| now < deadline) {
            return None;
        }
        self.deadline = None;
        self.last_sent = Some(now);
        let reason = std::mem::take(&mut self.pending_reason);
        (!reason.is_empty()).then_some(reason)
    }

    fn cancel(&mut self) -> Option<RedrawReason> {
        let had_deadline = self.deadline.take().is_some();
        self.last_sent = None;
        let reason = std::mem::take(&mut self.pending_reason);
        (had_deadline && !reason.is_empty()).then_some(reason)
    }

    /// Move an already-pending trailing frame to the active interval. Returns
    /// true when the shorter interval has already elapsed and the caller must
    /// deliver that frame immediately.
    fn reconfigure(&mut self, now: Instant, interval: Duration) -> Option<RedrawReason> {
        self.deadline?;
        let Some(last_sent) = self.last_sent else {
            self.deadline = None;
            self.pending_reason = RedrawReason::default();
            return None;
        };
        let deadline = last_sent + interval;
        if now >= deadline {
            self.deadline = None;
            self.last_sent = Some(now);
            let reason = std::mem::take(&mut self.pending_reason);
            (!reason.is_empty()).then_some(reason)
        } else {
            self.deadline = Some(deadline);
            None
        }
    }
}

struct RoutineWakeLimiter {
    state: Mutex<RoutineWakeState>,
    changed: Condvar,
}

impl RoutineWakeLimiter {
    fn new() -> Self {
        Self {
            state: Mutex::new(RoutineWakeState::default()),
            changed: Condvar::new(),
        }
    }

    fn request(&self, interval: Duration, reason: RedrawReason) {
        let action = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.on_notify(Instant::now(), interval, reason)
        };
        match action {
            RoutineWakeAction::SendNow(reason) => signal(reason),
            RoutineWakeAction::Schedule => self.changed.notify_one(),
            RoutineWakeAction::Coalesce => {}
        }
    }

    fn cancel_pending(&self) -> Option<RedrawReason> {
        let pending = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .cancel();
        self.changed.notify_one();
        pending
    }

    fn reconfigure_pending(&self, interval: Duration) -> Option<RedrawReason> {
        let reason = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .reconfigure(Instant::now(), interval);
        self.changed.notify_one();
        reason
    }

    fn run(&self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            let Some(deadline) = state.deadline else {
                state = self
                    .changed
                    .wait(state)
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                continue;
            };
            let now = Instant::now();
            if now < deadline {
                state = match self.changed.wait_timeout(state, deadline - now) {
                    Ok((state, _)) => state,
                    Err(poisoned) => poisoned.into_inner().0,
                };
                continue;
            }
            let reason = state.on_deadline(now);
            drop(state);
            if let Some(reason) = reason {
                signal(reason);
            }
            state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }
}

fn routine_limiter() -> Option<&'static Arc<RoutineWakeLimiter>> {
    ROUTINE_LIMITER
        .get_or_init(|| {
            let limiter = Arc::new(RoutineWakeLimiter::new());
            let worker = Arc::clone(&limiter);
            match std::thread::Builder::new()
                .name("muxdock-terminal-redraw".to_owned())
                .spawn(move || worker.run())
            {
                Ok(_) => Some(limiter),
                Err(error) => {
                    eprintln!("[muxdock] terminal redraw coalescer unavailable: {error}");
                    None
                }
            }
        })
        .as_ref()
}

/// Set the minimum interval between routine visible-terminal repaint wakes.
///
/// Zero disables burst coalescing. Switching back to zero flushes any trailing
/// pending frame so resize/minimize never strands the newest parsed screen.
pub fn set_terminal_frame_interval(interval: Duration) {
    let micros = u64::try_from(interval.as_micros()).unwrap_or(u64::MAX);
    let previous = TERMINAL_FRAME_INTERVAL_MICROS.swap(micros, Ordering::Relaxed);
    if previous != 0
        && micros == 0
        && let Some(limiter) = ROUTINE_LIMITER.get().and_then(Option::as_ref)
        && let Some(reason) = limiter.cancel_pending()
    {
        signal(reason);
    } else if previous != 0
        && micros != 0
        && previous != micros
        && let Some(limiter) = ROUTINE_LIMITER.get().and_then(Option::as_ref)
        && let Some(reason) = limiter.reconfigure_pending(interval)
    {
        signal(reason);
    }
}

/// Signal routine visible-terminal output.
///
/// When any high-cost render surface is visible, the process may coalesce a
/// sustained burst while guaranteeing the first and final frames. Urgent
/// callers keep using notify directly.
pub fn notify_terminal() {
    notify_with_terminal_cadence(RedrawReason::VISUAL);
}

/// Signal a grid-derived terminal status transition.
///
/// Unlike authoritative title, binding, BEL, and lifecycle changes, a TUI's
/// rendered status marker can disappear and reappear across arbitrary PTY read
/// boundaries. On high-cost windows these heuristic chrome wakes share the
/// routine terminal cadence while retaining the semantic reason bit, so the
/// delivered message still recomputes Agent Dock and window-title state.
pub fn notify_terminal_semantic() {
    notify_with_terminal_cadence(RedrawReason::SEMANTIC);
}

fn notify_with_terminal_cadence(reason: RedrawReason) {
    let interval_micros = TERMINAL_FRAME_INTERVAL_MICROS.load(Ordering::Relaxed);
    if interval_micros == 0 {
        signal(reason);
    } else if let Some(limiter) = routine_limiter() {
        limiter.request(Duration::from_micros(interval_micros), reason);
    } else {
        signal(reason);
    }
}

#[derive(Clone, Copy)]
enum WakeOutcome {
    Enqueued,
    Full,
    Disconnected,
}

struct WakeStats {
    started_at: Instant,
    attempts: u64,
    enqueued: u64,
    full: u64,
    disconnected: u64,
}

impl WakeStats {
    fn new() -> Self {
        Self {
            started_at: Instant::now(),
            attempts: 0,
            enqueued: 0,
            full: 0,
            disconnected: 0,
        }
    }
}

fn record_wake(outcome: WakeOutcome) {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    static STATS: OnceLock<Mutex<WakeStats>> = OnceLock::new();

    if !*ENABLED.get_or_init(|| std::env::var_os("MUXDOCK_RENDER_STATS").is_some()) {
        return;
    }

    let Ok(mut stats) = STATS.get_or_init(|| Mutex::new(WakeStats::new())).lock() else {
        return;
    };
    stats.attempts += 1;
    match outcome {
        WakeOutcome::Enqueued => stats.enqueued += 1,
        WakeOutcome::Full => stats.full += 1,
        WakeOutcome::Disconnected => stats.disconnected += 1,
    }

    let elapsed = stats.started_at.elapsed();
    if elapsed >= Duration::from_secs(1) {
        let seconds = elapsed.as_secs_f64();
        eprintln!(
            "MUXDOCK_RENDER_STATS wake attempts={:.1}/s enqueued={:.1}/s full={:.1}/s disconnected={}",
            f64::from(u32::try_from(stats.attempts).unwrap_or(u32::MAX)) / seconds,
            f64::from(u32::try_from(stats.enqueued).unwrap_or(u32::MAX)) / seconds,
            f64::from(u32::try_from(stats.full).unwrap_or(u32::MAX)) / seconds,
            stats.disconnected,
        );
        *stats = WakeStats::new();
    }
}

fn arm_token_locked(channel: &mut WakeChannel) {
    if channel.token_armed || PENDING_REASONS.load(Ordering::Acquire) == 0 {
        return;
    }
    let Some(sender) = channel.sender.as_mut() else {
        return;
    };
    match sender.try_send(()) {
        Ok(()) => {
            channel.token_armed = true;
            record_wake(WakeOutcome::Enqueued);
        }
        Err(error) if error.is_full() => {
            // A token is already present. Treat it as armed even if a stream
            // replacement raced the bookkeeping reset.
            channel.token_armed = true;
            record_wake(WakeOutcome::Full);
        }
        Err(_) => {
            channel.sender = None;
            channel.token_armed = false;
            record_wake(WakeOutcome::Disconnected);
        }
    }
}

fn signal(reason: RedrawReason) {
    PENDING_REASONS.fetch_or(reason.0, Ordering::Release);
    let mut channel = wake_channel()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    arm_token_locked(&mut channel);
}

/// Signal an urgent semantic transition (title/status/BEL/exit/error).
///
/// Safe to call from any thread and at any frequency. Multiple callers merge
/// their reason bits behind one capacity-one wake token.
pub fn notify() {
    signal(RedrawReason::SEMANTIC);
}

/// Signal visual work immediately, bypassing the routine PTY frame limiter.
///
/// Native warmup/fallback and atlas recovery use this path because delaying
/// their ownership barrier can expose a stale or black surface.
pub fn notify_render_now() {
    signal(RedrawReason::VISUAL);
}

fn consume_reasons() -> RedrawReason {
    let reasons = RedrawReason(PENDING_REASONS.swap(0, Ordering::AcqRel));
    let mut channel = wake_channel()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    channel.token_armed = false;
    // Close the classic lost-wake race: a producer that merged its reason
    // while the consumed token was still marked armed leaves pending bits;
    // re-arm after clearing that marker.
    arm_token_locked(&mut channel);
    drop(channel);
    reasons
}

/// Builder for [`iced::Subscription::run`]. Called once by iced per
/// subscription identity (function pointer); subsequent
/// `subscription()` re-evaluations reuse the live stream.
pub fn stream() -> impl Stream<Item = RedrawReason> {
    // `futures::mpsc::channel(n)` has a real capacity of `n + num_senders`
    // — each sender gets a guaranteed slot. We hold exactly one Sender
    // (behind the Mutex), so buffer 0 + 1 sender = real capacity 1, which
    // is the coalescing primitive we want. A non-zero buffer would let
    // multiple notifies through before backpressure kicks in.
    let (tx, rx) = mpsc::channel(0);
    {
        let mut channel = wake_channel()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        channel.sender = Some(tx);
        channel.token_armed = false;
        arm_token_locked(&mut channel);
        drop(channel);
    }
    rx.map(|()| consume_reasons())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)] // Tests panic on failure by design.
    use super::*;
    use iced::futures::StreamExt;
    use std::sync::Mutex;
    use std::thread;

    /// Tests in this module share the global `SENDER`. They must run
    /// serially because each test's stream() call binds the global, and
    /// later tests would see a stale sender. cargo test runs tests on
    /// multiple threads by default, so we serialise with a mutex.
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    /// Serialise on the module lock without letting one failed test poison
    /// every later one into a `PoisonError` cascade.
    fn test_lock() -> std::sync::MutexGuard<'static, ()> {
        TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Bind a fresh stream that inherits no reason bits. Tests in other
    /// modules drive the process-global `PENDING_REASONS` (session feeds,
    /// bell notifiers, live-share events) without taking `TEST_LOCK`; a bit
    /// they leave behind would otherwise be armed into the new channel by
    /// `stream()` and merge into this test's first observed reason.
    fn fresh_stream() -> std::pin::Pin<Box<impl Stream<Item = RedrawReason>>> {
        PENDING_REASONS.store(0, Ordering::SeqCst);
        Box::pin(stream())
    }

    struct ResetTerminalFrameInterval;

    impl Drop for ResetTerminalFrameInterval {
        fn drop(&mut self) {
            set_terminal_frame_interval(Duration::ZERO);
        }
    }

    #[test]
    fn notify_then_recv_returns_immediately() {
        let _guard = test_lock();
        let mut s = fresh_stream();
        notify();
        // poll_next should return the semantic reason without blocking.
        let polled = futures_lite_block_on(s.next());
        assert_eq!(polled, Some(RedrawReason::SEMANTIC));
    }

    #[test]
    fn coalesces_multiple_notifies() {
        let _guard = test_lock();
        let mut s = fresh_stream();
        for _ in 0..100 {
            notify();
        }
        // First poll yields one wakeup.
        assert_eq!(
            futures_lite_block_on(s.next()),
            Some(RedrawReason::SEMANTIC)
        );
        // Second poll has nothing — capacity 1 means 99 of the 100 were dropped.
        // Use a try-style poll with a dummy waker.
        assert!(try_poll_once(&mut s).is_pending());
    }

    #[test]
    fn multi_producer_no_total_loss() {
        let _guard = test_lock();
        let mut s = fresh_stream();
        let handles: Vec<_> = (0..8)
            .map(|_| {
                thread::spawn(|| {
                    for _ in 0..1000 {
                        notify();
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        // After all producers finish, drain. We must see at least one
        // wakeup (proving signal arrived) and at most 8000 (proving
        // coalescing). Any value in [1, 8000] is correct.
        let mut count = 0;
        while try_poll_once(&mut s).is_ready() {
            count += 1;
            assert!(count <= 8000, "drain exceeded 8000 — coalescing failed");
        }
        assert!(count >= 1, "no wakeups arrived from any producer");
    }

    #[test]
    fn semantic_reason_is_not_lost_behind_a_full_visual_token() {
        let _guard = test_lock();
        let _reset = ResetTerminalFrameInterval;
        set_terminal_frame_interval(Duration::ZERO);
        let mut stream = fresh_stream();

        notify_terminal();
        notify();

        let reason = futures_lite_block_on(stream.next()).unwrap();
        assert!(reason.includes_visual());
        assert!(reason.includes_semantic());
        assert!(try_poll_once(&mut stream).is_pending());
    }

    #[test]
    fn routine_wake_gate_sends_first_and_one_trailing_frame() {
        let interval = Duration::from_millis(64);
        let started = Instant::now();
        let mut state = RoutineWakeState::default();

        assert_eq!(
            state.on_notify(started, interval, RedrawReason::VISUAL),
            RoutineWakeAction::SendNow(RedrawReason::VISUAL)
        );
        assert_eq!(
            state.on_notify(
                started + Duration::from_millis(10),
                interval,
                RedrawReason::VISUAL,
            ),
            RoutineWakeAction::Schedule
        );
        assert_eq!(
            state.on_notify(
                started + Duration::from_millis(20),
                interval,
                RedrawReason::SEMANTIC,
            ),
            RoutineWakeAction::Coalesce
        );
        assert_eq!(state.on_deadline(started + Duration::from_millis(63)), None);
        let reason = state.on_deadline(started + interval).unwrap();
        assert!(reason.includes_visual());
        assert!(reason.includes_semantic());
        assert!(state.deadline.is_none());
    }

    #[test]
    fn routine_wake_gate_sends_the_next_frame_immediately_after_idle() {
        let interval = Duration::from_millis(100);
        let started = Instant::now();
        let mut state = RoutineWakeState::default();

        assert_eq!(
            state.on_notify(started, interval, RedrawReason::VISUAL),
            RoutineWakeAction::SendNow(RedrawReason::VISUAL)
        );
        assert_eq!(
            state.on_notify(
                started + Duration::from_millis(10),
                interval,
                RedrawReason::VISUAL,
            ),
            RoutineWakeAction::Schedule
        );
        assert_eq!(
            state.on_deadline(started + interval),
            Some(RedrawReason::VISUAL)
        );
        assert_eq!(
            state.on_notify(
                started + Duration::from_millis(250),
                interval,
                RedrawReason::VISUAL,
            ),
            RoutineWakeAction::SendNow(RedrawReason::VISUAL)
        );
    }

    #[test]
    fn routine_wake_gate_resets_when_coalescing_is_disabled() {
        let interval = Duration::from_millis(64);
        let started = Instant::now();
        let mut state = RoutineWakeState::default();

        assert_eq!(
            state.on_notify(started, interval, RedrawReason::VISUAL),
            RoutineWakeAction::SendNow(RedrawReason::VISUAL)
        );
        assert_eq!(
            state.on_notify(
                started + Duration::from_millis(1),
                interval,
                RedrawReason::VISUAL,
            ),
            RoutineWakeAction::Schedule
        );
        assert_eq!(state.cancel(), Some(RedrawReason::VISUAL));
        assert_eq!(
            state.on_notify(
                started + Duration::from_millis(2),
                interval,
                RedrawReason::VISUAL,
            ),
            RoutineWakeAction::SendNow(RedrawReason::VISUAL)
        );
    }

    #[test]
    fn routine_wake_gate_reconfigures_an_existing_trailing_deadline() {
        let started = Instant::now();
        let mut state = RoutineWakeState::default();
        assert_eq!(
            state.on_notify(started, Duration::from_millis(100), RedrawReason::VISUAL,),
            RoutineWakeAction::SendNow(RedrawReason::VISUAL)
        );
        assert_eq!(
            state.on_notify(
                started + Duration::from_millis(1),
                Duration::from_millis(100),
                RedrawReason::VISUAL,
            ),
            RoutineWakeAction::Schedule
        );

        assert_eq!(
            state.reconfigure(
                started + Duration::from_millis(10),
                Duration::from_millis(64),
            ),
            None
        );
        assert_eq!(state.deadline, Some(started + Duration::from_millis(64)));

        assert_eq!(
            state.reconfigure(
                started + Duration::from_millis(10),
                Duration::from_millis(100),
            ),
            None
        );
        assert_eq!(state.deadline, Some(started + Duration::from_millis(100)));

        assert_eq!(
            state.reconfigure(
                started + Duration::from_millis(70),
                Duration::from_millis(64),
            ),
            Some(RedrawReason::VISUAL)
        );
        assert!(state.deadline.is_none());
        assert_eq!(state.last_sent, Some(started + Duration::from_millis(70)));
    }

    #[test]
    fn routine_wake_worker_delivers_the_trailing_frame() {
        let _guard = test_lock();
        let _reset = ResetTerminalFrameInterval;
        set_terminal_frame_interval(Duration::from_millis(100));
        let mut stream = fresh_stream();

        notify_terminal();
        assert_eq!(
            futures_lite_block_on(stream.next()),
            Some(RedrawReason::VISUAL)
        );
        notify_terminal();
        assert!(try_poll_once(&mut stream).is_pending());
        assert!(
            poll_until_ready(&mut stream, Duration::from_secs(2)),
            "the sleeping worker did not deliver the trailing frame"
        );
    }

    #[test]
    fn terminal_semantic_wake_worker_retains_the_semantic_reason() {
        let _guard = test_lock();
        let _reset = ResetTerminalFrameInterval;
        set_terminal_frame_interval(Duration::from_millis(100));
        let mut stream = fresh_stream();

        notify_terminal();
        assert_eq!(
            futures_lite_block_on(stream.next()),
            Some(RedrawReason::VISUAL)
        );
        notify_terminal_semantic();
        assert!(try_poll_once(&mut stream).is_pending());
        assert_eq!(
            futures_lite_block_on(stream.next()),
            Some(RedrawReason::SEMANTIC),
            "the trailing wake must still run Agent Dock status recomputation"
        );
    }

    #[test]
    fn disabling_the_routine_wake_gate_flushes_a_pending_frame() {
        let _guard = test_lock();
        let _reset = ResetTerminalFrameInterval;
        set_terminal_frame_interval(Duration::from_secs(10));
        let mut stream = fresh_stream();

        notify_terminal();
        assert_eq!(
            futures_lite_block_on(stream.next()),
            Some(RedrawReason::VISUAL)
        );
        notify_terminal();
        assert!(try_poll_once(&mut stream).is_pending());

        set_terminal_frame_interval(Duration::ZERO);
        assert!(
            poll_until_ready(&mut stream, Duration::from_millis(250)),
            "disabling coalescing did not flush the pending frame"
        );
    }

    // --- minimal block_on/poll helpers (no extra deps) -------------------
    fn futures_lite_block_on<F: std::future::Future>(fut: F) -> F::Output {
        use std::task::{Context, Poll, Waker};
        let waker = Waker::noop().clone();
        let mut cx = Context::from_waker(&waker);
        let mut fut = Box::pin(fut);
        loop {
            if let Poll::Ready(v) = fut.as_mut().poll(&mut cx) {
                return v;
            }
            std::thread::yield_now();
        }
    }

    fn try_poll_once<S: Stream<Item = RedrawReason> + Unpin>(
        s: &mut S,
    ) -> std::task::Poll<Option<RedrawReason>> {
        use std::task::{Context, Waker};
        let waker = Waker::noop().clone();
        let mut cx = Context::from_waker(&waker);
        std::pin::Pin::new(s).poll_next(&mut cx)
    }

    fn poll_until_ready<S: Stream<Item = RedrawReason> + Unpin>(
        stream: &mut S,
        timeout: Duration,
    ) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if try_poll_once(stream).is_ready() {
                return true;
            }
            thread::sleep(Duration::from_millis(1));
        }
        false
    }
}
