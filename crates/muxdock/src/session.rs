use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use muxdock_core::MutexExt;
use muxdock_core::agent::AgentAdapter;
use muxdock_core::dock::{SessionId, View};
use muxdock_core::profile::Profile;
use muxdock_core::tool::ToolKind;
use muxdock_core::vt::shared_screen::SharedScreen;
use muxdock_core::vt::{ScreenBuffer, ScreenSize, ScrollbackViewportAnchor, VtParser};
use muxdock_platform::pty::{Pty, PtySize, SpawnConfig, spawn_pty};
use muxdock_platform::{
    TerminalAppearance, command_for_profile_with_terminal_appearance,
    fallback_command_with_terminal_appearance,
};
use muxdock_share_proto::{
    bootstrap::HostTerminalSequencer,
    ids::ClientId,
    payload::TerminalSeq,
    snapshot::{SnapshotValidationError, TerminalBootstrapV1},
    snapshot_codec::{EncodedSnapshotV1, encode_snapshot},
};
use tokio::sync::mpsc;

use crate::live_share::{HostShareController, HostTerminalOutbound, JoinShareController};

/// Where a session's Agent Dock stats (git / context / subscription) are
/// computed. Resolved at launch from the profile or project target, so the
/// dock-stat collectors don't depend on `profile_id` — project-launched
/// sessions carry an empty `profile_id` yet still need correct routing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DockTarget {
    /// Stats computed locally against `cwd`.
    Local,
    /// Stats computed on a remote host via the helper RPC. `host_arg` is the
    /// `user@host` (or bare host) ssh argument; `project_path` is the remote
    /// cwd (the session's local `cwd` is only the SSH launcher's dir).
    Ssh {
        host_arg: String,
        port: Option<u16>,
        project_path: String,
    },
    /// Stats unsupported, but files dropped/pasted are translated to a
    /// `/mnt/<drive>` mount path (the Windows fs is mounted in WSL). No
    /// upload needed. `distro` is retained for diagnostics/future use.
    Wsl { distro: String },
    /// No dock stats computed (e.g. WSL — Windows-side git can't read the
    /// Linux cwd; see the card-enrichment design's scope guards).
    Unsupported,
}

/// Live, observed signal for one session, shared between the reader thread
/// (writer) and the dock-entry builder (reader). Only the terminal bell is
/// sourced from the PTY here — it's a control code, reliable regardless of
/// repaint. Status recency and error state come from the session's
/// transcript file on disk (see
/// [`muxdock_core::project_view::claude_code::read_session_status`]), which is
/// append-only and immune to the repaint/replay that makes scraping the
/// rendered byte stream unreliable.
#[derive(Debug, Default)]
pub struct SessionActivity {
    /// True once the terminal bell (BEL) fires; cleared when the user
    /// sends input. Agents ring BEL on permission prompts and turn end.
    pub waiting: AtomicBool,
    /// Shared by desktop input, Live Remote input and delayed capacity retries.
    /// Hold this before the screen and PTY writer; never hold the screen while
    /// acquiring the writer (DSR replies also use the writer).
    pub capacity_retry: Mutex<muxdock_core::agent_dock::capacity_retry::CodexCapacityRetryState>,
    /// The child exited and MuxDock holds the pane (`TerminalSession::exit_state`).
    /// User input then never reaches the dead PTY (ADR-0264).
    held: AtomicBool,
    /// A Live Share viewer pressed Enter while held. The app takes the request
    /// on its next wake and relaunches the pane.
    relaunch_requested: AtomicBool,
    /// Epoch milliseconds of the last human input, 0 = never. Set only by
    /// [`Self::write_user_input`] (desktop keys, paste, IME commit, Live Share
    /// viewer input); scheduled input, capacity retries and Session Connect
    /// write around it. Session Connect waits a few seconds after it before
    /// typing into the session (ADR-0267, spec 6.4).
    last_human_input_ms: AtomicU64,
}

impl SessionActivity {
    /// Mark the pane held (child exited) or live again. Leaving the held state
    /// drops a relaunch request that was not served.
    pub fn set_held(&self, held: bool) {
        self.held.store(held, Ordering::SeqCst);
        if !held {
            self.relaunch_requested.store(false, Ordering::SeqCst);
        }
    }

    /// Take the relaunch request left by input that arrived while held.
    pub fn take_relaunch_request(&self) -> bool {
        self.relaunch_requested.swap(false, Ordering::SeqCst)
    }

    /// Fit the state to a fresh process relaunched in the same pane.
    pub fn reset_for_relaunch(&self) {
        self.waiting.store(false, Ordering::SeqCst);
        *self.capacity_retry.lock_or_recover() =
            muxdock_core::agent_dock::capacity_retry::CodexCapacityRetryState::default();
        self.set_held(false);
    }

    /// Clear the "needs input" state. Called when the user sends input to
    /// the session (keystroke or paste).
    pub fn note_user_input(&self) {
        self.waiting.store(false, Ordering::SeqCst);
    }

    /// Record that a person typed or pasted into the session now. Automatic
    /// writers (scheduled input, capacity retry, Session Connect) never call it.
    pub fn note_human_input(&self) {
        let now_ms = u64::try_from(crate::config::epoch_ms()).unwrap_or(0);
        self.note_human_input_at(now_ms);
    }

    fn note_human_input_at(&self, now_ms: u64) {
        // 0 means "never", so a clock at the epoch still records an input.
        self.last_human_input_ms
            .store(now_ms.max(1), Ordering::SeqCst);
    }

    /// Epoch milliseconds of the last human input, 0 = never. Session Connect
    /// resets its loop guard when this changes (ADR-0267, spec 6.6).
    pub fn last_human_input_ms(&self) -> u64 {
        self.last_human_input_ms.load(Ordering::SeqCst)
    }

    /// Milliseconds from the last human input to `now_ms` (epoch ms); `None`
    /// when nobody has typed into the session. A clock that stepped back
    /// reads as 0.
    pub fn ms_since_human_input(&self, now_ms: u64) -> Option<u64> {
        match self.last_human_input_ms.load(Ordering::SeqCst) {
            0 => None,
            last => Some(now_ms.saturating_sub(last)),
        }
    }

    /// Atomically withdraw staged automatic text before forwarding a user's
    /// input. Remote input must obey the same ownership rule as desktop keys.
    ///
    /// Every caller forwards something a person did: desktop keys, paste, IME
    /// commits, inserted prompts and attachment references, and Live Share
    /// viewer input. So this is where human input time is recorded
    /// ([`Self::note_human_input`]); automatic text must not come through here.
    #[allow(clippy::significant_drop_tightening)] // Retry ownership must span the PTY write.
    pub fn write_user_input(
        &self,
        screen: &Mutex<ScreenBuffer>,
        writer: &Mutex<Box<dyn Write + Send>>,
        bytes: &[u8],
    ) -> std::io::Result<()> {
        if self.held.load(Ordering::SeqCst) {
            // The child is gone, so nothing may reach its PTY (ADR-0264).
            return Ok(());
        }
        let mut retry = self.capacity_retry.lock_or_recover();
        let (marker_visible, win32) = {
            let screen = screen.lock_or_recover();
            (
                muxdock_core::agent_dock::capacity_retry::codex_capacity_retry_needed(&screen),
                screen.modes().win32_input_mode,
            )
        };
        let cancel = retry.note_user_input(marker_visible);
        let mut writer = writer.lock_or_recover();
        if cancel {
            writer.write_all(&capacity_retry_cancel_bytes(win32))?;
        }
        writer.write_all(bytes)?;
        writer.flush()?;
        self.note_user_input();
        self.note_human_input();
        Ok(())
    }

    /// Input typed by a Live Share viewer. The same as [`Self::write_user_input`],
    /// except that Enter on a held pane asks the app to relaunch it, like Enter
    /// on the desktop (ADR-0264). Attachment references a viewer uploaded use
    /// `write_user_input` and never relaunch a pane.
    pub fn write_viewer_input(
        &self,
        screen: &Mutex<ScreenBuffer>,
        writer: &Mutex<Box<dyn Write + Send>>,
        bytes: &[u8],
    ) -> std::io::Result<()> {
        if self.held.load(Ordering::SeqCst) && muxdock_core::vt::input::submits_enter(bytes) {
            self.relaunch_requested.store(true, Ordering::SeqCst);
            crate::redraw_signal::notify();
        }
        self.write_user_input(screen, writer, bytes)
    }

    /// Validate and write one automatic phase under the same lock as user
    /// input. A viewer taking over between text and Return cancels that Return.
    #[allow(clippy::significant_drop_tightening)] // Releasing before IO would reorder user input.
    pub fn write_capacity_retry(
        &self,
        screen: &Mutex<ScreenBuffer>,
        writer: &Mutex<Box<dyn Write + Send>>,
        marker_count: usize,
        text_phase: bool,
    ) -> std::io::Result<bool> {
        let mut retry = self.capacity_retry.lock_or_recover();
        let (current_count, turn_in_progress, win32) = {
            let screen = screen.lock_or_recover();
            (
                muxdock_core::agent_dock::capacity_retry::codex_capacity_retry_marker_count(
                    &screen,
                ),
                muxdock_core::agent_dock::capacity_retry::codex_turn_in_progress(&screen),
                screen.modes().win32_input_mode,
            )
        };
        retry.refresh(current_count);
        if !retry.should_submit(marker_count, current_count) {
            return Ok(false);
        }
        if turn_in_progress {
            // Codex is (again) running the turn — its own reconnect owns the
            // error. A Return now would steer `continue` into the live turn.
            if retry.yield_to_running_turn() {
                let mut writer = writer.lock_or_recover();
                writer.write_all(&capacity_retry_cancel_bytes(win32))?;
                writer.flush()?;
            }
            return Ok(false);
        }
        let bytes = if text_phase {
            crate::terminal_handler::terminal_text_bytes("continue", win32)
        } else {
            crate::terminal_handler::terminal_text_bytes(if win32 { "\n" } else { "\r" }, win32)
        };
        let mut writer = writer.lock_or_recover();
        // Record ownership before IO: even a partial write must not leave a
        // later user edit sharing the automatic command's input line.
        if text_phase {
            retry.note_text_written(marker_count);
        } else {
            retry.note_automatic_attempt(marker_count);
        }
        writer.write_all(&bytes)?;
        writer.flush()?;
        self.note_user_input();
        Ok(true)
    }

    #[allow(clippy::significant_drop_tightening)] // Withdraw staged text before releasing ownership.
    pub fn cancel_capacity_retry(
        &self,
        screen: &Mutex<ScreenBuffer>,
        writer: &Mutex<Box<dyn Write + Send>>,
    ) -> std::io::Result<()> {
        let mut retry = self.capacity_retry.lock_or_recover();
        let cancel = retry.note_user_input(true);
        retry.cancel_pending();
        if cancel {
            let win32 = screen.lock_or_recover().modes().win32_input_mode;
            let mut writer = writer.lock_or_recover();
            writer.write_all(&capacity_retry_cancel_bytes(win32))?;
            writer.flush()?;
        }
        Ok(())
    }
}

fn capacity_retry_cancel_bytes(win32: bool) -> Vec<u8> {
    if win32 {
        crate::terminal_handler::win32_input_control_bytes(85, 22, 0x08)
    } else {
        vec![0x15]
    }
}

pub struct TerminalSession {
    pub screen: Arc<Mutex<ScreenBuffer>>,
    /// Parser, screen, and host-sharing terminal sequence under one ordering
    /// boundary. Rendering keeps using `screen`; reader/resize/snapshot paths
    /// use this runtime.
    pub terminal_runtime: Arc<TerminalRuntime>,
    pub writer: Arc<Mutex<Box<dyn Write + Send>>>,
    pub profile_id: String,
    pub profile_name: String,
    /// Tool identity for tab/dock icons. Set at spawn.
    pub tool: ToolKind,
    #[allow(dead_code)]
    pub cwd: String,
    pub program: String,
    pub adapter: Arc<Mutex<AgentAdapter>>,
    /// Master PTY handle for locally owned local/WSL/SSH sessions. Relayed
    /// sessions have no process on this client and store `None`.
    pub pty: Option<Box<dyn Pty>>,
    /// True once the child process has exited. Set by reader EOF on Unix, by
    /// the native process watcher on Windows, or by the guarded `ReapPoll`
    /// fallback if watcher setup failed. `reap_exited_sessions` reads it to
    /// auto-close the tab — fixing the "frozen pane after `/exit`" bug.
    pub exited: Arc<AtomicBool>,
    /// True when child exit has an event-driven signal (the reader EOF path on
    /// Unix, or a native process-handle wait on Windows). If arming the native
    /// watcher failed, the subscription retains the legacy 500ms `try_wait`
    /// fallback for this session only.
    pub exit_watch_armed: bool,
    /// Session entry ID from the sidebar, used to clear the "open" indicator on close.
    pub session_entry_id: Option<String>,
    /// Where Agent Dock stats are computed (local / remote / unsupported).
    /// Resolved at launch so the dock-stat collectors don't depend on
    /// `profile_id` (empty for project-launched sessions).
    pub dock_target: DockTarget,
    /// Wall-clock time the session was created, for Agent Dock uptime.
    pub started_at: std::time::SystemTime,
    /// Observed activity signals (output recency, BEL, in-band error) that
    /// drive the dock's live status. Shared with the reader thread.
    pub activity: Arc<SessionActivity>,
    /// Held-exit state: `Some` once the child exited and muxdock kept the pane
    /// (agent sessions only). `None` while running. Drives the footer, the
    /// Enter-to-relaunch key gate, and the dock status. See [`muxdock_core::exit`].
    pub exit_state: Option<muxdock_core::exit::ExitState>,
    /// How to rebuild this session's command for Enter-to-relaunch. `Some` for
    /// project/launcher agent sessions; `None` for shells and profile sessions
    /// (which reap on exit as before). See [`muxdock_platform::RelaunchInfo`].
    pub relaunch: Option<muxdock_platform::RelaunchInfo>,
    /// Active or recently ended host-sharing controller.
    pub live_share: Option<HostShareController>,
    /// True only while the initial broker connection and `HostOpen` are in
    /// flight.
    pub live_share_connecting: bool,
    /// Active or recently ended joiner-side relay controller. Mutually
    /// exclusive with a real PTY and host-side sharing.
    pub join_share: Option<JoinShareController>,
    pub project_share: Option<crate::shared_project_connection::ProjectTerminal>,
}

impl TerminalSession {
    pub fn is_relay(&self) -> bool {
        self.join_share.is_some() || self.project_share.is_some()
    }
    /// A shared-project tab in control: it sends its grid size to the Host,
    /// whose screen then follows the tab (ADR-0290).
    pub fn relay_host_follows_pane(&self) -> bool {
        self.project_share
            .as_ref()
            .is_some_and(crate::shared_project_connection::ProjectTerminal::can_input)
    }
    /// A relay tab whose size changes can't reach the terminal it shows: a
    /// joined Live Share tab, or a shared-project tab without input control.
    pub fn relay_cannot_resize_source(&self) -> bool {
        self.join_share.is_some()
            || self
                .project_share
                .as_ref()
                .is_some_and(|project| !project.can_input())
    }
    /// Shared-project paths belong to the Host. Until its own file capability
    /// exists, neither local IO nor the legacy SSH/file-fetch path may use them.
    pub fn client_file_operations_allowed(&self) -> bool {
        self.project_share.is_none()
    }
    /// Arm the platform exit signal before publishing this session to the UI.
    /// A successful Windows watcher blocks on the child process handle outside
    /// the iced event loop and wakes the UI exactly once at exit; routine
    /// "still alive" checks therefore never request a frame.
    pub fn arm_exit_watcher(&mut self) {
        if self.exit_watch_armed || self.pty.is_none() {
            self.exit_watch_armed = true;
            return;
        }
        let exited = Arc::clone(&self.exited);
        let result = self
            .pty
            .as_mut()
            .expect("PTY checked above")
            .arm_exit_watcher(Box::new(move || {
                exited.store(true, Ordering::SeqCst);
                crate::redraw_signal::notify();
            }));
        match result {
            Ok(()) => self.exit_watch_armed = true,
            Err(error) => {
                self.exit_watch_armed = false;
                eprintln!("[muxdock] native child exit watcher unavailable: {error}");
            }
        }
    }
}

