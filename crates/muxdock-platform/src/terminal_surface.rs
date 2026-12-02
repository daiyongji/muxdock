//! Opt-in Windows native terminal-surface coexistence and renderer probe.
//!
//! ADR-0094 starts with a deterministic coexistence surface. Its next,
//! separately selected slice consumes an owned copy of the existing renderer's
//! quads and glyph atlas on the same platform thread. iced/wgpu remains live
//! underneath until a later exact handoff phase.

use std::ffi::OsStr;
use std::io;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use muxdock_render::{AtlasRect, AtlasUpdates, GlyphAtlas, Quad, Uniforms};
use raw_window_handle::RawWindowHandle;

const PROBE_ENV: &str = "MUXDOCK_NATIVE_PANE_PROBE";
// The worker side of the native surface exists only in `windows_impl`.
#[cfg_attr(not(windows), allow(dead_code))]
const PROBE_CONTENT_ENV: &str = "MUXDOCK_NATIVE_PANE_PROBE_CONTENT";
const NATIVE_TERMINAL_ENV: &str = "MUXDOCK_NATIVE_TERMINAL";
#[cfg(any(windows, test))]
const PROBE_FAILPOINT_ENV: &str = "MUXDOCK_NATIVE_PANE_PROBE_FAILPOINT";

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum TerminalSurfaceContent {
    #[default]
    Diagnostic,
    Terminal,
}

impl TerminalSurfaceContent {
    #[cfg_attr(not(windows), allow(dead_code))]
    fn parse(value: Option<&OsStr>) -> Result<Self, String> {
        match value {
            None => Ok(Self::Diagnostic),
            Some(value) if value == OsStr::new("diagnostic") => Ok(Self::Diagnostic),
            Some(value) if value == OsStr::new("terminal") => Ok(Self::Terminal),
            Some(value) => Err(format!(
                "invalid {PROBE_CONTENT_ENV}={}; expected diagnostic or terminal",
                value.display()
            )),
        }
    }
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum NativeProbeFailpoint {
    Init,
    ResizeBuffers,
    Present,
    Commit,
    Wait,
    DeviceLost,
}

#[cfg(any(windows, test))]
impl NativeProbeFailpoint {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "init" => Some(Self::Init),
            "resize-buffers" => Some(Self::ResizeBuffers),
            "present" => Some(Self::Present),
            "commit" => Some(Self::Commit),
            "wait" => Some(Self::Wait),
            "device-lost" => Some(Self::DeviceLost),
            _ => None,
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Init => "init",
            Self::ResizeBuffers => "resize-buffers",
            Self::Present => "present",
            Self::Commit => "commit",
            Self::Wait => "wait",
            Self::DeviceLost => "device-lost",
        }
    }
}

#[cfg(any(windows, test))]
#[derive(Debug, Default, Eq, PartialEq)]
struct NativeProbeFailureInjection {
    target: Option<NativeProbeFailpoint>,
    remaining_matches: u32,
}

#[cfg(any(windows, test))]
impl NativeProbeFailureInjection {
    #[cfg_attr(not(windows), allow(dead_code))]
    fn from_environment() -> Result<Self, String> {
        let Some(value) = std::env::var_os(PROBE_FAILPOINT_ENV) else {
            return Ok(Self::default());
        };
        let value = value.into_string().map_err(|_| {
            format!("{PROBE_FAILPOINT_ENV} must contain valid Unicode diagnostic text")
        })?;
        Self::parse(&value)
    }

    fn parse(value: &str) -> Result<Self, String> {
        let value = value.trim();
        let (name, occurrence) = value
            .rsplit_once(':')
            .map_or((value, "1"), |(name, occurrence)| (name, occurrence));
        let target = NativeProbeFailpoint::parse(name).ok_or_else(|| {
            format!(
                "invalid {PROBE_FAILPOINT_ENV}={value:?}; expected init, resize-buffers, present, commit, wait, or device-lost, optionally followed by :N"
            )
        })?;
        let remaining_matches = occurrence.parse::<u32>().map_err(|_| {
            format!("invalid {PROBE_FAILPOINT_ENV} occurrence {occurrence:?}; expected 1..=10000")
        })?;
        if !(1..=10_000).contains(&remaining_matches) {
            return Err(format!(
                "invalid {PROBE_FAILPOINT_ENV} occurrence {remaining_matches}; expected 1..=10000"
            ));
        }
        Ok(Self {
            target: Some(target),
            remaining_matches,
        })
    }

    fn fail_now(&mut self, point: NativeProbeFailpoint) -> bool {
        if self.target != Some(point) {
            return false;
        }
        self.remaining_matches = self.remaining_matches.saturating_sub(1);
        if self.remaining_matches != 0 {
            return false;
        }
        self.target = None;
        eprintln!(
            "[muxdock-platform] injecting native terminal surface failure at {}",
            point.name()
        );
        true
    }
}

/// A pane rectangle in physical client-area pixels.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PhysicalPaneRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[cfg(any(windows, test))]
fn premultiplied_color(color: [f32; 4]) -> [f32; 4] {
    let alpha = color[3];
    [color[0] * alpha, color[1] * alpha, color[2] * alpha, alpha]
}

impl PhysicalPaneRect {
    /// Convert logical client coordinates to physical edge coordinates.
    ///
    /// Converting both edges, instead of independently scaling width and
    /// height, keeps adjacent panes on the same physical split boundary.
    #[must_use]
    pub fn from_logical(x: f32, y: f32, width: f32, height: f32, scale: f32) -> Option<Self> {
        if ![x, y, width, height, scale].into_iter().all(f32::is_finite)
            || x < 0.0
            || y < 0.0
            || width <= 0.0
            || height <= 0.0
            || scale <= 0.0
        {
            return None;
        }

        let left = physical_edge(x, scale);
        let top = physical_edge(y, scale);
        let right = physical_edge(x + width, scale);
        let bottom = physical_edge(y + height, scale);
        let width = right.saturating_sub(left);
        let height = bottom.saturating_sub(top);

        (width > 0 && height > 0).then_some(Self {
            x: left,
            y: top,
            width,
            height,
        })
    }

    /// Intersect the pane with the physical client viewport.
    ///
    /// iced clips overflowing widget bounds in its wgpu render pass, while a
    /// DirectComposition visual is independent of that scissor. Applying the
    /// same client-area limit here prevents a native pane from covering UI
    /// that the portable terminal itself cannot draw over.
    #[must_use]
    pub fn clipped_to(self, viewport_width: u32, viewport_height: u32) -> Option<Self> {
        let right = self.x.saturating_add(self.width).min(viewport_width);
        let bottom = self.y.saturating_add(self.height).min(viewport_height);
        let width = right.saturating_sub(self.x);
        let height = bottom.saturating_sub(self.y);

        (width > 0 && height > 0).then_some(Self {
            width,
            height,
            ..self
        })
    }
}

// Window client coordinates stay far below f32's exact-integer ceiling. The
// finite/non-negative checks above plus this clamp make the narrowing explicit.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn physical_edge(logical: f32, scale: f32) -> u32 {
    const MAX_EXACT_F32_INTEGER: f32 = 16_777_215.0;
    (logical * scale).round().clamp(0.0, MAX_EXACT_F32_INTEGER) as u32
}

/// Observable lifecycle state for the opt-in coexistence probe.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum TerminalSurfaceProbeStatus {
    Starting,
    Active,
    Failed(String),
    Stopped,
}

/// Opaque generation returned by a nonblocking native-visual hide request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TerminalSurfaceHideTicket {
    revision: u64,
    permit_generation: u64,
}

/// Current outcome of one exact native-visual hide request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TerminalSurfaceHideState {
    Pending,
    Hidden,
    Superseded,
    WorkerExited,
}

/// Outcome of waiting for the visible acknowledgement of the request that was
/// current when the wait began.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TerminalSurfaceVisibleState {
    /// No visible request was current when the wait began.
    NotRequested,
    /// The exact current request was acknowledged as visible.
    Visible,
    /// A newer request replaced or hid the request being observed.
    Superseded,
    /// The native-surface worker stopped before acknowledging visibility.
    WorkerExited,
    /// The bounded wait elapsed while the exact visible request was pending.
    TimedOut,
}

/// Exact generation returned when one terminal frame enters the latest-state
/// mailbox. Control/show revisions are intentionally separate from frame
/// sequences so routine output cannot supersede an overlay or lifecycle wait.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TerminalSurfaceFrameTicket {
    control_revision: u64,
    frame_sequence: u64,
    permit_generation: u64,
}

/// Current outcome of one exact terminal-frame submission.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TerminalSurfaceFrameState {
    Pending,
    Presented,
    Superseded,
    WorkerExited,
}

#[derive(Debug)]
struct OwnedTerminalAtlas {
    version: u64,
    width: u32,
    height: u32,
    bytes_per_row: u32,
    #[cfg_attr(not(windows), allow(dead_code))]
    pixels: Arc<[u8]>,
    // Only the Windows renderer consumes this metadata outside shared tests.
    #[cfg_attr(not(windows), allow(dead_code))]
    incremental_region: Option<(u64, AtlasRect)>,
}

impl OwnedTerminalAtlas {
    fn snapshot(atlas: &GlyphAtlas, previous: Option<&Arc<Self>>) -> Arc<Self> {
        if let Some(previous) = previous
            && previous.matches(atlas)
        {
            return Arc::clone(previous);
        }
        let incremental_region = previous
            .filter(|previous| {
                previous.width == atlas.width_px()
                    && previous.height == atlas.height_px()
                    && previous.bytes_per_row == atlas.bytes_per_row()
            })
            .and_then(|previous| {
                let AtlasUpdates::Rects(rects) = atlas.updates_since(Some(previous.version)) else {
                    return None;
                };
                let first = rects.first()?;
                let (mut left, mut top) = (first.x, first.y);
                let (mut right, mut bottom) = (first.x + first.w, first.y + first.h);
                for rect in &rects[1..] {
                    left = left.min(rect.x);
                    top = top.min(rect.y);
                    right = right.max(rect.x + rect.w);
                    bottom = bottom.max(rect.y + rect.h);
                }
                Some((
                    previous.version,
                    AtlasRect {
                        x: left,
                        y: top,
                        w: right - left,
                        h: bottom - top,
                    },
                ))
            });
        Arc::new(Self {
            version: atlas.version(),
            width: atlas.width_px(),
            height: atlas.height_px(),
            bytes_per_row: atlas.bytes_per_row(),
            // Construct the Arc directly: a temporary full-sized Vec would
            // add another allocation/copy before Arc<[u8]>'s own allocation.
            pixels: Arc::from(atlas.pixels()),
            incremental_region,
        })
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    fn region_since(&self, uploaded: Option<u64>, size: (u32, u32)) -> Option<AtlasRect> {
        self.incremental_region
            .filter(|(base, _)| uploaded == Some(*base) && size == (self.width, self.height))
            .map(|(_, rect)| rect)
    }

    fn matches(&self, atlas: &GlyphAtlas) -> bool {
        self.version == atlas.version()
            && self.width == atlas.width_px()
            && self.height == atlas.height_px()
            && self.bytes_per_row == atlas.bytes_per_row()
    }
}

#[derive(Debug)]
#[cfg_attr(not(windows), allow(dead_code))]
struct OwnedTerminalFrame {
    sequence: u64,
    permit_generation: u64,
    instances: Arc<[Quad]>,
    uniforms: Uniforms,
    background: [f32; 4],
    atlas: Arc<OwnedTerminalAtlas>,
}

#[derive(Clone, Copy, Debug, Default)]
struct RequestedState {
    geometry: Option<PhysicalPaneRect>,
    visible: bool,
    shutdown: bool,
    revision: u64,
}

impl RequestedState {
    fn show(&mut self, rect: PhysicalPaneRect) -> bool {
        if self.shutdown || (self.geometry == Some(rect) && self.visible) {
            return false;
        }
        self.geometry = Some(rect);
        self.visible = true;
        self.advance();
        true
    }

    fn hide(&mut self) -> bool {
        if self.shutdown || !self.visible {
            return false;
        }
        self.visible = false;
        self.advance();
        true
    }

    fn shutdown(&mut self) -> bool {
        if self.shutdown {
            return false;
        }
        self.shutdown = true;
        self.visible = false;
        self.advance();
        true
    }

    fn advance(&mut self) {
        if let Some(next) = self.revision.checked_add(1) {
            self.revision = next;
        } else {
            // Exhaustion is practically unreachable, but wrapping would make
            // stale requests current again. Permanently disable the probe.
            self.shutdown = true;
            self.visible = false;
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum AppliedVisibility {
    #[default]
    Hidden,
    Visible,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct AppliedState {
    revision: u64,
    visibility: AppliedVisibility,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[cfg_attr(not(windows), allow(dead_code))]
enum WorkerOutcome {
    #[default]
    Starting,
    Running,
    Stopped,
    Failed,
}

impl WorkerOutcome {
    const fn is_terminal(self) -> bool {
        matches!(self, Self::Stopped | Self::Failed)
    }
}

#[derive(Default)]
struct SignalState {
    requested: RequestedState,
    acknowledged: AppliedState,
    latest_frame: Option<Arc<OwnedTerminalFrame>>,
    submitted_frame_sequence: u64,
    presented_frame_sequence: u64,
    /// Latest submit/hide operation reserved by the current permit. This is
    /// advanced before large lock-free frame copies so completion order can
    /// never resurrect a hide or let an older copy replace a newer submit.
    frame_operation_generation: u64,
    latest_atlas: Option<Arc<OwnedTerminalAtlas>>,
    permit_generation: u64,
    permit_owner: Option<u64>,
    permitted: bool,
    /// The worker found the requested pane completely outside the current
    /// client viewport. The next same-geometry show must become a new control
    /// revision so viewport restoration cannot sleep behind a Hidden ack.
    visible_retry: bool,
    worker_outcome: WorkerOutcome,
}

impl SignalState {
    fn accepts_permit(&self, permit: u64) -> bool {
        !self.requested.shutdown
            && !self.worker_outcome.is_terminal()
            && self.permitted
            && self.permit_generation == permit
    }

    fn advance_frame_operation(&mut self) -> Option<u64> {
        let next = self.frame_operation_generation.checked_add(1)?;
        self.frame_operation_generation = next;
        Some(next)
    }

    fn accepts_frame_publication(&self, permit: u64, operation_generation: u64) -> bool {
        self.accepts_permit(permit) && self.frame_operation_generation == operation_generation
    }

    fn show_with_retry(&mut self, rect: PhysicalPaneRect) -> bool {
        let changed = self.requested.show(rect);
        if changed {
            self.visible_retry = false;
            return true;
        }
        if self.visible_retry && self.requested.visible && !self.requested.shutdown {
            self.visible_retry = false;
            self.requested.advance();
            return true;
        }
        false
    }

    fn fail_closed_on_generation_exhaustion(&mut self) -> bool {
        self.permitted = false;
        self.permit_owner = None;
        self.visible_retry = false;
        self.requested.shutdown()
    }
}

#[derive(Clone)]
#[cfg_attr(not(windows), allow(dead_code))]
struct WorkerRequest {
    control: RequestedState,
    frame: Option<Arc<OwnedTerminalFrame>>,
}

#[derive(Default)]
struct ProbeSignal {
    state: Mutex<SignalState>,
    changed: Condvar,
}

impl ProbeSignal {
    fn update(&self, apply: impl FnOnce(&mut RequestedState) -> bool) -> u64 {
        let (changed, revision) = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let changed = apply(&mut state.requested);
            if !state.requested.visible {
                state.visible_retry = false;
            }
            (changed, state.requested.revision)
        };
        if changed {
            self.changed.notify_all();
        }
        revision
    }

    fn acquire_permit(&self, owner: u64) -> Option<u64> {
        let (permit, notify) = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let result = if state.requested.shutdown || state.worker_outcome.is_terminal() {
                (None, false)
            } else if state.permitted && state.permit_owner == Some(owner) {
                (Some(state.permit_generation), false)
            } else if let (Some(next), Some(_operation)) = (
                state.permit_generation.checked_add(1),
                state.advance_frame_operation(),
            ) {
                state.permitted = true;
                state.permit_owner = Some(owner);
                state.permit_generation = next;
                // Any mailbox frame belongs to the prior owner generation.
                // Retire it without presenting; the new owner must submit a
                // complete frame before the visual can be acknowledged.
                state.presented_frame_sequence = state.submitted_frame_sequence;
                state.visible_retry = false;
                let _control_changed = state.requested.hide();
                (Some(next), true)
            } else {
                // Never wrap a capability generation. Shutting down is the
                // only safe response because every old lease must stay stale.
                let _changed = state.fail_closed_on_generation_exhaustion();
                (None, true)
            };
            drop(state);
            result
        };
        if notify {
            self.changed.notify_all();
        }
        permit
    }

    fn update_with_permit(
        &self,
        permit: u64,
        apply: impl FnOnce(&mut RequestedState) -> bool,
    ) -> Option<u64> {
        let (accepted, changed, revision) = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.requested.shutdown
                || state.worker_outcome.is_terminal()
                || !state.permitted
                || state.permit_generation != permit
            {
                (false, false, state.requested.revision)
            } else {
                let mut changed = apply(&mut state.requested);
                if state.visible_retry && state.requested.visible {
                    if !changed {
                        state.requested.advance();
                        changed = true;
                    }
                    state.visible_retry = false;
                } else if !state.requested.visible {
                    state.visible_retry = false;
                }
                (true, changed, state.requested.revision)
            }
        };
        if changed {
            self.changed.notify_all();
        }
        accepted.then_some(revision)
    }

    fn hide_with_permit(&self, permit: u64) -> bool {
        let (accepted, changed) = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let result = if !state.accepts_permit(permit) {
                (false, false)
            } else if state.advance_frame_operation().is_none() {
                let shutdown_changed = state.fail_closed_on_generation_exhaustion();
                (false, shutdown_changed)
            } else {
                state.visible_retry = false;
                let control_changed = state.requested.hide();
                let frame_changed =
                    state.presented_frame_sequence != state.submitted_frame_sequence;
                state.presented_frame_sequence = state.submitted_frame_sequence;
                (true, control_changed || frame_changed)
            };
            drop(state);
            result
        };
        if changed {
            self.changed.notify_all();
        }
        accepted
    }

    #[allow(clippy::too_many_arguments)]
    fn submit_terminal_frame(
        &self,
        permit: u64,
        rect: PhysicalPaneRect,
        instances: &[Quad],
        mut uniforms: Uniforms,
        background: [f32; 4],
        atlas: &GlyphAtlas,
    ) -> Option<TerminalSurfaceFrameTicket> {
        // Reject stale leases before doing either potentially large copy. The
        // permit is checked again when the immutable packet is published, so
        // revocation while copying cannot leak a frame from the old owner.
        let (operation_generation, previous_atlas) = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !state.accepts_permit(permit) {
                return None;
            }
            let Some(operation_generation) = state.advance_frame_operation() else {
                let changed = state.fail_closed_on_generation_exhaustion();
                drop(state);
                if changed {
                    self.changed.notify_all();
                }
                return None;
            };
            let previous_atlas = state.latest_atlas.clone();
            drop(state);
            (operation_generation, previous_atlas)
        };

        let owned_instances = Arc::from(instances);
        let copied_atlas = OwnedTerminalAtlas::snapshot(atlas, previous_atlas.as_ref());

        // The composition swapchain is sized to the clipped native pane, not
        // the full iced render target.
        #[allow(clippy::cast_precision_loss)]
        {
            uniforms.viewport_size = [rect.width as f32, rect.height as f32];
        }

        let (ticket, notify) = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !state.accepts_frame_publication(permit, operation_generation) {
                return None;
            }

            let Some(frame_sequence) = state.submitted_frame_sequence.checked_add(1) else {
                let changed = state.fail_closed_on_generation_exhaustion();
                drop(state);
                if changed {
                    self.changed.notify_all();
                }
                return None;
            };

            // Another valid producer may have installed the same exact atlas
            // while this caller copied instances. Prefer that existing Arc;
            // otherwise publish the lock-free snapshot constructed above.
            let atlas_snapshot = state
                .latest_atlas
                .as_ref()
                .filter(|snapshot| snapshot.matches(atlas))
                .cloned()
                .unwrap_or(copied_atlas);
            let control_changed = state.show_with_retry(rect);
            let control_revision = state.requested.revision;
            state.latest_atlas = Some(Arc::clone(&atlas_snapshot));
            state.latest_frame = Some(Arc::new(OwnedTerminalFrame {
                sequence: frame_sequence,
                permit_generation: permit,
                instances: owned_instances,
                uniforms,
                background,
                atlas: atlas_snapshot,
            }));
            state.submitted_frame_sequence = frame_sequence;
            (
                TerminalSurfaceFrameTicket {
                    control_revision,
                    frame_sequence,
                    permit_generation: permit,
                },
                control_changed || state.presented_frame_sequence != frame_sequence,
            )
        };
        if notify {
            self.changed.notify_all();
        }
        Some(ticket)
    }

