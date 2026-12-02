//! Event-driven native terminal frame production for one iced window.
//!
//! The platform surface never becomes exclusive until one exact submitted
//! frame is acknowledged as presented. Conversely, an already-visible native
//! surface is not hidden during fallback until the matching portable primitive
//! was encoded in a successfully presented iced window frame.

use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex, OnceLock, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use iced::window;
use muxdock_core::MutexExt;
use muxdock_platform::terminal_surface::{
    PhysicalPaneRect, TerminalSurfaceFrameState, TerminalSurfaceHideState, TerminalSurfaceProbe,
    TerminalSurfaceProbeLease, TerminalSurfaceProbeStatus,
};

use crate::terminal_shader::{TerminalFrameGeometry, TerminalFrameRequestKey, TerminalFrameSource};

const NATIVE_FRAME_ACK_TIMEOUT: Duration = Duration::from_millis(750);
const NATIVE_HIDE_ACK_TIMEOUT: Duration = Duration::from_secs(1);
// Ceil one second / 30 so routine production never exceeds 30 FPS.
const NATIVE_ROUTINE_FRAME_INTERVAL: Duration = Duration::from_micros(33_334);

fn native_debug_enabled() -> bool {
    std::env::var_os("MUXDOCK_DEBUG").is_some()
}

/// Current ownership phase of a per-window native terminal producer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NativeTerminalFramePhase {
    /// The ordinary iced/wgpu terminal primitive owns the visible grid.
    #[default]
    Portable,
    /// Portable remains visible while the first complete native frame is built.
    Warming,
    /// An exact native frame was presented; routine visual output bypasses iced.
    Exclusive,
    /// Portable is being presented before the native visual is hidden.
    FallingBack,
    /// The window/probe owner has stopped this producer.
    Stopped,
}

/// Exact lifecycle notification emitted by the vendored iced_winit compositor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeWindowFrameEvent {
    /// Rendering for `serial` is about to build/encode widget primitives.
    Begin { serial: u64 },
    /// The compositor successfully presented the same `serial`.
    Presented { serial: u64 },
}

/// Generation stamped into one portable primitive during fallback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PortableFallbackToken {
    pub generation: u64,
}