/// `sessions` (the `Vec<Option<TerminalSession>>` arena) tombstones and
/// reuses slots but never compacts, so a session's index is stable for
/// its lifetime — identical semantics to `dock::SessionId`. The bridge
/// is therefore a transparent cast, not a lookup.
#[inline]
#[must_use]
pub fn sid(session_idx: usize) -> SessionId {
    SessionId(session_idx as u64)
}

#[inline]
#[must_use]
#[allow(clippy::cast_possible_truncation)]
pub fn sidx(id: SessionId) -> usize {
    id.0 as usize
}

/// A terminal tab payload for the dock tree.
#[inline]
#[must_use]
pub fn term_view(session_idx: usize) -> View {
    View::Terminal(sid(session_idx))
}

/// Extract the session index from a terminal `View`. Infallible now that
/// `View` holds terminals only.
#[inline]
#[must_use]
pub fn view_sidx(v: &View) -> usize {
    let View::Terminal(id) = v;
    sidx(*id)
}

pub struct PendingClose {
    pub pty: Box<dyn Pty>,
    pub deadline: Instant,
}

struct HostRelayState {
    sequencer: HostTerminalSequencer,
    generation: u64,
    active: bool,
    sender: Option<mpsc::Sender<HostTerminalOutbound>>,
    failure: Option<HostRelayFailure>,
    /// The next output starts a fresh compression stream (ADR-0257): set when
    /// sharing starts and at every snapshot cut, so a joiner whose snapshot
    /// ends here can decode the output that follows it.
    output_reset_pending: bool,
    /// Output held back to leave with the next frame (ADR-0258). It is parsed
    /// already but has no `terminal_seq` yet; flushing assigns one.
    pending_output: Vec<u8>,
    /// When the last output frame was queued.
    last_output_at: Option<Instant>,
    /// Output until then is sent at once: it is likely the echo of input.
    input_echo_until: Option<Instant>,
    coalesce_window: Duration,
}

/// ADR-0258: output within this long of the previous frame waits and leaves
/// together with whatever follows, at most once per window. Claude Code
/// repaints its status every 100–120 ms, so a shorter window merges little.
const HOST_OUTPUT_COALESCE_WINDOW: Duration = Duration::from_millis(200);
/// Output this soon after input is sent at once, so typing echoes promptly.
const HOST_OUTPUT_ECHO_FAST_PATH: Duration = Duration::from_millis(250);
/// Held output is sent as soon as it reaches this size.
const HOST_OUTPUT_COALESCE_MAX_BYTES: usize = 16 * 1024;