    fn frame_state(&self, ticket: TerminalSurfaceFrameTicket) -> TerminalSurfaceFrameState {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Self::frame_state_locked(&state, ticket)
    }

    fn frame_state_locked(
        state: &SignalState,
        ticket: TerminalSurfaceFrameTicket,
    ) -> TerminalSurfaceFrameState {
        if state.worker_outcome.is_terminal() {
            TerminalSurfaceFrameState::WorkerExited
        } else if !state.permitted
            || state.permit_generation != ticket.permit_generation
            || state.requested.revision != ticket.control_revision
            || state.submitted_frame_sequence != ticket.frame_sequence
            || state.visible_retry
        {
            TerminalSurfaceFrameState::Superseded
        } else if state.presented_frame_sequence == ticket.frame_sequence
            && state.acknowledged
                == (AppliedState {
                    revision: ticket.control_revision,
                    visibility: AppliedVisibility::Visible,
                })
        {
            TerminalSurfaceFrameState::Presented
        } else {
            TerminalSurfaceFrameState::Pending
        }
    }

    // The mutex guard must be moved into Condvar::wait_timeout_while and
    // reacquired there; tightening either binding cannot shorten contention.
    #[allow(clippy::significant_drop_tightening)]
    fn wait_for_terminal_frame(
        &self,
        ticket: TerminalSurfaceFrameTicket,
        timeout: Duration,
    ) -> TerminalSurfaceFrameState {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (state, _wait) = self
            .changed
            .wait_timeout_while(state, timeout, |state| {
                Self::frame_state_locked(state, ticket) == TerminalSurfaceFrameState::Pending
            })
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let outcome = Self::frame_state_locked(&state, ticket);
        drop(state);
        outcome
    }