#[derive(Clone)]
struct PumpConfig {
    source: TerminalFrameSource,
    geometry: TerminalFrameGeometry,
    key: TerminalFrameRequestKey,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FallbackEncodingSource {
    WholeWindow,
    TerminalPrimitive,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FrameRequestPriority {
    Routine,
    Urgent,
}

impl PumpConfig {
    fn owner(&self) -> u64 {
        self.source.widget_id()
    }

    fn native_rect(&self) -> Option<PhysicalPaneRect> {
        let bounds = self.geometry.surface_bounds?;
        let rect = PhysicalPaneRect::from_logical(
            bounds.x,
            bounds.y,
            bounds.width,
            bounds.height,
            self.geometry.physical_scale,
        )?;
        (rect.clipped_to(
            self.geometry.physical_viewport[0],
            self.geometry.physical_viewport[1],
        ) == Some(rect))
        .then_some(rect)
    }
}

#[derive(Default)]
struct PumpState {
    phase: NativeTerminalFramePhase,
    shutdown: bool,
    config_generation: u64,
    request_sequence: u64,
    handled_sequence: u64,
    urgent_through_sequence: u64,
    desired: Option<PumpConfig>,
    active_owner: Option<u64>,
    lease: Option<TerminalSurfaceProbeLease>,
    native_may_be_visible: bool,
    fallback_generation: u64,
    current_window_frame: Option<u64>,
    encoded_fallback: Option<(u64, u64, FallbackEncodingSource)>,
    window_fallback_generation: Option<u64>,
    hide_requested: Option<u64>,
}

impl PumpState {
    fn advance_config(&mut self) -> bool {
        let Some(next) = self.config_generation.checked_add(1) else {
            self.shutdown = true;
            self.phase = NativeTerminalFramePhase::Stopped;
            return false;
        };
        self.config_generation = next;
        true
    }

    fn request_frame(&mut self, priority: FrameRequestPriority) -> bool {
        let Some(next) = self.request_sequence.checked_add(1) else {
            self.shutdown = true;
            self.phase = NativeTerminalFramePhase::Stopped;
            return false;
        };
        self.request_sequence = next;
        if priority == FrameRequestPriority::Urgent {
            self.urgent_through_sequence = next;
        }
        true
    }

    fn pending_frame_priority(&self) -> Option<FrameRequestPriority> {
        if self.request_sequence == self.handled_sequence {
            None
        } else if self.handled_sequence < self.urgent_through_sequence {
            Some(FrameRequestPriority::Urgent)
        } else {
            Some(FrameRequestPriority::Routine)
        }
    }

    fn has_pending_frame(&self) -> bool {
        matches!(
            self.phase,
            NativeTerminalFramePhase::Warming | NativeTerminalFramePhase::Exclusive
        ) && self.desired.is_some()
            && self.pending_frame_priority().is_some()
    }

    fn begin_fallback(&mut self) -> bool {
        if self.phase == NativeTerminalFramePhase::FallingBack {
            return true;
        }
        let Some(next) = self.fallback_generation.checked_add(1) else {
            self.shutdown = true;
            self.phase = NativeTerminalFramePhase::Stopped;
            return false;
        };
        self.fallback_generation = next;
        self.phase = NativeTerminalFramePhase::FallingBack;
        self.encoded_fallback = None;
        self.window_fallback_generation = None;
        if !self.native_may_be_visible && self.active_owner.is_none() {
            self.hide_requested = Some(next);
        }
        true
    }

    fn terminal_primitive_takes_fallback(&mut self) {
        self.window_fallback_generation = None;
        if self
            .encoded_fallback
            .is_some_and(|(_, _, source)| source == FallbackEncodingSource::WholeWindow)
        {
            self.encoded_fallback = None;
        }
    }

    fn on_window_frame(&mut self, event: NativeWindowFrameEvent) -> bool {
        match event {
            NativeWindowFrameEvent::Begin { serial } => {
                self.current_window_frame = Some(serial);
                if self
                    .encoded_fallback
                    .is_some_and(|(_, encoded_serial, _)| encoded_serial != serial)
                {
                    self.encoded_fallback = None;
                }
                if self.phase == NativeTerminalFramePhase::FallingBack
                    && self.window_fallback_generation == Some(self.fallback_generation)
                {
                    self.encoded_fallback = Some((
                        self.fallback_generation,
                        serial,
                        FallbackEncodingSource::WholeWindow,
                    ));
                }
                false
            }
            NativeWindowFrameEvent::Presented { serial } => {
                let request_hide = self.phase == NativeTerminalFramePhase::FallingBack
                    && self
                        .encoded_fallback
                        .is_some_and(|(generation, encoded_serial, _)| {
                            generation == self.fallback_generation && encoded_serial == serial
                        });
                if request_hide {
                    self.hide_requested = Some(self.fallback_generation);
                }
                if self.current_window_frame == Some(serial) {
                    self.current_window_frame = None;
                }
                request_hide
            }
        }
    }

    fn mark_portable_encoded(&mut self, token: PortableFallbackToken) {
        if self.phase != NativeTerminalFramePhase::FallingBack
            || self.fallback_generation != token.generation
        {
            return;
        }
        let Some(serial) = self.current_window_frame else {
            return;
        };
        self.encoded_fallback = Some((
            token.generation,
            serial,
            FallbackEncodingSource::TerminalPrimitive,
        ));
    }
}

struct PumpShared {
    window_id: window::Id,
    probe: TerminalSurfaceProbe,
    wake_iced: fn(),
    wake_iced_semantic: fn(),
    state: Mutex<PumpState>,
    changed: Condvar,
}

impl PumpShared {
    fn stop(&self) {
        {
            let mut state = self.state.lock_or_recover();
            state.shutdown = true;
            state.phase = NativeTerminalFramePhase::Stopped;
            state.desired = None;
            state.lease = None;
        }
        self.changed.notify_all();
    }

    fn on_window_frame(&self, event: NativeWindowFrameEvent) {
        let (request_hide, fallback_generation) = {
            let mut state = self.state.lock_or_recover();
            if state.shutdown {
                return;
            }
            let request_hide = state.on_window_frame(event);
            (request_hide, state.fallback_generation)
        };
        if request_hide {
            if native_debug_enabled()
                && let NativeWindowFrameEvent::Presented { serial } = event
            {
                eprintln!(
                    "[muxdock-ui] portable fallback generation={fallback_generation} exact Present serial={serial} acknowledged; requesting native hide"
                );
            }
            self.changed.notify_all();
        }
    }

    fn mark_portable_encoded(&self, token: PortableFallbackToken) {
        let mut state = self.state.lock_or_recover();
        state.mark_portable_encoded(token);
    }
}

struct PumpOwner {
    shared: Arc<PumpShared>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl PumpOwner {
    fn stop(&self) {
        self.shared.stop();
    }
}

impl Drop for PumpOwner {
    fn drop(&mut self) {
        self.shared.stop();
        unregister_pump(self.shared.window_id, &self.shared);
        let worker = self
            .worker
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(worker) = worker
            && worker.thread().id() != thread::current().id()
        {
            let _joined = worker.join();
        }
    }
}

/// Cloneable application/widget handle for one per-window native producer.
#[derive(Clone)]
pub struct NativeTerminalFramePump {
    owner: Arc<PumpOwner>,
}

impl NativeTerminalFramePump {
    /// Start one producer bound to `window_id` and its native surface probe.
    #[must_use]
    pub fn new(
        window_id: window::Id,
        probe: TerminalSurfaceProbe,
        wake_iced: fn(),
        wake_iced_semantic: fn(),
    ) -> Self {
        let shared = Arc::new(PumpShared {
            window_id,
            probe,
            wake_iced,
            wake_iced_semantic,
            state: Mutex::new(PumpState::default()),
            changed: Condvar::new(),
        });
        let worker_shared = Arc::clone(&shared);
        let worker = thread::Builder::new()
            .name("muxdock-native-terminal-frame".to_owned())
            .spawn(move || worker_main(&worker_shared))
            .ok();
        let owner = Arc::new(PumpOwner {
            shared,
            worker: Mutex::new(worker),
        });
        register_pump(window_id, &owner);
        Self { owner }
    }

    /// Stop accepting work. Stale weak PTY callbacks immediately fail open.
    pub fn stop(&self) {
        self.owner.stop();
    }

    /// Install a latest-state frame source for the focused native owner.
    pub(crate) fn configure(
        &self,
        source: TerminalFrameSource,
        geometry: TerminalFrameGeometry,
    ) -> NativeTerminalFramePhase {
        if geometry.surface_bounds.is_none() {
            // The newly drawn/clipped widget may not yet be the native owner.
            // Revoke whichever owner is actually current; deactivating by the
            // new widget id would leave the previous child surface on top and
            // could incorrectly return Exclusive for this portable frame.
            self.deactivate_current();
            return self.phase();
        }

        let key = source.capture_request_key(geometry);
        let config = PumpConfig {
            source,
            geometry,
            key,
        };
        let owner = config.owner();
        let mut notify_worker = false;
        let phase = {
            let mut state = self.owner.shared.state.lock_or_recover();
            if state.shutdown {
                return NativeTerminalFramePhase::Stopped;
            }

            let prior_owner = state
                .desired
                .as_ref()
                .map(PumpConfig::owner)
                .or(state.active_owner);
            if state.phase == NativeTerminalFramePhase::FallingBack {
                // A normal iced `view` continues to configure the focused
                // terminal while fallback is waiting for the exact portable
                // Present -> native Hidden barrier. Keep the newest desired
                // source for the post-hide warmup, but never let that routine
                // configure call cancel FallingBack. Otherwise the native
                // child can remain above the portable frame indefinitely and
                // reproduce the all-black terminal failure this barrier is
                // specifically meant to prevent.
                state.desired = Some(config);
                // A real terminal primitive has taken over this frame. Cancel
                // any older empty-pane/full-window broad marker so only this
                // primitive's successfully prepared fallback token can permit
                // the hide.
                state.terminal_primitive_takes_fallback();
            } else if prior_owner.is_some_and(|prior| prior != owner) && state.native_may_be_visible
            {
                state.desired = Some(config);
                // Invalidate any in-flight build for the previous owner before
                // entering the portable-present barrier. A late exact Present
                // from that owner is still treated as possibly visible below,
                // but it must never revive Exclusive ownership.
                if state.advance_config() {
                    notify_worker |= state.begin_fallback();
                }
            } else {
                let key_changed = state
                    .desired
                    .as_ref()
                    .is_none_or(|desired| desired.key != config.key);
                state.desired = Some(config);
                if prior_owner != Some(owner) || key_changed {
                    if state.advance_config() {
                        notify_worker |= state.request_frame(FrameRequestPriority::Urgent);
                        if state.phase != NativeTerminalFramePhase::Exclusive {
                            state.phase = NativeTerminalFramePhase::Warming;
                        }
                    }
                } else if state.phase == NativeTerminalFramePhase::Portable
                    && state.advance_config()
                {
                    notify_worker |= state.request_frame(FrameRequestPriority::Urgent);
                    state.phase = NativeTerminalFramePhase::Warming;
                }
            }
            state.phase
        };
        if notify_worker {
            self.owner.shared.changed.notify_all();
        }
        phase
    }

    /// Begin safe fallback for `owner`; no native hide occurs before a
    /// matching successfully-presented portable frame when native may be shown.
    pub(crate) fn deactivate(&self, owner: u64) {
        let notify = {
            let mut state = self.owner.shared.state.lock_or_recover();
            if state.shutdown {
                return;
            }
            let owns_desired = state
                .desired
                .as_ref()
                .is_some_and(|config| config.owner() == owner);
            let owns_active = state.active_owner == Some(owner);
            if !owns_desired && !owns_active {
                return;
            }
            state.desired = None;
            state.begin_fallback()
        };
        if notify {
            self.owner.shared.changed.notify_all();
        }
    }

    /// Begin fallback for whichever render identity currently owns the surface.
    pub fn deactivate_current(&self) {
        let owner = {
            let state = self.owner.shared.state.lock_or_recover();
            state
                .desired
                .as_ref()
                .map(PumpConfig::owner)
                .or(state.active_owner)
        };
        if let Some(owner) = owner {
            self.deactivate(owner);
        }
    }

    /// Begin fallback when the replacement frame has no terminal primitive.
    ///
    /// Empty panes and full-window overlays cannot stamp a portable fallback
    /// token. In those explicit call sites, one matching successfully
    /// presented iced window frame is the portable ownership barrier instead.
    pub fn deactivate_current_on_next_window_frame(&self) {
        let notify = {
            let mut state = self.owner.shared.state.lock_or_recover();
            if state.shutdown {
                return;
            }
            let had_desired = state.desired.is_some();
            state.desired = None;
            if !had_desired && state.active_owner.is_none() && !state.native_may_be_visible {
                return;
            }
            let notify = state.begin_fallback();
            if state.phase == NativeTerminalFramePhase::FallingBack {
                let generation = state.fallback_generation;
                state.window_fallback_generation = Some(generation);
                if let Some(serial) = state.current_window_frame {
                    state.encoded_fallback =
                        Some((generation, serial, FallbackEncodingSource::WholeWindow));
                }
            }
            notify
        };
        if notify {
            self.owner.shared.changed.notify_all();
        }
    }

    /// Wait until the native child is known hidden, for an overlay gate.
    #[must_use]
    pub fn wait_until_hidden(&self, timeout: Duration) -> TerminalSurfaceHideState {
        let state = self.owner.shared.state.lock_or_recover();
        let fallback_generation = state.fallback_generation;
        let (state, _) = self
            .owner
            .shared
            .changed
            .wait_timeout_while(state, timeout, |state| {
                !state.shutdown
                    && state.phase == NativeTerminalFramePhase::FallingBack
                    && state.fallback_generation == fallback_generation
            })
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.shutdown {
            TerminalSurfaceHideState::WorkerExited
        } else if state.phase == NativeTerminalFramePhase::FallingBack
            && state.fallback_generation == fallback_generation
        {
            TerminalSurfaceHideState::Pending
        } else {
            TerminalSurfaceHideState::Hidden
        }
    }

    /// Current phase. Stopped producers are treated as portable by callers.
    #[must_use]
    pub fn phase(&self) -> NativeTerminalFramePhase {
        self.owner.shared.state.lock_or_recover().phase
    }

    /// Return the exact fallback generation to stamp into a portable primitive.
    pub(crate) fn portable_fallback_token(&self) -> Option<PortableFallbackToken> {
        let state = self.owner.shared.state.lock_or_recover();
        (state.phase == NativeTerminalFramePhase::FallingBack).then_some(PortableFallbackToken {
            generation: state.fallback_generation,
        })
    }

    pub(crate) fn mark_portable_encoded(&self, token: PortableFallbackToken) {
        self.owner.shared.mark_portable_encoded(token);
    }

    /// Build a weak PTY callback for one render identity.
    ///
    /// `true` is returned only in acknowledged Exclusive state. Every stale,
    /// warming, falling-back, stopped, or missing route returns `false`, which
    /// keeps the ordinary iced repaint as the fail-open path.
    #[must_use]
    pub fn visual_notifier(&self, owner: u64) -> Arc<dyn Fn() -> bool + Send + Sync> {
        let weak = Arc::downgrade(&self.owner);
        Arc::new(move || {
            let Some(pump) = weak.upgrade() else {
                return false;
            };
            let notify = {
                let mut state = pump.shared.state.lock_or_recover();
                if state.shutdown
                    || state
                        .desired
                        .as_ref()
                        .is_none_or(|config| config.owner() != owner)
                    || !matches!(
                        state.phase,
                        NativeTerminalFramePhase::Warming | NativeTerminalFramePhase::Exclusive
                    )
                {
                    return false;
                }
                state.request_frame(FrameRequestPriority::Routine)
            };
            if notify {
                pump.shared.changed.notify_all();
            }
            pump.shared.state.lock_or_recover().phase == NativeTerminalFramePhase::Exclusive
        })
    }
}

enum WorkerWork {
    Frame {
        generation: u64,
        request_sequence: u64,
        config: Box<PumpConfig>,
        lease: Option<TerminalSurfaceProbeLease>,
    },
    Hide {
        fallback_generation: u64,
    },
}

fn frame_dispatch_delay(
    last_frame_started: Option<Instant>,
    priority: FrameRequestPriority,
    now: Instant,
) -> Duration {
    if priority == FrameRequestPriority::Urgent {
        return Duration::ZERO;
    }
    let Some(last_frame_started) = last_frame_started else {
        return Duration::ZERO;
    };
    NATIVE_ROUTINE_FRAME_INTERVAL.saturating_sub(now.saturating_duration_since(last_frame_started))
}

fn worker_main(shared: &Arc<PumpShared>) {
    let mut last_frame_started = None;
    loop {
        let work = {
            let mut state = shared.state.lock_or_recover();
            loop {
                state = shared
                    .changed
                    .wait_while(state, |state| {
                        !state.shutdown
                            && state.hide_requested.is_none()
                            && !state.has_pending_frame()
                    })
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if state.shutdown {
                    return;
                }
                if let Some(fallback_generation) = state.hide_requested.take() {
                    break WorkerWork::Hide {
                        fallback_generation,
                    };
                }
                let Some(priority) = state.pending_frame_priority() else {
                    continue;
                };
                let delay = frame_dispatch_delay(last_frame_started, priority, Instant::now());
                if !delay.is_zero() {
                    let (next_state, _) = shared
                        .changed
                        .wait_timeout(state, delay)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    state = next_state;
                    continue;
                }
                let Some(config) = state.desired.clone() else {
                    continue;
                };
                break WorkerWork::Frame {
                    generation: state.config_generation,
                    request_sequence: state.request_sequence,
                    config: Box::new(config),
                    lease: state.lease.clone(),
                };
            }
        };

        match work {
            WorkerWork::Frame {
                generation,
                request_sequence,
                config,
                lease,
            } => {
                last_frame_started = Some(Instant::now());
                run_frame_work(shared, generation, request_sequence, &config, lease);
            }
            WorkerWork::Hide {
                fallback_generation,
            } => run_hide_work(shared, fallback_generation),
        }
    }
}

fn run_frame_work(
    shared: &Arc<PumpShared>,
    generation: u64,
    request_sequence: u64,
    config: &PumpConfig,
    lease: Option<TerminalSurfaceProbeLease>,
) {
    let owner = config.owner();
    let lease = lease.or_else(|| shared.probe.render_lease(owner));
    let Some(lease) = lease else {
        if matches!(
            shared.probe.status(),
            TerminalSurfaceProbeStatus::Failed(_) | TerminalSurfaceProbeStatus::Stopped
        ) {
            stop_after_worker_exit(shared);
        } else {
            fail_frame_work(shared, generation, false);
        }
        return;
    };

    {
        let mut state = shared.state.lock_or_recover();
        if state.shutdown
            || state.config_generation != generation
            || !matches!(
                state.phase,
                NativeTerminalFramePhase::Warming | NativeTerminalFramePhase::Exclusive
            )
            || state
                .desired
                .as_ref()
                .is_none_or(|desired| desired.owner() != owner)
        {
            return;
        }
        state.active_owner = Some(owner);
        state.lease = Some(lease.clone());
    }

    let Some(rect) = config.native_rect() else {
        fail_frame_work(shared, generation, false);
        return;
    };
    let (built_key, ticket) = config
        .source
        .build_with_atlas(config.geometry, |built, atlas| {
            let ticket = lease.submit_terminal_frame(
                rect,
                &built.instances,
                built.uniforms,
                built.background,
                atlas,
            );
            (built.request_key.clone(), ticket)
        });
    let Some(ticket) = ticket else {
        fail_frame_work(shared, generation, false);
        return;
    };

    let outcome = lease.wait_for_terminal_frame(ticket, NATIVE_FRAME_ACK_TIMEOUT);
    match outcome {
        TerminalSurfaceFrameState::Presented => {
            let mut wake = false;
            let mut notify = false;
            {
                let mut state = shared.state.lock_or_recover();
                if state.shutdown {
                    return;
                }
                state.native_may_be_visible = true;
                let owner_is_current = state
                    .desired
                    .as_ref()
                    .is_some_and(|desired| desired.owner() == owner);
                let phase_accepts_native = matches!(
                    state.phase,
                    NativeTerminalFramePhase::Warming | NativeTerminalFramePhase::Exclusive
                );
                if owner_is_current && phase_accepts_native {
                    if state.config_generation == generation {
                        state.handled_sequence = request_sequence;
                        if let Some(desired) = state.desired.as_mut() {
                            desired.key = built_key;
                        }
                    }
                    // An exact complete frame for the still-current owner is a
                    // safe first frame even if a newer request was coalesced
                    // while it was in flight. The worker will immediately
                    // build the newest sequence next.
                    wake = state.phase != NativeTerminalFramePhase::Exclusive;
                    state.phase = NativeTerminalFramePhase::Exclusive;
                } else {
                    // Owner/phase changed after submission. The frame really
                    // presented, so preserve the visibility risk and keep (or
                    // enter) the portable-present -> Hidden barrier.
                    notify = state.begin_fallback();
                }
            }
            if notify {
                shared.changed.notify_all();
            }
            if wake {
                if native_debug_enabled() {
                    eprintln!(
                        "[muxdock-ui] native terminal frame owner={owner} generation={generation} exact Present acknowledged; entering Exclusive"
                    );
                }
                (shared.wake_iced)();
            }
        }
        TerminalSurfaceFrameState::Pending => fail_frame_work(shared, generation, true),
        TerminalSurfaceFrameState::Superseded => fail_frame_work(shared, generation, false),
        TerminalSurfaceFrameState::WorkerExited => stop_after_worker_exit(shared),
    }
}

fn stop_after_worker_exit(shared: &Arc<PumpShared>) {
    {
        let mut state = shared.state.lock_or_recover();
        state.shutdown = true;
        state.phase = NativeTerminalFramePhase::Stopped;
        state.desired = None;
        state.lease = None;
        state.active_owner = None;
        state.encoded_fallback = None;
        state.window_fallback_generation = None;
        state.hide_requested = None;
        // Do not claim the native visual is hidden. The application semantic
        // wake below transfers ownership to the probe teardown lifecycle.
    }
    shared.changed.notify_all();
    if native_debug_enabled() {
        eprintln!(
            "[muxdock-ui] native terminal frame worker exited; stopping producer and requesting probe teardown"
        );
    }
    (shared.wake_iced_semantic)();
}

fn fail_frame_work(shared: &Arc<PumpShared>, generation: u64, submitted_may_present: bool) {
    let mut notify = false;
    let mut wake = false;
    {
        let mut state = shared.state.lock_or_recover();
        if submitted_may_present {
            // Record visibility before freshness checks. A timed-out submitted
            // frame can be presented after its config was superseded.
            state.native_may_be_visible = true;
        }
        if state.shutdown {
            return;
        }
        if state.config_generation == generation {
            state.lease = None;
            state.active_owner = None;
            if state.native_may_be_visible {
                notify = state.begin_fallback();
                wake = true;
            } else {
                // The current iced frame is already building the portable
                // primitive. Do not self-wake into a permanent
                // Portable->Warming failure loop; retry only on later real
                // application activity.
                state.phase = NativeTerminalFramePhase::Portable;
                state.handled_sequence = state.request_sequence;
            }
        } else if state.native_may_be_visible {
            notify = state.begin_fallback();
            wake = true;
        }
        drop(state);
    }
    if notify {
        shared.changed.notify_all();
    }
    if wake {
        (shared.wake_iced)();
    }
}

fn run_hide_work(shared: &Arc<PumpShared>, fallback_generation: u64) {
    let ticket = shared.probe.request_hide();
    let outcome = shared.probe.wait_for_hide(ticket, NATIVE_HIDE_ACK_TIMEOUT);
    if outcome == TerminalSurfaceHideState::WorkerExited {
        stop_after_worker_exit(shared);
        return;
    }
    let (wake, hidden_phase) = {
        let mut state = shared.state.lock_or_recover();
        if state.shutdown
            || state.phase != NativeTerminalFramePhase::FallingBack
            || state.fallback_generation != fallback_generation
        {
            return;
        }
        let resolved = match outcome {
            TerminalSurfaceHideState::Hidden => {
                state.native_may_be_visible = false;
                state.lease = None;
                state.active_owner = None;
                state.encoded_fallback = None;
                state.window_fallback_generation = None;
                if state.desired.is_some() {
                    if state.advance_config() {
                        let _requested = state.request_frame(FrameRequestPriority::Urgent);
                        state.phase = NativeTerminalFramePhase::Warming;
                    }
                } else {
                    state.phase = NativeTerminalFramePhase::Portable;
                }
                (true, Some(state.phase))
            }
            TerminalSurfaceHideState::Pending | TerminalSurfaceHideState::Superseded => {
                state.hide_requested = Some(fallback_generation);
                (false, None)
            }
            TerminalSurfaceHideState::WorkerExited => unreachable!("handled before locking state"),
        };
        drop(state);
        resolved
    };
    // Wake both the producer and any bounded overlay waiter after every
    // resolution, including Hidden with no next desired terminal.
    shared.changed.notify_all();
    if native_debug_enabled()
        && let Some(phase) = hidden_phase
    {
        eprintln!(
            "[muxdock-ui] native fallback generation={fallback_generation} exact Hidden acknowledged; entering {phase:?}"
        );
    }
    if wake {
        (shared.wake_iced)();
    }
}

type PumpRegistry = HashMap<window::Id, Weak<PumpOwner>>;
static PUMP_REGISTRY: OnceLock<Mutex<PumpRegistry>> = OnceLock::new();

fn pump_registry() -> &'static Mutex<PumpRegistry> {
    PUMP_REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

fn register_pump(window_id: window::Id, owner: &Arc<PumpOwner>) {
    pump_registry()
        .lock_or_recover()
        .insert(window_id, Arc::downgrade(owner));
}

fn unregister_pump(window_id: window::Id, shared: &Arc<PumpShared>) {
    let mut registry = pump_registry().lock_or_recover();
    let remove = registry
        .get(&window_id)
        .and_then(Weak::upgrade)
        .is_none_or(|owner| Arc::ptr_eq(&owner.shared, shared));
    if remove {
        registry.remove(&window_id);
    }
}

/// Forward one exact iced compositor lifecycle event to the window's pump.
pub fn native_terminal_window_frame_event(window_id: window::Id, event: NativeWindowFrameEvent) {
    let owner = pump_registry()
        .lock_or_recover()
        .get(&window_id)
        .and_then(Weak::upgrade);
    if let Some(owner) = owner {
        owner.shared.on_window_frame(event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn falling_back(generation: u64) -> PumpState {
        PumpState {
            phase: NativeTerminalFramePhase::FallingBack,
            fallback_generation: generation,
            ..PumpState::default()
        }
    }

    #[test]
    fn first_warming_frame_bypasses_routine_cadence() {
        let last_frame_started = Instant::now();
        let mut state = PumpState {
            phase: NativeTerminalFramePhase::Warming,
            ..PumpState::default()
        };

        assert!(state.request_frame(FrameRequestPriority::Urgent));
        assert_eq!(
            state.pending_frame_priority(),
            Some(FrameRequestPriority::Urgent)
        );
        assert_eq!(
            frame_dispatch_delay(
                Some(last_frame_started),
                FrameRequestPriority::Urgent,
                last_frame_started + Duration::from_millis(1)
            ),
            Duration::ZERO
        );
    }

    #[test]
    fn routine_requests_coalesce_until_the_tail_deadline() {
        let last_frame_started = Instant::now();
        let mut state = PumpState {
            phase: NativeTerminalFramePhase::Exclusive,
            ..PumpState::default()
        };

        assert!(state.request_frame(FrameRequestPriority::Routine));
        assert!(state.request_frame(FrameRequestPriority::Routine));
        assert!(state.request_frame(FrameRequestPriority::Routine));
        assert_eq!(state.request_sequence, 3);
        assert_eq!(
            state.pending_frame_priority(),
            Some(FrameRequestPriority::Routine)
        );
        assert_eq!(
            frame_dispatch_delay(
                Some(last_frame_started),
                FrameRequestPriority::Routine,
                last_frame_started + Duration::from_millis(10)
            ),
            NATIVE_ROUTINE_FRAME_INTERVAL.saturating_sub(Duration::from_millis(10))
        );
        assert_eq!(
            frame_dispatch_delay(
                Some(last_frame_started),
                FrameRequestPriority::Routine,
                last_frame_started + NATIVE_ROUTINE_FRAME_INTERVAL
            ),
            Duration::ZERO
        );
    }

    #[test]
    fn urgent_request_survives_later_routine_coalescing() {
        let last_frame_started = Instant::now();
        let mut state = PumpState {
            phase: NativeTerminalFramePhase::Exclusive,
            ..PumpState::default()
        };

        assert!(state.request_frame(FrameRequestPriority::Routine));
        assert!(state.request_frame(FrameRequestPriority::Urgent));
        assert!(state.request_frame(FrameRequestPriority::Routine));
        assert_eq!(state.request_sequence, 3);
        assert_eq!(state.urgent_through_sequence, 2);
        assert_eq!(
            state.pending_frame_priority(),
            Some(FrameRequestPriority::Urgent)
        );
        assert_eq!(
            frame_dispatch_delay(
                Some(last_frame_started),
                FrameRequestPriority::Urgent,
                last_frame_started + Duration::from_millis(1)
            ),
            Duration::ZERO
        );
    }

    #[test]
    fn routine_arriving_during_first_frame_remains_a_tail_request() {
        let last_frame_started = Instant::now();
        let mut state = PumpState {
            phase: NativeTerminalFramePhase::Warming,
            ..PumpState::default()
        };

        assert!(state.request_frame(FrameRequestPriority::Urgent));
        let first_request = state.request_sequence;
        assert!(state.request_frame(FrameRequestPriority::Routine));
        state.handled_sequence = first_request;

        assert_eq!(
            state.pending_frame_priority(),
            Some(FrameRequestPriority::Routine)
        );
        assert_eq!(
            frame_dispatch_delay(
                Some(last_frame_started),
                FrameRequestPriority::Routine,
                last_frame_started + NATIVE_ROUTINE_FRAME_INTERVAL
            ),
            Duration::ZERO
        );
    }

    #[test]
    fn whole_window_fallback_hides_only_after_its_exact_present() {
        let mut state = falling_back(7);
        state.window_fallback_generation = Some(7);

        assert!(!state.on_window_frame(NativeWindowFrameEvent::Begin { serial: 41 }));
        assert!(!state.on_window_frame(NativeWindowFrameEvent::Presented { serial: 40 }));
        assert_eq!(state.hide_requested, None);
        assert!(state.on_window_frame(NativeWindowFrameEvent::Presented { serial: 41 }));
        assert_eq!(state.hide_requested, Some(7));
    }

    #[test]
    fn terminal_primitive_cancels_an_older_whole_window_barrier() {
        let mut state = falling_back(9);
        state.window_fallback_generation = Some(9);
        assert!(!state.on_window_frame(NativeWindowFrameEvent::Begin { serial: 52 }));
        assert_eq!(
            state.encoded_fallback,
            Some((9, 52, FallbackEncodingSource::WholeWindow))
        );

        // Real ordering: iced_winit emits Begin before widget draw/configure.
        state.terminal_primitive_takes_fallback();
        assert!(!state.on_window_frame(NativeWindowFrameEvent::Presented { serial: 52 }));
        assert_eq!(state.encoded_fallback, None);
        assert_eq!(state.hide_requested, None);
    }

    #[test]
    fn portable_primitive_requires_matching_generation_and_present_serial() {
        let mut state = falling_back(11);
        assert!(!state.on_window_frame(NativeWindowFrameEvent::Begin { serial: 63 }));
        state.mark_portable_encoded(PortableFallbackToken { generation: 10 });
        assert_eq!(state.encoded_fallback, None);

        state.mark_portable_encoded(PortableFallbackToken { generation: 11 });
        assert_eq!(
            state.encoded_fallback,
            Some((11, 63, FallbackEncodingSource::TerminalPrimitive))
        );
        assert!(!state.on_window_frame(NativeWindowFrameEvent::Presented { serial: 62 }));
        assert!(state.on_window_frame(NativeWindowFrameEvent::Presented { serial: 63 }));
        assert_eq!(state.hide_requested, Some(11));
    }

    #[test]
    fn in_flight_native_frame_never_takes_the_optimistic_hide_path() {
        let mut state = PumpState {
            active_owner: Some(17),
            ..PumpState::default()
        };

        assert!(state.begin_fallback());
        assert_eq!(state.phase, NativeTerminalFramePhase::FallingBack);
        assert_eq!(state.hide_requested, None);
    }
}