impl HostRelayState {
    fn holds_output(&self, now: Instant) -> bool {
        !self.coalesce_window.is_zero()
            && self.pending_output.len() < HOST_OUTPUT_COALESCE_MAX_BYTES
            && self
                .last_output_at
                .is_some_and(|sent| now.saturating_duration_since(sent) < self.coalesce_window)
            && self.input_echo_until.is_none_or(|until| now >= until)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostRelayFailure {
    pub(crate) recoverable: bool,
    pub(crate) reason: String,
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
struct FeedChange {
    visual: bool,
    title: bool,
    screen_semantic: ScreenSemanticWake,
    synchronized_output: bool,
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
enum ScreenSemanticWake {
    #[default]
    None,
    /// An authoritative or low-churn grid transition which must wake iced now.
    Urgent,
    /// Claude's rendered marker heuristic, eligible for the terminal cadence.
    Coalesced,
}

#[cfg(test)]
impl FeedChange {
    const fn repaint(self) -> bool {
        self.visual || self.title
    }
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum FeedNotification {
    #[default]
    None,
    RoutineVisual,
    CoalescedSemantic,
    UrgentSemantic,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct ScreenSemanticFingerprint {
    /// Effective present-tense busy state. Claude's retry countdown is
    /// equivalent to its normal interrupt marker for Agent Dock status.
    busy: bool,
    /// Claude returned to its composer while one or more background shells
    /// are still running.
    background_shell_wait: bool,
    /// Codex's temporary model-capacity error must wake the application even
    /// when the terminal canvas is backgrounded.
    capacity_retry_markers: Option<usize>,
    /// Display-only context from the committed Codex composer footer.
    context_used_percent: Option<u8>,
    codex_model_effort: Option<(String, String)>,
    background_terminals: Option<u32>,
}

impl ScreenSemanticFingerprint {
    fn status(&self) -> (bool, bool) {
        (self.busy, self.background_shell_wait)
    }

    fn capture(tool: ToolKind, screen: &ScreenBuffer, previous: Option<&Self>) -> Self {
        let marker_busy = tool
            .busy_markers()
            .iter()
            .any(|marker| screen.visible_contains(marker));
        if tool != ToolKind::ClaudeCode {
            let rows = (tool == ToolKind::Codex).then(|| screen.visible_rows());
            let cursor = usize::from(screen.cursor_row());
            return Self {
                busy: marker_busy,
                background_shell_wait: false,
                capacity_retry_markers: (tool == ToolKind::Codex)
                    .then(|| {
                        muxdock_core::agent_dock::capacity_retry::codex_capacity_retry_marker_count(
                            screen,
                        )
                    })
                    .flatten(),
                context_used_percent: rows.as_ref().and_then(|rows| {
                    muxdock_core::project_view::codex::parse_codex_context_percent(rows, cursor)
                }),
                codex_model_effort: rows.as_ref().and_then(|rows| {
                    muxdock_core::project_view::codex::parse_codex_model_effort(rows, cursor)
                        .or_else(|| {
                            // The picker hides the footer. Keep the confirmed pair
                            // while the user considers a session-only override.
                            let pair = previous?.codex_model_effort.as_ref()?;
                            rows.iter()
                                .any(|row| {
                                    let row = row.trim();
                                    row == "› /model"
                                        || row == "Select Model and Effort"
                                        || row.starts_with("Select Reasoning Level for ")
                                })
                                .then(|| pair.clone())
                        })
                }),
                background_terminals: rows.as_ref().and_then(|rows| {
                    muxdock_core::project_view::codex::parse_codex_background_terminals(
                        rows, cursor,
                    )
                }),
            };
        }

        let rows = screen.visible_rows();
        let retry_busy =
            muxdock_core::project_view::claude_code::parse_claude_retry_line_indexed(&rows)
                .is_some();
        // Newer Claude Code builds can omit the legacy "esc to interrupt"
        // suffix from the live row (for example, `✳ Computing… (14m 51s · …)`).
        // The working-line parser is stricter than a generic duration match;
        // treat a recognized row as the same present-tense busy signal so a
        // relayed Live Remote session is counted as Running.
        let working_busy =
            muxdock_core::project_view::claude_code::parse_claude_working_line_indexed(&rows)
                .is_some();
        let background_shell_wait =
            muxdock_core::project_view::claude_code::parse_claude_shell_wait_line_indexed(&rows)
                .is_some();
        Self {
            busy: marker_busy || retry_busy || working_busy,
            background_shell_wait,
            capacity_retry_markers: None,
            context_used_percent: None,
            codex_model_effort: None,
            background_terminals: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ScreenSemanticTracking {
    tool: ToolKind,
    fingerprint: ScreenSemanticFingerprint,
    /// This Codex session has titled itself with the running spinner, so its
    /// plain title means Idle. Never set with `[tui] animations = false`
    /// (ADR-0274).
    codex_title_spinner_seen: bool,
}

impl Default for HostRelayState {
    fn default() -> Self {
        Self {
            sequencer: HostTerminalSequencer::new(),
            generation: 0,
            active: false,
            sender: None,
            failure: None,
            output_reset_pending: true,
            pending_output: Vec::new(),
            last_output_at: None,
            input_echo_until: None,
            coalesce_window: HOST_OUTPUT_COALESCE_WINDOW,
        }
    }
}

/// Ordered owner of parser and screen mutations for one real PTY.
pub struct TerminalRuntime {
    screen: Arc<Mutex<ScreenBuffer>>,
    parser: Mutex<VtParser<SharedScreen>>,
    relay: Mutex<HostRelayState>,
    /// Whether this terminal currently has a mounted canvas in a renderable
    /// window. The reader still parses every byte while false; it only avoids
    /// waking iced for routine background output.
    render_visible: AtomicBool,
    /// Grid/cursor changes accumulated while synchronized output is enabled.
    /// `CSI ? 2026 l` publishes the batch once, without a timer or frame cap.
    visual_pending: AtomicBool,
    /// Normalized terminal-title change awaiting notification classification.
    /// Kept separate so a visibility transition cannot drop an iced-chrome wake.
    title_pending: AtomicBool,
    /// Optional event-driven native frame route. Returning `true` means an
    /// acknowledged native-exclusive surface owns the visible grid, so iced
    /// needs no routine terminal redraw for this visual batch. Title/chrome,
    /// adapter metadata, BEL, and exit remain iced-owned urgent wakes.
    native_visual_notifier: Mutex<Option<Arc<dyn Fn() -> bool + Send + Sync>>>,
    /// Present-tense status signals scraped from the terminal grid. This is
    /// configured once the session's real tool identity is known; plain visual
    /// output remains unclassified until then.
    screen_semantics: Mutex<Option<ScreenSemanticTracking>>,
    /// The PTY reader whose output this runtime takes. A relaunch in the same
    /// pane moves it on, so the old reader's late bytes are dropped (ADR-0264).
    reader_epoch: AtomicU64,
}

/// CAN ends any sequence the dead process left half-written, then RIS resets
/// the grid, modes, title and scrollback for the relaunched one.
const RELAUNCH_RESET: &[u8] = b"\x18\x1bc";

impl TerminalRuntime {
    #[must_use]
    pub fn new(screen: Arc<Mutex<ScreenBuffer>>) -> Arc<Self> {
        Self::from_native_parser(VtParser::new(SharedScreen::new(screen)))
    }

    /// Take the existing native parser once, including partial VT/UTF-8 state
    /// and the original screen's private protocol-reply callback.
    pub(crate) fn from_native_parser(parser: VtParser<SharedScreen>) -> Arc<Self> {
        let screen = parser.sink().screen();
        Arc::new(Self {
            screen,
            parser: Mutex::new(parser),
            relay: Mutex::new(HostRelayState::default()),
            // Keep startup output responsive until the first application view
            // synchronizes the active-tab state across all windows.
            render_visible: AtomicBool::new(true),
            visual_pending: AtomicBool::new(false),
            title_pending: AtomicBool::new(false),
            native_visual_notifier: Mutex::new(None),
            screen_semantics: Mutex::new(None),
            reader_epoch: AtomicU64::new(0),
        })
    }

    /// Restore a relayed terminal from a semantic host snapshot.
    ///
    /// The parser sink and renderer share the same restored screen. Runtime
    /// callbacks are intentionally left unset because a joiner has no local
    /// PTY to answer.
    pub fn from_bootstrap(
        snapshot: TerminalBootstrapV1,
    ) -> Result<(TerminalSeq, Arc<Self>), SnapshotValidationError> {
        let size = snapshot.canonical_size;
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: size.cols,
            rows: size.rows,
        })));
        let sink_screen = Arc::clone(&screen);
        let (base_terminal_seq, parser) =
            VtParser::<SharedScreen>::import_terminal_bootstrap_with_screen_sink(
                snapshot,
                move |restored| {
                    *sink_screen.lock_or_recover() = restored;
                    SharedScreen::new(sink_screen)
                },
            )?;
        Ok((
            base_terminal_seq,
            Arc::new(Self {
                screen,
                parser: Mutex::new(parser),
                relay: Mutex::new(HostRelayState::default()),
                render_visible: AtomicBool::new(true),
                visual_pending: AtomicBool::new(false),
                title_pending: AtomicBool::new(false),
                native_visual_notifier: Mutex::new(None),
                screen_semantics: Mutex::new(None),
                reader_epoch: AtomicU64::new(0),
            }),
        ))
    }

    /// Atomically replace a relayed terminal's parser and screen from a fresh
    /// host snapshot while preserving the runtime identity mounted by the UI.
    pub fn restore_bootstrap(
        &self,
        snapshot: TerminalBootstrapV1,
    ) -> Result<TerminalSeq, SnapshotValidationError> {
        let mut parser_guard = self.parser.lock_or_recover();
        let sink_screen = Arc::clone(&self.screen);
        let (base_terminal_seq, parser) =
            VtParser::<SharedScreen>::import_terminal_bootstrap_with_screen_sink(
                snapshot,
                move |restored| {
                    *sink_screen.lock_or_recover() = restored;
                    SharedScreen::new(sink_screen)
                },
            )?;
        *parser_guard = parser;
        drop(parser_guard);
        let screen = self.screen.lock_or_recover();
        if let Some(tracking) = self.screen_semantics.lock_or_recover().as_mut() {
            tracking.fingerprint = ScreenSemanticFingerprint::capture(tracking.tool, &screen, None);
        }
        drop(screen);
        self.visual_pending.store(false, Ordering::Relaxed);
        self.title_pending.store(false, Ordering::Relaxed);
        Ok(base_terminal_seq)
    }

    #[must_use]
    pub fn screen(&self) -> Arc<Mutex<ScreenBuffer>> {
        Arc::clone(&self.screen)
    }

    /// Mark whether routine PTY output should request an immediate redraw.
    ///
    /// Relaxed ordering is sufficient: the screen mutex synchronizes terminal
    /// contents, and a briefly stale visibility hint can only add or defer one
    /// coalesced repaint. Re-activation also emits an immediate follow-up wake
    /// so a background relay surface cannot remain stale after selection.
    pub fn set_render_visible(&self, visible: bool) {
        let previous = self.render_visible.swap(visible, Ordering::Relaxed);
        if previous != visible {
            // Do not carry a synchronized/background batch into a later read.
            self.visual_pending.store(false, Ordering::Relaxed);
            // The active-tab view normally causes iced to render once, but a
            // background relay can also have had its retained GPU surface
            // released. Wake one explicit follow-up frame after reactivation
            // so the freshly visible terminal is prepared and composited
            // instead of leaving the pane at its background colour.
            if visibility_transition_requires_follow_up(previous, visible) {
                crate::redraw_signal::notify_render_now();
            }
        }
    }

    /// Install or replace the event-driven native visual route for this
    /// runtime. The callback is invoked without holding parser/screen locks.
    pub fn set_native_visual_notifier(
        &self,
        notifier: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    ) {
        *self.native_visual_notifier.lock_or_recover() = notifier;
    }

    /// Configure the tool-specific, present-tense screen signals that must wake
    /// iced-owned status chrome even while a native-exclusive surface owns the
    /// terminal grid.
    ///
    /// Call this before starting the PTY reader (or before applying relay
    /// output). The current grid establishes the baseline, so configuration
    /// itself never fabricates a semantic transition. Repeating the same tool
    /// preserves the current baseline.
    pub fn set_screen_semantic_tool(&self, tool: ToolKind) {
        if self
            .screen_semantics
            .lock_or_recover()
            .as_ref()
            .is_some_and(|current| current.tool == tool)
        {
            return;
        }

        // Serialize with parser feeds so the captured grid and installed
        // baseline are one atomic configuration boundary.
        let parser_guard = self.parser.lock_or_recover();
        let screen = self.screen.lock_or_recover();
        let fingerprint = ScreenSemanticFingerprint::capture(tool, &screen, None);
        let codex_title_spinner_seen = tool == ToolKind::Codex
            && muxdock_core::agent_dock::title_state::codex_title_shows_spinner(screen.title());
        drop(screen);
        let mut tracking = self.screen_semantics.lock_or_recover();
        if tracking.as_ref().is_none_or(|current| current.tool != tool) {
            *tracking = Some(ScreenSemanticTracking {
                tool,
                fingerprint,
                codex_title_spinner_seen,
            });
        }
        drop(tracking);
        drop(parser_guard);
    }

    /// Return the committed grid-derived status consumed by Agent Dock.
    ///
    /// Parser feeds update this snapshot immediately outside DEC synchronized
    /// output and only at the reset boundary inside it. Holding the screen lock
    /// while reading the snapshot prevents a global semantic wake from
    /// observing an in-flight grid with a stale/new baseline mismatch.
    pub(crate) fn screen_semantics_for_status(&self, tool: ToolKind) -> (bool, bool) {
        let screen = self.screen.lock_or_recover();
        let guard = self.screen_semantics.lock_or_recover();
        let tracking = guard.as_ref().filter(|tracking| tracking.tool == tool);
        let status = if tool == ToolKind::Codex
            && muxdock_core::agent_dock::title_state::codex_title_is_authoritative(
                screen.title(),
                tracking.is_some_and(|tracking| tracking.codex_title_spinner_seen),
            ) {
            // ADR-0103: the recognized Codex title is authoritative. Keep the
            // raw committed fingerprint internally for title-less fallback,
            // but never let a stale grid marker override Idle/Waiting here.
            // A plain title counts only once a spinner proved this Codex
            // titles its turns (ADR-0274).
            (false, false)
        } else {
            tracking.map_or_else(
                || ScreenSemanticFingerprint::capture(tool, &screen, None).status(),
                |tracking| tracking.fingerprint.status(),
            )
        };
        drop(guard);
        drop(screen);
        status
    }

    pub(crate) fn codex_model_effort(&self) -> Option<(String, String)> {
        self.screen_semantics
            .lock_or_recover()
            .as_ref()
            .and_then(|tracking| tracking.fingerprint.codex_model_effort.clone())
    }

    pub(crate) fn codex_background_terminals(&self) -> Option<u32> {
        self.screen_semantics
            .lock_or_recover()
            .as_ref()
            .and_then(|tracking| tracking.fingerprint.background_terminals)
    }

    pub(crate) fn codex_context_used_percent(&self) -> Option<u8> {
        self.screen_semantics
            .lock_or_recover()
            .as_ref()
            .filter(|tracking| tracking.tool == ToolKind::Codex)
            .and_then(|tracking| tracking.fingerprint.context_used_percent)
    }

    fn notify_native_visual(&self) -> bool {
        let notifier = self.native_visual_notifier.lock_or_recover().clone();
        notifier.is_some_and(|notify| notify())
    }

    fn should_notify_after_feed(
        &self,
        change: FeedChange,
        adapter_semantic_changed: bool,
    ) -> FeedNotification {
        if change.visual {
            self.visual_pending.store(true, Ordering::Relaxed);
        }
        if change.title {
            self.title_pending.store(true, Ordering::Relaxed);
        }

        let render_visible = self.render_visible.load(Ordering::Relaxed);
        if !render_visible {
            // The selecting/restoring action paints the latest parsed grid.
            // Title state belongs to iced chrome and must still produce an
            // urgent wake while the terminal canvas itself is in the background.
            self.visual_pending.store(false, Ordering::Relaxed);
        }
        let title_changed = self.title_pending.swap(false, Ordering::Relaxed);

        // Session UUID / remote PID capture affects binding outside the grid.
        // It must not wait for another visual byte (or synchronized-output
        // reset), including for a terminal that is currently in the background.
        // Normalized title changes have the same urgent semantics because they
        // update iced-owned tab/window chrome. Claude's grid scrape is a
        // heuristic which may churn across arbitrary PTY reads, so it shares
        // the high-cost terminal cadence. Authoritative urgent signals win
        // when a read contains both classes.
        let semantic_notification = if adapter_semantic_changed
            || change.screen_semantic == ScreenSemanticWake::Urgent
            || title_changed
        {
            Some(FeedNotification::UrgentSemantic)
        } else if change.screen_semantic == ScreenSemanticWake::Coalesced {
            Some(FeedNotification::CoalescedSemantic)
        } else {
            None
        };
        if let Some(notification) = semantic_notification {
            if render_visible && !change.synchronized_output {
                // This semantic wake also publishes any visual change from the
                // same read; do not emit a duplicate wake on the next no-op.
                let visual = self.visual_pending.swap(false, Ordering::Relaxed);
                if visual {
                    let _native_exclusive = self.notify_native_visual();
                }
            }
            return notification;
        }

        if !render_visible {
            return FeedNotification::None;
        }
        if change.synchronized_output {
            return FeedNotification::None;
        }

        let visual = self.visual_pending.swap(false, Ordering::Relaxed);
        let native_exclusive = visual && self.notify_native_visual();
        if visual && !native_exclusive {
            FeedNotification::RoutineVisual
        } else {
            FeedNotification::None
        }
    }

    /// Parse and relay PTY output. Callers that already arrange their own UI
    /// wake-up (for example Live Share tests/transport paths) do not need the
    /// per-feed classification used by the local reader thread.
    #[cfg(test)]
    pub fn feed_output(&self, bytes: &[u8]) {
        let _ = self.feed_output_classified(bytes);
    }

    #[cfg(test)]
    fn feed_output_classified(&self, bytes: &[u8]) -> FeedChange {
        let mut relay = self.relay.lock_or_recover();
        let change = self.feed_output_locked(&mut relay, bytes);
        drop(relay);
        change
    }

    /// Parse output and pass it to a host share. The caller holds the relay
    /// lock, which orders every feed against snapshot cuts and relaunches.
    fn feed_output_locked(&self, relay: &mut HostRelayState, bytes: &[u8]) -> FeedChange {
        let change = self.parse_output_classified(bytes);
        if relay.sender.is_none() {
            relay.pending_output.clear();
            if relay.active && relay.failure.is_some() {
                let _ = relay.sequencer.next_output();
            }
            return change;
        }
        relay.pending_output.extend_from_slice(bytes);
        let now = Instant::now();
        if !relay.holds_output(now) {
            flush_host_output_locked(relay, now);
        }
        change
    }

    /// The reader generation a newly spawned PTY reader takes output under.
    pub(crate) fn reader_epoch(&self) -> u64 {
        self.reader_epoch.load(Ordering::SeqCst)
    }

    /// Feed output read by the reader of `epoch`. `None` once a relaunch has
    /// handed the runtime to a newer PTY: the old reader keeps draining its
    /// pipe so the dead PTY can close, but its bytes are dropped. The check
    /// runs under the relay lock, so no byte lands after the relaunch reset.
    fn feed_reader_output_classified(&self, epoch: u64, bytes: &[u8]) -> Option<FeedChange> {
        let mut relay = self.relay.lock_or_recover();
        if self.reader_epoch.load(Ordering::SeqCst) != epoch {
            return None;
        }
        let change = self.feed_output_locked(&mut relay, bytes);
        drop(relay);
        Some(change)
    }

    /// Hand this runtime to a process relaunched in the same pane (ADR-0264).
    /// Output from earlier readers is dropped from now on, and a full reset
    /// clears what the dead process left. The reset is parsed like output, so
    /// Live Share viewers apply it too and a share of the pane continues on
    /// the same terminal stream without a new snapshot.
    pub(crate) fn begin_relaunch(&self) {
        let mut relay = self.relay.lock_or_recover();
        self.reader_epoch.fetch_add(1, Ordering::SeqCst);
        let _change = self.feed_output_locked(&mut relay, RELAUNCH_RESET);
        drop(relay);
    }

    /// Send output held back by coalescing (ADR-0258). The host task calls this
    /// one window after each output frame.
    pub(crate) fn flush_host_output(&self, generation: u64) {
        let mut relay = self.relay.lock_or_recover();
        if relay.generation == generation && relay.active {
            flush_host_output_locked(&mut relay, Instant::now());
        }
    }

    /// How long output may wait for the next frame (zero: never).
    pub(crate) fn host_output_coalesce_window(&self) -> Duration {
        self.relay.lock_or_recover().coalesce_window
    }

    /// A viewer typed: send the output that follows at once, so the echo does
    /// not wait for the coalescing window.
    pub(crate) fn note_remote_input(&self) {
        self.relay.lock_or_recover().input_echo_until =
            Some(Instant::now() + HOST_OUTPUT_ECHO_FAST_PATH);
    }

    #[cfg(test)]
    pub(crate) fn set_host_output_coalesce_window(&self, window: Duration) {
        self.relay.lock_or_recover().coalesce_window = window;
    }

    /// Remember that this Codex session titles its turns with the running
    /// spinner, from then on making its plain title an authoritative Idle.
    fn note_codex_title_spinner(&self, screen: &ScreenBuffer) {
        if !muxdock_core::agent_dock::title_state::codex_title_shows_spinner(screen.title()) {
            return;
        }
        if let Some(tracking) = self
            .screen_semantics
            .lock_or_recover()
            .as_mut()
            .filter(|tracking| tracking.tool == ToolKind::Codex)
        {
            tracking.codex_title_spinner_seen = true;
        }
    }

    fn parse_output_classified(&self, bytes: &[u8]) -> FeedChange {
        let mut parser = self.parser.lock_or_recover();
        let (before, synchronized_before) = {
            let screen = self.screen.lock_or_recover();
            (screen.revision(), screen.modes().synchronized_output)
        };
        parser.feed(bytes);
        let screen = self.screen.lock_or_recover();
        let after = screen.revision();
        let visual = after.visual_changed_since(before);
        let title = after.title_changed_since(before);
        if title {
            self.note_codex_title_spinner(&screen);
        }
        let synchronized_output = screen.modes().synchronized_output;
        // DEC synchronized output is one logical terminal frame. Keep the
        // committed Agent Dock fingerprint stable while that frame is open,
        // then compare its final grid once on reset. The reset itself may not
        // change a visible cell, so synchronized_before is also a commit cue.
        let semantic_commit = !synchronized_output && (visual || synchronized_before);
        let screen_semantic = if semantic_commit {
            let mut tracking = self.screen_semantics.lock_or_recover();
            tracking
                .as_mut()
                .map_or(ScreenSemanticWake::None, |tracking| {
                    let next = ScreenSemanticFingerprint::capture(
                        tracking.tool,
                        &screen,
                        Some(&tracking.fingerprint),
                    );
                    let changed = next != tracking.fingerprint;
                    let capacity_retry_changed =
                        next.capacity_retry_markers != tracking.fingerprint.capacity_retry_markers;
                    let footer_changed = next.context_used_percent
                        != tracking.fingerprint.context_used_percent
                        || next.codex_model_effort != tracking.fingerprint.codex_model_effort
                        || next.background_terminals != tracking.fingerprint.background_terminals;
                    tracking.fingerprint = next;
                    // Current Codex publishes an authoritative OSC title for Idle,
                    // Running, and Waiting. Keep its raw committed grid snapshot
                    // available to status consumers, but do not let that duplicate
                    // signal wake iced while a recognized title is authoritative.
                    // Without animations the title is never authoritative for
                    // Idle, and the grid marker wakes as before ADR-0103
                    // (ADR-0274).
                    let authoritative_codex_title = tracking.tool == ToolKind::Codex
                        && muxdock_core::agent_dock::title_state::codex_title_is_authoritative(
                            screen.title(),
                            tracking.codex_title_spinner_seen,
                        );
                    if !changed
                        || (authoritative_codex_title && !capacity_retry_changed && !footer_changed)
                    {
                        ScreenSemanticWake::None
                    } else if tracking.tool == ToolKind::ClaudeCode {
                        // Claude's visible marker can be cleared and rewritten in
                        // separate unsynchronized reads. Preserve the semantic
                        // reason, but let high-cost windows coalesce these inferred
                        // transitions with routine terminal presentation.
                        ScreenSemanticWake::Coalesced
                    } else {
                        ScreenSemanticWake::Urgent
                    }
                })
        } else {
            ScreenSemanticWake::None
        };
        drop(screen);
        drop(parser);
        FeedChange {
            visual,
            title,
            screen_semantic,
            synchronized_output,
        }
    }

    /// Apply one ordered relay frame and preserve whether its wake is routine
    /// terminal paint or urgent iced-owned semantic chrome.
    pub(crate) fn apply_relay_output_classified(&self, bytes: &[u8]) -> FeedNotification {
        let change = {
            let _relay = self.relay.lock_or_recover();
            self.parse_output_classified(bytes)
        };
        self.should_notify_after_feed(change, false)
    }

    /// Apply one already-authenticated and ordered host output frame to a
    /// relayed terminal without allocating a new host-side sequence. Returns
    /// whether the joiner should wake iced for a semantic visual/title change.
    #[cfg(test)]
    fn apply_relay_output(&self, bytes: &[u8]) -> bool {
        self.apply_relay_output_classified(bytes) != FeedNotification::None
    }

    /// Apply one already-authenticated and ordered canonical host resize.
    ///
    /// Local pane/window geometry must never call this path.
    pub fn apply_relay_resize(&self, cols: u16, rows: u16) -> bool {
        let _relay = self.relay.lock_or_recover();
        let mut screen = self.screen.lock_or_recover();
        let current = screen.size();
        if current.cols == cols && current.rows == rows {
            return false;
        }
        screen.resize(ScreenSize { cols, rows });
        true
    }

    pub fn resize_with(&self, cols: u16, rows: u16, resize_pty: impl FnOnce()) -> bool {
        self.resize_with_optional_viewport(cols, rows, None, resize_pty)
            .0
    }

    /// Resize a local owner while atomically remapping a scrolled-back
    /// app-managed viewport through any committed-history reflow.
    pub fn resize_with_scrollback_view(
        &self,
        cols: u16,
        rows: u16,
        viewport: ScrollbackViewportAnchor,
        resize_pty: impl FnOnce(),
    ) -> (bool, ScrollbackViewportAnchor) {
        let (changed, next_viewport) =
            self.resize_with_optional_viewport(cols, rows, Some(viewport), resize_pty);
        (changed, next_viewport.unwrap_or(viewport))
    }

    fn resize_with_optional_viewport(
        &self,
        cols: u16,
        rows: u16,
        mut viewport: Option<ScrollbackViewportAnchor>,
        resize_pty: impl FnOnce(),
    ) -> (bool, Option<ScrollbackViewportAnchor>) {
        let mut relay = self.relay.lock_or_recover();
        let changed = {
            let mut screen = self.screen.lock_or_recover();
            let current = screen.size();
            if current.cols == cols && current.rows == rows {
                false
            } else {
                let new_size = ScreenSize { cols, rows };
                if let Some(current_viewport) = viewport {
                    viewport =
                        Some(screen.resize_preserving_scrollback_view(new_size, current_viewport));
                } else {
                    screen.resize(new_size);
                }
                true
            }
        };
        if !changed {
            return (false, viewport);
        }
        resize_pty();

        // Output written before the resize leaves before it (ADR-0258).
        flush_host_output_locked(&mut relay, Instant::now());
        let Some(sender) = relay.sender.clone() else {
            if relay.active && relay.failure.is_some() {
                let _ = relay.sequencer.next_resize();
            }
            return (true, viewport);
        };
        let Ok(event) = relay.sequencer.next_resize() else {
            record_host_relay_failure(&mut relay, false, "terminal resize sequence is exhausted");
            return (true, viewport);
        };
        let outbound = HostTerminalOutbound::Resize {
            terminal_seq: event.terminal_seq(),
            cols,
            rows,
        };
        if sender.try_send(outbound).is_err() {
            record_host_relay_failure(&mut relay, true, "host relay resize queue is full");
        }
        drop(relay);
        (true, viewport)
    }

    pub fn attach_host_share(
        &self,
        sender: mpsc::Sender<HostTerminalOutbound>,
    ) -> Result<u64, String> {
        self.attach_host_share_after(sender, TerminalSeq::ZERO)
    }

    /// Attach a share whose first terminal event follows `last_terminal_seq`.
    /// A room taken back after a restart starts above every sequence its
    /// earlier run used (ADR-0293).
    pub fn attach_host_share_after(
        &self,
        sender: mpsc::Sender<HostTerminalOutbound>,
        last_terminal_seq: TerminalSeq,
    ) -> Result<u64, String> {
        let mut relay = self.relay.lock_or_recover();
        if relay.sender.is_some() {
            return Err("this terminal is already being shared".to_owned());
        }
        relay.generation = relay.generation.wrapping_add(1).max(1);
        relay.sequencer = HostTerminalSequencer::from_last_terminal_seq(last_terminal_seq);
        relay.active = true;
        relay.sender = Some(sender);
        relay.failure = None;
        relay.output_reset_pending = true;
        relay.pending_output.clear();
        relay.last_output_at = None;
        relay.input_echo_until = None;
        Ok(relay.generation)
    }

    pub fn detach_host_share(&self, generation: u64) {
        let mut relay = self.relay.lock_or_recover();
        if relay.generation == generation {
            relay.active = false;
            relay.sender = None;
            relay.failure = None;
        }
    }

    pub(crate) fn reattach_host_share(
        &self,
        generation: u64,
        sender: mpsc::Sender<HostTerminalOutbound>,
    ) -> Result<(), String> {
        let mut relay = self.relay.lock_or_recover();
        if relay.generation != generation || !relay.active {
            return Err("sharing ended before host relay reattach".to_owned());
        }
        relay.sender = Some(sender);
        relay.failure = None;
        drop(relay);
        Ok(())
    }

    pub(crate) fn host_share_failure(&self, generation: u64) -> Option<HostRelayFailure> {
        let relay = self.relay.lock_or_recover();
        (relay.generation == generation && relay.active)
            .then(|| relay.failure.clone())
            .flatten()
    }

    pub(crate) fn record_host_share_failure(
        &self,
        generation: u64,
        recoverable: bool,
        reason: impl Into<String>,
    ) {
        let mut relay = self.relay.lock_or_recover();
        if relay.generation == generation && relay.active {
            record_host_relay_failure(&mut relay, recoverable, reason);
        }
    }

    pub fn host_share_terminal_seq(&self, generation: u64) -> Result<TerminalSeq, String> {
        let relay = self.relay.lock_or_recover();
        if relay.generation != generation || !relay.active {
            return Err("sharing ended before terminal sequence capture".to_owned());
        }
        Ok(relay.sequencer.last_terminal_seq())
    }

    // The relay guard is the ordering barrier: releasing it before parser and
    // screen export would let output or resize cross the snapshot cut.
    #[allow(clippy::significant_drop_tightening)]
    pub fn encode_snapshot_for_share(
        &self,
        generation: u64,
    ) -> Result<(TerminalSeq, EncodedSnapshotV1), String> {
        let snapshot = {
            let mut relay = self.relay.lock_or_recover();
            if relay.generation != generation || !relay.active {
                return Err("sharing ended before terminal snapshot export".to_owned());
            }
            // Held output is already in the screen, so it must take its
            // sequence number before the cut (ADR-0258).
            flush_host_output_locked(&mut relay, Instant::now());
            if let Some(failure) = &relay.failure {
                return Err(failure.reason.clone());
            }
            let base_terminal_seq = relay.sequencer.snapshot_cut().base_terminal_seq();
            relay.output_reset_pending = true;
            let parser = self.parser.lock_or_recover();
            let screen = self.screen.lock_or_recover();
            parser
                .export_terminal_bootstrap_with_screen(&screen, base_terminal_seq)
                .map_err(|error| format!("terminal snapshot export failed: {error}"))?
        };
        let base_terminal_seq = snapshot.base_terminal_seq;
        let encoded = encode_snapshot(&snapshot)
            .map_err(|error| format!("terminal snapshot encoding failed: {error}"))?;
        Ok((base_terminal_seq, encoded))
    }

    pub fn enqueue_snapshot_for_share(
        &self,
        generation: u64,
        client_id: ClientId,
        base_terminal_seq: TerminalSeq,
        encoded: EncodedSnapshotV1,
    ) -> Result<(), String> {
        let mut relay = self.relay.lock_or_recover();
        if relay.generation != generation || !relay.active {
            return Err("sharing ended before terminal snapshot delivery".to_owned());
        }
        if let Some(failure) = &relay.failure {
            return Err(failure.reason.clone());
        }
        let Some(sender) = relay.sender.clone() else {
            record_host_relay_failure(&mut relay, true, "host relay sender is unavailable");
            return Err("sharing ended before terminal snapshot delivery".to_owned());
        };
        if sender
            .try_send(HostTerminalOutbound::Snapshot {
                client_id,
                base_terminal_seq,
                encoded,
            })
            .is_err()
        {
            record_host_relay_failure(&mut relay, true, "host relay snapshot queue is full");
            drop(relay);
            return Err("host relay queue is full; sharing stopped".to_owned());
        }
        drop(relay);
        Ok(())
    }
}

#[must_use]
const fn visibility_transition_requires_follow_up(previous: bool, visible: bool) -> bool {
    !previous && visible
}

/// Give held output its sequence number and queue it as one frame.
fn flush_host_output_locked(relay: &mut HostRelayState, now: Instant) {
    if relay.pending_output.is_empty() {
        return;
    }
    let bytes = std::mem::take(&mut relay.pending_output);
    let Some(sender) = relay.sender.clone() else {
        return;
    };
    let Ok(event) = relay.sequencer.next_output() else {
        record_host_relay_failure(relay, false, "terminal output sequence is exhausted");
        return;
    };
    let outbound = HostTerminalOutbound::Output {
        terminal_seq: event.terminal_seq(),
        reset: std::mem::take(&mut relay.output_reset_pending),
        bytes,
    };
    relay.last_output_at = Some(now);
    if sender.try_send(outbound).is_err() {
        record_host_relay_failure(relay, true, "host relay output queue is full");
    }
}

fn record_host_relay_failure(
    relay: &mut HostRelayState,
    recoverable: bool,
    reason: impl Into<String>,
) {
    if !relay.active || relay.failure.is_some() {
        return;
    }
    relay.sender = None;
    relay.failure = Some(HostRelayFailure {
        recoverable,
        reason: reason.into(),
    });
}

fn parse_adapter_semantics(adapter: &mut AgentAdapter, bytes: &[u8]) -> bool {
    let remote_pid_before = adapter.captured_remote_pid();
    let captured_session = adapter.parse_output(bytes).is_some_and(|meta| {
        eprintln!(
            "[muxdock] [{}] captured session UUID: {} (cwd={})",
            crate::now_stamp(),
            meta.id,
            meta.cwd
        );
        true
    });

    captured_session || adapter.captured_remote_pid() != remote_pid_before
}

#[allow(clippy::needless_pass_by_value)]
pub fn spawn_reader_thread(
    pty: &Box<dyn Pty>,
    terminal_runtime: Arc<TerminalRuntime>,
    adapter: Arc<Mutex<AgentAdapter>>,
    writer: Arc<Mutex<Box<dyn Write + Send>>>,
    exited: Arc<AtomicBool>,
    activity: Arc<SessionActivity>,
    disconnect_hint: Option<String>,
) {
    let screen = terminal_runtime.screen();
    {
        let writer = Arc::clone(&writer);
        if let Ok(mut s) = screen.lock() {
            s.set_reply_writer(move |reply: &str| {
                if let Ok(mut w) = writer.lock() {
                    let _ = w.write_all(reply.as_bytes());
                    let _ = w.flush();
                }
            });
        }
    }
    // BEL → "needs input": agents ring the bell on permission prompts and
    // at turn end. Tool-agnostic; cleared when the user sends input.
    {
        let activity = Arc::clone(&activity);
        if let Ok(mut s) = screen.lock() {
            s.set_bell_notifier(move || {
                activity.waiting.store(true, Ordering::SeqCst);
                crate::redraw_signal::notify();
            });
        }
    }

    let epoch = terminal_runtime.reader_epoch();
    let mut reader = pty.reader();
    thread::spawn(move || {
        let mut buf = [0u8; 4096];
        let mut total: u64 = 0;
        loop {
            match reader.read(&mut buf) {
                Ok(0) => {
                    eprintln!("[muxdock] reader EOF after {total} bytes — child exited");
                    if let Some(hint) = disconnect_hint.as_deref() {
                        let _ = terminal_runtime.feed_reader_output_classified(
                            epoch,
                            format!("\r\n{hint}\r\n").as_bytes(),
                        );
                    }
                    // Flag the dead child and wake the UI one final time so
                    // it can reap the session (the per-read notify() below
                    // won't fire again — this thread is about to exit).
                    exited.store(true, Ordering::SeqCst);
                    crate::redraw_signal::notify();
                    break;
                }
                Ok(n) => {
                    let bytes = &buf[..n];
                    total += n as u64;
                    // A relaunch moved the pane to a newer PTY: keep
                    // draining this one, but its bytes go nowhere.
                    let Some(change) = terminal_runtime.feed_reader_output_classified(epoch, bytes)
                    else {
                        continue;
                    };
                    let adapter_semantic_changed = adapter
                        .lock()
                        .is_ok_and(|mut adapter| parse_adapter_semantics(&mut adapter, bytes));
                    // Routine grid changes wake only a visible runtime and may
                    // be frame-limited. Synchronized output accumulates visual
                    // revisions until reset. Title/binding metadata and
                    // BEL/exit remain urgent out-of-band signals.
                    match terminal_runtime
                        .should_notify_after_feed(change, adapter_semantic_changed)
                    {
                        FeedNotification::None => {}
                        FeedNotification::RoutineVisual => {
                            crate::redraw_signal::notify_terminal();
                        }
                        FeedNotification::CoalescedSemantic => {
                            crate::redraw_signal::notify_terminal_semantic();
                        }
                        FeedNotification::UrgentSemantic => {
                            crate::redraw_signal::notify();
                        }
                    }
                }
                Err(e) => {
                    eprintln!("[muxdock] reader I/O error after {total} bytes: {e}");
                    // A master-side read error means the PTY is gone; treat
                    // it the same as EOF so the session is reaped.
                    exited.store(true, Ordering::SeqCst);
                    crate::redraw_signal::notify();
                    break;
                }
            }
        }
    });
}

fn ensure_session_creation_allowed() -> Result<(), String> {
    if !crate::app_isolation_policy::current().live_sessions() {
        return Err("Terminal creation is disabled in isolated GUI mode.".to_owned());
    }
    Ok(())
}

pub fn spawn_demo_session(
    size: PtySize,
    terminal_appearance: TerminalAppearance,
) -> Result<
    (
        Box<dyn Write + Send>,
        Box<dyn Pty>,
        Arc<Mutex<ScreenBuffer>>,
        String,
        String,
        String,
    ),
    String,
> {
    spawn_shell_in(size, terminal_appearance, None)
}

/// A plain shell, started in `cwd` when given.
pub fn spawn_shell_in(
    size: PtySize,
    terminal_appearance: TerminalAppearance,
    cwd: Option<&std::path::Path>,
) -> Result<
    (
        Box<dyn Write + Send>,
        Box<dyn Pty>,
        Arc<Mutex<ScreenBuffer>>,
        String,
        String,
        String,
    ),
    String,
> {
    ensure_session_creation_allowed()?;
    let mut cmd = fallback_command_with_terminal_appearance(terminal_appearance);
    cmd.cwd = cwd.map(std::path::Path::to_path_buf);
    spawn_with_command(&cmd, "shell".to_string(), size)
}

pub fn spawn_session_for_profile(
    profile: &Profile,
    size: PtySize,
    claude_classic_renderer: bool,
    terminal_appearance: TerminalAppearance,
) -> Result<
    (
        Box<dyn Write + Send>,
        Box<dyn Pty>,
        Arc<Mutex<ScreenBuffer>>,
        String,
        String,
        String,
    ),
    String,
> {
    ensure_session_creation_allowed()?;
    let cmd = command_for_profile_with_terminal_appearance(
        profile,
        claude_classic_renderer,
        terminal_appearance,
    );
    spawn_with_command(&cmd, profile.name.clone(), size)
}

pub fn spawn_with_command(
    cmd: &SpawnConfig,
    profile_name: String,
    size: PtySize,
) -> Result<
    (
        Box<dyn Write + Send>,
        Box<dyn Pty>,
        Arc<Mutex<ScreenBuffer>>,
        String,
        String,
        String,
    ),
    String,
> {
    ensure_session_creation_allowed()?;
    eprintln!(
        "[muxdock] spawning: program={} args={:?} cwd={:?} size={}x{}",
        cmd.program, cmd.args, cmd.cwd, size.cols, size.rows
    );
    let pty = spawn_pty(cmd, size).map_err(|e| e.to_string())?;
    eprintln!("[muxdock] spawn OK ({profile_name})");
    let writer = pty.writer();
    let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
        cols: size.cols,
        rows: size.rows,
    })));
    let cwd = cmd
        .cwd
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned())
        .or_else(|| {
            std::env::current_dir()
                .ok()
                .map(|p| p.to_string_lossy().into_owned())
        })
        .unwrap_or_default();
    Ok((writer, pty, screen, profile_name, cwd, cmd.program.clone()))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::panic, clippy::unwrap_used)]
    use super::*;
    use std::collections::HashMap;
    use std::time::Duration;

    use muxdock_core::agent::AgentAdapter;
    use muxdock_core::profile::AgentKind;
    use muxdock_share_proto::snapshot_codec::decode_snapshot;

    struct InputCapture(Arc<Mutex<Vec<u8>>>);

    impl Write for InputCapture {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn shared_input_withdraws_continue_and_invalidates_delayed_return() {
        for win32 in [false, true] {
            let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
                cols: 100,
                rows: 8,
            })));
            let runtime = TerminalRuntime::new(Arc::clone(&screen));
            runtime.feed_output(b"Selected model is at capacity.");
            if win32 {
                runtime.feed_output(b"\x1b[?9001h");
            }
            let output = Arc::new(Mutex::new(Vec::new()));
            let writer: Mutex<Box<dyn Write + Send>> =
                Mutex::new(Box::new(InputCapture(Arc::clone(&output))));
            let activity = SessionActivity::default();
            assert!(
                activity
                    .capacity_retry
                    .lock()
                    .unwrap()
                    .begin_automatic_attempt(1)
            );
            assert!(
                activity
                    .write_capacity_retry(&screen, &writer, 1, true)
                    .unwrap()
            );
            let user = crate::terminal_handler::terminal_text_bytes("/resume", win32);
            activity.write_user_input(&screen, &writer, &user).unwrap();
            assert!(
                !activity
                    .write_capacity_retry(&screen, &writer, 1, false)
                    .unwrap()
            );
            let mut expected = crate::terminal_handler::terminal_text_bytes("continue", win32);
            expected.extend(capacity_retry_cancel_bytes(win32));
            expected.extend(user);
            assert_eq!(*output.lock().unwrap(), expected);
            assert!(
                !activity
                    .capacity_retry
                    .lock()
                    .unwrap()
                    .begin_automatic_attempt(1)
            );
        }
    }

    #[test]
    fn shared_input_before_retry_text_prevents_both_automatic_phases() {
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 100,
            rows: 8,
        })));
        let runtime = TerminalRuntime::new(Arc::clone(&screen));
        runtime.feed_output(b"Selected model is at capacity.");
        let output = Arc::new(Mutex::new(Vec::new()));
        let writer: Mutex<Box<dyn Write + Send>> =
            Mutex::new(Box::new(InputCapture(Arc::clone(&output))));
        let activity = SessionActivity::default();
        assert!(
            activity
                .capacity_retry
                .lock()
                .unwrap()
                .begin_automatic_attempt(1)
        );
        activity.write_user_input(&screen, &writer, b"/").unwrap();
        assert!(
            !activity
                .write_capacity_retry(&screen, &writer, 1, true)
                .unwrap()
        );
        assert!(
            !activity
                .write_capacity_retry(&screen, &writer, 1, false)
                .unwrap()
        );
        assert_eq!(*output.lock().unwrap(), b"/");
    }

    #[test]
    fn capacity_retry_still_submits_once_and_disable_withdraws_staged_text() {
        for disable in [false, true] {
            let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
                cols: 100,
                rows: 8,
            })));
            let runtime = TerminalRuntime::new(Arc::clone(&screen));
            runtime.feed_output(b"Selected model is at capacity.");
            let output = Arc::new(Mutex::new(Vec::new()));
            let writer: Mutex<Box<dyn Write + Send>> =
                Mutex::new(Box::new(InputCapture(Arc::clone(&output))));
            let activity = SessionActivity::default();
            assert!(
                activity
                    .capacity_retry
                    .lock()
                    .unwrap()
                    .begin_automatic_attempt(1)
            );
            assert!(
                activity
                    .write_capacity_retry(&screen, &writer, 1, true)
                    .unwrap()
            );
            if disable {
                activity.cancel_capacity_retry(&screen, &writer).unwrap();
            }
            assert_eq!(
                activity
                    .write_capacity_retry(&screen, &writer, 1, false)
                    .unwrap(),
                !disable
            );
            assert!(
                !activity
                    .write_capacity_retry(&screen, &writer, 1, false)
                    .unwrap()
            );
            assert!(
                !activity
                    .capacity_retry
                    .lock()
                    .unwrap()
                    .begin_automatic_attempt(1)
            );
            assert_eq!(
                *output.lock().unwrap(),
                if disable {
                    b"continue\x15".as_slice()
                } else {
                    b"continue\r".as_slice()
                }
            );
        }
    }

    #[test]
    fn capacity_retry_does_not_loop_on_additional_visible_errors() {
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 100,
            rows: 8,
        })));
        let runtime = TerminalRuntime::new(Arc::clone(&screen));
        runtime.feed_output(b"Selected model is at capacity.");
        let output = Arc::new(Mutex::new(Vec::new()));
        let writer: Mutex<Box<dyn Write + Send>> =
            Mutex::new(Box::new(InputCapture(Arc::clone(&output))));
        let activity = SessionActivity::default();

        assert!(
            activity
                .capacity_retry
                .lock()
                .unwrap()
                .begin_automatic_attempt(1)
        );
        assert!(
            activity
                .write_capacity_retry(&screen, &writer, 1, true)
                .unwrap()
        );
        assert!(
            activity
                .write_capacity_retry(&screen, &writer, 1, false)
                .unwrap()
        );

        // Codex keeps the first error in the visible history and may append
        // another marker while the provider remains unavailable. That must
        // not create an automatic continue loop.
        runtime.feed_output(b"\nSelected model is at capacity.");
        let marker_count =
            muxdock_core::agent_dock::capacity_retry::codex_capacity_retry_marker_count(
                &screen.lock().unwrap(),
            );
        assert_eq!(marker_count, Some(2));
        activity
            .capacity_retry
            .lock()
            .unwrap()
            .refresh(marker_count);
        assert!(
            !activity
                .capacity_retry
                .lock()
                .unwrap()
                .begin_automatic_attempt(2)
        );

        assert_eq!(*output.lock().unwrap(), b"continue\r");
    }

    /// Codex retries capacity failures inside the running turn. A delayed
    /// phase that finds the working line back on screen must neither type nor
    /// submit `continue` (Codex would steer it into the live turn), and must
    /// withdraw text it already staged.
    #[test]
    fn capacity_retry_backs_off_while_codex_turn_is_running() {
        for staged in [false, true] {
            let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
                cols: 100,
                rows: 8,
            })));
            let runtime = TerminalRuntime::new(Arc::clone(&screen));
            runtime.feed_output(b"Selected model is at capacity.");
            let output = Arc::new(Mutex::new(Vec::new()));
            let writer: Mutex<Box<dyn Write + Send>> =
                Mutex::new(Box::new(InputCapture(Arc::clone(&output))));
            let activity = SessionActivity::default();
            assert!(
                activity
                    .capacity_retry
                    .lock()
                    .unwrap()
                    .begin_automatic_attempt(1)
            );
            if staged {
                assert!(
                    activity
                        .write_capacity_retry(&screen, &writer, 1, true)
                        .unwrap()
                );
            }
            runtime.feed_output(
                b"\r\n\xe2\x80\xa2 Reconnecting... 2/5 (9s \xe2\x80\xa2 esc to interrupt)",
            );
            assert!(
                !activity
                    .write_capacity_retry(&screen, &writer, 1, !staged)
                    .unwrap()
            );
            assert_eq!(
                *output.lock().unwrap(),
                if staged {
                    b"continue\x15".as_slice()
                } else {
                    b"".as_slice()
                }
            );
            // No user latch: if the turn then ends on this error, it is still
            // retried once.
            assert!(
                activity
                    .capacity_retry
                    .lock()
                    .unwrap()
                    .should_retry(Some(1))
            );
        }
    }

    fn feed_notification(runtime: &TerminalRuntime, bytes: &[u8]) -> FeedNotification {
        let change = runtime.feed_output_classified(bytes);
        runtime.should_notify_after_feed(change, false)
    }

    fn feed_requests_repaint(runtime: &TerminalRuntime, bytes: &[u8]) -> bool {
        feed_notification(runtime, bytes) != FeedNotification::None
    }

    fn background_relay_claude(initial: &[u8]) -> Arc<TerminalRuntime> {
        let runtime = TerminalRuntime::new(Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 80,
            rows: 4,
        }))));
        // Seed the canonical relay grid before installing its committed
        // Agent Dock semantic baseline.
        runtime.feed_output(initial);
        runtime.set_screen_semantic_tool(ToolKind::ClaudeCode);
        runtime.set_render_visible(false);
        runtime
    }

    #[test]
    fn reactivating_a_background_terminal_requires_a_follow_up_frame() {
        assert!(visibility_transition_requires_follow_up(false, true));
        assert!(!visibility_transition_requires_follow_up(true, true));
        assert!(!visibility_transition_requires_follow_up(false, false));
        assert!(!visibility_transition_requires_follow_up(true, false));
    }

    #[test]
    fn terminal_runtime_orders_output_resize_and_snapshot_cut() {
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 10,
            rows: 3,
        })));
        let runtime = TerminalRuntime::new(screen);
        // Every output is its own frame here; ADR-0258 coalescing has its own tests.
        runtime.set_host_output_coalesce_window(Duration::ZERO);
        let (sender, mut receiver) = mpsc::channel(4);
        let generation = runtime.attach_host_share(sender).unwrap();

        runtime.feed_output(b"abc");
        let mut pty_resized = false;
        assert!(runtime.resize_with(12, 4, || pty_resized = true));
        assert!(pty_resized);

        match receiver.try_recv().unwrap() {
            HostTerminalOutbound::Output {
                terminal_seq,
                reset,
                bytes,
            } => {
                assert_eq!(terminal_seq, TerminalSeq::new(1));
                assert!(reset, "the first shared output starts the stream");
                assert_eq!(bytes, b"abc");
            }
            _ => panic!("expected ordered host output"),
        }
        match receiver.try_recv().unwrap() {
            HostTerminalOutbound::Resize {
                terminal_seq,
                cols,
                rows,
            } => {
                assert_eq!(terminal_seq, TerminalSeq::new(2));
                assert_eq!((cols, rows), (12, 4));
            }
            _ => panic!("expected ordered terminal resize"),
        }

        let (base_terminal_seq, encoded) = runtime.encode_snapshot_for_share(generation).unwrap();
        assert_eq!(base_terminal_seq, TerminalSeq::new(2));
        let decoded = decode_snapshot(encoded.compressed_bytes(), encoded.descriptor()).unwrap();
        assert_eq!(decoded.base_terminal_seq, TerminalSeq::new(2));
        assert_eq!(
            (decoded.canonical_size.cols, decoded.canonical_size.rows),
            (12, 4)
        );
        let primary_text: String = decoded
            .screen
            .primary
            .cells
            .iter()
            .map(|cell| cell.ch)
            .collect();
        assert!(primary_text.contains("abc"));

        let client_id = ClientId::from_bytes([0x31; 16]);
        runtime
            .enqueue_snapshot_for_share(generation, client_id, base_terminal_seq, encoded)
            .unwrap();
        match receiver.try_recv().unwrap() {
            HostTerminalOutbound::Snapshot {
                client_id: actual_client_id,
                base_terminal_seq: actual_base,
                ..
            } => {
                assert_eq!(actual_client_id, client_id);
                assert_eq!(actual_base, TerminalSeq::new(2));
            }
            _ => panic!("expected terminal snapshot after its exact cut"),
        }

        // ADR-0257: the first output after the cut restarts the compressed
        // stream, so the joiner can decode from there; later output does not.
        runtime.feed_output(b"def");
        runtime.feed_output(b"ghi");
        for (expected_seq, expected_reset) in [(3, true), (4, false)] {
            match receiver.try_recv().unwrap() {
                HostTerminalOutbound::Output {
                    terminal_seq,
                    reset,
                    ..
                } => {
                    assert_eq!(terminal_seq, TerminalSeq::new(expected_seq));
                    assert_eq!(reset, expected_reset);
                }
                _ => panic!("expected output after the snapshot cut"),
            }
        }
    }

    #[test]
    fn held_pane_input_never_reaches_the_pty_and_enter_asks_for_a_relaunch() {
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 20,
            rows: 4,
        })));
        let output = Arc::new(Mutex::new(Vec::new()));
        let writer: Mutex<Box<dyn Write + Send>> =
            Mutex::new(Box::new(InputCapture(Arc::clone(&output))));
        let activity = SessionActivity::default();
        activity.set_held(true);

        activity
            .write_viewer_input(&screen, &writer, b"abc")
            .unwrap();
        assert!(!activity.take_relaunch_request(), "other keys are dropped");
        // An attachment reference never relaunches a pane.
        activity
            .write_user_input(&screen, &writer, b"note\r")
            .unwrap();
        assert!(!activity.take_relaunch_request());
        // A Windows-console viewer sends Enter as a DEC 9001 record pair.
        activity
            .write_viewer_input(
                &screen,
                &writer,
                b"\x1b[13;28;13;1;0;1_\x1b[13;28;13;0;0;1_",
            )
            .unwrap();
        assert!(activity.take_relaunch_request());
        assert!(!activity.take_relaunch_request(), "a request is taken once");
        assert!(
            output.lock().unwrap().is_empty(),
            "the dead PTY got nothing"
        );

        activity
            .write_viewer_input(&screen, &writer, b"\r")
            .unwrap();
        activity.reset_for_relaunch();
        assert!(
            !activity.take_relaunch_request(),
            "a relaunch drops a request it already served"
        );
        activity.write_user_input(&screen, &writer, b"x").unwrap();
        assert_eq!(*output.lock().unwrap(), b"x");
    }

    #[test]
    fn human_input_time_reads_none_until_noted_and_never_goes_negative() {
        let activity = SessionActivity::default();
        assert_eq!(activity.ms_since_human_input(5_000), None);
        activity.note_human_input_at(2_000);
        assert_eq!(activity.ms_since_human_input(5_000), Some(3_000));
        assert_eq!(
            activity.ms_since_human_input(1_000),
            Some(0),
            "a clock that stepped back reads as just now"
        );
        activity.note_human_input_at(0);
        assert_eq!(
            activity.ms_since_human_input(10),
            Some(9),
            "an input at the epoch still counts as an input"
        );
    }

    #[test]
    fn note_human_input_records_the_wall_clock() {
        let activity = SessionActivity::default();
        let before = u64::try_from(crate::config::epoch_ms()).unwrap();
        activity.note_human_input();
        let after = u64::try_from(crate::config::epoch_ms()).unwrap();
        let since = activity.ms_since_human_input(after).unwrap();
        assert!(since <= after - before, "{since} ms is older than the call");
    }

    #[test]
    fn desktop_and_viewer_input_mark_human_input_but_automatic_writes_do_not() {
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 20,
            rows: 4,
        })));
        let output = Arc::new(Mutex::new(Vec::new()));
        let writer: Mutex<Box<dyn Write + Send>> =
            Mutex::new(Box::new(InputCapture(Arc::clone(&output))));
        let activity = SessionActivity::default();

        // Scheduled input and Test Loop injections only clear "needs input";
        // capacity retries write through their own path.
        activity.note_user_input();
        activity
            .write_capacity_retry(&screen, &writer, 1, true)
            .unwrap();
        activity.cancel_capacity_retry(&screen, &writer).unwrap();
        assert_eq!(activity.ms_since_human_input(u64::MAX), None);

        // Input to a held pane never reaches anyone.
        activity.set_held(true);
        activity
            .write_viewer_input(&screen, &writer, b"abc")
            .unwrap();
        assert_eq!(activity.ms_since_human_input(u64::MAX), None);
        activity.set_held(false);

        activity.write_user_input(&screen, &writer, b"x").unwrap();
        let desktop = activity.ms_since_human_input(u64::MAX);
        assert!(desktop.is_some(), "desktop input is human input");

        let viewer = SessionActivity::default();
        viewer.write_viewer_input(&screen, &writer, b"y").unwrap();
        assert!(
            viewer.ms_since_human_input(u64::MAX).is_some(),
            "Live Share viewer input is human input"
        );
    }

    #[test]
    fn relaunch_resets_the_shared_stream_and_drops_the_old_readers_bytes() {
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 20,
            rows: 4,
        })));
        let runtime = TerminalRuntime::new(Arc::clone(&screen));
        runtime.set_host_output_coalesce_window(Duration::ZERO);
        let (sender, mut receiver) = mpsc::channel(8);
        let _generation = runtime.attach_host_share(sender).unwrap();

        let old = runtime.reader_epoch();
        let dead = b"\x1b[?1049h\x1b[?1h\x1b]0;old\x07dead";
        assert!(runtime.feed_reader_output_classified(old, dead).is_some());
        runtime.begin_relaunch();
        let new = runtime.reader_epoch();
        assert_ne!(new, old);
        assert!(
            runtime
                .feed_reader_output_classified(old, b"late")
                .is_none(),
            "the old reader's bytes are dropped"
        );
        assert!(
            runtime
                .feed_reader_output_classified(new, b"fresh")
                .is_some()
        );

        // A share of the pane sees one ordered stream: the dead output, the
        // reset, then the relaunched process. No snapshot is needed.
        let frames: Vec<(u64, Vec<u8>)> = std::iter::from_fn(|| receiver.try_recv().ok())
            .map(|frame| match frame {
                HostTerminalOutbound::Output {
                    terminal_seq,
                    bytes,
                    ..
                } => (terminal_seq.get(), bytes),
                _ => panic!("expected host output"),
            })
            .collect();
        assert_eq!(
            frames,
            vec![
                (1, dead.to_vec()),
                (2, RELAUNCH_RESET.to_vec()),
                (3, b"fresh".to_vec())
            ]
        );

        let screen = screen.lock().unwrap();
        assert!(!screen.on_alt_screen(), "the reset leaves the alt screen");
        assert!(!screen.modes().cursor_keys_application);
        assert!(screen.title().is_empty());
        assert_eq!(screen.row_text(0).trim_end(), "fresh");
    }

    fn coalescing_runtime() -> (
        Arc<TerminalRuntime>,
        mpsc::Receiver<HostTerminalOutbound>,
        u64,
    ) {
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 20,
            rows: 4,
        })));
        let runtime = TerminalRuntime::new(screen);
        runtime.set_host_output_coalesce_window(Duration::from_secs(60));
        let (sender, receiver) = mpsc::channel(8);
        let generation = runtime.attach_host_share(sender).unwrap();
        (runtime, receiver, generation)
    }

    fn next_output(receiver: &mut mpsc::Receiver<HostTerminalOutbound>) -> (u64, bool, Vec<u8>) {
        match receiver.try_recv().unwrap() {
            HostTerminalOutbound::Output {
                terminal_seq,
                reset,
                bytes,
            } => (terminal_seq.get(), reset, bytes),
            _ => panic!("expected host output"),
        }
    }

    #[test]
    fn host_output_within_the_window_leaves_as_one_frame() {
        let (runtime, mut receiver, generation) = coalescing_runtime();
        runtime.feed_output(b"a");
        runtime.feed_output(b"b");
        runtime.feed_output(b"c");
        // Output after a quiet spell leaves at once; the rest waits.
        assert_eq!(next_output(&mut receiver), (1, true, b"a".to_vec()));
        assert!(receiver.try_recv().is_err());

        runtime.flush_host_output(generation);
        assert_eq!(next_output(&mut receiver), (2, false, b"bc".to_vec()));
        runtime.flush_host_output(generation);
        assert!(receiver.try_recv().is_err());
    }

    #[test]
    fn held_output_leaves_before_a_resize_and_a_snapshot_cut() {
        let (runtime, mut receiver, generation) = coalescing_runtime();
        runtime.feed_output(b"a");
        runtime.feed_output(b"b");
        assert!(runtime.resize_with(21, 4, || {}));
        assert_eq!(next_output(&mut receiver), (1, true, b"a".to_vec()));
        assert_eq!(next_output(&mut receiver), (2, false, b"b".to_vec()));
        assert!(matches!(
            receiver.try_recv().unwrap(),
            HostTerminalOutbound::Resize { terminal_seq, .. } if terminal_seq == TerminalSeq::new(3)
        ));

        runtime.feed_output(b"c");
        let (base_terminal_seq, _encoded) = runtime.encode_snapshot_for_share(generation).unwrap();
        // "c" is in the snapshot's screen, so it takes a number before the cut.
        assert_eq!(next_output(&mut receiver), (4, false, b"c".to_vec()));
        assert_eq!(base_terminal_seq, TerminalSeq::new(4));

        runtime.feed_output(b"d");
        runtime.flush_host_output(generation);
        assert_eq!(next_output(&mut receiver), (5, true, b"d".to_vec()));
    }

    #[test]
    fn output_after_remote_input_is_sent_at_once() {
        let (runtime, mut receiver, _generation) = coalescing_runtime();
        runtime.feed_output(b"prompt");
        assert_eq!(next_output(&mut receiver).2, b"prompt".to_vec());
        runtime.note_remote_input();
        runtime.feed_output(b"x");
        assert_eq!(next_output(&mut receiver), (2, false, b"x".to_vec()));
    }

    #[test]
    fn held_output_leaves_once_it_reaches_the_size_limit() {
        let (runtime, mut receiver, _generation) = coalescing_runtime();
        runtime.feed_output(b"a");
        assert_eq!(next_output(&mut receiver).0, 1);
        let chunk = vec![b'x'; 4096];
        for _ in 0..(HOST_OUTPUT_COALESCE_MAX_BYTES / chunk.len()) {
            runtime.feed_output(&chunk);
        }
        let (seq, _, bytes) = next_output(&mut receiver);
        assert_eq!(seq, 2);
        assert_eq!(bytes.len(), HOST_OUTPUT_COALESCE_MAX_BYTES);
    }

    #[test]
    fn terminal_runtime_queue_overflow_detaches_only_sharing() {
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 10,
            rows: 3,
        })));
        let runtime = TerminalRuntime::new(screen);
        // Every output is its own frame here; ADR-0258 coalescing has its own tests.
        runtime.set_host_output_coalesce_window(Duration::ZERO);
        let (sender, mut receiver) = mpsc::channel(1);
        let first_generation = runtime.attach_host_share(sender).unwrap();

        runtime.feed_output(b"a");
        runtime.feed_output(b"b");

        match receiver.try_recv().unwrap() {
            HostTerminalOutbound::Output {
                terminal_seq,
                bytes,
                ..
            } => {
                assert_eq!(terminal_seq, TerminalSeq::new(1));
                assert_eq!(bytes, b"a");
            }
            _ => panic!("expected first queued output"),
        }
        assert!(matches!(
            receiver.try_recv(),
            Err(mpsc::error::TryRecvError::Disconnected)
        ));
        assert!(runtime.encode_snapshot_for_share(first_generation).is_err());

        let (replacement, mut replacement_receiver) = mpsc::channel(1);
        let second_generation = runtime.attach_host_share(replacement).unwrap();
        assert_ne!(second_generation, first_generation);
        runtime.feed_output(b"c");
        match replacement_receiver.try_recv().unwrap() {
            HostTerminalOutbound::Output {
                terminal_seq,
                reset,
                bytes,
            } => {
                assert_eq!(terminal_seq, TerminalSeq::new(1));
                assert!(reset, "a new share starts a new stream");
                assert_eq!(bytes, b"c");
            }
            _ => panic!("expected the real terminal to remain usable"),
        }
    }

    #[test]
    fn terminal_runtime_reattaches_after_recoverable_queue_failure() {
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 10,
            rows: 3,
        })));
        let runtime = TerminalRuntime::new(screen);
        // Every output is its own frame here; ADR-0258 coalescing has its own tests.
        runtime.set_host_output_coalesce_window(Duration::ZERO);
        let (sender, mut receiver) = mpsc::channel(1);
        let generation = runtime.attach_host_share(sender.clone()).unwrap();

        runtime.feed_output(b"a");
        runtime.feed_output(b"b");
        runtime.feed_output(b"c");

        let failure = runtime.host_share_failure(generation).unwrap();
        assert!(failure.recoverable);
        assert_eq!(failure.reason, "host relay output queue is full");
        assert_eq!(
            runtime.host_share_terminal_seq(generation).unwrap(),
            TerminalSeq::new(3)
        );
        assert!(matches!(
            receiver.try_recv().unwrap(),
            HostTerminalOutbound::Output {
                terminal_seq,
                bytes,
                ..
            } if terminal_seq == TerminalSeq::new(1) && bytes == b"a"
        ));

        runtime.reattach_host_share(generation, sender).unwrap();
        assert!(runtime.host_share_failure(generation).is_none());

        runtime.feed_output(b"d");
        assert!(matches!(
            receiver.try_recv().unwrap(),
            HostTerminalOutbound::Output {
                terminal_seq,
                bytes,
                ..
            } if terminal_seq == TerminalSeq::new(4) && bytes == b"d"
        ));
        assert_eq!(
            runtime.encode_snapshot_for_share(generation).unwrap().0,
            TerminalSeq::new(4)
        );
    }

    #[test]
    fn relayed_runtime_restores_parser_state_and_applies_only_host_resize() {
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 10,
            rows: 3,
        })));
        let host = TerminalRuntime::new(screen);
        let (sender, _receiver) = mpsc::channel(4);
        let generation = host.attach_host_share(sender).unwrap();

        host.feed_output(b"abc\x1b[2;");
        let (base_terminal_seq, encoded) = host.encode_snapshot_for_share(generation).unwrap();
        let descriptor = encoded.descriptor();
        let snapshot = muxdock_share_proto::snapshot_codec::decode_snapshot(
            encoded.compressed_bytes(),
            descriptor,
        )
        .unwrap();
        let (restored_base, relayed) = TerminalRuntime::from_bootstrap(snapshot).unwrap();
        assert_eq!(restored_base, base_terminal_seq);

        host.feed_output(b"3H@");
        assert!(relayed.apply_relay_output(b"3H@"));
        {
            let screen = relayed.screen();
            let guard = screen.lock().unwrap();
            assert_eq!(guard.cell(1, 2).ch, '@');
            assert_eq!(guard.size(), ScreenSize { cols: 10, rows: 3 });
            drop(guard);
        }

        assert!(relayed.apply_relay_resize(14, 5));
        assert!(!relayed.apply_relay_resize(14, 5));
        assert_eq!(
            relayed.screen().lock().unwrap().size(),
            ScreenSize { cols: 14, rows: 5 }
        );
    }

    #[test]
    fn relayed_runtime_refreshes_snapshot_without_replacing_ui_identity() {
        let host = TerminalRuntime::new(Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 10,
            rows: 3,
        }))));
        let (sender, _receiver) = mpsc::channel(8);
        let generation = host.attach_host_share(sender).unwrap();

        host.feed_output(b"old");
        let (_, first_encoded) = host.encode_snapshot_for_share(generation).unwrap();
        let first_snapshot = muxdock_share_proto::snapshot_codec::decode_snapshot(
            first_encoded.compressed_bytes(),
            first_encoded.descriptor(),
        )
        .unwrap();
        let (_, relayed) = TerminalRuntime::from_bootstrap(first_snapshot).unwrap();
        let mounted_screen = relayed.screen();

        host.feed_output(b"\x1b[2J\x1b[Hfresh\x1b[2;");
        let (fresh_base, fresh_encoded) = host.encode_snapshot_for_share(generation).unwrap();
        let fresh_snapshot = muxdock_share_proto::snapshot_codec::decode_snapshot(
            fresh_encoded.compressed_bytes(),
            fresh_encoded.descriptor(),
        )
        .unwrap();
        assert_eq!(
            relayed.restore_bootstrap(fresh_snapshot).unwrap(),
            fresh_base
        );
        assert!(Arc::ptr_eq(&mounted_screen, &relayed.screen()));
        assert_eq!(mounted_screen.lock().unwrap().cell(0, 0).ch, 'f');

        host.feed_output(b"3H@");
        assert!(relayed.apply_relay_output(b"3H@"));
        assert_eq!(mounted_screen.lock().unwrap().cell(1, 2).ch, '@');
    }

    #[test]
    fn relay_output_wakes_for_real_output_but_not_title_spinner_phase() {
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 40,
            rows: 3,
        })));
        let runtime = TerminalRuntime::new(screen);

        assert!(runtime.apply_relay_output(b"x"));
        assert!(runtime.apply_relay_output("\x1b]0;⠋ Working | relay-project\x07".as_bytes()));
        assert!(
            !runtime.apply_relay_output("\x1b]0;⠙ Working | relay-project\x07".as_bytes()),
            "spinner phase alone must not wake the joiner"
        );
    }

    #[test]
    fn relay_output_releases_ordering_lock_before_native_callback() {
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 10,
            rows: 3,
        })));
        let runtime = TerminalRuntime::new(screen);
        let weak_runtime = Arc::downgrade(&runtime);
        let callback_observed_unlocked = Arc::new(AtomicBool::new(false));
        let callback_result = Arc::clone(&callback_observed_unlocked);
        runtime.set_native_visual_notifier(Some(Arc::new(move || {
            let unlocked = weak_runtime
                .upgrade()
                .is_some_and(|runtime| runtime.relay.try_lock().is_ok());
            callback_result.store(unlocked, Ordering::SeqCst);
            false
        })));

        assert!(runtime.apply_relay_output(b"x"));
        assert!(
            callback_observed_unlocked.load(Ordering::SeqCst),
            "native callback must run after the relay ordering mutex is released"
        );
    }

    #[test]
    fn relay_output_releases_one_synchronized_repaint() {
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 10,
            rows: 3,
        })));
        let runtime = TerminalRuntime::new(screen);

        assert!(!runtime.apply_relay_output(b"\x1b[?2026h"));
        assert!(!runtime.apply_relay_output(b"batched"));
        assert!(runtime.apply_relay_output(b"\x1b[?2026l"));
        assert!(
            !runtime.apply_relay_output(b"\x1b[?2026l"),
            "the synchronized batch must publish exactly once"
        );
    }

    #[test]
    fn synchronized_visual_batch_releases_as_one_routine_notification() {
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 10,
            rows: 3,
        })));
        let runtime = TerminalRuntime::new(screen);

        assert_eq!(
            feed_notification(&runtime, b"\x1b[?2026h"),
            FeedNotification::None
        );
        assert_eq!(
            feed_notification(&runtime, b"batched"),
            FeedNotification::None
        );
        assert_eq!(
            feed_notification(&runtime, b"\x1b[?2026l"),
            FeedNotification::RoutineVisual
        );
        assert_eq!(
            feed_notification(&runtime, b"\x1b[?2026l"),
            FeedNotification::None,
            "the synchronized batch must publish exactly once"
        );
    }

    #[test]
    fn relay_output_respects_visibility_and_resize_reports_real_change() {
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 10,
            rows: 3,
        })));
        let runtime = TerminalRuntime::new(screen);
        runtime.set_render_visible(false);

        assert!(!runtime.apply_relay_output(b"background"));
        assert_eq!(runtime.screen().lock().unwrap().cell(0, 0).ch, 'b');
        assert!(
            !runtime.apply_relay_resize(10, 3),
            "a repeated canonical size must not wake the joiner"
        );
        assert!(runtime.apply_relay_resize(12, 4));
        assert_eq!(
            runtime.screen().lock().unwrap().size(),
            ScreenSize { cols: 12, rows: 4 }
        );
    }

    #[test]
    fn synchronized_output_suppresses_redraw_until_reset() {
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 10,
            rows: 3,
        })));
        let runtime = TerminalRuntime::new(screen);

        assert!(feed_requests_repaint(&runtime, b"before"));
        assert!(!feed_requests_repaint(&runtime, b"\x1b[?2026h"));
        assert!(!feed_requests_repaint(&runtime, b"\x1b[2;5Hhidden"));
        assert!(feed_requests_repaint(&runtime, b"\x1b[?2026l"));
        assert!(
            !feed_requests_repaint(&runtime, b"\x1b]777;ignored\x07"),
            "the accumulated synchronized batch must publish exactly once"
        );
    }

    #[test]
    fn synchronized_output_does_not_publish_title_phase_only_batch() {
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 20,
            rows: 2,
        })));
        let runtime = TerminalRuntime::new(screen);

        assert!(feed_requests_repaint(
            &runtime,
            "\x1b]0;⠋ Working | project\x07".as_bytes()
        ));
        assert!(feed_requests_repaint(&runtime, b"\x1b[?25l"));
        assert!(!feed_requests_repaint(&runtime, b"\x1b[?2026h"));
        assert!(!feed_requests_repaint(
            &runtime,
            "\x1b]0;⠙ Working | project\x07".as_bytes()
        ));
        assert!(
            !feed_requests_repaint(&runtime, b"\x1b[?2026l"),
            "a synchronized batch with no semantic visual change stays quiet"
        );
    }

    #[test]
    fn synchronized_output_release_restores_a_visible_cursor_once() {
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 20,
            rows: 2,
        })));
        let runtime = TerminalRuntime::new(screen);

        assert!(!feed_requests_repaint(&runtime, b"\x1b[?2026h"));
        assert!(
            feed_requests_repaint(&runtime, b"\x1b[?2026l"),
            "an incidental frame during synchronization may have hidden the cursor"
        );
        assert!(
            !feed_requests_repaint(&runtime, b"\x1b]777;ignored\x07"),
            "the effective-cursor transition must publish exactly once"
        );
    }

    #[test]
    fn background_relay_claude_synchronized_rewrite_keeps_final_semantics_quiet() {
        let runtime = background_relay_claude(b"\x1b[2;1H(esc to interrupt)");
        let frames: [(&str, &[u8]); 4] = [
            ("begin", b"\x1b[?2026h"),
            ("clear", b"\x1b[2;1H\x1b[2K"),
            ("rewrite", b"\x1b[2;1H(esc to interrupt)"),
            ("reset", b"\x1b[?2026l"),
        ];

        for (label, frame) in frames {
            assert_eq!(
                runtime.apply_relay_output_classified(frame),
                FeedNotification::None,
                "{label} must not publish an intermediate semantic state"
            );
        }
        assert!(
            runtime
                .screen()
                .lock()
                .unwrap()
                .visible_contains("esc to interrupt")
        );
    }

    #[test]
    fn synchronized_output_keeps_meaningful_title_changes_urgent() {
        let runtime = background_relay_claude(b"\x1b[2;1H(esc to interrupt)");
        assert_eq!(
            runtime.apply_relay_output_classified(b"\x1b[?2026h"),
            FeedNotification::None
        );
        assert_eq!(
            runtime.apply_relay_output_classified(b"\x1b[2;1H\x1b[2K"),
            FeedNotification::None
        );
        assert!(
            !runtime
                .screen()
                .lock()
                .unwrap()
                .visible_contains("esc to interrupt"),
            "the raw grid must expose the in-flight clear for this regression"
        );
        assert_eq!(
            runtime.screen_semantics_for_status(ToolKind::ClaudeCode),
            (true, false),
            "Agent Dock must keep the committed Running state"
        );
        assert_eq!(
            runtime.apply_relay_output_classified(b"\x1b]0;relay project\x07"),
            FeedNotification::UrgentSemantic,
            "out-of-band title chrome must not wait for the grid commit"
        );
        assert_eq!(
            runtime.screen_semantics_for_status(ToolKind::ClaudeCode),
            (true, false),
            "the title wake must not expose the synchronized partial grid"
        );
        assert_eq!(
            runtime.apply_relay_output_classified(b"\x1b[2;1H(esc to interrupt)"),
            FeedNotification::None
        );
        assert_eq!(
            runtime.apply_relay_output_classified(b"\x1b[?2026l"),
            FeedNotification::None
        );
    }

    #[test]
    fn background_relay_claude_single_feed_sync_commits_only_final_semantics() {
        let stable = background_relay_claude(b"\x1b[2;1H(esc to interrupt)");
        assert_eq!(
            stable.apply_relay_output_classified(
                b"\x1b[?2026h\x1b[2;1H\x1b[2K\x1b[2;1H(esc to interrupt)\x1b[?2026l"
            ),
            FeedNotification::None,
            "one read containing a stable transaction must stay quiet"
        );

        let changed = background_relay_claude(b"\x1b[2;1H(esc to interrupt)");
        assert_eq!(
            changed.apply_relay_output_classified(b"\x1b[?2026h\x1b[2;1H\x1b[2K\x1b[?2026l"),
            FeedNotification::CoalescedSemantic,
            "Claude's final grid transition must publish once on the terminal cadence"
        );
        assert_eq!(
            changed.screen_semantics_for_status(ToolKind::ClaudeCode),
            (false, false)
        );
    }

    #[test]
    fn background_relay_claude_real_transition_publishes_only_at_sync_reset() {
        let cases: [(&str, &[u8], &[u8], bool); 2] = [
            (
                "running-to-idle",
                b"\x1b[2;1H(esc to interrupt)",
                b"\x1b[2;1H\x1b[2K",
                false,
            ),
            ("idle-to-running", b"", b"\x1b[2;1H(esc to interrupt)", true),
        ];

        for (label, initial, mutation, final_busy) in cases {
            let runtime = background_relay_claude(initial);
            assert_eq!(
                runtime.apply_relay_output_classified(b"\x1b[?2026h"),
                FeedNotification::None,
                "{label}: begin"
            );
            assert_eq!(
                runtime.apply_relay_output_classified(mutation),
                FeedNotification::None,
                "{label}: intermediate grid must stay uncommitted"
            );
            assert_eq!(
                runtime.apply_relay_output_classified(b"\x1b[?2026l"),
                FeedNotification::CoalescedSemantic,
                "{label}: final semantic state must publish exactly at reset on the terminal cadence"
            );
            assert_eq!(
                runtime
                    .screen()
                    .lock()
                    .unwrap()
                    .visible_contains("esc to interrupt"),
                final_busy,
                "{label}: final grid"
            );
        }
    }

    #[test]
    fn background_relay_claude_sync_reset_commits_without_visual_revision() {
        // With DECTCEM already hidden, toggling synchronized output does not
        // change effective cursor presentation. The reset feed therefore has
        // no visual revision of its own, but it is still the semantic commit.
        let runtime = background_relay_claude(b"\x1b[?25l\x1b[2;1H(esc to interrupt)");
        assert_eq!(
            runtime.apply_relay_output_classified(b"\x1b[?2026h"),
            FeedNotification::None
        );
        assert_eq!(
            runtime.apply_relay_output_classified(b"\x1b[2;1H\x1b[2K"),
            FeedNotification::None
        );

        let before_reset = runtime.screen().lock().unwrap().revision();
        assert_eq!(
            runtime.apply_relay_output_classified(b"\x1b[?2026l"),
            FeedNotification::CoalescedSemantic
        );
        let screen_arc = runtime.screen();
        let screen = screen_arc.lock().unwrap();
        assert_eq!(
            screen.revision().visual_revision(),
            before_reset.visual_revision(),
            "the test must exercise a reset with no visual revision"
        );
        assert!(!screen.modes().synchronized_output);
        assert!(!screen.visible_contains("esc to interrupt"));
        drop(screen);
    }

    #[test]
    fn background_terminal_suppresses_only_routine_redraws() {
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 10,
            rows: 3,
        })));
        let runtime = TerminalRuntime::new(screen);

        assert!(feed_requests_repaint(&runtime, b"visible"));
        runtime.set_render_visible(false);
        assert!(!feed_requests_repaint(&runtime, b"x"));
        assert_eq!(runtime.screen().lock().unwrap().cell(0, 7).ch, 'x');
        runtime.set_render_visible(true);
        assert!(
            !feed_requests_repaint(&runtime, b"\x1b]777;ignored\x07"),
            "selecting the tab already painted background state"
        );
        assert!(feed_requests_repaint(&runtime, b"y"));
    }

    #[test]
    fn native_visual_result_controls_only_routine_notification() {
        for (native_exclusive, expected) in [
            (false, FeedNotification::RoutineVisual),
            (true, FeedNotification::None),
        ] {
            let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
                cols: 10,
                rows: 3,
            })));
            let runtime = TerminalRuntime::new(screen);
            let callback_called = Arc::new(AtomicBool::new(false));
            let callback_result = Arc::clone(&callback_called);
            runtime.set_native_visual_notifier(Some(Arc::new(move || {
                callback_result.store(true, Ordering::SeqCst);
                native_exclusive
            })));

            assert_eq!(feed_notification(&runtime, b"x"), expected);
            assert!(callback_called.load(Ordering::SeqCst));
        }
    }

    #[test]
    fn claude_screen_semantic_transitions_use_terminal_cadence_under_native_exclusive() {
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 120,
            rows: 6,
        })));
        let runtime = TerminalRuntime::new(screen);
        runtime.set_screen_semantic_tool(ToolKind::ClaudeCode);
        runtime.set_native_visual_notifier(Some(Arc::new(|| true)));

        assert_eq!(
            feed_notification(&runtime, b"\x1b[2;1H(esc to interrupt)"),
            FeedNotification::CoalescedSemantic,
            "entering the normal busy state must retain an iced-owned semantic wake"
        );
        assert_eq!(
            feed_notification(&runtime, b"\x1b[1;1Hspinner phase 1"),
            FeedNotification::None,
            "ordinary visual output while the busy fingerprint is stable stays native-only"
        );
        assert_eq!(
            feed_notification(&runtime, b"\x1b[1;1H\x1b[2Kspinner phase 2"),
            FeedNotification::None,
            "spinner phase changes must not become semantic wakes"
        );
        assert_eq!(
            feed_notification(&runtime, b"\x1b[2;1H\x1b[2K"),
            FeedNotification::CoalescedSemantic,
            "leaving the busy state must share the high-cost terminal cadence"
        );

        let retry = concat!(
            "\x1b[5;1H",
            "Unable to connect to API - Retrying in 1s - attempt 4/10"
        );
        assert_eq!(
            feed_notification(&runtime, retry.as_bytes()),
            FeedNotification::CoalescedSemantic,
            "Claude retry is an effective busy transition even without an interrupt marker"
        );
        let retry_phase = concat!(
            "\x1b[5;1H\x1b[2K",
            "Unable to connect to API - Retrying in 0s - attempt 4/10"
        );
        assert_eq!(
            feed_notification(&runtime, retry_phase.as_bytes()),
            FeedNotification::None,
            "retry countdown animation must stay quiet while effective busy is unchanged"
        );
        assert_eq!(
            feed_notification(&runtime, b"\x1b[5;1H\x1b[2K"),
            FeedNotification::CoalescedSemantic
        );

        let shells = "\x1b[6;1Hauto mode on \u{00b7} 3 shells \u{00b7} <- for agents";
        assert_eq!(
            feed_notification(&runtime, shells.as_bytes()),
            FeedNotification::CoalescedSemantic,
            "entering Claude background-shell wait must wake status chrome"
        );
        let shell_count = "\x1b[6;1H\x1b[2Kauto mode on \u{00b7} 2 shells \u{00b7} <- for agents";
        assert_eq!(
            feed_notification(&runtime, shell_count.as_bytes()),
            FeedNotification::None,
            "the shell count is presentation detail, not another semantic transition"
        );
        assert_eq!(
            feed_notification(&runtime, b"\x1b[6;1H\x1b[2K"),
            FeedNotification::CoalescedSemantic,
            "leaving background-shell wait must wake status chrome"
        );
    }

    #[test]
    fn claude_working_row_without_interrupt_hint_is_running_for_relay_status() {
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 120,
            rows: 6,
        })));
        let runtime = TerminalRuntime::new(screen);
        runtime.set_screen_semantic_tool(ToolKind::ClaudeCode);

        let row = "\x1b[2;1H✳ Computing… (14m 51s · ↓ 67.1k tokens)";
        assert_eq!(
            feed_notification(&runtime, row.as_bytes()),
            FeedNotification::CoalescedSemantic
        );
        assert_eq!(
            runtime.screen_semantics_for_status(ToolKind::ClaudeCode),
            (true, false)
        );
    }

    #[test]
    fn claude_unsynchronized_split_rewrite_is_coalescible_but_titles_stay_urgent() {
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 120,
            rows: 6,
        })));
        let runtime = TerminalRuntime::new(screen);
        runtime.set_screen_semantic_tool(ToolKind::ClaudeCode);
        runtime.set_native_visual_notifier(Some(Arc::new(|| true)));

        assert_eq!(
            feed_notification(&runtime, b"\x1b[2;1H(esc to interrupt)"),
            FeedNotification::CoalescedSemantic
        );
        assert_eq!(
            feed_notification(&runtime, b"\x1b[2;1H\x1b[2K"),
            FeedNotification::CoalescedSemantic,
            "the transient clear must not bypass the terminal frame limiter"
        );
        assert_eq!(
            feed_notification(&runtime, b"\x1b[2;1H(esc to interrupt)"),
            FeedNotification::CoalescedSemantic,
            "the matching rewrite must coalesce with the transient clear"
        );
        assert_eq!(
            feed_notification(&runtime, b"\x1b]0;project changed\x07"),
            FeedNotification::UrgentSemantic,
            "authoritative iced-owned title chrome must remain immediate"
        );
    }

    #[test]
    fn configuring_screen_semantics_uses_the_current_grid_as_baseline() {
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 80,
            rows: 3,
        })));
        let runtime = TerminalRuntime::new(screen);
        runtime.set_native_visual_notifier(Some(Arc::new(|| true)));

        assert_eq!(
            feed_notification(&runtime, b"\x1b[2;1Hesc to interrupt"),
            FeedNotification::None,
            "unconfigured screen scraping must not infer a tool"
        );
        runtime.set_screen_semantic_tool(ToolKind::Codex);
        runtime.set_screen_semantic_tool(ToolKind::Codex);
        assert_eq!(
            feed_notification(&runtime, b"\x1b[1;1Hspinner"),
            FeedNotification::None,
            "configuration and repeated configuration preserve the current baseline"
        );
        assert_eq!(
            feed_notification(&runtime, b"\x1b[2;1H\x1b[2K"),
            FeedNotification::UrgentSemantic
        );
    }

    #[test]
    fn codex_authoritative_title_keeps_grid_churn_native_only() {
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 80,
            rows: 3,
        })));
        let runtime = TerminalRuntime::new(screen);
        runtime.set_screen_semantic_tool(ToolKind::Codex);
        runtime.set_native_visual_notifier(Some(Arc::new(|| true)));

        assert_eq!(
            feed_notification(&runtime, "\x1b]0;⠋ Working | project\x07".as_bytes()),
            FeedNotification::UrgentSemantic,
            "the authoritative title must publish the real Idle-to-Running transition"
        );
        assert_eq!(
            feed_notification(&runtime, b"\x1b[2;1Hesc to interrupt"),
            FeedNotification::None,
            "the duplicate grid marker must stay on the native-only visual route"
        );
        assert_eq!(
            feed_notification(&runtime, b"\x1b[2;1H\x1b[2K"),
            FeedNotification::None,
            "a split clear must not fabricate a Running-to-Idle chrome transition"
        );
        assert_eq!(
            feed_notification(&runtime, b"\x1b[2;1Hesc to interrupt"),
            FeedNotification::None,
            "the matching split rewrite must not fabricate another chrome transition"
        );
        assert_eq!(
            feed_notification(&runtime, b"\x1b]0;project\x07"),
            FeedNotification::UrgentSemantic,
            "the authoritative title must publish the real Running-to-Idle transition"
        );
    }

    #[test]
    fn codex_authoritative_idle_neutralizes_a_delayed_busy_grid_clear() {
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 80,
            rows: 3,
        })));
        let runtime = TerminalRuntime::new(screen);
        runtime.set_screen_semantic_tool(ToolKind::Codex);
        runtime.set_native_visual_notifier(Some(Arc::new(|| true)));

        assert_eq!(
            feed_notification(&runtime, "\x1b]0;⠋ Working | project\x07".as_bytes()),
            FeedNotification::UrgentSemantic
        );
        assert_eq!(
            feed_notification(&runtime, b"\x1b[2;1Hesc to interrupt"),
            FeedNotification::None
        );
        assert_eq!(
            feed_notification(&runtime, b"\x1b]0;project\x07"),
            FeedNotification::UrgentSemantic,
            "the Idle title may arrive before the old busy marker is cleared"
        );
        assert_eq!(
            runtime.screen_semantics_for_status(ToolKind::Codex),
            (false, false),
            "the authoritative Idle title must neutralize the committed marker"
        );
        assert_eq!(
            feed_notification(&runtime, b"\x1b[2;1H\x1b[2K"),
            FeedNotification::None,
            "the delayed grid clear must not need a second iced wake"
        );
    }

    #[test]
    fn codex_plain_title_without_a_spinner_keeps_the_grid_busy_signal() {
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 80,
            rows: 3,
        })));
        let runtime = TerminalRuntime::new(screen);
        runtime.set_screen_semantic_tool(ToolKind::Codex);
        runtime.set_native_visual_notifier(Some(Arc::new(|| true)));

        // `[tui] animations = false`: Codex titles the running turn with its
        // thread name and never draws a spinner.
        feed_notification(&runtime, b"\x1b]0;Run sleep command | project\x07");
        assert_eq!(
            feed_notification(&runtime, b"\x1b[2;1HWorking (5s - esc to interrupt)"),
            FeedNotification::UrgentSemantic,
            "without a title spinner the grid marker is the run signal"
        );
        assert_eq!(
            runtime.screen_semantics_for_status(ToolKind::Codex),
            (true, false),
            "a plain title must not hide the running turn"
        );
        assert_eq!(
            feed_notification(&runtime, b"\x1b[2;1H\x1b[2K"),
            FeedNotification::UrgentSemantic,
            "the end of the turn must still wake the status chrome"
        );
        assert_eq!(
            runtime.screen_semantics_for_status(ToolKind::Codex),
            (false, false)
        );
    }

    #[test]
    fn codex_spinner_before_configuration_makes_the_plain_title_authoritative() {
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 80,
            rows: 3,
        })));
        let runtime = TerminalRuntime::new(screen);
        feed_notification(&runtime, "\x1b]0;⠋ Working | project\x07".as_bytes());
        runtime.set_screen_semantic_tool(ToolKind::Codex);
        runtime.set_native_visual_notifier(Some(Arc::new(|| true)));

        feed_notification(&runtime, b"\x1b]0;project\x07");
        assert_eq!(
            feed_notification(&runtime, b"\x1b[2;1Hesc to interrupt"),
            FeedNotification::None,
            "a spinner seen before configuration still proves the title"
        );
        assert_eq!(
            runtime.screen_semantics_for_status(ToolKind::Codex),
            (false, false)
        );
    }

    #[test]
    fn screen_semantic_transition_is_urgent_in_the_background() {
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 80,
            rows: 3,
        })));
        let runtime = TerminalRuntime::new(screen);
        runtime.set_screen_semantic_tool(ToolKind::OpenCode);
        runtime.set_render_visible(false);

        assert_eq!(
            feed_notification(&runtime, b"\x1b[2;1Hesc interrupt"),
            FeedNotification::UrgentSemantic
        );
    }

    #[test]
    fn codex_capacity_transition_is_urgent_in_the_background() {
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 80,
            rows: 3,
        })));
        let runtime = TerminalRuntime::new(screen);
        runtime.set_screen_semantic_tool(ToolKind::Codex);
        runtime.set_render_visible(false);

        assert_eq!(
            feed_notification(
                &runtime,
                b"Selected model is at capacity. Please try a different model."
            ),
            FeedNotification::UrgentSemantic
        );
    }

    #[test]
    fn codex_background_terminals_wake_hidden_card_on_count_changes() {
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 80,
            rows: 4,
        })));
        let runtime = TerminalRuntime::new(screen);
        runtime.set_screen_semantic_tool(ToolKind::Codex);
        runtime.set_render_visible(false);
        feed_notification(&runtime, "\x1b]0;codex | project\x07› ".as_bytes());
        for count in [2, 2, 3, 0] {
            let previous = runtime.codex_background_terminals();
            let hint = if count == 0 {
                String::new()
            } else {
                format!("{count} background terminals running · /ps to view · /stop to close")
            };
            let update = format!("\x1b[2;1H\x1b[2K{hint}\x1b[1;3H");
            let wake = feed_notification(&runtime, update.as_bytes());
            let expected = (count > 0).then_some(count);
            assert_eq!(runtime.codex_background_terminals(), expected);
            assert_eq!(
                wake,
                if expected == previous {
                    FeedNotification::None
                } else {
                    FeedNotification::UrgentSemantic
                }
            );
        }
    }

    #[test]
    fn codex_effort_only_change_wakes_hidden_card_once_on_commit() {
        let runtime = TerminalRuntime::new(Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 80,
            rows: 4,
        }))));
        runtime.set_screen_semantic_tool(ToolKind::Codex);
        runtime.set_render_visible(false);
        feed_notification(
            &runtime,
            "\x1b]0;⠋ Working | example\x07› \r\nGPT-6 Sol high · ~/sample\x1b[1;3H".as_bytes(),
        );
        let update = "\x1b[2;1H\x1b[2KGPT-6 Sol xhigh · ~/sample\x1b[1;3H";
        assert_eq!(
            feed_notification(&runtime, format!("\x1b[?2026h{update}").as_bytes()),
            FeedNotification::None
        );
        assert_eq!(
            runtime.codex_model_effort(),
            Some(("gpt-6-sol".into(), "high".into()))
        );
        assert_eq!(
            feed_notification(&runtime, b"\x1b[?2026l"),
            FeedNotification::UrgentSemantic
        );
        assert_eq!(
            runtime.codex_model_effort(),
            Some(("gpt-6-sol".into(), "xhigh".into()))
        );
        assert_eq!(
            feed_notification(&runtime, update.as_bytes()),
            FeedNotification::None
        );
        for menu in [
            "› /model",
            "Select Model and Effort",
            "Select Reasoning Level for GPT-6 Sol",
        ] {
            let picker = format!("\x1b[2J\x1b[H{menu}");
            assert_eq!(
                feed_notification(&runtime, picker.as_bytes()),
                FeedNotification::None
            );
            assert_eq!(
                runtime.codex_model_effort(),
                Some(("gpt-6-sol".into(), "xhigh".into()))
            );
        }
    }

    #[test]
    fn codex_context_footer_change_wakes_with_unchanged_idle_title() {
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 80,
            rows: 4,
        })));
        let runtime = TerminalRuntime::new(screen);
        runtime.set_screen_semantic_tool(ToolKind::Codex);
        runtime.set_render_visible(false);
        feed_notification(
            &runtime,
            "\x1b]0;codex | project\x07› \r\nContext 0% used\x1b[1;3H".as_bytes(),
        );
        assert_eq!(runtime.codex_context_used_percent(), Some(0));
        assert_eq!(
            feed_notification(
                &runtime,
                b"\x1b[?2026h\x1b[2;1H\x1b[2KContext 38% used\x1b[1;3H"
            ),
            FeedNotification::None
        );
        assert_eq!(runtime.codex_context_used_percent(), Some(0));
        assert_eq!(
            feed_notification(&runtime, b"\x1b[?2026l"),
            FeedNotification::UrgentSemantic
        );
        assert_eq!(runtime.codex_context_used_percent(), Some(38));
        assert_eq!(
            feed_notification(&runtime, b"\x1b[2;1H\x1b[2KContext 38% used\x1b[1;3H"),
            FeedNotification::None
        );
        assert_eq!(
            feed_notification(&runtime, b"\x1b[2;1H\x1b[2K\x1b[1;3H"),
            FeedNotification::UrgentSemantic
        );
        assert_eq!(runtime.codex_context_used_percent(), None);
    }

    #[test]
    fn codex_context_replays_real_conpty_footer_and_truncation() {
        for (cols, bytes) in [
            (
                140,
                include_bytes!("../../muxdock-ui/tests/fixtures/codex-inline-0.163-conpty.ansi")
                    .as_slice(),
            ),
            (
                80,
                include_bytes!("../../muxdock-ui/tests/fixtures/codex-inline-0.163-conpty-80.ansi")
                    .as_slice(),
            ),
        ] {
            let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize { cols, rows: 40 })));
            let runtime = TerminalRuntime::new(Arc::clone(&screen));
            runtime.set_screen_semantic_tool(ToolKind::Codex);
            let commit = b"\x1b[?2026l";
            let mut offset = 0;
            let mut saw_context = false;
            while let Some(end) = bytes[offset..]
                .windows(commit.len())
                .position(|part| part == commit)
            {
                let next = offset + end + commit.len();
                runtime.feed_output(&bytes[offset..next]);
                saw_context |= runtime.codex_context_used_percent() == Some(0);
                offset = next;
            }
            runtime.feed_output(&bytes[offset..]);
            if cols == 140 {
                assert!(
                    saw_context,
                    "a real wide frame contains the fresh context footer"
                );
            }
            assert_eq!(
                runtime.codex_context_used_percent(),
                None,
                "cols={cols}, rows={:?}",
                screen.lock().unwrap().visible_rows()
            );
        }
    }

    #[test]
    fn relay_output_preserves_routine_and_urgent_classification() {
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 80,
            rows: 3,
        })));
        let runtime = TerminalRuntime::new(screen);
        runtime.set_screen_semantic_tool(ToolKind::Codex);

        assert_eq!(
            runtime.apply_relay_output_classified(b"x"),
            FeedNotification::RoutineVisual
        );
        assert_eq!(
            runtime.apply_relay_output_classified(b"\x1b[2;1Hesc to interrupt"),
            FeedNotification::UrgentSemantic
        );
        assert_eq!(
            runtime.apply_relay_output_classified(b"\x1b]0;relay title\x07"),
            FeedNotification::UrgentSemantic
        );
    }

    #[test]
    fn urgent_title_preempts_a_native_exclusive_visual_result() {
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 20,
            rows: 2,
        })));
        let runtime = TerminalRuntime::new(screen);
        let callback_called = Arc::new(AtomicBool::new(false));
        let callback_result = Arc::clone(&callback_called);
        runtime.set_native_visual_notifier(Some(Arc::new(move || {
            callback_result.store(true, Ordering::SeqCst);
            true
        })));

        assert_eq!(
            feed_notification(&runtime, b"x\x1b]0;urgent title\x07"),
            FeedNotification::UrgentSemantic
        );
        assert!(callback_called.load(Ordering::SeqCst));
    }

    #[test]
    fn title_only_output_is_urgent_even_in_the_background() {
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 20,
            rows: 2,
        })));
        let runtime = TerminalRuntime::new(screen);
        runtime.set_render_visible(false);

        let change = runtime.feed_output_classified(b"\x1b]0;background project title\x07");
        assert!(!change.visual);
        assert!(change.title);
        assert_eq!(
            runtime.should_notify_after_feed(change, false),
            FeedNotification::UrgentSemantic
        );
    }

    #[test]
    fn visibility_and_background_visual_paths_do_not_drop_a_pending_title() {
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 10,
            rows: 3,
        })));
        let runtime = TerminalRuntime::new(screen);
        runtime.title_pending.store(true, Ordering::Relaxed);
        runtime.set_render_visible(false);

        assert_eq!(
            feed_notification(&runtime, b"x"),
            FeedNotification::UrgentSemantic
        );
        assert!(!runtime.visual_pending.load(Ordering::Relaxed));
        assert_eq!(
            feed_notification(&runtime, b"y"),
            FeedNotification::None,
            "later background-only visual output remains quiet"
        );
    }

    #[test]
    fn title_spinner_noop_grid_and_real_title_are_classified() {
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 40,
            rows: 3,
        })));
        let runtime = TerminalRuntime::new(screen);

        assert!(feed_requests_repaint(
            &runtime,
            "\x1b]0;⠋ Working | project-a\x07".as_bytes()
        ));
        assert!(!feed_requests_repaint(
            &runtime,
            "\x1b]0;⠙ Working | project-a\x07".as_bytes()
        ));
        assert!(!feed_requests_repaint(
            &runtime,
            b"\x1b]777;MUXDOCK_NON_VISUAL=1\x07"
        ));
        assert!(feed_requests_repaint(&runtime, b"x"));
        assert!(feed_requests_repaint(
            &runtime,
            b"\x1b]0;plain project-b\x07"
        ));
    }

    #[test]
    fn metadata_control_feeds_stay_silent_but_visual_changes_wake() {
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 40,
            rows: 4,
        })));
        let runtime = TerminalRuntime::new(screen);

        let metadata = concat!(
            "\x1b[6n\x1b[c\x1b[>c\x1b[18t\x1b[1;31m\x1b(0\x1b(B\x1b=\x1b>",
            "\x1b[?1;7;9;1000;1002;1003;1004;1006;1007;2004;9001h",
            "\x1b[>1u\x1b[123z\x1bF",
        );
        assert!(
            !feed_requests_repaint(&runtime, metadata.as_bytes()),
            "queries, SGR, charsets, keypad/input modes, and unknown controls are future-only metadata"
        );

        assert!(
            feed_requests_repaint(&runtime, b"\x1b[2;3H"),
            "a real cursor move must wake a visible terminal"
        );
        assert!(
            !feed_requests_repaint(&runtime, b"\x1b[2;3H"),
            "repeating the current cursor position must stay silent"
        );
        assert!(
            feed_requests_repaint(&runtime, b"X"),
            "a grid write must wake a visible terminal"
        );
        assert!(
            !feed_requests_repaint(&runtime, b"\x1b[38;5;202m"),
            "changing only the attributes for future writes must stay silent"
        );
        assert!(
            feed_requests_repaint(&runtime, b"\x1b[?25l"),
            "a cursor-visibility change must wake"
        );
        assert!(!feed_requests_repaint(&runtime, b"\x1b[?25l"));
        assert!(
            !feed_requests_repaint(&runtime, b"\x1b[4;8H\x1b[6 q"),
            "moving and restyling a hidden cursor must stay silent"
        );
        assert!(feed_requests_repaint(&runtime, b"\x1b[?25h"));
        assert!(
            feed_requests_repaint(&runtime, b"\x1b[2K"),
            "a grid erase must wake"
        );
    }

    #[test]
    fn invisible_adapter_capture_still_requests_semantic_wake() {
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 40,
            rows: 3,
        })));
        let runtime = TerminalRuntime::new(screen);
        runtime.set_render_visible(false);
        let mut adapter = AgentAdapter::for_kind(AgentKind::ClaudeCode);
        let bytes = b"\x1b]777;session 12345678-1234-5678-9abc-1234567890ab\x07";

        let change = runtime.feed_output_classified(bytes);
        assert!(!change.repaint(), "private OSC must not alter the screen");
        let semantic_changed = parse_adapter_semantics(&mut adapter, bytes);
        assert!(semantic_changed);
        assert_eq!(
            runtime.should_notify_after_feed(change, semantic_changed),
            FeedNotification::UrgentSemantic
        );
    }

    /// The fallback exit signal the auto-close path relies on if the native
    /// watcher cannot be armed: after the child exits, `pty.try_wait()` must
    /// report it. On Windows ConPTY the master read never returns EOF when the
    /// child dies, so the fallback remains covered even though healthy sessions
    /// now use the event-driven process wait.
    ///
    /// A reader thread drains the PTY for the duration, mirroring production
    /// (every live session has one). This matters on Windows: ConPTY does
    /// not let the child be reaped until its output is drained, so polling
    /// `try_wait` with nothing reading never observes the exit.
    #[test]
    fn child_exit_observable_via_try_wait() {
        #[cfg(windows)]
        let cmd = SpawnConfig {
            program: "cmd.exe".into(),
            args: vec!["/C".into(), "exit".into(), "0".into()],
            cwd: None,
            env: HashMap::new(),
        };
        #[cfg(not(windows))]
        let cmd = SpawnConfig {
            program: "true".into(),
            args: vec![],
            cwd: None,
            env: HashMap::new(),
        };

        let mut pty = match spawn_pty(&cmd, PtySize::new(80, 24)) {
            Ok(p) => p,
            Err(e) => {
                // No usable TTY layer (sandboxed CI): skip rather than fail.
                eprintln!("skipping try_wait exit test: {e}");
                return;
            }
        };
        // Drain the PTY exactly as production does.
        let writer = Arc::new(Mutex::new(pty.writer()));
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 80,
            rows: 24,
        })));
        let adapter = Arc::new(Mutex::new(AgentAdapter::Shell));
        let exited = Arc::new(AtomicBool::new(false));
        let activity = Arc::new(SessionActivity::default());
        let terminal_runtime = TerminalRuntime::new(Arc::clone(&screen));
        spawn_reader_thread(
            &pty,
            terminal_runtime,
            adapter,
            writer,
            Arc::clone(&exited),
            activity,
            None,
        );

        // 3s is far longer than a process exit; generous so a slow CI box
        // doesn't flake.
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut observed = false;
        while Instant::now() < deadline {
            if matches!(pty.try_wait(), Ok(true)) {
                observed = true;
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            observed,
            "pty.try_wait never reported the child's exit — the fallback signal is broken"
        );
    }

    /// A closed session's memory is only reclaimed once its PTY is dropped: the
    /// reader thread owns the `TerminalRuntime`, and on Windows it sees EOF only
    /// after `ClosePseudoConsole`. The screen must then be freed even though the
    /// reply-writer closure inside it keeps the PTY writer alive until that point.
    #[test]
    fn dropping_the_pty_ends_the_reader_and_frees_the_screen() {
        let cmd = SpawnConfig {
            program: if cfg!(windows) { "cmd.exe" } else { "sleep" }.into(),
            args: vec![if cfg!(windows) { "/K" } else { "30" }.into()],
            cwd: None,
            env: HashMap::new(),
        };
        let mut pty = match spawn_pty(&cmd, PtySize::new(80, 24)) {
            Ok(pty) => pty,
            Err(error) => {
                eprintln!("skipping PTY release test: {error}");
                return;
            }
        };
        let writer = Arc::new(Mutex::new(pty.writer()));
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 80,
            rows: 24,
        })));
        let released = Arc::downgrade(&screen);
        spawn_reader_thread(
            &pty,
            TerminalRuntime::new(screen),
            Arc::new(Mutex::new(AgentAdapter::Shell)),
            writer,
            Arc::new(AtomicBool::new(false)),
            Arc::new(SessionActivity::default()),
            None,
        );
        assert!(
            released.upgrade().is_some(),
            "the reader thread must own the screen while the PTY is open"
        );

        pty.kill().expect("kill the PTY child");
        drop(pty);

        let deadline = Instant::now() + Duration::from_secs(5);
        while released.upgrade().is_some() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            released.upgrade().is_none(),
            "dropping the PTY did not release the session's screen"
        );
    }

    /// Production-shaped Windows guard: ConPTY output is drained by the real
    /// parser thread while the native process wait delivers one callback. No UI
    /// timer or `try_wait` loop participates.
    #[cfg(windows)]
    #[test]
    fn child_exit_watcher_notifies_without_ui_polling() {
        let cmd = SpawnConfig {
            program: "cmd.exe".into(),
            args: vec!["/C".into(), "exit".into(), "0".into()],
            cwd: None,
            env: HashMap::new(),
        };
        let mut pty = match spawn_pty(&cmd, PtySize::new(80, 24)) {
            Ok(pty) => pty,
            Err(error) => {
                eprintln!("skipping native exit watcher test: {error}");
                return;
            }
        };
        let writer = Arc::new(Mutex::new(pty.writer()));
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 80,
            rows: 24,
        })));
        let adapter = Arc::new(Mutex::new(AgentAdapter::Shell));
        let exited = Arc::new(AtomicBool::new(false));
        let activity = Arc::new(SessionActivity::default());
        let terminal_runtime = TerminalRuntime::new(Arc::clone(&screen));
        spawn_reader_thread(
            &pty,
            terminal_runtime,
            adapter,
            writer,
            Arc::clone(&exited),
            activity,
            None,
        );
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        pty.arm_exit_watcher(Box::new(move || {
            let _ = tx.send(());
        }))
        .expect("native process watcher should arm");

        assert!(
            rx.recv_timeout(Duration::from_secs(3)).is_ok(),
            "native process watcher did not report child exit"
        );
    }

    /// On Unix the reader thread additionally flags exit *immediately* on
    /// PTY EOF — the fast path that closes the tab without waiting for the
    /// poll tick. This path does not fire on Windows ConPTY (the master
    /// read stays open after the child exits), hence the cfg gate.
    #[cfg(unix)]
    #[test]
    fn reader_flags_exit_on_eof() {
        let cmd = SpawnConfig {
            program: "true".into(),
            args: vec![],
            cwd: None,
            env: HashMap::new(),
        };
        let pty = match spawn_pty(&cmd, PtySize::new(80, 24)) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("skipping reader EOF test: {e}");
                return;
            }
        };
        let writer = Arc::new(Mutex::new(pty.writer()));
        let screen = Arc::new(Mutex::new(ScreenBuffer::new(ScreenSize {
            cols: 80,
            rows: 24,
        })));
        let adapter = Arc::new(Mutex::new(AgentAdapter::Shell));
        let exited = Arc::new(AtomicBool::new(false));
        let terminal_runtime = TerminalRuntime::new(Arc::clone(&screen));

        spawn_reader_thread(
            &pty,
            terminal_runtime,
            adapter,
            writer,
            Arc::clone(&exited),
            Arc::new(SessionActivity::default()),
            None,
        );

        let deadline = Instant::now() + Duration::from_secs(2);
        while !exited.load(Ordering::SeqCst) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            exited.load(Ordering::SeqCst),
            "reader thread did not flag exit on EOF"
        );
    }
}