    fn suppress(&self) -> TerminalSurfaceHideTicket {
        let (changed, ticket) = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let permit_changed = state.permitted || state.permit_owner.is_some();
            if permit_changed {
                state.permitted = false;
                state.permit_owner = None;
                state.presented_frame_sequence = state.submitted_frame_sequence;
                state.visible_retry = false;
                if let (Some(next), Some(_operation)) = (
                    state.permit_generation.checked_add(1),
                    state.advance_frame_operation(),
                ) {
                    state.permit_generation = next;
                } else {
                    // Do not wrap and accidentally revive an old lease.
                    let _changed = state.fail_closed_on_generation_exhaustion();
                }
            }
            let request_changed = state.requested.hide();
            (
                permit_changed || request_changed,
                TerminalSurfaceHideTicket {
                    revision: state.requested.revision,
                    permit_generation: state.permit_generation,
                },
            )
        };
        if changed {
            self.changed.notify_all();
        }
        ticket
    }

    fn hide_state(&self, ticket: TerminalSurfaceHideTicket) -> TerminalSurfaceHideState {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Self::hide_state_locked(&state, ticket)
    }

    // The mutex guard must be moved into Condvar::wait_timeout_while and
    // reacquired there; tightening either binding cannot shorten contention.
    #[allow(clippy::significant_drop_tightening)]
    fn wait_for_hide(
        &self,
        ticket: TerminalSurfaceHideTicket,
        timeout: Duration,
    ) -> TerminalSurfaceHideState {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let (state, _wait) = self
            .changed
            .wait_timeout_while(state, timeout, |state| {
                Self::hide_state_locked(state, ticket) == TerminalSurfaceHideState::Pending
            })
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let outcome = Self::hide_state_locked(&state, ticket);
        drop(state);
        outcome
    }

    // The mutex guard must remain held while the current visible revision is
    // captured and then be moved into Condvar::wait_timeout_while. Otherwise a
    // replacement request could slip between those operations unnoticed.
    #[allow(clippy::significant_drop_tightening)]
    fn wait_for_visible(&self, timeout: Duration) -> TerminalSurfaceVisibleState {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.worker_outcome.is_terminal() {
            return TerminalSurfaceVisibleState::WorkerExited;
        }
        if !state.requested.visible {
            return TerminalSurfaceVisibleState::NotRequested;
        }

        let revision = state.requested.revision;
        let (state, _wait) = self
            .changed
            .wait_timeout_while(state, timeout, |state| {
                Self::visible_acknowledgement_pending(state, revision)
            })
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let outcome = Self::visible_state_locked(&state, revision);
        drop(state);
        outcome
    }

    fn wait_for_first_visible(&self, timeout: Duration) -> TerminalSurfaceVisibleState {
        self.wait_for_first_visible_observing(timeout, || {}, |_| {})
    }

    // The callbacks are private synchronization points used by pure tests to
    // prove both wait phases without timing sleeps. Production calls use no-op
    // closures, which leave the mutex/Condvar protocol unchanged.
    #[allow(clippy::significant_drop_tightening)]
    fn wait_for_first_visible_observing(
        &self,
        timeout: Duration,
        on_waiting_for_request: impl FnOnce(),
        on_visible_request: impl FnOnce(u64),
    ) -> TerminalSurfaceVisibleState {
        let started = Instant::now();
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.worker_outcome.is_terminal() {
            return TerminalSurfaceVisibleState::WorkerExited;
        }

        if !state.requested.visible {
            let baseline_revision = state.requested.revision;
            on_waiting_for_request();
            let (next_state, _wait) = self
                .changed
                .wait_timeout_while(state, timeout, |state| {
                    Self::first_visible_request_pending(state, baseline_revision)
                })
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state = next_state;

            if state.worker_outcome.is_terminal() {
                return TerminalSurfaceVisibleState::WorkerExited;
            }
            if Self::first_visible_request_superseded(&state, baseline_revision) {
                return TerminalSurfaceVisibleState::Superseded;
            }
            let Some(first_revision) = baseline_revision.checked_add(1) else {
                return TerminalSurfaceVisibleState::TimedOut;
            };
            if !state.requested.visible {
                return TerminalSurfaceVisibleState::TimedOut;
            }
            if state.requested.revision != first_revision {
                return TerminalSurfaceVisibleState::Superseded;
            }
        }

        let revision = state.requested.revision;
        on_visible_request(revision);
        let remaining = timeout.saturating_sub(started.elapsed());
        let (state, _wait) = self
            .changed
            .wait_timeout_while(state, remaining, |state| {
                Self::visible_acknowledgement_pending(state, revision)
            })
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let outcome = Self::visible_state_locked(&state, revision);
        drop(state);
        outcome
    }

    fn first_visible_request_pending(state: &SignalState, baseline_revision: u64) -> bool {
        !state.worker_outcome.is_terminal()
            && !state.requested.visible
            && !Self::first_visible_request_superseded(state, baseline_revision)
    }

    fn first_visible_request_superseded(state: &SignalState, baseline_revision: u64) -> bool {
        baseline_revision
            .checked_add(2)
            .is_some_and(|threshold| state.requested.revision >= threshold)
    }

    fn visible_acknowledgement_pending(state: &SignalState, revision: u64) -> bool {
        !state.worker_outcome.is_terminal()
            && state.requested.visible
            && state.requested.revision == revision
            && state.acknowledged
                != (AppliedState {
                    revision,
                    visibility: AppliedVisibility::Visible,
                })
    }

    fn visible_state_locked(state: &SignalState, revision: u64) -> TerminalSurfaceVisibleState {
        if state.worker_outcome.is_terminal() {
            TerminalSurfaceVisibleState::WorkerExited
        } else if !state.requested.visible || state.requested.revision != revision {
            TerminalSurfaceVisibleState::Superseded
        } else if state.acknowledged
            == (AppliedState {
                revision,
                visibility: AppliedVisibility::Visible,
            })
        {
            TerminalSurfaceVisibleState::Visible
        } else {
            TerminalSurfaceVisibleState::TimedOut
        }
    }

    fn hide_state_locked(
        state: &SignalState,
        ticket: TerminalSurfaceHideTicket,
    ) -> TerminalSurfaceHideState {
        if state.requested.revision != ticket.revision
            || state.permit_generation != ticket.permit_generation
            || state.permitted
            || state.requested.visible
        {
            TerminalSurfaceHideState::Superseded
        } else if state.acknowledged
            == (AppliedState {
                revision: ticket.revision,
                visibility: AppliedVisibility::Hidden,
            })
        {
            TerminalSurfaceHideState::Hidden
        } else if state.worker_outcome.is_terminal() {
            TerminalSurfaceHideState::WorkerExited
        } else {
            TerminalSurfaceHideState::Pending
        }
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    fn wait_for_request(&self) -> WorkerRequest {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while !state.requested.shutdown
            && state.requested.revision == state.acknowledged.revision
            && state.submitted_frame_sequence == state.presented_frame_sequence
        {
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        let frame = (state.submitted_frame_sequence != state.presented_frame_sequence)
            .then(|| state.latest_frame.clone())
            .flatten();
        WorkerRequest {
            control: state.requested,
            frame,
        }
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    fn is_current(&self, revision: u64) -> bool {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        !state.requested.shutdown && state.requested.revision == revision
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    fn is_current_permit(&self, control_revision: u64, permit_generation: u64) -> bool {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        !state.requested.shutdown
            && state.permitted
            && state.requested.revision == control_revision
            && state.permit_generation == permit_generation
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    fn acknowledge_if_current(&self, revision: u64, visibility: AppliedVisibility) -> bool {
        let acknowledged = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.requested.shutdown || state.requested.revision != revision {
                false
            } else {
                state.acknowledged = AppliedState {
                    revision,
                    visibility,
                };
                if visibility == AppliedVisibility::Visible || !state.requested.visible {
                    state.visible_retry = false;
                }
                true
            }
        };
        if acknowledged {
            self.changed.notify_all();
        }
        acknowledged
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    fn acknowledge_presented_frame_if_current_permit(
        &self,
        control_revision: u64,
        permit_generation: u64,
        frame_sequence: u64,
    ) -> bool {
        let acknowledged = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if state.requested.shutdown
                || !state.permitted
                || state.requested.revision != control_revision
                || state.permit_generation != permit_generation
                || frame_sequence <= state.presented_frame_sequence
                || frame_sequence > state.submitted_frame_sequence
            {
                false
            } else {
                state.acknowledged = AppliedState {
                    revision: control_revision,
                    visibility: AppliedVisibility::Visible,
                };
                state.presented_frame_sequence = frame_sequence;
                state.visible_retry = false;
                true
            }
        };
        if acknowledged {
            self.changed.notify_all();
        }
        acknowledged
    }

    /// Publish a Hidden acknowledgement when the requested pane is currently
    /// outside the HWND client viewport. Only the frame whose geometry was
    /// actually checked is retired: a newer frame may have been submitted after
    /// `GetClientRect`, potentially in response to the window becoming visible,
    /// and must remain pending. Unlike an explicit hide, the logical request
    /// remains visible; when no newer frame exists, `visible_retry` forces the
    /// next same-geometry show to advance control.
    #[cfg_attr(not(windows), allow(dead_code))]
    fn acknowledge_clipped_hidden_if_current(
        &self,
        control_revision: u64,
        frame_identity: Option<(u64, u64)>,
    ) -> bool {
        let (acknowledged, notify) = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let frame_can_advance = frame_identity.map_or_else(
                || state.submitted_frame_sequence == state.presented_frame_sequence,
                |(permit_generation, frame_sequence)| {
                    state.permitted
                        && state.permit_generation == permit_generation
                        && frame_sequence > state.presented_frame_sequence
                        && frame_sequence <= state.submitted_frame_sequence
                },
            );
            let result = if state.requested.shutdown
                || !state.requested.visible
                || state.requested.revision != control_revision
                || !frame_can_advance
            {
                (false, false)
            } else {
                state.acknowledged = AppliedState {
                    revision: control_revision,
                    visibility: AppliedVisibility::Hidden,
                };
                if let Some((_permit_generation, frame_sequence)) = frame_identity {
                    state.presented_frame_sequence = frame_sequence;
                }
                state.visible_retry =
                    state.submitted_frame_sequence == state.presented_frame_sequence;
                (true, true)
            };
            drop(state);
            result
        };
        if notify {
            self.changed.notify_all();
        }
        acknowledged
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    fn set_worker_outcome(&self, outcome: WorkerOutcome) {
        {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.worker_outcome = outcome;
        }
        self.changed.notify_all();
    }

    fn acknowledged(&self) -> AppliedState {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .acknowledged
    }
}

struct ProbeControl {
    signal: Arc<ProbeSignal>,
    status: Arc<Mutex<TerminalSurfaceProbeStatus>>,
    worker: Mutex<WorkerJoinState>,
    content: TerminalSurfaceContent,
}

#[derive(Debug, Eq, PartialEq)]
#[cfg_attr(not(windows), allow(dead_code))]
enum WorkerCompletion {
    NoSurfaceAfterInitFailure(String),
    SurfaceTornDown {
        run_error: Option<String>,
    },
    TeardownFailed {
        run_error: Option<String>,
        teardown_error: String,
    },
}

#[cfg_attr(not(windows), allow(dead_code))]
impl WorkerCompletion {
    fn status(&self) -> TerminalSurfaceProbeStatus {
        match self {
            Self::NoSurfaceAfterInitFailure(error) => {
                TerminalSurfaceProbeStatus::Failed(error.clone())
            }
            Self::SurfaceTornDown { run_error: None } => TerminalSurfaceProbeStatus::Stopped,
            Self::SurfaceTornDown {
                run_error: Some(error),
            } => TerminalSurfaceProbeStatus::Failed(error.clone()),
            Self::TeardownFailed {
                run_error: None,
                teardown_error,
            } => TerminalSurfaceProbeStatus::Failed(teardown_error.clone()),
            Self::TeardownFailed {
                run_error: Some(run_error),
                teardown_error,
            } => TerminalSurfaceProbeStatus::Failed(format!("{run_error}; {teardown_error}")),
        }
    }

    const fn worker_outcome(&self) -> WorkerOutcome {
        match self {
            Self::SurfaceTornDown { run_error: None } => WorkerOutcome::Stopped,
            Self::NoSurfaceAfterInitFailure(_)
            | Self::SurfaceTornDown { run_error: Some(_) }
            | Self::TeardownFailed { .. } => WorkerOutcome::Failed,
        }
    }
}

struct WorkerJoinState {
    handle: Option<JoinHandle<WorkerCompletion>>,
    result: Option<Result<(), String>>,
}

fn shutdown_result_from_join(joined: std::thread::Result<WorkerCompletion>) -> Result<(), String> {
    match joined {
        Ok(
            WorkerCompletion::NoSurfaceAfterInitFailure(_)
            | WorkerCompletion::SurfaceTornDown { .. },
        ) => Ok(()),
        Ok(WorkerCompletion::TeardownFailed { teardown_error, .. }) => Err(teardown_error),
        Err(_panic) => Err(
            "native terminal surface worker panicked before the teardown/join barrier completed"
                .into(),
        ),
    }
}

impl ProbeControl {
    fn shutdown_and_join(&self) -> Result<(), String> {
        self.signal.update(RequestedState::shutdown);

        // Hold the lifecycle lock across join. Concurrent callers wait for the
        // same barrier and then receive its cached result.
        let mut worker = self
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(result) = &worker.result {
            return result.clone();
        }

        let (result, publish_barrier_failure) = worker.handle.take().map_or_else(
            || {
                (
                    Err(
                        "native terminal surface worker handle disappeared before its teardown/join result was cached"
                            .into(),
                    ),
                    true,
                )
            },
            |handle| {
                let joined = handle.join();
                let join_panicked = joined.is_err();
                (shutdown_result_from_join(joined), join_panicked)
            },
        );
        if publish_barrier_failure && let Err(error) = &result {
            *self
                .status
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                TerminalSurfaceProbeStatus::Failed(error.clone());
        }

        worker.result = Some(result.clone());
        result
    }
}

impl Drop for ProbeControl {
    fn drop(&mut self) {
        let _ = self.shutdown_and_join();
    }
}

/// Cloneable control handle for the Phase 0 native pane probe.
/// Control operations revoke outstanding render leases synchronously, then ask
/// the platform worker to detach without blocking iced's UI/render thread.
#[derive(Clone)]
pub struct TerminalSurfaceProbe {
    control: Arc<ProbeControl>,
}

/// Generation-bound capability used by one allowed terminal render tree.
#[derive(Clone)]
pub struct TerminalSurfaceProbeLease {
    control: Arc<ProbeControl>,
    permit: u64,
}

impl std::fmt::Debug for TerminalSurfaceProbe {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TerminalSurfaceProbe")
            .field("status", &self.status())
            .field(
                "applied_visibility",
                &self.control.signal.acknowledged().visibility,
            )
            .finish_non_exhaustive()
    }
}

impl TerminalSurfaceProbe {
    /// Whether this probe accepts complete terminal-frame submissions instead
    /// of rendering the deterministic diagnostic fill.
    #[must_use]
    pub fn renders_terminal_pixels(&self) -> bool {
        self.control.content == TerminalSurfaceContent::Terminal
    }

    /// Attach the probe to a top-level native window.
    pub fn attach(handle: RawWindowHandle) -> io::Result<Self> {
        #[cfg(windows)]
        {
            windows_impl::attach(handle)
        }
        #[cfg(not(windows))]
        {
            let _ = handle;
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "native terminal surfaces are available only on Windows",
            ))
        }
    }

    /// Attach a production terminal surface to a top-level native window.
    ///
    /// Unlike [`Self::attach`], this entry point always renders terminal
    /// content and never consults the Phase 0 probe content selector.
    pub fn attach_terminal(handle: RawWindowHandle) -> io::Result<Self> {
        #[cfg(windows)]
        {
            windows_impl::attach_terminal(handle)
        }
        #[cfg(not(windows))]
        {
            let _ = handle;
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "native terminal surfaces are available only on Windows",
            ))
        }
    }

    /// Acquire a generation-bound capability for one terminal render owner.
    /// Changing the owner immediately invalidates every earlier lease.
    #[must_use]
    pub fn render_lease(&self, owner: u64) -> Option<TerminalSurfaceProbeLease> {
        let permit = self.control.signal.acquire_permit(owner)?;
        Some(TerminalSurfaceProbeLease {
            control: Arc::clone(&self.control),
            permit,
        })
    }

    /// Revoke render leases and asynchronously request that the worker hide the visual.
    #[must_use]
    pub fn request_hide(&self) -> TerminalSurfaceHideTicket {
        self.control.signal.suppress()
    }

    /// Poll one exact hide request without blocking the caller.
    #[must_use]
    pub fn poll_hide(&self, ticket: TerminalSurfaceHideTicket) -> TerminalSurfaceHideState {
        self.control.signal.hide_state(ticket)
    }

    /// Wait at most `timeout` for one exact hide request to resolve.
    ///
    /// This blocks the calling thread and is intended only for a background task. A
    /// `Pending` result means the timeout elapsed before the compositor barrier resolved.
    #[must_use]
    pub fn wait_for_hide(
        &self,
        ticket: TerminalSurfaceHideTicket,
        timeout: Duration,
    ) -> TerminalSurfaceHideState {
        self.control.signal.wait_for_hide(ticket, timeout)
    }

    /// Wait at most `timeout` for the exact visible request that is current now.
    ///
    /// This blocks the calling thread and is intended only for a background
    /// task. A later geometry/show request supersedes this wait instead of
    /// allowing an acknowledgement for a different revision to satisfy it.
    #[must_use]
    pub fn wait_for_visible(&self, timeout: Duration) -> TerminalSurfaceVisibleState {
        self.control.signal.wait_for_visible(timeout)
    }

    /// Wait at most `timeout` for the first visible request and its exact
    /// matching compositor acknowledgement.
    ///
    /// The single deadline covers both phases. This blocks the calling thread
    /// and is intended only for a background task. Once the first visible
    /// revision is observed, any replacement or hide resolves as `Superseded`.
    #[must_use]
    pub fn wait_for_first_visible(&self, timeout: Duration) -> TerminalSurfaceVisibleState {
        self.control.signal.wait_for_first_visible(timeout)
    }

    /// Convenience request for lifecycle paths that do not need the acknowledgement.
    pub fn hide(&self) {
        let _ticket = self.request_hide();
    }

    /// Stop and join the dedicated thread before the owning HWND can be reused.
    ///
    /// Worker initialization failures without a native surface, and worker run
    /// failures followed by successful teardown, still satisfy this barrier.
    /// Teardown failure or a worker panic is reported to the caller.
    pub fn shutdown(&self) -> Result<(), String> {
        self.control.shutdown_and_join()
    }

    /// Return the most recent worker lifecycle state.
    #[must_use]
    pub fn status(&self) -> TerminalSurfaceProbeStatus {
        self.control
            .status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl TerminalSurfaceProbeLease {
    /// Whether this lease expects owned terminal-frame submissions instead of
    /// the deterministic Phase 0 diagnostic fill.
    #[must_use]
    pub fn renders_terminal_pixels(&self) -> bool {
        self.control.content == TerminalSurfaceContent::Terminal
    }

    /// Reveal deterministic probe content only while this lease is current.
    pub fn show(&self, rect: PhysicalPaneRect) {
        if self.renders_terminal_pixels() {
            return;
        }
        let _ = self
            .control
            .signal
            .update_with_permit(self.permit, |requested| requested.show(rect));
    }

    /// Submit a complete renderer-owned terminal frame to the platform thread.
    ///
    /// The method copies quads and, only when its version changes, the glyph
    /// atlas. No terminal, UI, registry, or atlas lock crosses the thread
    /// boundary.
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn submit_terminal_frame(
        &self,
        rect: PhysicalPaneRect,
        instances: &[Quad],
        uniforms: Uniforms,
        background: [f32; 4],
        atlas: &GlyphAtlas,
    ) -> Option<TerminalSurfaceFrameTicket> {
        self.renders_terminal_pixels().then_some(())?;
        self.control.signal.submit_terminal_frame(
            self.permit,
            rect,
            instances,
            uniforms,
            background,
            atlas,
        )
    }

    /// Poll one exact terminal-frame submission without blocking.
    #[must_use]
    pub fn poll_terminal_frame(
        &self,
        ticket: TerminalSurfaceFrameTicket,
    ) -> TerminalSurfaceFrameState {
        self.control.signal.frame_state(ticket)
    }

    /// Wait at most `timeout` for one exact terminal-frame submission.
    ///
    /// This blocks the calling thread and is intended only for the native
    /// frame producer. A later frame, owner, geometry, or hide resolves as
    /// `Superseded`; worker teardown resolves as `WorkerExited`; `Pending`
    /// means the deadline elapsed without an exact compositor acknowledgement.
    #[must_use]
    pub fn wait_for_terminal_frame(
        &self,
        ticket: TerminalSurfaceFrameTicket,
        timeout: Duration,
    ) -> TerminalSurfaceFrameState {
        self.control.signal.wait_for_terminal_frame(ticket, timeout)
    }

    /// Hide for clipped geometry without revoking the owning render tree.
    pub fn hide(&self) {
        let _accepted = self.control.signal.hide_with_permit(self.permit);
    }
}

/// Whether the deliberately opt-in Phase 0 probe was requested exactly.
#[must_use]
pub fn terminal_surface_probe_requested() -> bool {
    cfg!(windows) && probe_requested_value(std::env::var_os(PROBE_ENV).as_deref())
}

fn probe_requested_value(value: Option<&OsStr>) -> bool {
    value == Some(OsStr::new("1"))
}

/// Whether the production native terminal renderer is enabled.
///
/// Windows enables it by default. `MUXDOCK_NATIVE_TERMINAL=0` is the exact
/// opt-out; `1` explicitly enables it. Any other value disables the renderer
/// fail-safe so a malformed deployment setting cannot expose a native layer.
#[must_use]
pub fn native_terminal_enabled() -> bool {
    if !cfg!(windows) {
        return false;
    }
    match native_terminal_enabled_value(std::env::var_os(NATIVE_TERMINAL_ENV).as_deref()) {
        Ok(enabled) => enabled,
        Err(error) => {
            eprintln!("[muxdock-platform] {error}; native terminal disabled");
            false
        }
    }
}

fn native_terminal_enabled_value(value: Option<&OsStr>) -> Result<bool, String> {
    match value {
        None => Ok(true),
        Some(value) if value == OsStr::new("0") => Ok(false),
        Some(value) if value == OsStr::new("1") => Ok(true),
        Some(value) => Err(format!(
            "invalid {NATIVE_TERMINAL_ENV}={}; expected 0 or 1",
            value.to_string_lossy()
        )),
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod windows_impl {
    use std::io;
    use std::sync::{Arc, Mutex};

    use raw_window_handle::RawWindowHandle;
    use windows::Win32::Foundation::{E_UNEXPECTED, HMODULE, HWND, RECT};
    use windows::Win32::Graphics::Direct3D::Fxc::{
        D3DCOMPILE_ENABLE_STRICTNESS, D3DCOMPILE_OPTIMIZATION_LEVEL3, D3DCompile,
    };
    use windows::Win32::Graphics::Direct3D::{
        D3D_DRIVER_TYPE_HARDWARE, D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP, ID3DBlob, ID3DInclude,
    };
    use windows::Win32::Graphics::Direct3D11::{
        D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_SHADER_RESOURCE, D3D11_BIND_VERTEX_BUFFER,
        D3D11_BLEND_DESC, D3D11_BLEND_INV_SRC_ALPHA, D3D11_BLEND_ONE, D3D11_BLEND_OP_ADD,
        D3D11_BLEND_SRC_ALPHA, D3D11_BOX, D3D11_BUFFER_DESC, D3D11_COLOR_WRITE_ENABLE_ALL,
        D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_SINGLETHREADED,
        D3D11_INPUT_ELEMENT_DESC, D3D11_INPUT_PER_INSTANCE_DATA, D3D11_RENDER_TARGET_BLEND_DESC,
        D3D11_SDK_VERSION, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
        D3D11_VIEWPORT, D3D11CreateDevice, ID3D11BlendState, ID3D11Buffer, ID3D11ClassLinkage,
        ID3D11Device, ID3D11DeviceContext, ID3D11InputLayout, ID3D11PixelShader,
        ID3D11RenderTargetView, ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader,
    };
    use windows::Win32::Graphics::DirectComposition::{
        DCompositionCreateDevice, IDCompositionDevice, IDCompositionTarget, IDCompositionVisual,
    };
    use windows::Win32::Graphics::Dxgi::Common::{
        DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R32G32_SINT,
        DXGI_FORMAT_R32G32_UINT, DXGI_FORMAT_R32G32B32A32_FLOAT, DXGI_SAMPLE_DESC,
    };
    use windows::Win32::Graphics::Dxgi::{
        DXGI_ERROR_DEVICE_REMOVED, DXGI_PRESENT, DXGI_PRESENT_PARAMETERS, DXGI_SCALING_STRETCH,
        DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
        DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIAdapter, IDXGIDevice, IDXGIDevice1, IDXGIFactory2,
        IDXGIOutput, IDXGISwapChain1,
    };
    use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
    use windows::Win32::UI::WindowsAndMessaging::GetClientRect;
    use windows::core::{Error as WindowsError, IUnknown, Interface, PCSTR};

    use super::{
        NativeProbeFailpoint, NativeProbeFailureInjection, PROBE_CONTENT_ENV, PhysicalPaneRect,
        ProbeControl, ProbeSignal, TerminalSurfaceContent, TerminalSurfaceProbe,
        TerminalSurfaceProbeStatus, WorkerCompletion, WorkerJoinState, WorkerOutcome,
        premultiplied_color,
    };

    pub fn attach(handle: RawWindowHandle) -> io::Result<TerminalSurfaceProbe> {
        let content = TerminalSurfaceContent::parse(std::env::var_os(PROBE_CONTENT_ENV).as_deref())
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        attach_with_content(handle, content)
    }

    pub fn attach_terminal(handle: RawWindowHandle) -> io::Result<TerminalSurfaceProbe> {
        attach_with_content(handle, TerminalSurfaceContent::Terminal)
    }

    fn attach_with_content(
        handle: RawWindowHandle,
        content: TerminalSurfaceContent,
    ) -> io::Result<TerminalSurfaceProbe> {
        let RawWindowHandle::Win32(handle) = handle else {
            return Err(io::Error::other(
                "native terminal surface: not a Win32 window handle",
            ));
        };
        let hwnd_bits = handle.hwnd.get();
        eprintln!("[muxdock-platform] native terminal surface target HWND=0x{hwnd_bits:X}");
        let failure_injection = NativeProbeFailureInjection::from_environment()
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))?;
        let signal = Arc::new(ProbeSignal::default());
        let worker_signal = Arc::clone(&signal);
        let status = Arc::new(Mutex::new(TerminalSurfaceProbeStatus::Starting));
        let worker_status = Arc::clone(&status);

        let worker = std::thread::Builder::new()
            .name("muxdock-native-pane-probe".into())
            .spawn(move || {
                worker_thread(
                    hwnd_bits,
                    &worker_signal,
                    &worker_status,
                    failure_injection,
                    content,
                )
            })
            .map_err(|error| {
                io::Error::other(format!("native terminal surface thread: {error}"))
            })?;

        Ok(TerminalSurfaceProbe {
            control: Arc::new(ProbeControl {
                signal,
                status,
                worker: Mutex::new(WorkerJoinState {
                    handle: Some(worker),
                    result: None,
                }),
                content,
            }),
        })
    }

    struct WorkerOutcomeGuard<'a> {
        signal: &'a ProbeSignal,
        outcome: WorkerOutcome,
    }

    impl<'a> WorkerOutcomeGuard<'a> {
        fn new(signal: &'a ProbeSignal) -> Self {
            signal.set_worker_outcome(WorkerOutcome::Running);
            Self {
                signal,
                outcome: WorkerOutcome::Failed,
            }
        }
    }

    impl Drop for WorkerOutcomeGuard<'_> {
        fn drop(&mut self) {
            self.signal.set_worker_outcome(self.outcome);
        }
    }

    fn worker_thread(
        hwnd_bits: isize,
        signal: &ProbeSignal,
        status: &Arc<Mutex<TerminalSurfaceProbeStatus>>,
        mut failure_injection: NativeProbeFailureInjection,
        content: TerminalSurfaceContent,
    ) -> WorkerCompletion {
        let mut outcome_guard = WorkerOutcomeGuard::new(signal);
        let initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if let Err(error) = initialized.ok() {
            let completion = WorkerCompletion::NoSurfaceAfterInitFailure(format!(
                "native terminal surface COM initialization failed: {error}"
            ));
            publish_worker_completion(status, &mut outcome_guard, &completion);
            return completion;
        }

        let completion = {
            let hwnd = HWND(hwnd_bits as *mut core::ffi::c_void);
            let worker = if failure_injection.fail_now(NativeProbeFailpoint::Init) {
                Err(injected_failure(NativeProbeFailpoint::Init))
            } else {
                ProbeWorker::new(hwnd, failure_injection, content)
            };
            match worker {
                Ok(mut worker) => {
                    set_status(status, TerminalSurfaceProbeStatus::Active);
                    let run_error = worker
                        .run(signal)
                        .err()
                        .map(|error| format!("native terminal surface worker run failed: {error}"));
                    if let Some(error) = &run_error {
                        // Publish fallback eligibility before teardown. A real
                        // device-loss path may block inside a DComp wait while
                        // releasing resources; callers must already reject new
                        // frames and observe WorkerExited during that barrier.
                        outcome_guard.outcome = WorkerOutcome::Failed;
                        signal.set_worker_outcome(WorkerOutcome::Failed);
                        fail(status, error.clone());
                    }
                    match worker.teardown() {
                        Ok(()) => WorkerCompletion::SurfaceTornDown { run_error },
                        Err(error) => WorkerCompletion::TeardownFailed {
                            run_error,
                            teardown_error: format!(
                                "native terminal surface teardown barrier failed: {error}"
                            ),
                        },
                    }
                }
                Err(error) => WorkerCompletion::NoSurfaceAfterInitFailure(format!(
                    "native terminal surface initialization failed: {error}"
                )),
            }
        };

        unsafe { CoUninitialize() };
        publish_worker_completion(status, &mut outcome_guard, &completion);
        completion
    }

    fn publish_worker_completion(
        status: &Mutex<TerminalSurfaceProbeStatus>,
        outcome_guard: &mut WorkerOutcomeGuard<'_>,
        completion: &WorkerCompletion,
    ) {
        outcome_guard.outcome = completion.worker_outcome();
        match completion.status() {
            TerminalSurfaceProbeStatus::Failed(error) => fail(status, error),
            status_value => set_status(status, status_value),
        }
    }

    fn set_status(status: &Mutex<TerminalSurfaceProbeStatus>, value: TerminalSurfaceProbeStatus) {
        *status
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = value;
    }

    fn fail(status: &Mutex<TerminalSurfaceProbeStatus>, error: String) {
        eprintln!("[muxdock-platform] native terminal surface disabled: {error}");
        set_status(status, TerminalSurfaceProbeStatus::Failed(error));
    }

    #[derive(Default)]
    struct NativeUploadStats {
        atlas_full: u64,
        atlas_regions: u64,
        atlas_bytes: u64,
        instance_writes: u64,
        instance_bytes: u64,
        uniform_writes: u64,
    }

    struct TerminalRenderer {
        vertex_shader: ID3D11VertexShader,
        pixel_shader: ID3D11PixelShader,
        input_layout: ID3D11InputLayout,
        blend_state: ID3D11BlendState,
        uniform_buffer: ID3D11Buffer,
        instance_buffer: Option<ID3D11Buffer>,
        instance_capacity: u32,
        last_instances: Vec<muxdock_render::Quad>,
        last_uniforms: Option<muxdock_render::Uniforms>,
        atlas_texture: Option<ID3D11Texture2D>,
        atlas_view: Option<ID3D11ShaderResourceView>,
        atlas_version: Option<u64>,
        atlas_size: (u32, u32),
        uploads: NativeUploadStats,
    }

    impl TerminalRenderer {
        fn new(device: &ID3D11Device) -> windows::core::Result<Self> {
            let source = include_str!("terminal_surface.hlsl");
            let vertex_bytecode = compile_shader(source, b"vs_main\0", b"vs_5_0\0")?;
            let pixel_bytecode = compile_shader(source, b"ps_main\0", b"ps_5_0\0")?;

            let mut vertex_shader = None;
            let mut pixel_shader = None;
            unsafe {
                device.CreateVertexShader(
                    &vertex_bytecode,
                    None::<&ID3D11ClassLinkage>,
                    Some(&raw mut vertex_shader),
                )?;
                device.CreatePixelShader(
                    &pixel_bytecode,
                    None::<&ID3D11ClassLinkage>,
                    Some(&raw mut pixel_shader),
                )?;
            }
            let vertex_shader = vertex_shader.ok_or_else(missing_output)?;
            let pixel_shader = pixel_shader.ok_or_else(missing_output)?;

            let elements = [
                input_element(b"INSTANCE_POSITION\0", DXGI_FORMAT_R32G32_SINT, 0),
                input_element(b"INSTANCE_SIZE\0", DXGI_FORMAT_R32G32_UINT, 8),
                input_element(b"INSTANCE_TEXCOORD\0", DXGI_FORMAT_R32G32_UINT, 16),
                input_element(b"INSTANCE_COLOR\0", DXGI_FORMAT_R32G32B32A32_FLOAT, 24),
                input_element(b"INSTANCE_FLAGS_KIND\0", DXGI_FORMAT_R32G32_UINT, 40),
            ];
            let mut input_layout = None;
            unsafe {
                device.CreateInputLayout(
                    &elements,
                    &vertex_bytecode,
                    Some(&raw mut input_layout),
                )?;
            }
            let input_layout = input_layout.ok_or_else(missing_output)?;

            let target_blend = D3D11_RENDER_TARGET_BLEND_DESC {
                BlendEnable: true.into(),
                SrcBlend: D3D11_BLEND_SRC_ALPHA,
                DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
                BlendOp: D3D11_BLEND_OP_ADD,
                SrcBlendAlpha: D3D11_BLEND_ONE,
                DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
                BlendOpAlpha: D3D11_BLEND_OP_ADD,
                RenderTargetWriteMask: u8::try_from(D3D11_COLOR_WRITE_ENABLE_ALL.0)
                    .map_err(|_| missing_output())?,
            };
            let mut blend_desc = D3D11_BLEND_DESC::default();
            blend_desc.RenderTarget[0] = target_blend;
            let mut blend_state = None;
            unsafe {
                device.CreateBlendState(&raw const blend_desc, Some(&raw mut blend_state))?;
            }
            let blend_state = blend_state.ok_or_else(missing_output)?;

            let uniform_buffer = create_buffer(
                device,
                u32::try_from(std::mem::size_of::<muxdock_render::Uniforms>())
                    .map_err(|_| missing_output())?,
                D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            )?;

            Ok(Self {
                vertex_shader,
                pixel_shader,
                input_layout,
                blend_state,
                uniform_buffer,
                instance_buffer: None,
                instance_capacity: 0,
                last_instances: Vec::new(),
                last_uniforms: None,
                atlas_texture: None,
                atlas_view: None,
                atlas_version: None,
                atlas_size: (0, 0),
                uploads: NativeUploadStats::default(),
            })
        }

        fn render(
            &mut self,
            device: &ID3D11Device,
            context: &ID3D11DeviceContext,
            swap_chain: &IDXGISwapChain1,
            frame: &super::OwnedTerminalFrame,
            width: u32,
            height: u32,
        ) -> windows::core::Result<()> {
            self.update_atlas(device, context, &frame.atlas)?;
            self.update_instances(device, context, &frame.instances)?;
            if self.last_uniforms != Some(frame.uniforms) {
                unsafe {
                    context.UpdateSubresource(
                        &self.uniform_buffer,
                        0,
                        None,
                        bytemuck::bytes_of(&frame.uniforms).as_ptr().cast(),
                        0,
                        0,
                    );
                }
                self.last_uniforms = Some(frame.uniforms);
                self.uploads.uniform_writes += 1;
            }

            let texture = unsafe { swap_chain.GetBuffer::<ID3D11Texture2D>(0)? };
            let mut target = None;
            unsafe {
                device.CreateRenderTargetView(&texture, None, Some(&raw mut target))?;
            }
            let target = target.ok_or_else(missing_output)?;
            unsafe {
                context.ClearRenderTargetView(&target, &premultiplied_color(frame.background));
                context.OMSetRenderTargets(
                    Some(&[Some(target)]),
                    None::<&windows::Win32::Graphics::Direct3D11::ID3D11DepthStencilView>,
                );
                context.OMSetBlendState(&self.blend_state, None, u32::MAX);
                context.RSSetViewports(Some(&[D3D11_VIEWPORT {
                    TopLeftX: 0.0,
                    TopLeftY: 0.0,
                    #[allow(clippy::cast_precision_loss)]
                    Width: width as f32,
                    #[allow(clippy::cast_precision_loss)]
                    Height: height as f32,
                    MinDepth: 0.0,
                    MaxDepth: 1.0,
                }]));
                context.IASetInputLayout(&self.input_layout);
                context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
                context.VSSetShader(&self.vertex_shader, None);
                context.PSSetShader(&self.pixel_shader, None);
                let constants = [Some(self.uniform_buffer.clone())];
                context.VSSetConstantBuffers(0, Some(&constants));
                context.PSSetConstantBuffers(0, Some(&constants));
                context.PSSetShaderResources(0, Some(std::slice::from_ref(&self.atlas_view)));
            }

            if let Some(instance_buffer) = &self.instance_buffer
                && !frame.instances.is_empty()
            {
                let buffers = [Some(instance_buffer.clone())];
                let stride = u32::try_from(std::mem::size_of::<muxdock_render::Quad>())
                    .map_err(|_| missing_output())?;
                let offset = 0;
                unsafe {
                    context.IASetVertexBuffers(
                        0,
                        1,
                        Some(buffers.as_ptr()),
                        Some(&raw const stride),
                        Some(&raw const offset),
                    );
                    context.DrawInstanced(
                        4,
                        u32::try_from(frame.instances.len()).map_err(|_| missing_output())?,
                        0,
                        0,
                    );
                }
            }
            Ok(())
        }

        fn update_atlas(
            &mut self,
            device: &ID3D11Device,
            context: &ID3D11DeviceContext,
            atlas: &super::OwnedTerminalAtlas,
        ) -> windows::core::Result<()> {
            if self.atlas_version == Some(atlas.version)
                && self.atlas_size == (atlas.width, atlas.height)
            {
                return Ok(());
            }
            let expected = usize::try_from(atlas.bytes_per_row)
                .ok()
                .and_then(|pitch| {
                    usize::try_from(atlas.height)
                        .ok()
                        .and_then(|rows| pitch.checked_mul(rows))
                })
                .ok_or_else(missing_output)?;
            let minimum_pitch = atlas.width.checked_mul(4).ok_or_else(missing_output)?;
            if atlas.pixels.len() != expected
                || atlas.width == 0
                || atlas.height == 0
                || atlas.bytes_per_row < minimum_pitch
            {
                return Err(missing_output());
            }

            unsafe {
                // Avoid binding/update hazards when the same atlas allocation
                // survives into a later frame.
                context.PSSetShaderResources(0, Some(&[None]));
            }
            if self.atlas_size != (atlas.width, atlas.height) {
                let descriptor = D3D11_TEXTURE2D_DESC {
                    Width: atlas.width,
                    Height: atlas.height,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                };
                let initial = D3D11_SUBRESOURCE_DATA {
                    pSysMem: atlas.pixels.as_ptr().cast(),
                    SysMemPitch: atlas.bytes_per_row,
                    SysMemSlicePitch: 0,
                };
                let mut texture = None;
                unsafe {
                    device.CreateTexture2D(
                        &raw const descriptor,
                        Some(&raw const initial),
                        Some(&raw mut texture),
                    )?;
                }
                let texture = texture.ok_or_else(missing_output)?;
                let mut view = None;
                unsafe {
                    device.CreateShaderResourceView(&texture, None, Some(&raw mut view))?;
                }
                self.atlas_texture = Some(texture);
                self.atlas_view = Some(view.ok_or_else(missing_output)?);
                self.atlas_size = (atlas.width, atlas.height);
                self.uploads.atlas_full += 1;
                self.uploads.atlas_bytes += expected as u64;
            } else if let Some(texture) = &self.atlas_texture {
                let region = atlas.region_since(self.atlas_version, self.atlas_size);
                let destination = region.map(|rect| D3D11_BOX {
                    left: u32::from(rect.x),
                    top: u32::from(rect.y),
                    front: 0,
                    right: u32::from(rect.x) + u32::from(rect.w),
                    bottom: u32::from(rect.y) + u32::from(rect.h),
                    back: 1,
                });
                let offset = region.map_or(0, |rect| {
                    usize::from(rect.y) * atlas.bytes_per_row as usize + usize::from(rect.x) * 4
                });
                if let Some(rect) = region {
                    self.uploads.atlas_regions += 1;
                    self.uploads.atlas_bytes += u64::from(rect.w) * u64::from(rect.h) * 4;
                } else {
                    self.uploads.atlas_full += 1;
                    self.uploads.atlas_bytes += expected as u64;
                }
                unsafe {
                    context.UpdateSubresource(
                        texture,
                        0,
                        destination.as_ref().map(std::ptr::from_ref),
                        atlas.pixels[offset..].as_ptr().cast(),
                        atlas.bytes_per_row,
                        0,
                    );
                }
            } else {
                return Err(missing_output());
            }
            self.atlas_version = Some(atlas.version);
            Ok(())
        }

        fn update_instances(
            &mut self,
            device: &ID3D11Device,
            context: &ID3D11DeviceContext,
            instances: &[muxdock_render::Quad],
        ) -> windows::core::Result<()> {
            let count = u32::try_from(instances.len()).map_err(|_| missing_output())?;
            if count == 0 {
                self.last_instances.clear();
                return Ok(());
            }
            let grew = self.instance_buffer.is_none() || count > self.instance_capacity;
            if grew {
                let capacity = count.max(self.instance_capacity.saturating_mul(2)).max(256);
                let stride = u32::try_from(std::mem::size_of::<muxdock_render::Quad>())
                    .map_err(|_| missing_output())?;
                let byte_width = capacity.checked_mul(stride).ok_or_else(missing_output)?;
                self.instance_buffer = Some(create_buffer(
                    device,
                    byte_width,
                    D3D11_BIND_VERTEX_BUFFER.0 as u32,
                )?);
                self.instance_capacity = capacity;
            }
            let Some(buffer) = &self.instance_buffer else {
                return Err(missing_output());
            };
            let changed = if grew {
                Some(0..instances.len())
            } else {
                muxdock_render::cell_shader::changed_instance_range(&self.last_instances, instances)
            };
            let Some(changed) = changed else {
                return Ok(());
            };
            if !changed.is_empty() {
                let stride = std::mem::size_of::<muxdock_render::Quad>();
                let destination = D3D11_BOX {
                    left: u32::try_from(changed.start * stride).map_err(|_| missing_output())?,
                    top: 0,
                    front: 0,
                    right: u32::try_from(changed.end * stride).map_err(|_| missing_output())?,
                    bottom: 1,
                    back: 1,
                };
                let source = bytemuck::cast_slice::<_, u8>(&instances[changed]);
                self.uploads.instance_writes += 1;
                self.uploads.instance_bytes += source.len() as u64;
                unsafe {
                    context.UpdateSubresource(
                        buffer,
                        0,
                        Some(&raw const destination),
                        source.as_ptr().cast(),
                        0,
                        0,
                    );
                }
            }
            self.last_instances.clear();
            self.last_instances.extend_from_slice(instances);
            Ok(())
        }
    }

    impl Drop for TerminalRenderer {
        fn drop(&mut self) {
            if std::env::var_os("MUXDOCK_DEBUG").is_some() {
                eprintln!(
                    "[muxdock-platform] native upload totals: atlas_full={} atlas_regions={} atlas_bytes={} instance_writes={} instance_bytes={} uniform_writes={}",
                    self.uploads.atlas_full,
                    self.uploads.atlas_regions,
                    self.uploads.atlas_bytes,
                    self.uploads.instance_writes,
                    self.uploads.instance_bytes,
                    self.uploads.uniform_writes,
                );
            }
        }
    }

    fn compile_shader(
        source: &str,
        entry: &'static [u8],
        target: &'static [u8],
    ) -> windows::core::Result<Vec<u8>> {
        let mut code: Option<ID3DBlob> = None;
        let mut errors: Option<ID3DBlob> = None;
        let result = unsafe {
            D3DCompile(
                source.as_ptr().cast(),
                source.len(),
                PCSTR::null(),
                None,
                None::<&ID3DInclude>,
                PCSTR(entry.as_ptr()),
                PCSTR(target.as_ptr()),
                D3DCOMPILE_ENABLE_STRICTNESS | D3DCOMPILE_OPTIMIZATION_LEVEL3,
                0,
                &raw mut code,
                Some(&raw mut errors),
            )
        };
        if let Err(error) = result {
            if let Some(errors) = errors {
                let message = unsafe {
                    std::slice::from_raw_parts(
                        errors.GetBufferPointer().cast::<u8>(),
                        errors.GetBufferSize(),
                    )
                };
                eprintln!(
                    "[muxdock-platform] native terminal HLSL compile failed: {}",
                    String::from_utf8_lossy(message)
                );
            }
            return Err(error);
        }
        let code = code.ok_or_else(missing_output)?;
        let bytes = unsafe {
            std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize())
        };
        Ok(bytes.to_vec())
    }

    fn input_element(
        semantic: &'static [u8],
        format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT,
        offset: u32,
    ) -> D3D11_INPUT_ELEMENT_DESC {
        D3D11_INPUT_ELEMENT_DESC {
            SemanticName: PCSTR(semantic.as_ptr()),
            SemanticIndex: 0,
            Format: format,
            InputSlot: 0,
            AlignedByteOffset: offset,
            InputSlotClass: D3D11_INPUT_PER_INSTANCE_DATA,
            InstanceDataStepRate: 1,
        }
    }

    fn create_buffer(
        device: &ID3D11Device,
        byte_width: u32,
        bind_flags: u32,
    ) -> windows::core::Result<ID3D11Buffer> {
        if byte_width == 0 {
            return Err(missing_output());
        }
        let descriptor = D3D11_BUFFER_DESC {
            ByteWidth: byte_width,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: bind_flags,
            CPUAccessFlags: 0,
            MiscFlags: 0,
            StructureByteStride: 0,
        };
        let mut buffer = None;
        unsafe {
            device.CreateBuffer(&raw const descriptor, None, Some(&raw mut buffer))?;
        }
        buffer.ok_or_else(missing_output)
    }

    struct ProbeWorker {
        hwnd: HWND,
        device: ID3D11Device,
        context: ID3D11DeviceContext,
        swap_chain: IDXGISwapChain1,
        dcomp: IDCompositionDevice,
        target: IDCompositionTarget,
        visual: IDCompositionVisual,
        rect: Option<PhysicalPaneRect>,
        swap_size: (u32, u32),
        root_attached: bool,
        content_attached: bool,
        content: TerminalSurfaceContent,
        terminal_renderer: Option<TerminalRenderer>,
        failure_injection: NativeProbeFailureInjection,
    }

    impl ProbeWorker {
        fn new(
            hwnd: HWND,
            failure_injection: NativeProbeFailureInjection,
            content: TerminalSurfaceContent,
        ) -> windows::core::Result<Self> {
            let mut device = None;
            let mut device_context = None;
            let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_SINGLETHREADED;

            unsafe {
                D3D11CreateDevice(
                    None::<&IDXGIAdapter>,
                    D3D_DRIVER_TYPE_HARDWARE,
                    HMODULE::default(),
                    flags,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&raw mut device),
                    None,
                    Some(&raw mut device_context),
                )?;
            }

            let device = device.ok_or_else(missing_output)?;
            let device_context = device_context.ok_or_else(missing_output)?;
            let dxgi_device: IDXGIDevice = device.cast()?;
            let dxgi_device1: IDXGIDevice1 = dxgi_device.cast()?;
            unsafe {
                dxgi_device1.SetMaximumFrameLatency(1)?;
            }
            let adapter = unsafe { dxgi_device.GetAdapter()? };
            let factory: IDXGIFactory2 = unsafe { adapter.GetParent()? };
            let descriptor = DXGI_SWAP_CHAIN_DESC1 {
                Width: 1,
                Height: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Stereo: false.into(),
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                Flags: 0,
            };
            let swap_chain = unsafe {
                factory.CreateSwapChainForComposition(
                    &device,
                    &raw const descriptor,
                    None::<&IDXGIOutput>,
                )?
            };
            let dcomp: IDCompositionDevice = unsafe { DCompositionCreateDevice(&dxgi_device)? };
            // The below-child layer still composes above pixels presented directly to the
            // HWND. MuxDock has no pane child HWNDs, so this overlays iced without adding
            // focus, input, or IME ownership.
            let target = unsafe { dcomp.CreateTargetForHwnd(hwnd, false)? };
            let visual = unsafe { dcomp.CreateVisual()? };
            let terminal_renderer = if content == TerminalSurfaceContent::Terminal {
                eprintln!(
                    "[muxdock-platform] native terminal surface content=terminal (portable renderer remains active)"
                );
                Some(TerminalRenderer::new(&device)?)
            } else {
                None
            };

            Ok(Self {
                hwnd,
                device,
                context: device_context,
                swap_chain,
                dcomp,
                target,
                visual,
                rect: None,
                swap_size: (1, 1),
                root_attached: false,
                content_attached: false,
                content,
                terminal_renderer,
                failure_injection,
            })
        }

        fn run(&mut self, signal: &ProbeSignal) -> windows::core::Result<()> {
            loop {
                let requested = signal.wait_for_request();
                if requested.control.shutdown {
                    return Ok(());
                }
                self.apply(signal, &requested)?;
            }
        }

        fn inject_failure(&mut self, point: NativeProbeFailpoint) -> windows::core::Result<()> {
            if self.failure_injection.fail_now(point) {
                Err(injected_failure(point))
            } else {
                Ok(())
            }
        }

        fn apply(
            &mut self,
            signal: &ProbeSignal,
            requested: &super::WorkerRequest,
        ) -> windows::core::Result<()> {
            let control = requested.control;
            if !signal.is_current(control.revision) {
                self.detach_root_and_wait()?;
                return Ok(());
            }
            if !control.visible {
                self.detach_root_and_wait()?;
                let _ = signal
                    .acknowledge_if_current(control.revision, super::AppliedVisibility::Hidden);
                return Ok(());
            }
            let Some(rect) = control.geometry else {
                self.detach_root_and_wait()?;
                let _ = signal.acknowledge_clipped_hidden_if_current(
                    control.revision,
                    requested
                        .frame
                        .as_deref()
                        .map(|frame| (frame.permit_generation, frame.sequence)),
                );
                return Ok(());
            };
            if self.content == TerminalSurfaceContent::Terminal && requested.frame.is_none() {
                self.detach_root_and_wait()?;
                let _ = signal.acknowledge_clipped_hidden_if_current(control.revision, None);
                return Ok(());
            }
            self.show_at(signal, control.revision, rect, requested.frame.as_deref())
        }

        fn show_at(
            &mut self,
            signal: &ProbeSignal,
            revision: u64,
            requested_rect: PhysicalPaneRect,
            frame: Option<&super::OwnedTerminalFrame>,
        ) -> windows::core::Result<()> {
            let Some(rect) = self.client_clipped_rect(requested_rect)? else {
                self.detach_root_and_wait()?;
                let _ = signal.acknowledge_clipped_hidden_if_current(
                    revision,
                    frame.map(|frame| (frame.permit_generation, frame.sequence)),
                );
                return Ok(());
            };
            if self.content == TerminalSurfaceContent::Terminal && rect != requested_rect {
                // The frame uniforms and every instance are relative to the
                // submitted pane. Rendering them into a smaller, newly clipped
                // swapchain would scale or replay the wrong source origin.
                // Keep portable pixels until iced submits fresh exact geometry.
                self.detach_root_and_wait()?;
                let _ = signal.acknowledge_clipped_hidden_if_current(
                    revision,
                    frame.map(|frame| (frame.permit_generation, frame.sequence)),
                );
                return Ok(());
            }

            let geometry_changed = self.rect != Some(rect);
            let position_changed = self
                .rect
                .is_some_and(|previous| previous.x != rect.x || previous.y != rect.y);
            if position_changed && self.root_attached {
                // DComp offsets do not take effect until Commit. Detach the old
                // committed position before drawing/presenting a same-sized
                // buffer, otherwise fresh pixels can flash at the old pane.
                self.detach_root_and_wait()?;
                let permit_is_current = frame.is_none_or(|frame| {
                    signal.is_current_permit(revision, frame.permit_generation)
                });
                if !signal.is_current(revision) || !permit_is_current {
                    return Ok(());
                }
            }

            let size_changed = self.swap_size != (rect.width, rect.height);
            if size_changed {
                // Never leave newly allocated, not-yet-presented buffers above
                // the portable terminal during ResizeBuffers or its failures.
                self.detach_content_and_wait()?;
                if !signal.is_current(revision) {
                    return Ok(());
                }
                self.inject_failure(NativeProbeFailpoint::ResizeBuffers)?;
                unsafe {
                    self.swap_chain.ResizeBuffers(
                        2,
                        rect.width,
                        rect.height,
                        DXGI_FORMAT_B8G8R8A8_UNORM,
                        DXGI_SWAP_CHAIN_FLAG(0),
                    )?;
                }
                self.swap_size = (rect.width, rect.height);
                self.context_barrier();
            }

            if geometry_changed {
                unsafe {
                    self.visual.SetOffsetX2(physical_offset(rect.x))?;
                    self.visual.SetOffsetY2(physical_offset(rect.y))?;
                }
            }
            let permit_is_current = frame
                .is_none_or(|frame| signal.is_current_permit(revision, frame.permit_generation));
            if !signal.is_current(revision) || !permit_is_current {
                self.detach_root_and_wait()?;
                return Ok(());
            }
            if let Some(frame) = frame {
                let Some(renderer) = self.terminal_renderer.as_mut() else {
                    return Err(missing_output());
                };
                renderer.render(
                    &self.device,
                    &self.context,
                    &self.swap_chain,
                    frame,
                    rect.width,
                    rect.height,
                )?;
                // Rendering can include a large atlas/instance upload. A hide,
                // owner handoff, or control replacement during that work must
                // suppress Present rather than reveal revoked pixels.
                if !signal.is_current_permit(revision, frame.permit_generation) {
                    self.detach_root_and_wait()?;
                    return Ok(());
                }
                self.inject_failure(NativeProbeFailpoint::DeviceLost)?;
                self.inject_failure(NativeProbeFailpoint::Present)?;
                present(&self.swap_chain)?;
            } else if size_changed || !self.root_attached {
                self.clear_and_present()?;
            }
            let frame_permit_is_current = frame
                .is_none_or(|frame| signal.is_current_permit(revision, frame.permit_generation));
            if !signal.is_current(revision) || !frame_permit_is_current {
                self.detach_root_and_wait()?;
                return Ok(());
            }
            self.finish_show(signal, revision, rect, frame, geometry_changed)
        }

        fn finish_show(
            &mut self,
            signal: &ProbeSignal,
            revision: u64,
            rect: PhysicalPaneRect,
            frame: Option<&super::OwnedTerminalFrame>,
            geometry_changed: bool,
        ) -> windows::core::Result<()> {
            self.rect = Some(rect);
            let newly_attached =
                if geometry_changed || !self.root_attached || !self.content_attached {
                    let attached = self.attach_root_commit()?;
                    if !signal.is_current(revision) {
                        self.detach_root_and_wait()?;
                        return Ok(());
                    }
                    self.wait_for_commit()?;
                    attached
                } else {
                    false
                };
            let acknowledged = frame.map_or_else(
                || signal.acknowledge_if_current(revision, super::AppliedVisibility::Visible),
                |frame| {
                    signal.acknowledge_presented_frame_if_current_permit(
                        revision,
                        frame.permit_generation,
                        frame.sequence,
                    )
                },
            );
            if acknowledged {
                if newly_attached {
                    eprintln!(
                        "[muxdock-platform] native terminal surface visible at {},{} {}x{} physical px",
                        rect.x, rect.y, rect.width, rect.height
                    );
                }
                return Ok(());
            }

            let permit_still_current = frame
                .is_none_or(|frame| signal.is_current_permit(revision, frame.permit_generation));
            if !signal.is_current(revision) || !permit_still_current {
                self.detach_root_and_wait()?;
            }
            Ok(())
        }

        fn client_clipped_rect(
            &self,
            rect: PhysicalPaneRect,
        ) -> windows::core::Result<Option<PhysicalPaneRect>> {
            let mut client = RECT::default();
            unsafe { GetClientRect(self.hwnd, &raw mut client) }?;
            let width = u32::try_from(client.right.saturating_sub(client.left)).unwrap_or(0);
            let height = u32::try_from(client.bottom.saturating_sub(client.top)).unwrap_or(0);
            if self.rect.is_none() {
                eprintln!(
                    "[muxdock-platform] native terminal surface client={width}x{height} physical px"
                );
            }

            Ok(rect.clipped_to(width, height))
        }

        fn attach_root_commit(&mut self) -> windows::core::Result<bool> {
            let newly_attached = !self.root_attached;
            unsafe {
                if !self.content_attached {
                    self.visual.SetContent(&self.swap_chain)?;
                    self.content_attached = true;
                }
                if !self.root_attached {
                    self.target.SetRoot(&self.visual)?;
                    self.root_attached = true;
                }
            }
            self.commit()?;
            Ok(newly_attached)
        }

        fn commit(&mut self) -> windows::core::Result<()> {
            self.inject_failure(NativeProbeFailpoint::Commit)?;
            unsafe { self.dcomp.Commit() }
        }

        fn wait_for_commit(&mut self) -> windows::core::Result<()> {
            self.inject_failure(NativeProbeFailpoint::Wait)?;
            unsafe { self.dcomp.WaitForCommitCompletion() }
        }

        fn detach_root_and_wait(&mut self) -> windows::core::Result<()> {
            if !self.root_attached {
                return Ok(());
            }
            unsafe {
                self.target.SetRoot(None::<&IDCompositionVisual>)?;
            }
            self.commit()?;
            self.wait_for_commit()?;
            self.root_attached = false;
            Ok(())
        }

        fn detach_content_and_wait(&mut self) -> windows::core::Result<()> {
            let root = unsafe { self.target.SetRoot(None::<&IDCompositionVisual>) };
            let content = unsafe { self.visual.SetContent(None::<&IUnknown>) };
            let commit = self.commit();
            let wait = if commit.is_ok() {
                self.wait_for_commit()
            } else {
                Ok(())
            };
            if root.is_ok() {
                self.root_attached = false;
            }
            if content.is_ok() {
                self.content_attached = false;
            }
            self.context_barrier();
            root.and(content).and(commit).and(wait)
        }

        fn teardown(mut self) -> windows::core::Result<()> {
            // Evaluate every release barrier even when an earlier operation
            // failed, then report the first failure to the lifecycle status.
            let root = unsafe { self.target.SetRoot(None::<&IDCompositionVisual>) };
            let content = unsafe { self.visual.SetContent(None::<&IUnknown>) };
            let commit = self.commit();
            let wait = if commit.is_ok() {
                self.wait_for_commit()
            } else {
                Ok(())
            };
            self.context_barrier();

            let Self {
                device,
                context,
                swap_chain,
                dcomp,
                target,
                visual,
                ..
            } = self;
            drop(target);
            drop(visual);
            drop(swap_chain);
            drop(dcomp);
            drop(context);
            drop(device);

            root.and(content).and(commit).and(wait)
        }

        fn context_barrier(&self) {
            unsafe {
                self.context.ClearState();
                self.context.Flush();
            }
        }

        fn clear_and_present(&mut self) -> windows::core::Result<()> {
            // Premultiplied translucent blue: visually obvious, yet the live
            // portable terminal underneath remains inspectable during Phase 0.
            const COLOR: [f32; 4] = [0.03, 0.08, 0.18, 0.35];

            let texture = unsafe { self.swap_chain.GetBuffer::<ID3D11Texture2D>(0)? };
            let mut view: Option<ID3D11RenderTargetView> = None;
            unsafe {
                self.device
                    .CreateRenderTargetView(&texture, None, Some(&raw mut view))?;
            }
            let view = view.ok_or_else(missing_output)?;

            unsafe {
                self.context.ClearRenderTargetView(&view, &COLOR);
            }
            self.inject_failure(NativeProbeFailpoint::DeviceLost)?;
            self.inject_failure(NativeProbeFailpoint::Present)?;
            present(&self.swap_chain)
        }
    }

    fn present(swap_chain: &IDXGISwapChain1) -> windows::core::Result<()> {
        unsafe {
            let parameters = DXGI_PRESENT_PARAMETERS::default();
            swap_chain
                .Present1(1, DXGI_PRESENT(0), &raw const parameters)
                .ok()
        }
    }

    // DirectComposition's scalar offset API is f32 pixels. Real client-area
    // coordinates are well inside the exactly representable integer range.
    #[allow(clippy::cast_precision_loss)]
    fn physical_offset(pixel: u32) -> f32 {
        pixel as f32
    }

    fn missing_output() -> WindowsError {
        WindowsError::from_hresult(E_UNEXPECTED)
    }

    fn injected_failure(point: NativeProbeFailpoint) -> WindowsError {
        let hresult = if point == NativeProbeFailpoint::DeviceLost {
            DXGI_ERROR_DEVICE_REMOVED
        } else {
            E_UNEXPECTED
        };
        WindowsError::from_hresult(hresult)
    }

    #[cfg(test)]
    mod upload_tests {
        use super::*;
        use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
        use windows::Win32::Graphics::Direct3D11::{
            D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_USAGE_STAGING,
        };

        fn warp_device() -> windows::core::Result<(ID3D11Device, ID3D11DeviceContext)> {
            let mut device = None;
            let mut context = None;
            unsafe {
                D3D11CreateDevice(
                    None::<&IDXGIAdapter>,
                    D3D_DRIVER_TYPE_WARP,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&raw mut device),
                    None,
                    Some(&raw mut context),
                )?;
            }
            Ok((
                device.ok_or_else(missing_output)?,
                context.ok_or_else(missing_output)?,
            ))
        }

        fn read_texture(
            device: &ID3D11Device,
            context: &ID3D11DeviceContext,
            texture: &ID3D11Texture2D,
        ) -> windows::core::Result<Vec<u8>> {
            let mut descriptor = D3D11_TEXTURE2D_DESC::default();
            unsafe {
                texture.GetDesc(&raw mut descriptor);
            }
            descriptor.Usage = D3D11_USAGE_STAGING;
            descriptor.BindFlags = 0;
            descriptor.CPUAccessFlags =
                u32::try_from(D3D11_CPU_ACCESS_READ.0).map_err(|_| missing_output())?;
            let mut staging = None;
            unsafe {
                device.CreateTexture2D(&raw const descriptor, None, Some(&raw mut staging))?;
            }
            let staging = staging.ok_or_else(missing_output)?;
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            unsafe {
                context.CopyResource(&staging, texture);
                context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&raw mut mapped))?;
            }
            let row_bytes = descriptor.Width as usize * 4;
            let mut result = vec![0; row_bytes * descriptor.Height as usize];
            for (row, destination) in result.chunks_exact_mut(row_bytes).enumerate() {
                let source = unsafe {
                    std::slice::from_raw_parts(
                        mapped
                            .pData
                            .cast::<u8>()
                            .add(row * mapped.RowPitch as usize),
                        row_bytes,
                    )
                };
                destination.copy_from_slice(source);
            }
            unsafe {
                context.Unmap(&staging, 0);
            }
            Ok(result)
        }

        #[test]
        fn native_d3d11_atlas_patch_and_skipped_base_read_back_exact_pixels()
        -> windows::core::Result<()> {
            let (device, context) = warp_device()?;
            let mut renderer = TerminalRenderer::new(&device)?;
            let mut atlas =
                muxdock_render::GlyphAtlas::new(20, 40).map_err(|_| missing_output())?;
            let insert = |atlas: &mut muxdock_render::GlyphAtlas, id, width, value| {
                atlas
                    .insert(
                        muxdock_render::GlyphKey {
                            glyph_id: id,
                            font_face_id: 0,
                            font_size_px: 16,
                            cell_span: 1,
                        },
                        width,
                        8,
                        [0, 0],
                        &vec![value; usize::from(width) * 8 * 4],
                    )
                    .map(|_| ())
            };
            insert(&mut atlas, 1, 20, 0x11).map_err(|_| missing_output())?;
            insert(&mut atlas, 2, 4, 0x22).map_err(|_| missing_output())?;
            let first = super::super::OwnedTerminalAtlas::snapshot(&atlas, None);
            renderer.update_atlas(&device, &context, &first)?;
            insert(&mut atlas, 3, 5, 0x33).map_err(|_| missing_output())?;
            let second = super::super::OwnedTerminalAtlas::snapshot(&atlas, Some(&first));
            renderer.update_atlas(&device, &context, &second)?;
            assert_eq!(
                read_texture(
                    &device,
                    &context,
                    renderer.atlas_texture.as_ref().ok_or_else(missing_output)?
                )?,
                &*second.pixels
            );
            assert_eq!(renderer.uploads.atlas_regions, 1);
            insert(&mut atlas, 4, 4, 0x44).map_err(|_| missing_output())?;
            let skipped = super::super::OwnedTerminalAtlas::snapshot(&atlas, Some(&second));
            insert(&mut atlas, 5, 4, 0x55).map_err(|_| missing_output())?;
            let last = super::super::OwnedTerminalAtlas::snapshot(&atlas, Some(&skipped));
            renderer.update_atlas(&device, &context, &last)?;
            assert_eq!(renderer.uploads.atlas_full, 2);
            assert_eq!(
                read_texture(
                    &device,
                    &context,
                    renderer.atlas_texture.as_ref().ok_or_else(missing_output)?
                )?,
                &*last.pixels
            );
            atlas.reset();
            let reset = super::super::OwnedTerminalAtlas::snapshot(&atlas, Some(&last));
            renderer.update_atlas(&device, &context, &reset)?;
            assert_eq!(
                read_texture(
                    &device,
                    &context,
                    renderer.atlas_texture.as_ref().ok_or_else(missing_output)?
                )?,
                &*reset.pixels
            );
            assert_eq!(renderer.uploads.atlas_full, 3);
            Ok(())
        }

        fn read_buffer(
            device: &ID3D11Device,
            context: &ID3D11DeviceContext,
            buffer: &ID3D11Buffer,
            bytes: usize,
        ) -> windows::core::Result<Vec<u8>> {
            let mut descriptor = D3D11_BUFFER_DESC::default();
            unsafe {
                buffer.GetDesc(&raw mut descriptor);
            }
            descriptor.Usage = D3D11_USAGE_STAGING;
            descriptor.BindFlags = 0;
            descriptor.CPUAccessFlags =
                u32::try_from(D3D11_CPU_ACCESS_READ.0).map_err(|_| missing_output())?;
            let mut staging = None;
            unsafe {
                device.CreateBuffer(&raw const descriptor, None, Some(&raw mut staging))?;
            }
            let staging = staging.ok_or_else(missing_output)?;
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            unsafe {
                context.CopyResource(&staging, buffer);
                context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&raw mut mapped))?;
            }
            let result =
                unsafe { std::slice::from_raw_parts(mapped.pData.cast::<u8>(), bytes).to_vec() };
            unsafe {
                context.Unmap(&staging, 0);
            }
            Ok(result)
        }

        #[test]
        fn native_d3d11_instance_ranges_read_back_exact_order() -> windows::core::Result<()> {
            let (device, context) = warp_device()?;
            let mut renderer = TerminalRenderer::new(&device)?;
            let quad = |x| muxdock_render::Quad {
                position: [x, 0],
                size: [1, 1],
                texcoord: [0, 0],
                color: [1.0, 0.5, 0.0, 1.0],
                flags_kind: [0, 1],
            };
            for instances in [
                vec![quad(1), quad(2), quad(3)],
                vec![quad(1), quad(7), quad(3)],
                vec![quad(1), quad(7), quad(3)],
                vec![quad(1), quad(7)],
                vec![quad(1), quad(7), quad(8), quad(9)],
                vec![],
                vec![quad(10)],
            ] {
                renderer.update_instances(&device, &context, &instances)?;
                let expected = bytemuck::cast_slice::<_, u8>(&instances);
                assert_eq!(
                    read_buffer(
                        &device,
                        &context,
                        renderer
                            .instance_buffer
                            .as_ref()
                            .ok_or_else(missing_output)?,
                        expected.len()
                    )?,
                    expected
                );
            }
            assert_eq!(renderer.uploads.instance_writes, 4);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        AppliedState, AppliedVisibility, NativeProbeFailpoint, NativeProbeFailureInjection,
        OwnedTerminalAtlas, PhysicalPaneRect, ProbeControl, ProbeSignal, RequestedState,
        TerminalSurfaceContent, TerminalSurfaceFrameState, TerminalSurfaceFrameTicket,
        TerminalSurfaceHideState, TerminalSurfaceProbeStatus, TerminalSurfaceVisibleState,
        WorkerCompletion, WorkerJoinState, WorkerOutcome, native_terminal_enabled_value,
        premultiplied_color, probe_requested_value, shutdown_result_from_join,
    };
    use muxdock_render::{AtlasRect, GlyphAtlas, GlyphKey, Quad, Uniforms};
    use std::ffi::OsStr;
    use std::mem::size_of;
    use std::sync::{Arc, Mutex, mpsc};
    use std::time::Duration;

    fn test_rect() -> PhysicalPaneRect {
        PhysicalPaneRect {
            x: 10,
            y: 20,
            width: 300,
            height: 200,
        }
    }

    fn test_quad() -> Quad {
        Quad {
            position: [1, 2],
            size: [3, 4],
            texcoord: [5, 6],
            color: [0.1, 0.2, 0.3, 1.0],
            flags_kind: [0, 1],
        }
    }

    fn test_uniforms() -> Uniforms {
        Uniforms {
            viewport_size: [1.0, 1.0],
            cell_size: [8.0, 16.0],
            atlas_size: [1_024.0, 1_024.0],
            gamma_params: [0.5, 1.0],
            gamma_ratios: [0.1, 0.2, 0.3, 0.4],
        }
    }

    fn atlas_glyph(
        atlas: &mut GlyphAtlas,
        id: u16,
        width: u16,
        height: u16,
        value: u8,
    ) -> Result<(), muxdock_render::AtlasError> {
        atlas
            .insert(
                GlyphKey {
                    glyph_id: id,
                    font_face_id: 0,
                    font_size_px: 16,
                    cell_span: 1,
                },
                width,
                height,
                [0, 0],
                &vec![value; usize::from(width) * usize::from(height) * 4],
            )
            .map(|_| ())
    }

    #[test]
    fn native_atlas_unchanged_snapshot_reuses_owned_pixels()
    -> Result<(), muxdock_render::AtlasError> {
        let mut atlas = GlyphAtlas::new(20, 40)?;
        atlas_glyph(&mut atlas, 1, 8, 8, 0x11)?;
        let first = OwnedTerminalAtlas::snapshot(&atlas, None);
        let same = OwnedTerminalAtlas::snapshot(&atlas, Some(&first));
        assert!(Arc::ptr_eq(&first, &same));
        let original = first.pixels.to_vec();
        atlas_glyph(&mut atlas, 2, 8, 8, 0x22)?;
        let changed = OwnedTerminalAtlas::snapshot(&atlas, Some(&first));
        assert!(!Arc::ptr_eq(&first, &changed));
        assert_eq!(&*first.pixels, original);
        assert_eq!(&*changed.pixels, atlas.pixels());
        Ok(())
    }

    #[test]
    fn native_atlas_patch_reconstructs_full_pixels_with_nonzero_origin_and_padding()
    -> Result<(), muxdock_render::AtlasError> {
        let mut atlas = GlyphAtlas::new(20, 40)?;
        atlas_glyph(&mut atlas, 1, 20, 8, 0x11)?;
        atlas_glyph(&mut atlas, 2, 4, 8, 0x22)?;
        let first = OwnedTerminalAtlas::snapshot(&atlas, None);
        atlas_glyph(&mut atlas, 3, 5, 8, 0x33)?;
        atlas_glyph(&mut atlas, 4, 6, 8, 0x44)?;
        let next = OwnedTerminalAtlas::snapshot(&atlas, Some(&first));
        let region = next
            .region_since(Some(first.version), (first.width, first.height))
            .ok_or(muxdock_render::AtlasError::InvalidGeometry)?;
        assert_eq!(
            region,
            AtlasRect {
                x: 4,
                y: 8,
                w: 11,
                h: 8
            }
        );
        assert_eq!(next.bytes_per_row, 256);
        let mut gpu_pixels = first.pixels.to_vec();
        for row in 0..usize::from(region.h) {
            let start = (usize::from(region.y) + row) * next.bytes_per_row as usize
                + usize::from(region.x) * 4;
            let end = start + usize::from(region.w) * 4;
            gpu_pixels[start..end].copy_from_slice(&next.pixels[start..end]);
        }
        assert_eq!(gpu_pixels, &*next.pixels);
        assert!(usize::from(region.w) * usize::from(region.h) * 4 < next.pixels.len());
        Ok(())
    }

    #[test]
    fn native_atlas_skipped_snapshot_requires_full_upload() -> Result<(), muxdock_render::AtlasError>
    {
        let mut atlas = GlyphAtlas::new(64, 64)?;
        let first = OwnedTerminalAtlas::snapshot(&atlas, None);
        atlas_glyph(&mut atlas, 1, 8, 8, 0x11)?;
        let second = OwnedTerminalAtlas::snapshot(&atlas, Some(&first));
        atlas_glyph(&mut atlas, 2, 8, 8, 0x22)?;
        let third = OwnedTerminalAtlas::snapshot(&atlas, Some(&second));
        let size = (third.width, third.height);
        assert!(third.region_since(Some(second.version), size).is_some());
        assert!(third.region_since(Some(first.version), size).is_none());
        assert!(third.region_since(None, size).is_none());
        assert!(third.region_since(Some(third.version + 1), size).is_none());
        assert!(third.region_since(Some(second.version), (32, 64)).is_none());
        assert_eq!(&*third.pixels, atlas.pixels());
        Ok(())
    }

    #[test]
    fn native_atlas_structural_changes_require_full_upload()
    -> Result<(), muxdock_render::AtlasError> {
        let mut atlas = GlyphAtlas::new(64, 64)?;
        atlas_glyph(&mut atlas, 1, 8, 8, 0x11)?;
        let first = OwnedTerminalAtlas::snapshot(&atlas, None);
        atlas.reset();
        let reset = OwnedTerminalAtlas::snapshot(&atlas, Some(&first));
        assert!(reset.region_since(Some(first.version), (64, 64)).is_none());
        let replacement = GlyphAtlas::new(64, 64)?;
        let replaced = OwnedTerminalAtlas::snapshot(&replacement, Some(&reset));
        assert!(
            replaced
                .region_since(Some(reset.version), (64, 64))
                .is_none()
        );
        assert!(atlas.grow());
        let grown = OwnedTerminalAtlas::snapshot(&atlas, Some(&reset));
        assert!(grown.region_since(Some(reset.version), (64, 64)).is_none());
        assert!(
            grown
                .region_since(Some(reset.version), (128, 128))
                .is_none()
        );
        Ok(())
    }

    #[test]
    fn native_atlas_expired_journal_requires_full_upload() -> Result<(), muxdock_render::AtlasError>
    {
        let mut atlas = GlyphAtlas::new(128, 128)?;
        let first = OwnedTerminalAtlas::snapshot(&atlas, None);
        for id in 0..8_193 {
            atlas_glyph(&mut atlas, id, 1, 1, 0x55)?;
        }
        let next = OwnedTerminalAtlas::snapshot(&atlas, Some(&first));
        assert!(next.region_since(Some(first.version), (128, 128)).is_none());
        assert_eq!(&*next.pixels, atlas.pixels());
        Ok(())
    }

    #[test]
    fn native_composition_clear_uses_premultiplied_alpha() {
        assert_eq!(
            premultiplied_color([0.8, 0.4, 0.2, 0.5]).map(f32::to_bits),
            [0.4, 0.2, 0.1, 0.5].map(f32::to_bits)
        );
        assert_eq!(
            premultiplied_color([0.8, 0.4, 0.2, 1.0]).map(f32::to_bits),
            [0.8, 0.4, 0.2, 1.0].map(f32::to_bits)
        );
        assert_eq!(
            premultiplied_color([0.8, 0.4, 0.2, 0.0]).map(f32::to_bits),
            [0.0, 0.0, 0.0, 0.0].map(f32::to_bits)
        );
    }

    fn submit_test_frame(
        signal: &ProbeSignal,
        permit: u64,
        rect: PhysicalPaneRect,
        instances: &[Quad],
        atlas: &GlyphAtlas,
    ) -> Option<TerminalSurfaceFrameTicket> {
        signal.submit_terminal_frame(
            permit,
            rect,
            instances,
            test_uniforms(),
            [0.01, 0.02, 0.03, 1.0],
            atlas,
        )
    }

    #[test]
    fn probe_requires_exact_one() {
        assert!(probe_requested_value(Some(OsStr::new("1"))));
        for value in [None, Some(OsStr::new("0")), Some(OsStr::new("true"))] {
            assert!(!probe_requested_value(value));
        }
    }

    #[test]
    fn production_native_terminal_defaults_on_with_exact_opt_out() {
        assert_eq!(native_terminal_enabled_value(None), Ok(true));
        assert_eq!(
            native_terminal_enabled_value(Some(OsStr::new("1"))),
            Ok(true)
        );
        assert_eq!(
            native_terminal_enabled_value(Some(OsStr::new("0"))),
            Ok(false)
        );
    }

    #[test]
    fn production_native_terminal_invalid_values_fail_safe() {
        for value in ["", "true", "false", "yes", "Terminal", " 0"] {
            assert!(native_terminal_enabled_value(Some(OsStr::new(value))).is_err());
        }
    }

    #[test]
    fn terminal_content_selector_is_exact_and_defaults_to_diagnostic() {
        assert_eq!(
            TerminalSurfaceContent::parse(None),
            Ok(TerminalSurfaceContent::Diagnostic)
        );
        assert_eq!(
            TerminalSurfaceContent::parse(Some(OsStr::new("diagnostic"))),
            Ok(TerminalSurfaceContent::Diagnostic)
        );
        assert_eq!(
            TerminalSurfaceContent::parse(Some(OsStr::new("terminal"))),
            Ok(TerminalSurfaceContent::Terminal)
        );
        for value in ["", "Terminal", "native", "1"] {
            assert!(TerminalSurfaceContent::parse(Some(OsStr::new(value))).is_err());
        }
    }

    #[test]
    fn terminal_shader_abi_matches_renderer_payload() {
        assert_eq!(size_of::<Quad>(), 48);
        assert_eq!(size_of::<Uniforms>(), 48);

        let shader = include_str!("terminal_surface.hlsl");
        for required in [
            "int2 position : INSTANCE_POSITION",
            "uint2 size : INSTANCE_SIZE",
            "uint2 texcoord : INSTANCE_TEXCOORD",
            "float4 color : INSTANCE_COLOR",
            "uint2 flags_kind : INSTANCE_FLAGS_KIND",
            "VertexOutput vs_main",
            "float4 ps_main",
        ] {
            assert!(
                shader.contains(required),
                "missing HLSL ABI token: {required}"
            );
        }
    }

    #[test]
    fn terminal_frames_are_latest_wins_without_advancing_control_revision()
    -> Result<(), &'static str> {
        let signal = ProbeSignal::default();
        let permit = signal.acquire_permit(7).ok_or("missing render permit")?;
        let atlas = GlyphAtlas::default_geometry();
        let instances = [test_quad()];

        let first = submit_test_frame(&signal, permit, test_rect(), &instances, &atlas)
            .ok_or("first frame rejected")?;
        let first_atlas = signal
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .latest_atlas
            .clone()
            .ok_or("first atlas missing")?;
        let second = submit_test_frame(&signal, permit, test_rect(), &instances, &atlas)
            .ok_or("second frame rejected")?;
        let second_atlas = signal
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .latest_atlas
            .clone()
            .ok_or("second atlas missing")?;

        assert_eq!(second.control_revision, first.control_revision);
        assert_eq!(second.frame_sequence, first.frame_sequence + 1);
        assert!(Arc::ptr_eq(&first_atlas, &second_atlas));
        assert_eq!(
            signal.frame_state(first),
            TerminalSurfaceFrameState::Superseded
        );
        assert_eq!(
            signal.frame_state(second),
            TerminalSurfaceFrameState::Pending
        );
        // Presenting the first complete frame must be allowed even when a
        // newer frame arrived during Present1. Its own ticket stays
        // superseded and the latest mailbox entry remains pending.
        assert!(signal.acknowledge_presented_frame_if_current_permit(
            first.control_revision,
            first.permit_generation,
            first.frame_sequence,
        ));
        assert_eq!(
            signal.frame_state(first),
            TerminalSurfaceFrameState::Superseded
        );
        assert_eq!(
            signal.frame_state(second),
            TerminalSurfaceFrameState::Pending
        );
        assert!(signal.acknowledge_presented_frame_if_current_permit(
            second.control_revision,
            second.permit_generation,
            second.frame_sequence,
        ));
        assert_eq!(
            signal.frame_state(second),
            TerminalSurfaceFrameState::Presented
        );
        Ok(())
    }

    #[test]
    fn terminal_frame_wait_is_bounded_and_resolves_exact_ack() -> Result<(), &'static str> {
        let signal = Arc::new(ProbeSignal::default());
        let permit = signal.acquire_permit(7).ok_or("missing render permit")?;
        let atlas = GlyphAtlas::default_geometry();
        let instances = [test_quad()];
        let ticket = submit_test_frame(&signal, permit, test_rect(), &instances, &atlas)
            .ok_or("frame rejected")?;

        assert_eq!(
            signal.wait_for_terminal_frame(ticket, Duration::ZERO),
            TerminalSurfaceFrameState::Pending
        );

        let waiter_signal = Arc::clone(&signal);
        let waiter = std::thread::spawn(move || {
            waiter_signal.wait_for_terminal_frame(ticket, Duration::from_secs(1))
        });
        assert!(signal.acknowledge_presented_frame_if_current_permit(
            ticket.control_revision,
            ticket.permit_generation,
            ticket.frame_sequence,
        ));
        assert_eq!(
            waiter.join().map_err(|_| "frame waiter panicked")?,
            TerminalSurfaceFrameState::Presented
        );
        Ok(())
    }

    #[test]
    fn terminal_frame_wait_rejects_replacement_and_worker_exit() -> Result<(), &'static str> {
        let signal = ProbeSignal::default();
        let permit = signal.acquire_permit(7).ok_or("missing render permit")?;
        let atlas = GlyphAtlas::default_geometry();
        let instances = [test_quad()];
        let first = submit_test_frame(&signal, permit, test_rect(), &instances, &atlas)
            .ok_or("first frame rejected")?;
        let second = submit_test_frame(&signal, permit, test_rect(), &instances, &atlas)
            .ok_or("second frame rejected")?;

        assert_eq!(
            signal.wait_for_terminal_frame(first, Duration::from_secs(1)),
            TerminalSurfaceFrameState::Superseded
        );
        signal.set_worker_outcome(WorkerOutcome::Failed);
        assert_eq!(
            signal.wait_for_terminal_frame(second, Duration::from_secs(1)),
            TerminalSurfaceFrameState::WorkerExited
        );
        Ok(())
    }

    #[test]
    fn hiding_retires_pending_frame_and_rejects_the_old_owner() -> Result<(), &'static str> {
        let signal = ProbeSignal::default();
        let old_permit = signal.acquire_permit(7).ok_or("missing render permit")?;
        let atlas = GlyphAtlas::default_geometry();
        let instances = [test_quad()];
        let pending = submit_test_frame(&signal, old_permit, test_rect(), &instances, &atlas)
            .ok_or("pending frame rejected")?;

        assert!(signal.hide_with_permit(old_permit));
        assert_eq!(
            signal.frame_state(pending),
            TerminalSurfaceFrameState::Superseded
        );
        {
            let state = signal
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert!(!state.requested.visible);
            assert_eq!(
                state.submitted_frame_sequence,
                state.presented_frame_sequence
            );
            drop(state);
        }

        let new_permit = signal.acquire_permit(8).ok_or("new owner permit missing")?;
        assert_ne!(old_permit, new_permit);
        assert!(submit_test_frame(&signal, old_permit, test_rect(), &instances, &atlas).is_none());
        assert!(submit_test_frame(&signal, new_permit, test_rect(), &instances, &atlas).is_some());
        Ok(())
    }

    #[test]
    fn frame_operation_reservations_prevent_hide_resurrection_and_reverse_completion()
    -> Result<(), &'static str> {
        let signal = ProbeSignal::default();
        let permit = signal.acquire_permit(7).ok_or("missing render permit")?;
        let first_reservation = {
            let mut state = signal
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state
                .advance_frame_operation()
                .ok_or("first reservation exhausted")?
        };

        assert!(signal.hide_with_permit(permit));
        {
            let state = signal
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert!(!state.accepts_frame_publication(permit, first_reservation));
            drop(state);
        }

        let (older_submit, newer_submit) = {
            let mut state = signal
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let older = state
                .advance_frame_operation()
                .ok_or("older submit reservation exhausted")?;
            let newer = state
                .advance_frame_operation()
                .ok_or("newer submit reservation exhausted")?;
            drop(state);
            (older, newer)
        };
        let state = signal
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(!state.accepts_frame_publication(permit, older_submit));
        assert!(state.accepts_frame_publication(permit, newer_submit));
        drop(state);
        Ok(())
    }

    #[test]
    fn clipped_frame_is_retired_and_same_geometry_frame_recovers() -> Result<(), &'static str> {
        let signal = ProbeSignal::default();
        let permit = signal.acquire_permit(7).ok_or("missing render permit")?;
        let atlas = GlyphAtlas::default_geometry();
        let instances = [test_quad()];
        let clipped = submit_test_frame(&signal, permit, test_rect(), &instances, &atlas)
            .ok_or("clipped frame rejected")?;

        assert!(signal.acknowledge_clipped_hidden_if_current(
            clipped.control_revision,
            Some((clipped.permit_generation, clipped.frame_sequence)),
        ));
        assert_eq!(
            signal.frame_state(clipped),
            TerminalSurfaceFrameState::Superseded
        );
        {
            let state = signal
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            assert_eq!(
                state.submitted_frame_sequence,
                state.presented_frame_sequence
            );
            assert!(state.visible_retry);
            assert_eq!(state.acknowledged.visibility, AppliedVisibility::Hidden);
            drop(state);
        }

        let recovered = submit_test_frame(&signal, permit, test_rect(), &instances, &atlas)
            .ok_or("same-geometry recovery frame rejected")?;
        assert_ne!(recovered.control_revision, clipped.control_revision);
        assert_eq!(
            signal.frame_state(recovered),
            TerminalSurfaceFrameState::Pending
        );
        assert!(
            !signal
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .visible_retry
        );
        Ok(())
    }

    #[test]
    fn clipped_ack_preserves_an_inflight_newer_recovery_reservation() -> Result<(), &'static str> {
        let signal = ProbeSignal::default();
        let permit = signal.acquire_permit(7).ok_or("missing render permit")?;
        let atlas = GlyphAtlas::default_geometry();
        let instances = [test_quad()];
        let clipped = submit_test_frame(&signal, permit, test_rect(), &instances, &atlas)
            .ok_or("clipped frame rejected")?;
        let recovery_reservation = {
            let mut state = signal
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state
                .advance_frame_operation()
                .ok_or("recovery reservation exhausted")?
        };

        assert!(signal.acknowledge_clipped_hidden_if_current(
            clipped.control_revision,
            Some((clipped.permit_generation, clipped.frame_sequence)),
        ));
        let mut state = signal
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        assert!(state.accepts_frame_publication(permit, recovery_reservation));
        assert!(state.show_with_retry(test_rect()));
        assert_ne!(state.requested.revision, clipped.control_revision);
        drop(state);
        Ok(())
    }

    #[test]
    fn clipped_ack_preserves_an_unexamined_recovery_frame() -> Result<(), &'static str> {
        let signal = ProbeSignal::default();
        let permit = signal.acquire_permit(7).ok_or("missing render permit")?;
        let atlas = GlyphAtlas::default_geometry();
        let instances = [test_quad()];
        let first = submit_test_frame(&signal, permit, test_rect(), &instances, &atlas)
            .ok_or("first frame rejected")?;
        let latest = submit_test_frame(&signal, permit, test_rect(), &instances, &atlas)
            .ok_or("latest frame rejected")?;

        assert!(signal.acknowledge_clipped_hidden_if_current(
            first.control_revision,
            Some((first.permit_generation, first.frame_sequence)),
        ));
        assert_eq!(
            signal.frame_state(latest),
            TerminalSurfaceFrameState::Pending
        );
        let (submitted, presented) = {
            let state = signal
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (
                state.submitted_frame_sequence,
                state.presented_frame_sequence,
            )
        };
        assert_eq!(presented, first.frame_sequence);
        assert_eq!(submitted, latest.frame_sequence);
        assert_ne!(submitted, presented);
        assert!(
            !signal
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .visible_retry
        );
        Ok(())
    }

    #[test]
    fn native_probe_failpoint_parser_is_exact_and_bounded() {
        for (value, point) in [
            ("init", NativeProbeFailpoint::Init),
            ("resize-buffers", NativeProbeFailpoint::ResizeBuffers),
            ("present", NativeProbeFailpoint::Present),
            ("commit", NativeProbeFailpoint::Commit),
            ("wait", NativeProbeFailpoint::Wait),
            ("device-lost", NativeProbeFailpoint::DeviceLost),
        ] {
            assert_eq!(
                NativeProbeFailureInjection::parse(value),
                Ok(NativeProbeFailureInjection {
                    target: Some(point),
                    remaining_matches: 1,
                })
            );
        }

        for value in [
            "",
            "Present",
            "unknown",
            "present:0",
            "present:10001",
            "present:no",
            "present:2:3",
        ] {
            assert!(NativeProbeFailureInjection::parse(value).is_err());
        }
    }

    #[test]
    fn native_probe_failpoint_fires_once_on_the_requested_occurrence() {
        let mut injection = NativeProbeFailureInjection {
            target: Some(NativeProbeFailpoint::Present),
            remaining_matches: 3,
        };

        assert!(!injection.fail_now(NativeProbeFailpoint::Commit));
        assert!(!injection.fail_now(NativeProbeFailpoint::Present));
        assert!(!injection.fail_now(NativeProbeFailpoint::Present));
        assert!(injection.fail_now(NativeProbeFailpoint::Present));
        assert!(!injection.fail_now(NativeProbeFailpoint::Present));
        assert_eq!(injection, NativeProbeFailureInjection::default());
    }

    #[test]
    fn logical_rect_uses_shared_physical_edges() {
        let left = PhysicalPaneRect::from_logical(0.0, 10.0, 100.0, 80.0, 1.25);
        let right = PhysicalPaneRect::from_logical(100.0, 10.0, 100.0, 80.0, 1.25);
        let expected_left = PhysicalPaneRect {
            x: 0,
            y: 13,
            width: 125,
            height: 100,
        };

        assert_eq!(left, Some(expected_left));
        assert_eq!(
            right.map(|rect| rect.x),
            Some(expected_left.x + expected_left.width)
        );
    }

    #[test]
    fn physical_rect_is_clipped_to_the_client_viewport() {
        let rect = PhysicalPaneRect {
            x: 631,
            y: 136,
            width: 1_214,
            height: 712,
        };

        assert_eq!(
            rect.clipped_to(1_180, 760),
            Some(PhysicalPaneRect {
                x: 631,
                y: 136,
                width: 549,
                height: 624,
            })
        );
        assert_eq!(rect.clipped_to(631, 760), None);
        assert_eq!(rect.clipped_to(1_180, 136), None);
        assert_eq!(rect.clipped_to(0, 0), None);
    }

    #[test]
    fn logical_rect_rejects_empty_or_invalid_geometry() {
        assert!(PhysicalPaneRect::from_logical(0.0, 0.0, 0.0, 10.0, 1.0).is_none());
        assert!(PhysicalPaneRect::from_logical(0.0, 0.0, 10.0, 10.0, 0.0).is_none());
        assert!(PhysicalPaneRect::from_logical(f32::NAN, 0.0, 10.0, 10.0, 1.0).is_none());
    }

    #[test]
    fn requested_state_keeps_only_latest_geometry_and_shutdown_wins() {
        let first = PhysicalPaneRect {
            x: 10,
            y: 20,
            width: 300,
            height: 200,
        };
        let latest = PhysicalPaneRect {
            x: 40,
            y: 50,
            width: 640,
            height: 480,
        };
        let ignored = PhysicalPaneRect {
            x: 0,
            y: 0,
            width: 1,
            height: 1,
        };
        let mut requested = RequestedState::default();

        assert!(requested.show(first));
        assert!(requested.show(latest));
        assert_eq!(requested.geometry, Some(latest));
        assert!(requested.shutdown());
        assert!(!requested.show(ignored));
        assert!(!requested.hide());
        assert_eq!(requested.geometry, Some(latest));
        assert!(!requested.visible);
    }

    #[test]
    fn superseded_show_cannot_publish_a_visible_acknowledgement() {
        let signal = ProbeSignal::default();
        let rect = PhysicalPaneRect {
            x: 10,
            y: 20,
            width: 300,
            height: 200,
        };

        let show_revision = signal.update(|requested| requested.show(rect));
        let hide_revision = signal.update(RequestedState::hide);

        assert_ne!(show_revision, hide_revision);
        assert!(!signal.acknowledge_if_current(show_revision, AppliedVisibility::Visible));
        assert_eq!(signal.acknowledged(), AppliedState::default());
        assert!(signal.acknowledge_if_current(hide_revision, AppliedVisibility::Hidden));
        assert_eq!(
            signal.acknowledged(),
            AppliedState {
                revision: hide_revision,
                visibility: AppliedVisibility::Hidden,
            }
        );
    }

    #[test]
    fn repeated_hide_keeps_the_generation_that_still_needs_acknowledgement() {
        let signal = ProbeSignal::default();
        let rect = PhysicalPaneRect {
            x: 10,
            y: 20,
            width: 300,
            height: 200,
        };
        let _ = signal.update(|requested| requested.show(rect));

        let first_hide = signal.update(RequestedState::hide);
        let repeated_hide = signal.update(RequestedState::hide);

        assert_eq!(repeated_hide, first_hide);
        assert_eq!(signal.acknowledged(), AppliedState::default());
    }

    #[test]
    fn rapid_show_hide_show_only_acknowledges_the_latest_generation() {
        let signal = ProbeSignal::default();
        let first = PhysicalPaneRect {
            x: 10,
            y: 20,
            width: 300,
            height: 200,
        };
        let latest = PhysicalPaneRect { x: 40, ..first };
        let first_show = signal.update(|requested| requested.show(first));
        let hide = signal.update(RequestedState::hide);
        let latest_show = signal.update(|requested| requested.show(latest));

        assert!(!signal.acknowledge_if_current(first_show, AppliedVisibility::Visible));
        assert!(!signal.acknowledge_if_current(hide, AppliedVisibility::Hidden));
        assert!(signal.acknowledge_if_current(latest_show, AppliedVisibility::Visible));
    }

    #[test]
    fn suppress_revokes_old_render_leases_before_a_new_tree_can_show() {
        let signal = ProbeSignal::default();
        let first = PhysicalPaneRect {
            x: 10,
            y: 20,
            width: 300,
            height: 200,
        };
        let latest = PhysicalPaneRect { x: 40, ..first };
        let first_permit = signal.acquire_permit(7).unwrap_or_default();
        assert!(
            signal
                .update_with_permit(first_permit, |requested| requested.show(first))
                .is_some()
        );

        let _hide_revision = signal.suppress();
        assert!(
            signal
                .update_with_permit(first_permit, |requested| requested.show(latest))
                .is_none()
        );

        let next_permit = signal.acquire_permit(7).unwrap_or_default();
        assert_ne!(next_permit, first_permit);
        let next_show = signal.update_with_permit(next_permit, |requested| requested.show(latest));
        assert!(next_show.is_some());
    }

    #[test]
    fn changing_allowed_render_owner_revokes_the_previous_lease() {
        let signal = ProbeSignal::default();
        let first = PhysicalPaneRect {
            x: 10,
            y: 20,
            width: 300,
            height: 200,
        };
        let latest = PhysicalPaneRect { x: 40, ..first };
        let first_permit = signal.acquire_permit(7).unwrap_or_default();
        assert_eq!(signal.acquire_permit(7), Some(first_permit));
        assert!(
            signal
                .update_with_permit(first_permit, |requested| requested.show(first))
                .is_some()
        );

        let latest_permit = signal.acquire_permit(8).unwrap_or_default();
        assert_ne!(latest_permit, first_permit);
        assert!(
            signal
                .update_with_permit(first_permit, |requested| requested.show(latest))
                .is_none()
        );
        assert!(
            signal
                .update_with_permit(latest_permit, |requested| requested.show(latest))
                .is_some()
        );
    }

    #[test]
    fn hide_ticket_resolves_only_after_matching_hidden_acknowledgement() {
        let signal = ProbeSignal::default();
        let rect = PhysicalPaneRect {
            x: 10,
            y: 20,
            width: 300,
            height: 200,
        };
        let _ = signal.update(|requested| requested.show(rect));
        let hide_ticket = signal.suppress();

        assert_eq!(
            signal.hide_state(hide_ticket),
            TerminalSurfaceHideState::Pending
        );
        assert!(signal.acknowledge_if_current(hide_ticket.revision, AppliedVisibility::Hidden));
        assert_eq!(
            signal.hide_state(hide_ticket),
            TerminalSurfaceHideState::Hidden
        );
    }

    #[test]
    fn stale_or_terminal_hide_ticket_never_reports_hidden() {
        let signal = ProbeSignal::default();
        let rect = PhysicalPaneRect {
            x: 10,
            y: 20,
            width: 300,
            height: 200,
        };
        let _ = signal.update(|requested| requested.show(rect));
        let stale_hide = signal.suppress();
        let _ = signal.update(|requested| requested.show(rect));
        assert_eq!(
            signal.hide_state(stale_hide),
            TerminalSurfaceHideState::Superseded
        );

        let terminal_hide = signal.suppress();
        signal.set_worker_outcome(WorkerOutcome::Failed);
        assert_eq!(
            signal.hide_state(terminal_hide),
            TerminalSurfaceHideState::WorkerExited
        );
    }

    #[test]
    fn background_hide_wait_wakes_on_matching_acknowledgement() {
        let signal = Arc::new(ProbeSignal::default());
        let rect = PhysicalPaneRect {
            x: 10,
            y: 20,
            width: 300,
            height: 200,
        };
        let _ = signal.update(|requested| requested.show(rect));
        let hide_ticket = signal.suppress();
        let waiter = Arc::clone(&signal);
        let joined =
            std::thread::spawn(move || waiter.wait_for_hide(hide_ticket, Duration::from_secs(1)));

        assert!(signal.acknowledge_if_current(hide_ticket.revision, AppliedVisibility::Hidden));
        assert!(matches!(
            joined.join(),
            Ok(TerminalSurfaceHideState::Hidden)
        ));
    }

    #[test]
    fn visible_wait_rejects_a_missing_visible_request() {
        let signal = ProbeSignal::default();

        assert_eq!(
            signal.wait_for_visible(Duration::ZERO),
            TerminalSurfaceVisibleState::NotRequested
        );
    }

    #[test]
    fn background_visible_wait_wakes_on_matching_acknowledgement() {
        let signal = Arc::new(ProbeSignal::default());
        let rect = PhysicalPaneRect {
            x: 10,
            y: 20,
            width: 300,
            height: 200,
        };
        let revision = signal.update(|requested| requested.show(rect));
        let waiter = Arc::clone(&signal);
        let joined = std::thread::spawn(move || waiter.wait_for_visible(Duration::from_secs(1)));

        assert!(signal.acknowledge_if_current(revision, AppliedVisibility::Visible));
        assert!(matches!(
            joined.join(),
            Ok(TerminalSurfaceVisibleState::Visible)
        ));
    }

    #[test]
    fn stale_visible_acknowledgement_never_satisfies_the_current_request() {
        let signal = ProbeSignal::default();
        let first = PhysicalPaneRect {
            x: 10,
            y: 20,
            width: 300,
            height: 200,
        };
        let latest = PhysicalPaneRect { x: 40, ..first };
        let first_revision = signal.update(|requested| requested.show(first));
        assert!(signal.acknowledge_if_current(first_revision, AppliedVisibility::Visible));
        let latest_revision = signal.update(|requested| requested.show(latest));
        assert_ne!(first_revision, latest_revision);

        assert_eq!(
            signal.wait_for_visible(Duration::ZERO),
            TerminalSurfaceVisibleState::TimedOut
        );
    }

    #[test]
    fn visible_wait_classifies_a_replaced_revision_as_superseded() {
        let signal = ProbeSignal::default();
        let first = PhysicalPaneRect {
            x: 10,
            y: 20,
            width: 300,
            height: 200,
        };
        let latest = PhysicalPaneRect { x: 40, ..first };
        let observed_revision = signal.update(|requested| requested.show(first));
        let _latest_revision = signal.update(|requested| requested.show(latest));
        let state = signal
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        assert_eq!(
            ProbeSignal::visible_state_locked(&state, observed_revision),
            TerminalSurfaceVisibleState::Superseded
        );
    }

    #[test]
    fn worker_exit_wakes_background_visible_wait_as_worker_exited() {
        let signal = Arc::new(ProbeSignal::default());
        let rect = PhysicalPaneRect {
            x: 10,
            y: 20,
            width: 300,
            height: 200,
        };
        let _revision = signal.update(|requested| requested.show(rect));
        let waiter = Arc::clone(&signal);
        let joined = std::thread::spawn(move || waiter.wait_for_visible(Duration::from_secs(1)));

        signal.set_worker_outcome(WorkerOutcome::Failed);
        assert!(matches!(
            joined.join(),
            Ok(TerminalSurfaceVisibleState::WorkerExited)
        ));
    }

    #[test]
    fn visible_wait_is_bounded_when_worker_does_not_acknowledge() {
        let signal = ProbeSignal::default();
        let rect = PhysicalPaneRect {
            x: 10,
            y: 20,
            width: 300,
            height: 200,
        };
        let _revision = signal.update(|requested| requested.show(rect));

        assert_eq!(
            signal.wait_for_visible(Duration::ZERO),
            TerminalSurfaceVisibleState::TimedOut
        );
    }

    #[test]
    fn first_visible_wait_observes_a_later_show_and_matching_acknowledgement() {
        let signal = Arc::new(ProbeSignal::default());
        let (waiting_tx, waiting_rx) = mpsc::channel();
        let waiter = Arc::clone(&signal);
        let joined = std::thread::spawn(move || {
            waiter.wait_for_first_visible_observing(
                Duration::from_secs(1),
                move || {
                    let _sent = waiting_tx.send(());
                },
                |_| {},
            )
        });
        assert!(matches!(
            waiting_rx.recv_timeout(Duration::from_secs(1)),
            Ok(())
        ));

        let rect = PhysicalPaneRect {
            x: 10,
            y: 20,
            width: 300,
            height: 200,
        };
        let revision = signal.update(|requested| requested.show(rect));
        assert!(signal.acknowledge_if_current(revision, AppliedVisibility::Visible));
        assert!(matches!(
            joined.join(),
            Ok(TerminalSurfaceVisibleState::Visible)
        ));
    }

    #[test]
    fn first_visible_wait_is_bounded_when_no_show_arrives() {
        let signal = ProbeSignal::default();

        assert_eq!(
            signal.wait_for_first_visible(Duration::ZERO),
            TerminalSurfaceVisibleState::TimedOut
        );
    }

    #[test]
    fn worker_exit_wakes_first_visible_wait_before_any_show() {
        let signal = Arc::new(ProbeSignal::default());
        let (waiting_tx, waiting_rx) = mpsc::channel();
        let waiter = Arc::clone(&signal);
        let joined = std::thread::spawn(move || {
            waiter.wait_for_first_visible_observing(
                Duration::from_secs(1),
                move || {
                    let _sent = waiting_tx.send(());
                },
                |_| {},
            )
        });
        assert!(matches!(
            waiting_rx.recv_timeout(Duration::from_secs(1)),
            Ok(())
        ));

        signal.set_worker_outcome(WorkerOutcome::Failed);
        assert!(matches!(
            joined.join(),
            Ok(TerminalSurfaceVisibleState::WorkerExited)
        ));
    }

    #[test]
    fn first_visible_wait_reports_a_replaced_first_show_as_superseded() {
        let signal = Arc::new(ProbeSignal::default());
        let (waiting_tx, waiting_rx) = mpsc::channel();
        let (observed_tx, observed_rx) = mpsc::channel();
        let waiter = Arc::clone(&signal);
        let joined = std::thread::spawn(move || {
            waiter.wait_for_first_visible_observing(
                Duration::from_secs(1),
                move || {
                    let _sent = waiting_tx.send(());
                },
                move |revision| {
                    let _sent = observed_tx.send(revision);
                },
            )
        });
        assert!(matches!(
            waiting_rx.recv_timeout(Duration::from_secs(1)),
            Ok(())
        ));

        let first = PhysicalPaneRect {
            x: 10,
            y: 20,
            width: 300,
            height: 200,
        };
        let latest = PhysicalPaneRect { x: 40, ..first };
        let first_revision = signal.update(|requested| requested.show(first));
        assert_eq!(
            observed_rx.recv_timeout(Duration::from_secs(1)),
            Ok(first_revision)
        );
        let _latest_revision = signal.update(|requested| requested.show(latest));

        assert!(matches!(
            joined.join(),
            Ok(TerminalSurfaceVisibleState::Superseded)
        ));
    }

    #[test]
    fn worker_exit_wakes_background_hide_wait_as_worker_exited() {
        let signal = Arc::new(ProbeSignal::default());
        let rect = PhysicalPaneRect {
            x: 10,
            y: 20,
            width: 300,
            height: 200,
        };
        let _ = signal.update(|requested| requested.show(rect));
        let hide_ticket = signal.suppress();
        let waiter = Arc::clone(&signal);
        let joined =
            std::thread::spawn(move || waiter.wait_for_hide(hide_ticket, Duration::from_secs(1)));

        signal.set_worker_outcome(WorkerOutcome::Failed);
        assert!(matches!(
            joined.join(),
            Ok(TerminalSurfaceHideState::WorkerExited)
        ));
    }

    #[test]
    fn worker_terminal_outcomes_reject_existing_and_future_render_leases() {
        for outcome in [WorkerOutcome::Stopped, WorkerOutcome::Failed] {
            let signal = ProbeSignal::default();
            let rect = PhysicalPaneRect {
                x: 10,
                y: 20,
                width: 300,
                height: 200,
            };
            let permit = signal.acquire_permit(7).unwrap_or_default();
            let requested_before = signal
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .requested;
            signal.set_worker_outcome(outcome);

            assert!(
                signal
                    .update_with_permit(permit, |requested| requested.show(rect))
                    .is_none()
            );
            assert_eq!(signal.acquire_permit(7), None);
            let requested_after = signal
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .requested;
            assert_eq!(requested_after.geometry, requested_before.geometry);
            assert_eq!(requested_after.visible, requested_before.visible);
            assert_eq!(requested_after.shutdown, requested_before.shutdown);
            assert_eq!(requested_after.revision, requested_before.revision);
        }
    }

    #[test]
    fn acquiring_a_new_render_lease_supersedes_an_acknowledged_hide_ticket() {
        let signal = ProbeSignal::default();
        let rect = PhysicalPaneRect {
            x: 10,
            y: 20,
            width: 300,
            height: 200,
        };
        let permit = signal.acquire_permit(1).unwrap_or_default();
        let _ = signal.update_with_permit(permit, |requested| requested.show(rect));
        let hide_ticket = signal.suppress();
        assert!(signal.acknowledge_if_current(hide_ticket.revision, AppliedVisibility::Hidden));
        assert_eq!(
            signal.hide_state(hide_ticket),
            TerminalSurfaceHideState::Hidden
        );

        let _new_permit = signal.acquire_permit(1).unwrap_or_default();
        assert_eq!(
            signal.hide_state(hide_ticket),
            TerminalSurfaceHideState::Superseded
        );
    }

    #[test]
    fn hide_wait_is_bounded_when_worker_does_not_acknowledge() {
        let signal = ProbeSignal::default();
        let rect = PhysicalPaneRect {
            x: 10,
            y: 20,
            width: 300,
            height: 200,
        };
        let _ = signal.update(|requested| requested.show(rect));
        let hide_ticket = signal.suppress();

        assert_eq!(
            signal.wait_for_hide(hide_ticket, Duration::ZERO),
            TerminalSurfaceHideState::Pending
        );
    }

    #[test]
    fn init_and_run_failures_with_no_live_surface_satisfy_shutdown_barrier() {
        let init_failure = WorkerCompletion::NoSurfaceAfterInitFailure("init failed".into());
        let run_failure = WorkerCompletion::SurfaceTornDown {
            run_error: Some("run failed".into()),
        };

        assert_eq!(shutdown_result_from_join(Ok(init_failure)), Ok(()));
        assert_eq!(shutdown_result_from_join(Ok(run_failure)), Ok(()));
    }

    #[test]
    fn teardown_failure_fails_shutdown_barrier() {
        let completion = WorkerCompletion::TeardownFailed {
            run_error: Some("run failed first".into()),
            teardown_error: "teardown barrier failed".into(),
        };

        assert_eq!(
            shutdown_result_from_join(Ok(completion)),
            Err("teardown barrier failed".into())
        );
    }

    #[test]
    fn worker_panic_fails_shutdown_barrier() {
        let panic_payload: Box<dyn std::any::Any + Send> = Box::new("boom");
        let result = shutdown_result_from_join(Err(panic_payload));

        assert!(matches!(result, Err(error) if error.contains("panicked")));
    }

    #[test]
    fn concurrent_shutdown_callers_receive_the_same_cached_result() -> Result<(), &'static str> {
        let control = Arc::new(ProbeControl {
            signal: Arc::new(ProbeSignal::default()),
            status: Arc::new(Mutex::new(TerminalSurfaceProbeStatus::Starting)),
            worker: Mutex::new(WorkerJoinState {
                handle: Some(std::thread::spawn(|| WorkerCompletion::TeardownFailed {
                    run_error: None,
                    teardown_error: "teardown barrier failed".into(),
                })),
                result: None,
            }),
            content: TerminalSurfaceContent::Diagnostic,
        });
        let first_control = Arc::clone(&control);
        let second_control = Arc::clone(&control);
        let first = std::thread::spawn(move || first_control.shutdown_and_join());
        let second = std::thread::spawn(move || second_control.shutdown_and_join());
        let first_result = first.join().map_err(|_| "first shutdown caller panicked")?;
        let second_result = second
            .join()
            .map_err(|_| "second shutdown caller panicked")?;

        assert_eq!(first_result, second_result);
        assert_eq!(first_result, Err("teardown barrier failed".into()));
        assert_eq!(control.shutdown_and_join(), first_result);
        Ok(())
    }
}
